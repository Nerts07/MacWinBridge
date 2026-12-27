//! The connection as a pure state machine: datagrams, user requests and the time go in; datagrams
//! and events come out. No sockets or threads, so tests can run it over a simulated bad network.
use super::crypto::{self, Key, Replay};
use super::reliable::{Rx, Tx};
use super::wire::{self, *};
use anyhow::{Context, Result, bail};
use snow::{HandshakeState, StatelessTransportState};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MS: Duration = Duration::from_millis(1);
/// Mouse updates are merged to at most one datagram per this interval.
const MOUSE_GAP: Duration = Duration::from_millis(2);
/// While the Mac is being controlled, never be quiet for longer: it keeps both Wi-Fi radios awake.
const ACTIVE_GAP: Duration = Duration::from_millis(25);
const PING_ACTIVE: Duration = Duration::from_millis(250);
const PING_IDLE: Duration = Duration::from_secs(1);
const PING_BURST: Duration = Duration::from_millis(20);
/// While files are being sent, to notice when they start to delay everything else.
const PING_BUSY: Duration = Duration::from_millis(50);
/// Controlling the Mac without hearing from it for this long gives control back to Windows.
pub const STALL: Duration = Duration::from_secs(1);
pub const TIMEOUT: Duration = Duration::from_millis(3500);
/// The reason in `Event::Down` when the other laptop went to sleep.
pub const ASLEEP: &str = "the other laptop is asleep";
pub const PAIRING_TIME: Duration = Duration::from_secs(300);
const AUDIO_HISTORY: usize = 64;
const HANDSHAKES_PER_SECOND: u32 = 40;

#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub public: Key,
    pub psk: Key,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Paired { peer: Peer, name: String },
    PairingExpired,
    /// `stamp` must be stored and handed back to `Core::new` so old connection attempts stay invalid.
    Up { addr: SocketAddr, stamp: u64 },
    Down(&'static str),
    /// Still connected, but silent for too long while the Mac was being controlled.
    Stall,
    Msg(Msg),
    Mouse(Mouse),
    Audio(Audio),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dest {
    To(SocketAddr),
    /// Every home network this computer is on.
    Lan,
}

#[derive(Default)]
pub struct Out {
    pub packets: Vec<(Dest, Vec<u8>)>,
    pub events: Vec<Event>,
}

struct Session {
    noise: StatelessTransportState,
    local: u32,
    remote: u32,
    sent: u64,
    replay: Replay,
}

impl Session {
    fn new(hs: HandshakeState, local: u32, remote: u32) -> Result<Self> {
        Ok(Session { noise: hs.into_stateless_transport_mode()?, local, remote, sent: 0, replay: Replay::default() })
    }

    fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        self.sent += 1;
        let mut p = vec![0u8; 13 + plain.len() + 16];
        p[0] = DATA;
        p[1..5].copy_from_slice(&self.remote.to_le_bytes());
        p[5..13].copy_from_slice(&self.sent.to_le_bytes());
        let n = self.noise.write_message(self.sent, plain, &mut p[13..]).expect("datagram within Noise limits");
        p.truncate(13 + n);
        p
    }

    fn open(&mut self, p: &[u8]) -> Option<Vec<u8>> {
        let counter = u64::from_le_bytes(p.get(5..13)?.try_into().ok()?);
        let mut plain = vec![0u8; p.len()];
        let n = self.noise.read_message(counter, &p[13..], &mut plain).ok()?;
        plain.truncate(n);
        self.replay.accept(counter).then_some(plain)
    }
}

struct Pairing {
    psk: Key,
    until: Instant,
    /// Windows: the attempt in flight. Mac: unused.
    hs: Option<HandshakeState>,
    retry: Instant,
    /// Mac: the one computer this code was used by. It may ask again if our reply got lost.
    used_by: Option<Key>,
    /// Mac: the shared secret handed out.
    psk_out: Key,
}

pub struct Core {
    initiator: bool,
    private: Key,
    public: Key,
    name: String,
    peer: Option<Peer>,
    /// Where the peer was last seen, or an address the user gave.
    addr: Option<SocketAddr>,
    stamp: u64,
    start: Instant,

    pairing: Option<Pairing>,
    hs: Option<(u32, HandshakeState)>,
    hs_next: Instant,
    hs_tries: u32,
    hs_bucket: (Instant, u32),

    cur: Option<Session>,
    /// Mac: answered, but the other side has not proven yet that it holds the keys.
    unproven: Option<(Session, u64)>,

    tx: [Tx; CHANNELS],
    rx: [Rx; CHANNELS],
    ack_due: bool,
    mouse: Mouse,
    mouse_dirty: bool,
    mouse_sent: Option<Instant>,
    mouse_seen: u32,
    history: VecDeque<Audio>,

    /// By the user.
    paused: bool,
    /// Because this laptop is closed or sleeping.
    asleep: bool,
    active: bool,
    stalled: bool,
    heard: Instant,
    sent: Instant,
    pinged: Instant,
    burst: u32,
    /// File transfers sent from this side.
    busy: u32,
    last_audio: Option<Instant>,
    srtt: Option<Duration>,
    rtts: VecDeque<(Instant, Duration)>,
}

pub struct Setup {
    pub initiator: bool,
    pub private: Key,
    pub public: Key,
    pub name: String,
    pub peer: Option<Peer>,
    pub addr: Option<SocketAddr>,
    pub stamp: u64,
}

impl Core {
    pub fn new(s: Setup, now: Instant) -> Self {
        Core {
            initiator: s.initiator,
            private: s.private,
            public: s.public,
            name: s.name,
            peer: s.peer,
            addr: s.addr,
            stamp: s.stamp,
            start: now,
            pairing: None,
            hs: None,
            hs_next: now,
            hs_tries: 0,
            hs_bucket: (now, 0),
            cur: None,
            unproven: None,
            tx: [Tx::new(64), Tx::new(32)],
            rx: Default::default(),
            ack_due: false,
            mouse: Mouse::default(),
            mouse_dirty: false,
            mouse_sent: None,
            mouse_seen: 0,
            history: VecDeque::new(),
            paused: false,
            asleep: false,
            active: false,
            stalled: false,
            heard: now,
            sent: now,
            pinged: now,
            burst: 0,
            busy: 0,
            last_audio: None,
            srtt: None,
            rtts: VecDeque::new(),
        }
    }

    // ---- What the application asks for ----

    pub fn is_up(&self) -> bool {
        self.cur.is_some()
    }

    pub fn addr(&self) -> Option<SocketAddr> {
        self.addr
    }

    pub fn set_addr(&mut self, addr: SocketAddr, now: Instant) {
        self.addr = Some(addr);
        self.retry_now(now);
    }

    /// Look for the peer eagerly again, for example after waking from sleep.
    pub fn retry_now(&mut self, now: Instant) {
        self.hs_tries = 0;
        self.hs_next = now;
    }

    pub fn start_pairing(&mut self, code: &str, now: Instant) -> Result<()> {
        self.pairing = Some(Pairing {
            psk: crypto::code_to_psk(code)?,
            until: now + PAIRING_TIME,
            hs: None,
            retry: now,
            used_by: None,
            psk_out: crypto::random(),
        });
        Ok(())
    }

    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }

    pub fn forget_peer(&mut self, out: &mut Out) {
        self.say_bye(out);
        self.drop_session("unpaired", out);
        self.peer = None;
        self.addr = None;
        self.unproven = None;
        self.hs = None;
    }

    /// Paused means disconnected, and deaf until resumed.
    pub fn set_paused(&mut self, on: bool, now: Instant, out: &mut Out) {
        if on {
            self.say_bye(out);
            self.drop_session("paused", out);
            self.unproven = None;
        }
        self.paused = on;
        self.retry_now(now);
    }

    /// The same because this laptop sleeps, with a word to the other one.
    pub fn set_asleep(&mut self, on: bool, now: Instant, out: &mut Out) {
        if on {
            // More than once, because nobody will be there to repeat it.
            for _ in 0..4 {
                self.datagram(&[Frame::Asleep], now, out);
            }
            self.drop_session("this laptop is closed or asleep", out);
            self.unproven = None;
        }
        self.asleep = on;
        self.retry_now(now);
    }

    fn is_off(&self) -> bool {
        self.paused || self.asleep
    }

    pub fn send(&mut self, ch: u8, msg: &Msg) {
        if self.cur.is_some() {
            self.tx[ch as usize].push(wire::encode(msg));
        }
    }

    pub fn set_mouse(&mut self, epoch: u32, x: i32, y: i32) {
        self.mouse = Mouse { epoch, seq: self.mouse.seq.wrapping_add(1), x, y };
        self.mouse_dirty = self.cur.is_some();
    }

    /// Whether the Mac is being controlled right now. Tightens keepalives and failure detection.
    pub fn set_active(&mut self, on: bool, now: Instant) {
        if on && !self.active {
            // Time spent idle must not count towards a stall.
            self.heard = self.heard.max(now - Duration::from_millis(500).min(now - self.start));
        }
        self.active = on;
        self.stalled = false;
    }

    pub fn send_audio(&mut self, a: Audio, now: Instant, out: &mut Out) {
        if self.cur.is_none() {
            return;
        }
        self.last_audio = Some(now);
        self.history.push_back(a.clone());
        if self.history.len() > AUDIO_HISTORY {
            self.history.pop_front();
        }
        self.datagram(&[Frame::Audio(a)], now, out);
    }

    pub fn nack(&mut self, seqs: Vec<u32>, now: Instant, out: &mut Out) {
        self.datagram(&[Frame::AudioNack { seqs }], now, out);
    }

    /// Measure the network with `n` quick pings.
    pub fn start_burst(&mut self, n: u32) {
        self.burst = n;
    }

    /// Sending files: measure the delay from this side too.
    pub fn set_busy(&mut self, on: bool) {
        self.busy = if on { self.busy + 1 } else { self.busy.saturating_sub(1) };
    }

    /// Whether someone would notice a delay: the Mac is being controlled, or sound is playing.
    pub fn is_delicate(&self, now: Instant) -> bool {
        self.active || self.last_audio.is_some_and(|t| now < t + Duration::from_secs(1))
    }

    /// Round trips measured within the last `span`, oldest first.
    pub fn rtts(&self, now: Instant, span: Duration) -> Vec<Duration> {
        self.rtts.iter().filter(|(t, _)| *t + span >= now).map(|(_, d)| *d).collect()
    }

    pub fn say_bye(&mut self, out: &mut Out) {
        let now = self.sent;
        // Sent twice because nothing acknowledges it.
        self.datagram(&[Frame::Bye], now, out);
        self.datagram(&[Frame::Bye], now, out);
    }

    // ---- Datagrams in ----

    /// Anything invalid is dropped without a reply, so strangers cannot tell that we are here.
    pub fn handle(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) {
        if self.is_off() {
            return;
        }
        let r = match p.first() {
            Some(&DATA) => {
                self.on_data(p, from, now, out);
                Ok(())
            }
            Some(&LINK_INIT) if !self.initiator => self.on_link_init(p, from, now, out),
            Some(&LINK_REPLY) if self.initiator => self.on_link_reply(p, from, now, out),
            Some(&PAIR_INIT) if !self.initiator => self.on_pair_init(p, from, now, out),
            Some(&PAIR_REPLY) if self.initiator => self.on_pair_reply(p, from, now, out),
            _ => Ok(()),
        };
        let _ = r;
        self.poll(now, out);
    }

    /// Handshakes cost real CPU time, so cap how many a stranger can make us attempt.
    fn admit_handshake(&mut self, now: Instant) -> Result<()> {
        if now - self.hs_bucket.0 >= Duration::from_secs(1) {
            self.hs_bucket = (now, 0);
        }
        self.hs_bucket.1 += 1;
        if self.hs_bucket.1 > HANDSHAKES_PER_SECOND {
            bail!("too many attempts");
        }
        Ok(())
    }

    fn on_pair_init(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) -> Result<()> {
        self.admit_handshake(now)?;
        let name = self.name.clone();
        let public = self.public;
        let pairing = self.pairing.as_mut().filter(|x| now < x.until).context("not pairing")?;
        let mut hs = crypto::pair_handshake(false, &pairing.psk)?;
        let mut buf = [0u8; 1024];
        let n = hs.read_message(&p[1..], &mut buf)?;
        let theirs = crypto::to_key(buf[..n].get(..32).context("short")?)?;
        let their_name = String::from_utf8_lossy(&buf[32..n]).into_owned();
        if pairing.used_by.is_some_and(|k| k != theirs) {
            bail!("code already used");
        }
        let first = pairing.used_by.replace(theirs).is_none();
        let psk = pairing.psk_out;

        let mut payload = public.to_vec();
        payload.extend_from_slice(&psk);
        payload.extend_from_slice(name.as_bytes());
        let mut reply = vec![0u8; 1024];
        reply[0] = PAIR_REPLY;
        let n = hs.write_message(&payload, &mut reply[1..])?;
        reply.truncate(n + 1);
        out.packets.push((Dest::To(from), reply));
        if first {
            self.drop_session("paired again", out);
            self.unproven = None;
            self.stamp = 0;
            self.peer = Some(Peer { public: theirs, psk });
            out.events.push(Event::Paired { peer: self.peer.clone().unwrap(), name: their_name });
        }
        Ok(())
    }

    fn on_pair_reply(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) -> Result<()> {
        let pairing = self.pairing.as_mut().context("not pairing")?;
        let hs = pairing.hs.as_mut().context("nothing in flight")?;
        let mut buf = [0u8; 1024];
        let n = hs.read_message(&p[1..], &mut buf)?;
        if n < 64 {
            bail!("short");
        }
        let peer = Peer { public: crypto::to_key(&buf[..32])?, psk: crypto::to_key(&buf[32..64])? };
        let name = String::from_utf8_lossy(&buf[64..n]).into_owned();
        self.pairing = None;
        self.drop_session("paired again", out);
        self.peer = Some(peer.clone());
        self.addr = Some(from);
        self.retry_now(now);
        out.events.push(Event::Paired { peer, name });
        Ok(())
    }

    fn on_link_init(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) -> Result<()> {
        self.admit_handshake(now)?;
        let peer = self.peer.as_ref().context("not paired")?;
        let theirs = u32::from_le_bytes(p.get(1..5).context("short")?.try_into()?);
        let mut hs = crypto::link_handshake(false, &self.private, &peer.public, &peer.psk)?;
        let mut buf = [0u8; 256];
        let n = hs.read_message(&p[5..], &mut buf)?;
        if hs.get_remote_static() != Some(&peer.public[..]) {
            bail!("a stranger");
        }
        let stamp = u64::from_le_bytes(buf[..n].try_into()?);
        if stamp <= self.stamp {
            bail!("a recording, or a duplicate");
        }
        self.stamp = stamp;
        let ours = u32::from_le_bytes(crypto::random());
        let mut reply = vec![0u8; 256];
        reply[0] = LINK_REPLY;
        reply[1..5].copy_from_slice(&theirs.to_le_bytes());
        reply[5..9].copy_from_slice(&ours.to_le_bytes());
        let n = hs.write_message(&[], &mut reply[9..])?;
        reply.truncate(9 + n);
        self.unproven = Some((Session::new(hs, ours, theirs)?, stamp));
        out.packets.push((Dest::To(from), reply));
        Ok(())
    }

    fn on_link_reply(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) -> Result<()> {
        let ours = u32::from_le_bytes(p.get(1..5).context("short")?.try_into()?);
        let theirs = u32::from_le_bytes(p.get(5..9).context("short")?.try_into()?);
        let (idx, hs) = self.hs.as_mut().context("nothing in flight")?;
        if *idx != ours {
            bail!("not for this attempt");
        }
        hs.read_message(&p[9..], &mut [0u8; 256])?;
        let (_, hs) = self.hs.take().unwrap();
        let session = Session::new(hs, ours, theirs)?;
        let stamp = self.stamp;
        self.begin(session, from, stamp, now, out);
        // Lets the Mac see right away that we hold the keys.
        self.ack_due = true;
        Ok(())
    }

    fn begin(&mut self, s: Session, addr: SocketAddr, stamp: u64, now: Instant, out: &mut Out) {
        self.drop_session("reconnected", out);
        self.cur = Some(s);
        self.addr = Some(addr);
        self.heard = now;
        self.pinged = now - PING_IDLE.min(now - self.start);
        self.pairing = None;
        out.events.push(Event::Up { addr, stamp });
    }

    fn drop_session(&mut self, why: &'static str, out: &mut Out) {
        if self.cur.take().is_none() {
            return;
        }
        self.tx = [Tx::new(64), Tx::new(32)];
        self.rx = Default::default();
        self.ack_due = false;
        self.mouse_dirty = false;
        self.mouse_seen = 0;
        self.mouse.seq = 0;
        self.history.clear();
        self.active = false;
        self.stalled = false;
        self.burst = 0;
        self.srtt = None;
        self.rtts.clear();
        self.hs_tries = 0;
        out.events.push(Event::Down(why));
    }

    fn on_data(&mut self, p: &[u8], from: SocketAddr, now: Instant, out: &mut Out) {
        let Some(idx) = p.get(1..5).map(|b| u32::from_le_bytes(b.try_into().unwrap())) else { return };
        if p.len() < 13 + 16 {
            return;
        }
        let plain = if self.cur.as_ref().is_some_and(|s| s.local == idx) {
            self.cur.as_mut().unwrap().open(p)
        } else if self.unproven.as_ref().is_some_and(|(s, _)| s.local == idx) {
            let plain = self.unproven.as_mut().unwrap().0.open(p);
            if plain.is_some() {
                let (s, stamp) = self.unproven.take().unwrap();
                self.begin(s, from, stamp, now, out);
            }
            plain
        } else {
            None
        };
        let Some(plain) = plain else { return };
        self.addr = Some(from);
        self.heard = now;
        self.stalled = false;
        self.on_plain(&plain, now, out);
    }

    fn on_plain(&mut self, plain: &[u8], now: Instant, out: &mut Out) {
        if plain.len() < 4 * CHANNELS {
            return;
        }
        let (acks, mut rest) = plain.split_at(4 * CHANNELS);
        for (ch, a) in acks.chunks_exact(4).enumerate() {
            self.tx[ch].ack(u32::from_le_bytes(a.try_into().unwrap()));
        }
        while !rest.is_empty() {
            let Ok((frame, tail)) = postcard::take_from_bytes::<Frame>(rest) else { return };
            rest = tail;
            match frame {
                Frame::Rel { ch, first, items } => {
                    let Some(rx) = self.rx.get_mut(ch as usize) else { continue };
                    self.ack_due = true;
                    for m in rx.accept(first, items.into_iter().map(|b| b.into_vec())) {
                        if let Ok(m) = postcard::from_bytes(&m) {
                            out.events.push(Event::Msg(m));
                        }
                    }
                }
                Frame::Mouse(m) => {
                    if (m.seq.wrapping_sub(self.mouse_seen) as i32) > 0 {
                        self.mouse_seen = m.seq;
                        out.events.push(Event::Mouse(m));
                    }
                }
                Frame::Ping { t } => self.datagram(&[Frame::Pong { t }], now, out),
                Frame::Pong { t } => {
                    let rtt = (now - self.start).saturating_sub(Duration::from_micros(t));
                    self.srtt = Some(self.srtt.map_or(rtt, |s| (s * 7 + rtt) / 8));
                    self.rtts.push_back((now, rtt));
                    if self.rtts.len() > 600 {
                        self.rtts.pop_front();
                    }
                }
                Frame::Audio(a) => {
                    self.last_audio = Some(now);
                    out.events.push(Event::Audio(a));
                }
                Frame::AudioNack { seqs } => {
                    for s in seqs.iter().take(AUDIO_HISTORY) {
                        if let Some(a) = self.history.iter().find(|a| a.seq == *s).cloned() {
                            self.datagram(&[Frame::Audio(a)], now, out);
                        }
                    }
                }
                Frame::Asleep => {
                    self.drop_session(ASLEEP, out);
                    // Nothing to hurry for: look only now and then until it wakes.
                    self.hs_tries = 60;
                    self.hs_next = now + Duration::from_secs(2);
                    return;
                }
                Frame::Bye => {
                    self.drop_session("the other side quit", out);
                    self.hs_next = now + Duration::from_secs(1);
                    return;
                }
            }
        }
    }

    // ---- Time and datagrams out ----

    fn rto(&self) -> Duration {
        self.srtt.map_or(30 * MS, |s| (s * 2).clamp(10 * MS, 80 * MS))
    }

    /// Current acknowledgements travel in every datagram.
    fn datagram(&mut self, frames: &[Frame], now: Instant, out: &mut Out) {
        let (Some(s), Some(addr)) = (self.cur.as_mut(), self.addr) else { return };
        let mut plain = Vec::with_capacity(MAX_PLAIN);
        for rx in &self.rx {
            plain.extend_from_slice(&rx.next().to_le_bytes());
        }
        for f in frames {
            plain.extend_from_slice(&wire::encode(f));
        }
        self.ack_due = false;
        self.sent = now;
        out.packets.push((Dest::To(addr), s.seal(&plain)));
    }

    /// Sends whatever is due. Call after every change and whenever `deadline` passes.
    pub fn poll(&mut self, now: Instant, out: &mut Out) {
        if self.pairing.as_ref().is_some_and(|p| now >= p.until) {
            let used = self.pairing.take().unwrap().used_by.is_some();
            if !used {
                out.events.push(Event::PairingExpired);
            }
        }
        if self.cur.is_some() && now >= self.heard + TIMEOUT {
            self.drop_session("no answer", out);
            self.hs_next = now;
        }
        if self.initiator && !self.is_off() && self.cur.is_none() {
            let _ = self.reach_out(now, out);
        }
        if self.cur.is_none() {
            return;
        }
        if self.active && !self.stalled && now >= self.heard + STALL {
            self.stalled = true;
            out.events.push(Event::Stall);
        }

        // Clipboard data may fill several datagrams; the limit keeps bursts short.
        for _ in 0..8 {
            let rto = self.rto();
            let mut room = MAX_PLAIN - 4 * CHANNELS - 48;
            let mut frames = vec![];
            for ch in 0..CHANNELS {
                if let Some((first, items)) = self.tx[ch].collect(now, rto, room) {
                    room = room.saturating_sub(items.iter().map(|i| i.len() + 4).sum());
                    let items = items.into_iter().map(Into::into).collect();
                    frames.push(Frame::Rel { ch: ch as u8, first, items });
                }
                if room < 1000 {
                    break; // A clipboard chunk would not fit behind this any more.
                }
            }
            // After the reliable frames, so a click is applied before the movement that followed it.
            if self.mouse_dirty && self.mouse_sent.is_none_or(|t| now >= t + MOUSE_GAP) {
                self.mouse_dirty = false;
                self.mouse_sent = Some(now);
                frames.push(Frame::Mouse(self.mouse));
            }
            if frames.is_empty() {
                break;
            }
            self.datagram(&frames, now, out);
            if !self.tx.iter().any(Tx::has_unsent) {
                break;
            }
        }
        if self.pings() && now >= self.ping_at() {
            self.pinged = now;
            self.burst = self.burst.saturating_sub(1);
            let t = (now - self.start).as_micros() as u64;
            self.datagram(&[Frame::Ping { t }], now, out);
        }
        if self.ack_due {
            self.datagram(&[], now, out);
        }
    }

    fn pings(&self) -> bool {
        self.initiator || self.busy > 0
    }

    fn ping_at(&self) -> Instant {
        if self.burst > 0 {
            self.pinged + PING_BURST
        } else if self.busy > 0 {
            let gap = if self.active { ACTIVE_GAP } else { PING_BUSY };
            self.pinged + gap
        } else if self.active {
            (self.pinged + PING_ACTIVE).min(self.sent + ACTIVE_GAP)
        } else {
            self.pinged + PING_IDLE
        }
    }

    /// Windows only: find the Mac by asking the whole home network, plus its last address.
    /// The question is encrypted to the Mac's key; to everyone else it is noise.
    fn reach_out(&mut self, now: Instant, out: &mut Out) -> Result<()> {
        let mut packet = vec![0u8; 1024];
        if let Some(p) = self.pairing.as_mut() {
            if now < p.retry {
                return Ok(());
            }
            p.retry = now + Duration::from_millis(700);
            let mut hs = crypto::pair_handshake(true, &p.psk)?;
            packet[0] = PAIR_INIT;
            let mut payload = self.public.to_vec();
            payload.extend_from_slice(self.name.as_bytes());
            let n = hs.write_message(&payload, &mut packet[1..])?;
            packet.truncate(1 + n);
            p.hs = Some(hs);
        } else if let Some(peer) = &self.peer {
            if now < self.hs_next {
                return Ok(());
            }
            self.hs_tries += 1;
            self.hs_next = now
                + match self.hs_tries {
                    0..10 => Duration::from_millis(500),
                    10..60 => Duration::from_secs(1),
                    _ => Duration::from_secs(3),
                };
            let clock = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
            self.stamp = clock.max(self.stamp + 1);
            let idx = u32::from_le_bytes(crypto::random());
            let mut hs = crypto::link_handshake(true, &self.private, &peer.public, &peer.psk)?;
            packet[0] = LINK_INIT;
            packet[1..5].copy_from_slice(&idx.to_le_bytes());
            let n = hs.write_message(&self.stamp.to_le_bytes(), &mut packet[5..])?;
            packet.truncate(5 + n);
            self.hs = Some((idx, hs));
        } else {
            return Ok(());
        }
        if let Some(a) = self.addr {
            out.packets.push((Dest::To(a), packet.clone()));
        }
        out.packets.push((Dest::Lan, packet));
        Ok(())
    }

    /// When `poll` has to run next, if nothing else happens. `None` means the program can sleep.
    pub fn deadline(&self) -> Option<Instant> {
        let mut d: Vec<Instant> = vec![];
        d.extend(self.pairing.as_ref().map(|p| p.until));
        if self.cur.is_none() {
            if self.initiator && !self.is_off() {
                match &self.pairing {
                    Some(p) => d.push(p.retry),
                    None if self.peer.is_some() => d.push(self.hs_next),
                    None => {}
                }
            }
            return d.into_iter().min();
        }
        d.push(self.heard + TIMEOUT);
        if self.active && !self.stalled {
            d.push(self.heard + STALL);
        }
        if self.pings() {
            d.push(self.ping_at());
        }
        if self.mouse_dirty {
            d.push(self.mouse_sent.map_or(self.sent, |t| t + MOUSE_GAP));
        }
        d.extend(self.tx.iter().filter_map(|t| t.deadline(self.rto())));
        if self.tx.iter().any(Tx::has_unsent) {
            d.push(self.sent + MS);
        }
        d.into_iter().min()
    }
}

#[cfg(test)]
#[path = "core_tests.rs"]
mod tests;
