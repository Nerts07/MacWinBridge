use super::*;

const WIN: &str = "192.168.1.10:50000";
const MAC: &str = "192.168.1.20:47800";
const EVIL: &str = "192.168.1.66:6666";

fn a(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// Small deterministic generator, so a failure can be repeated.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// Two cores joined by a network with loss, jitter (hence reordering) and periodic stalls.
struct Net {
    now: Instant,
    t0: Instant,
    rng: Rng,
    loss: u64,
    jitter_us: u64,
    /// Every second the air is dead for this long, like AirDrop's channel hopping.
    spike: Duration,
    cut: bool,
    win: Core,
    mac: Core,
    air: Vec<(Instant, bool, SocketAddr, Vec<u8>)>,
    win_events: Vec<(Instant, Event)>,
    mac_events: Vec<(Instant, Event)>,
    tape: Vec<(bool, Vec<u8>)>,
}

fn core(initiator: bool) -> Core {
    let (private, public) = crypto::generate_keypair().unwrap();
    let name = if initiator { "win" } else { "mac" }.to_string();
    Core::new(Setup { initiator, private, public, name, peer: None, addr: None, stamp: 0 }, Instant::now())
}

impl Net {
    fn new() -> Self {
        let now = Instant::now();
        Net {
            now,
            t0: now,
            rng: Rng(0x9E3779B97F4A7C15),
            loss: 0,
            jitter_us: 500,
            spike: Duration::ZERO,
            cut: false,
            win: core(true),
            mac: core(false),
            air: vec![],
            win_events: vec![],
            mac_events: vec![],
            tape: vec![],
        }
    }

    fn paired() -> Self {
        let mut n = Net::new();
        let code = crypto::new_code();
        n.mac.start_pairing(&code, n.now).unwrap();
        n.win.start_pairing(&code, n.now).unwrap();
        n.run(1500);
        assert!(n.win.is_up() && n.mac.is_up());
        n
    }

    fn put(&mut self, from_win: bool, out: Out) {
        for (_, p) in out.packets {
            self.tape.push((from_win, p.clone()));
            if self.cut || self.rng.chance(self.loss) {
                continue;
            }
            let mut at = self.now + Duration::from_micros(1000 + self.rng.next() % self.jitter_us.max(1));
            let phase = Duration::from_micros(((at - self.t0).as_micros() % 1_000_000) as u64);
            if phase < self.spike {
                at += self.spike - phase;
            }
            self.air.push((at, from_win, a(if from_win { WIN } else { MAC }), p));
        }
        let now = self.now;
        let log = if from_win { &mut self.win_events } else { &mut self.mac_events };
        log.extend(out.events.into_iter().map(|e| (now, e)));
    }

    fn win(&mut self, f: impl FnOnce(&mut Core)) {
        let mut out = Out::default();
        f(&mut self.win);
        self.win.poll(self.now, &mut out);
        self.put(true, out);
    }

    fn mac(&mut self, f: impl FnOnce(&mut Core)) {
        let mut out = Out::default();
        f(&mut self.mac);
        self.mac.poll(self.now, &mut out);
        self.put(false, out);
    }

    /// Advances virtual time, visiting exactly the moments where something happens.
    fn run(&mut self, ms: u64) {
        let end = self.now + Duration::from_millis(ms);
        loop {
            let next = [self.win.deadline(), self.mac.deadline(), self.air.iter().map(|p| p.0).min()];
            let next = next.into_iter().flatten().min().unwrap_or(end).max(self.now);
            if next >= end {
                self.now = end;
                return;
            }
            self.now = next;
            let mut due: Vec<_> = vec![];
            self.air.retain(|p| {
                let hit = p.0 <= next;
                if hit {
                    due.push(p.clone());
                }
                !hit
            });
            for (_, from_win, from, p) in due {
                let mut out = Out::default();
                let to = if from_win { &mut self.mac } else { &mut self.win };
                to.handle(&p, from, self.now, &mut out);
                self.put(!from_win, out);
            }
            self.win(|_| {});
            self.mac(|_| {});
        }
    }

    /// Hands one datagram to the Mac from a stranger's address and returns whether it reacted.
    fn attack_mac(&mut self, p: &[u8]) -> bool {
        let mut out = Out::default();
        self.mac.poll(self.now, &mut Out::default());
        self.mac.handle(p, a(EVIL), self.now, &mut out);
        !out.packets.is_empty() || !out.events.is_empty()
    }
}

fn key(i: u32) -> Msg {
    Msg::Key { epoch: 1, code: (i % 128) as u16, down: i.is_multiple_of(2), repeat: false }
}

fn keys_seen(ev: &[(Instant, Event)]) -> Vec<Msg> {
    ev.iter().filter_map(|(_, e)| if let Event::Msg(m @ Msg::Key { .. }) = e { Some(m.clone()) } else { None }).collect()
}

#[test]
fn pairs_and_connects() {
    let n = Net::paired();
    let peer = |ev: &[(Instant, Event)]| {
        ev.iter().find_map(|(_, e)| if let Event::Paired { peer, name } = e { Some((peer.clone(), name.clone())) } else { None }).unwrap()
    };
    let (mac_peer, win_name) = peer(&n.mac_events);
    let (win_peer, mac_name) = peer(&n.win_events);
    assert_eq!((win_name.as_str(), mac_name.as_str()), ("win", "mac"));
    assert_eq!(mac_peer.psk, win_peer.psk);
    assert_eq!(mac_peer.public, n.win.public);
    assert_eq!(win_peer.public, n.mac.public);
}

#[test]
fn pairs_over_a_terrible_network() {
    let mut n = Net::new();
    n.loss = 40;
    let code = crypto::new_code();
    n.mac.start_pairing(&code, n.now).unwrap();
    n.win.start_pairing(&code, n.now).unwrap();
    n.run(30_000);
    assert!(n.win.is_up() && n.mac.is_up());
}

#[test]
fn a_wrong_code_gets_silence_and_expires() {
    let mut n = Net::new();
    n.mac.start_pairing(&crypto::new_code(), n.now).unwrap();
    n.win.start_pairing(&crypto::new_code(), n.now).unwrap();
    n.run(301_000);
    assert!(n.tape.iter().all(|(from_win, _)| *from_win), "the Mac must not answer");
    assert!(n.win_events.iter().any(|(_, e)| *e == Event::PairingExpired));
    assert!(n.mac_events.iter().any(|(_, e)| *e == Event::PairingExpired));
}

#[test]
fn a_code_works_for_one_computer_only() {
    let mut n = Net::new();
    let code = crypto::new_code();
    n.mac.start_pairing(&code, n.now).unwrap();
    n.win.start_pairing(&code, n.now).unwrap();
    // Stop right after the Mac accepted Windows, while the code itself is still valid.
    while !n.mac.pairing.as_ref().is_some_and(|p| p.used_by.is_some()) {
        n.run(1);
    }
    let mut thief = core(true);
    thief.start_pairing(&code, n.now).unwrap();
    let mut out = Out::default();
    thief.poll(n.now, &mut out);
    assert!(!out.packets.is_empty());
    assert!(!n.attack_mac(&out.packets[0].1));
}

#[test]
fn strangers_get_no_reply() {
    let mut n = Net::paired();
    // Someone with their own valid keys, who even knows the Mac's public key.
    let mut thief = core(true);
    thief.peer = Some(Peer { public: n.mac.public, psk: [7; 32] });
    let mut out = Out::default();
    thief.poll(n.now, &mut out);
    assert!(!n.attack_mac(&out.packets[0].1));
    // Random junk of every type and many lengths.
    for t in 0..=255u8 {
        for len in [1usize, 2, 5, 13, 29, 64, 120, 600] {
            let mut p: Vec<u8> = (0..len).map(|_| n.rng.next() as u8).collect();
            p[0] = t;
            assert!(!n.attack_mac(&p));
        }
    }
    assert!(n.mac.is_up());
}

#[test]
fn recorded_and_altered_packets_do_nothing() {
    let mut n = Net::paired();
    n.win(|c| c.send(CH_INPUT, &key(1)));
    n.run(100);
    let seen = n.mac_events.len();
    let tape: Vec<_> = n.tape.iter().filter(|(w, _)| *w).map(|(_, p)| p.clone()).collect();
    n.now += Duration::from_secs(2);
    for p in &tape {
        assert!(!n.attack_mac(p), "replay of type {}", p[0]);
    }
    // Fresh packets, each with one bit flipped at every position.
    let mut out = Out::default();
    n.win.send(CH_INPUT, &key(2));
    n.win.poll(n.now, &mut out);
    let good = out.packets[0].1.clone();
    for i in 0..good.len() {
        let mut p = good.clone();
        p[i] ^= 1;
        assert!(!n.attack_mac(&p), "flipped byte {i}");
    }
    assert_eq!(n.mac_events.len(), seen);
    assert_eq!(n.mac.addr, Some(a(WIN)), "an attacker must not redirect the link");
}

#[test]
fn an_old_connection_attempt_stays_invalid_after_a_restart() {
    let mut n = Net::paired();
    let init = n.tape.iter().rev().find(|(_, p)| p[0] == LINK_INIT).unwrap().1.clone();
    let stamp = n.mac_events.iter().find_map(|(_, e)| if let Event::Up { stamp, .. } = e { Some(*stamp) } else { None }).unwrap();
    n.mac = Core::new(
        Setup { initiator: false, private: n.mac.private, public: n.mac.public, name: "mac".into(), peer: n.mac.peer.clone(), addr: None, stamp },
        n.now,
    );
    assert!(!n.attack_mac(&init));
}

#[test]
fn nothing_readable_on_the_air() {
    let mut n = Net::paired();
    let secret = b"correct horse battery staple";
    n.win(|c| c.send(CH_BULK, &Msg::ClipData { id: 1, data: secret.to_vec() }));
    n.run(50);
    assert!(n.mac_events.iter().any(|(_, e)| matches!(e, Event::Msg(Msg::ClipData { data, .. }) if data == secret)));
    for (_, p) in &n.tape {
        assert!(!p.windows(8).any(|w| w == &secret[..8]));
        assert!(!p.windows(32).any(|w| w == n.win.public || w == n.mac.public), "keys would identify the devices");
    }
}

#[test]
fn keys_survive_loss_and_spikes_in_order() {
    let mut n = Net::paired();
    n.loss = 5;
    n.jitter_us = 6000;
    n.spike = Duration::from_millis(100);
    let t = n.now;
    n.win(|c| c.set_active(true, t));
    let mut sent = vec![];
    for i in 0..2000 {
        let m = key(i);
        n.win(|c| {
            c.send(CH_INPUT, &m);
            c.set_mouse(1, i as i32 * 3, -(i as i32));
        });
        sent.push((n.now, m));
        n.run(7);
    }
    n.run(1500);
    assert_eq!(keys_seen(&n.mac_events), sent.iter().map(|s| s.1.clone()).collect::<Vec<_>>());
    let last = n.mac_events.iter().rev().find_map(|(_, e)| if let Event::Mouse(m) = e { Some(*m) } else { None }).unwrap();
    assert_eq!((last.x, last.y), (1999 * 3, -1999));
    assert!(!n.win_events.iter().any(|(_, e)| matches!(e, Event::Stall | Event::Down(_))));

    let mut delay: Vec<_> = n.mac_events.iter().filter(|(_, e)| matches!(e, Event::Msg(Msg::Key { .. }))).zip(&sent).map(|(r, s)| r.0 - s.0).collect();
    delay.sort();
    let p = |q: usize| delay[delay.len() * q / 100];
    println!("key delay with 5% loss, 6 ms jitter, 100 ms spikes: p50 {:?} p90 {:?} p99 {:?} max {:?}", p(50), p(90), p(99), delay.last().unwrap());
    assert!(p(50) < Duration::from_millis(8) && *delay.last().unwrap() < Duration::from_millis(400));
}

#[test]
fn a_big_clipboard_does_not_hold_up_keys() {
    let mut n = Net::paired();
    n.loss = 2;
    let chunks = 1000;
    n.win(|c| {
        for i in 0..chunks {
            c.send(CH_BULK, &Msg::ClipData { id: 1, data: vec![i as u8; 1000] });
        }
    });
    let mut worst = Duration::ZERO;
    for i in 0..100 {
        let t = n.now;
        n.win(|c| c.send(CH_INPUT, &key(i)));
        n.run(10);
        if let Some((r, _)) = n.mac_events.iter().rev().find(|(_, e)| *e == Event::Msg(key(i))) {
            worst = worst.max(*r - t);
        }
    }
    n.run(5000);
    let got: Vec<_> = n.mac_events.iter().filter_map(|(_, e)| if let Event::Msg(Msg::ClipData { data, .. }) = e { Some(data[0]) } else { None }).collect();
    assert_eq!(got, (0..chunks).map(|i| i as u8).collect::<Vec<_>>());
    assert_eq!(keys_seen(&n.mac_events).len(), 100);
    assert!(worst < Duration::from_millis(100), "{worst:?}");
}

#[test]
fn a_dead_link_is_noticed_and_recovers() {
    let mut n = Net::paired();
    let t = n.now;
    n.win(|c| c.set_active(true, t));
    n.mac(|c| c.set_active(true, t));
    n.run(300);
    n.cut = true;
    let cut_at = n.now;
    n.run(1200);
    for ev in [&n.win_events, &n.mac_events] {
        let at = ev.iter().find(|(_, e)| *e == Event::Stall).expect("stall").0;
        assert!(at - cut_at <= Duration::from_millis(1050), "{:?}", at - cut_at);
    }
    n.run(3000);
    assert!(!n.win.is_up() && !n.mac.is_up());
    n.cut = false;
    n.run(1500);
    assert!(n.win.is_up() && n.mac.is_up());
    n.win(|c| c.send(CH_INPUT, &key(9)));
    n.run(50);
    assert_eq!(keys_seen(&n.mac_events), [key(9)]);
}

#[test]
fn a_restarted_peer_is_picked_up_quickly() {
    let mut n = Net::paired();
    let mut out = Out::default();
    n.mac.say_bye(&mut out);
    n.put(false, out);
    n.run(20);
    assert!(!n.win.is_up());
    n.mac = Core::new(
        Setup { initiator: false, private: n.mac.private, public: n.mac.public, name: "mac".into(), peer: n.mac.peer.clone(), addr: None, stamp: n.mac.stamp },
        n.now,
    );
    n.run(1600);
    assert!(n.win.is_up() && n.mac.is_up());
}

#[test]
fn an_idle_link_is_nearly_silent() {
    let mut n = Net::paired();
    n.run(2000);
    n.tape.clear();
    n.run(10_000);
    assert!(n.tape.len() <= 24, "{} datagrams in 10 s", n.tape.len());
}

#[test]
fn lost_audio_is_sent_again() {
    let mut n = Net::paired();
    let pcm = |s: u32| Audio { seq: s, rate: 48000, pcm: vec![s as u8; 960].into() };
    let send = |n: &mut Net, s: u32| {
        let mut out = Out::default();
        n.mac.send_audio(pcm(s), n.now, &mut out);
        n.put(false, out);
    };
    send(&mut n, 0);
    n.cut = true;
    send(&mut n, 1);
    n.cut = false;
    send(&mut n, 2);
    n.run(10);
    let mut out = Out::default();
    n.win.nack(vec![1], n.now, &mut out);
    n.put(true, out);
    n.run(10);
    let mut got: Vec<_> = n.win_events.iter().filter_map(|(_, e)| if let Event::Audio(a) = e { Some(a.clone()) } else { None }).collect();
    got.sort_by_key(|a| a.seq);
    assert_eq!(got, [pcm(0), pcm(1), pcm(2)]);
}

#[test]
fn a_sleeping_mac_is_left_alone_and_found_again() {
    let mut n = Net::paired();
    let t = n.now;
    let mut out = Out::default();
    n.mac.set_asleep(true, t, &mut out);
    n.put(false, out);
    n.run(20);
    assert!(n.win_events.iter().any(|(_, e)| *e == Event::Down(ASLEEP)));
    n.tape.clear();
    n.run(60_000);
    assert!(n.tape.iter().all(|(from_win, _)| *from_win), "a sleeping Mac answers nothing");
    assert!(n.tape.len() <= 45, "{} packets in a minute", n.tape.len());
    let t = n.now;
    n.mac(|c| c.set_asleep(false, t, &mut Out::default()));
    n.run(3500);
    assert!(n.win.is_up() && n.mac.is_up());
}
