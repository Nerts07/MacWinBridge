//! Copying files between the laptops.
//!
//! Copying (Ctrl+C) sends nothing. Switching laptops sends a short description, the "offer".
//! The files themselves travel when they are pasted; only small ones are fetched right away, so
//! that they can be pasted everywhere like local files.
pub mod get;
pub mod list;
pub mod send;

use crate::clipboard;
use crate::log;
use crate::net::crypto::{self, Key};
use crate::net::line::Line;
use crate::net::link::Link;
use crate::net::wire::{CH_BULK, Msg, Offer};
use crate::platform;
use anyhow::{Context, Result, anyhow, bail};
use list::Walk;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Something copied on this laptop. Its list is made when first needed, and then stays the same.
pub struct Share {
    id: u64,
    roots: Vec<PathBuf>,
    walk: OnceLock<Walk>,
    /// A copied picture. It exists only in memory.
    picture: Option<Vec<u8>>,
}

impl Share {
    pub fn walk(&self) -> &Walk {
        self.walk.get_or_init(|| {
            let w = list::walk(&self.roots);
            for s in w.skipped.iter().take(20) {
                log!("left out {s}");
            }
            w
        })
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct JobStatus {
    pub name: String,
    pub files_done: u32,
    pub files: u32,
    pub bytes_done: u64,
    pub bytes: u64,
    pub per_second: u64,
    pub waiting: bool,
    pub finished: bool,
    pub error: Option<String>,
    /// How it ended, or where the files are.
    pub text: String,
}

impl JobStatus {
    pub fn percent(&self) -> u64 {
        (self.bytes_done * 100).checked_div(self.bytes).unwrap_or(0).min(100)
    }

    /// Progress in a few words.
    pub fn describe(&self) -> String {
        let of = format!("{} of {}", size(self.bytes_done), size(self.bytes));
        match (&self.error, self.finished) {
            (Some(e), _) => format!("{}: {e}", self.name),
            (None, true) => format!("copied {} to {}", size(self.bytes), self.text),
            _ if self.waiting => format!("{}, {of}, waiting for the network", self.name),
            _ => format!("{}, {}% ({of}), {}/s", self.name, self.percent(), size(self.per_second)),
        }
    }
}

/// One copy that is under way, or the last one.
#[derive(Default)]
pub struct Job {
    cancelled: AtomicBool,
    st: Mutex<(JobStatus, Option<(Instant, u64)>)>,
    sock: Mutex<Option<TcpStream>>,
}

impl Job {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
        if let Some(s) = self.sock.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    pub fn status(&self) -> JobStatus {
        self.st.lock().unwrap().0.clone()
    }

    fn attach(&self, l: &Line) -> Result<()> {
        *self.sock.lock().unwrap() = Some(l.handle()?);
        if self.is_cancelled() {
            self.cancel();
        }
        Ok(())
    }

    fn set_total(&self, bytes: u64, files: u32) {
        let mut st = self.st.lock().unwrap();
        (st.0.bytes, st.0.files) = (bytes, files);
    }

    fn set_name(&self, name: &str) {
        self.st.lock().unwrap().0.name = name.rsplit('/').next().unwrap_or(name).into();
    }

    fn add(&self, n: u64) {
        let mut st = self.st.lock().unwrap();
        let (s, speed) = &mut *st;
        s.bytes_done += n;
        s.waiting = false;
        let (since, before) = speed.get_or_insert((Instant::now(), s.bytes_done - n));
        let t = since.elapsed();
        if t > Duration::from_millis(500) {
            s.per_second = ((s.bytes_done - *before) as f64 / t.as_secs_f64()) as u64;
            *speed = Some((Instant::now(), s.bytes_done));
        }
    }

    fn note_waiting(&self) {
        let mut st = self.st.lock().unwrap();
        st.0.waiting = true;
        st.0.per_second = 0;
        st.1 = None;
    }

    fn file_done(&self) {
        self.st.lock().unwrap().0.files_done += 1;
    }

    fn finish(&self, r: Result<String>) {
        *self.sock.lock().unwrap() = None;
        let mut st = self.st.lock().unwrap();
        st.0.finished = true;
        st.0.waiting = false;
        match r {
            Ok(t) => st.0.text = t,
            Err(e) => {
                log!("copying files: {e:#}");
                st.0.error = Some(format!("{e:#}"));
            }
        }
    }
}

/// The latest offer from the other laptop, while our own clipboard has not changed since.
struct Theirs {
    offer: Offer,
    /// Our clipboard's change counter when the offer took it over.
    count: u64,
    /// A picture, which goes straight into the clipboard.
    picture: bool,
    /// Small files are here already, and the clipboard holds them.
    ready: bool,
    /// Paste was pressed before they were.
    then: Option<Box<dyn FnOnce() + Send>>,
}

struct Inner {
    link: Arc<Link>,
    is_mac: bool,
    /// Where small files wait to be pasted.
    incoming: PathBuf,
    auto_fetch: u64,
    up: Mutex<bool>,
    up_changed: Condvar,
    ours: Mutex<VecDeque<Arc<Share>>>,
    theirs: Mutex<Option<Theirs>>,
    /// Windows: lines asked for and not yet opened.
    waiting: Mutex<HashMap<u64, mpsc::Sender<Line>>>,
    /// Open connections, so that they end together with the main one.
    socks: Mutex<HashMap<u64, TcpStream>>,
    answer: Mutex<Option<mpsc::Sender<Option<Offer>>>>,
    job: Mutex<Option<Arc<Job>>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// Takes a line off the list when it ends.
struct Registered(Weak<Inner>, u64);
impl Drop for Registered {
    fn drop(&mut self) {
        if let Some(i) = self.0.upgrade() {
            i.socks.lock().unwrap().remove(&self.1);
        }
    }
}

#[derive(Clone)]
pub struct Files(Arc<Inner>);

pub fn size(n: u64) -> String {
    let n = n as f64;
    match n {
        ..1e3 => format!("{n:.0} bytes"),
        1e3..1e6 => format!("{:.0} KB", n / 1e3),
        1e6..1e9 => format!("{:.0} MB", n / 1e6),
        _ => format!("{:.1} GB", n / 1e9),
    }
}

impl Files {
    /// `changed` is called when progress is worth showing.
    pub fn new(link: Arc<Link>, is_mac: bool, home: &Path, auto_fetch: u64, changed: impl Fn() + Send + Sync + 'static) -> Files {
        let incoming = home.join("incoming");
        // Left over from last time. Only Bridge writes there.
        let _ = fs::remove_dir_all(&incoming);
        Files(Arc::new(Inner {
            link,
            is_mac,
            incoming,
            auto_fetch,
            up: Mutex::new(false),
            up_changed: Condvar::new(),
            ours: Mutex::default(),
            theirs: Mutex::default(),
            waiting: Mutex::default(),
            socks: Mutex::default(),
            answer: Mutex::default(),
            job: Mutex::default(),
            changed: Box::new(changed),
        }))
    }

    pub fn link(&self) -> &Arc<Link> {
        &self.0.link
    }

    fn send(&self, m: Msg) {
        self.0.link.with(|c, _, _| c.send(CH_BULK, &m));
    }

    // ---- The main connection comes and goes ----

    pub fn set_up(&self, up: bool) {
        *self.0.up.lock().unwrap() = up;
        self.0.up_changed.notify_all();
        if !up {
            for (_, s) in self.0.socks.lock().unwrap().drain() {
                let _ = s.shutdown(Shutdown::Both);
            }
            self.0.waiting.lock().unwrap().clear();
        }
    }

    pub fn wait_until_up(&self, at_most: Duration) {
        let up = self.0.up.lock().unwrap();
        let _ = self.0.up_changed.wait_timeout_while(up, at_most, |up| !*up);
    }

    /// Opens a connection on which we ask and the other side answers.
    pub fn open_line(&self) -> Result<Line> {
        if !*self.0.up.lock().unwrap() {
            bail!("the other laptop is not connected");
        }
        let id = u64::from_le_bytes(crypto::random());
        if self.0.is_mac {
            return self.listen(id);
        }
        // Windows shields itself from incoming connections, so it asks the Mac to open the door.
        let (tx, rx) = mpsc::channel();
        self.0.waiting.lock().unwrap().insert(id, tx);
        self.send(Msg::Listen { id });
        let r = rx.recv_timeout(Duration::from_secs(12));
        self.0.waiting.lock().unwrap().remove(&id);
        r.map_err(|_| anyhow!("the other laptop did not open a file connection"))
    }

    fn peer(&self) -> Result<SocketAddr> {
        self.0.link.with(|c, _, _| c.addr()).context("the other laptop is not connected")
    }

    /// The Mac's part of opening a line.
    fn listen(&self, id: u64) -> Result<Line> {
        let peer = self.peer()?;
        // Only on the network that leads to the other laptop.
        let probe = UdpSocket::bind("0.0.0.0:0")?;
        probe.connect(peer)?;
        let l = TcpListener::bind((probe.local_addr()?.ip(), 0))?;
        let key: Key = crypto::random();
        self.send(Msg::Dial { id, port: l.local_addr()?.port(), key });
        self.register(Line::accept(l, peer.ip(), &key)?)
    }

    fn register(&self, mut line: Line) -> Result<Line> {
        let id = u64::from_le_bytes(crypto::random());
        self.0.socks.lock().unwrap().insert(id, line.handle()?);
        line.guard = Some(Box::new(Registered(Arc::downgrade(&self.0), id)));
        Ok(line)
    }

    fn serve(&self, line: Line) {
        // Errors are normal here: the other side hangs up when it has enough.
        let _ = send::serve(self, line);
    }

    // ---- Copied here ----

    fn share(&self, id: u64) -> Option<Arc<Share>> {
        self.0.ours.lock().unwrap().iter().find(|s| s.id == id).cloned()
    }

    /// Describes `roots` to the other laptop.
    pub fn offer(&self, roots: Vec<PathBuf>, by_switch: bool) {
        let Some(first) = roots.first() else { return };
        let offer = Offer {
            id: u64::from_le_bytes(crypto::random()),
            name: first.file_name().map_or_else(|| first.display().to_string(), |n| n.to_string_lossy().into_owned()),
            items: roots.len() as u32,
            bytes: list::quick_size(&roots),
            by_switch,
        };
        {
            let mut o = self.0.ours.lock().unwrap();
            // Earlier ones may still be in the middle of a long copy.
            if o.len() == 8 {
                o.pop_front();
            }
            o.push_back(Arc::new(Share { id: offer.id, roots, walk: OnceLock::new(), picture: None }));
        }
        self.send(Msg::Offer(offer));
    }

    /// Offers a copied picture, given as PNG.
    pub fn offer_picture(&self, png: Vec<u8>) {
        let id = u64::from_le_bytes(crypto::random());
        let size = png.len() as u64;
        let entry = list::Entry { path: "picture.png".into(), dir: false, size, modified: 0 };
        let walk = Walk { entries: vec![(PathBuf::new(), entry)], skipped: vec![] };
        {
            let mut o = self.0.ours.lock().unwrap();
            // One is enough; they can be large.
            o.retain(|s| s.picture.is_none());
            if o.len() == 8 {
                o.pop_front();
            }
            o.push_back(Arc::new(Share { id, roots: vec![], walk: walk.into(), picture: Some(png) }));
        }
        self.send(Msg::Picture(Offer { id, name: "a picture".into(), items: 1, bytes: Some(size), by_switch: true }));
    }

    // ---- Copied there ----

    /// Fetches a picture right away. Until it is here, there is nothing to paste rather than something old.
    fn take_picture(&self, offer: Offer) -> Option<u64> {
        let count = clipboard::clear();
        *self.0.theirs.lock().unwrap() = Some(Theirs { offer: offer.clone(), count, picture: true, ready: false, then: None });
        let me = self.clone();
        thread::spawn(move || {
            let png = match get::fetch_picture(&me, offer.id) {
                Ok(p) => p,
                Err(e) => return log!("fetching the copied picture: {e:#}"),
            };
            let then = {
                let mut t = me.0.theirs.lock().unwrap();
                let Some(t) = t.as_mut().filter(|t| t.offer.id == offer.id && t.count == clipboard::count()) else { return };
                t.count = clipboard::set_picture(&png);
                t.ready = true;
                t.then.take()
            };
            if let Some(press) = then {
                press();
            }
        });
        Some(count)
    }

    /// Something else is on the clipboard now.
    pub fn forget_theirs(&self) {
        *self.0.theirs.lock().unwrap() = None;
    }

    /// An offer because of a switch: it becomes our clipboard. Returns the new change counter.
    fn take_over(&self, offer: Offer) -> Option<u64> {
        let small = offer.bytes.is_some_and(|b| b <= self.0.auto_fetch);
        #[cfg(windows)]
        let count = if self.0.is_mac { clipboard::clear() } else { clipboard::offer_files(self, &offer)? };
        #[cfg(not(windows))]
        let count = clipboard::clear();
        *self.0.theirs.lock().unwrap() = Some(Theirs { offer: offer.clone(), count, picture: false, ready: false, then: None });
        (self.0.changed)();
        if small {
            let me = self.clone();
            thread::spawn(move || {
                let r = me.fetch_ahead(&offer);
                if let Err(e) = &r {
                    log!("fetching {} ahead: {e:#}", offer.name);
                }
            });
        }
        Some(count)
    }

    /// Fetches small files so that they paste like local ones, in every program.
    fn fetch_ahead(&self, offer: &Offer) -> Result<()> {
        let paths = self.stage(offer.id, &Arc::default())?;
        let then = {
            let mut t = self.0.theirs.lock().unwrap();
            let Some(t) = t.as_mut().filter(|t| t.offer.id == offer.id && t.count == clipboard::count()) else { return Ok(()) };
            t.count = clipboard::set_files(&paths);
            t.ready = true;
            t.then.take()
        };
        (self.0.changed)();
        if let Some(f) = then {
            f();
        }
        Ok(())
    }

    /// Copies into a folder of our own.
    fn stage(&self, offer: u64, job: &Arc<Job>) -> Result<Vec<PathBuf>> {
        // The previous one may still be needed by a paste; older ones are not.
        let mut old: Vec<_> = fs::read_dir(&self.0.incoming).into_iter().flatten().flatten().filter_map(|d| Some((d.metadata().ok()?.modified().ok()?, d.path()))).collect();
        old.sort();
        old.pop();
        for (_, p) in old {
            let _ = fs::remove_dir_all(p);
        }
        let dir = self.0.incoming.join(format!("{:016x}", u64::from_le_bytes(crypto::random())));
        platform::make_private_dir(&dir)?;
        let (paths, left_out) = get::copy_into(self, offer, &dir, job)?;
        if paths.is_empty() {
            bail!("nothing could be copied: {}", left_out.join("; "));
        }
        Ok(paths)
    }

    /// Our clipboard's counter if it holds the other laptop's files. Such a clipboard is not sent back.
    pub fn is_theirs(&self, count: u64) -> bool {
        self.0.theirs.lock().unwrap().as_ref().is_some_and(|t| t.count == count)
    }

    /// Name of what could be pasted here right now.
    pub fn pasteable(&self) -> Option<String> {
        let t = self.0.theirs.lock().unwrap();
        t.as_ref().filter(|t| !t.picture && t.count == clipboard::count()).map(|t| t.offer.name.clone())
    }

    /// The Mac: paste was pressed. True if Bridge takes care of it, because the files are not here yet.
    /// `press` presses paste again, once they are.
    pub fn paste_pressed(&self, press: impl FnOnce() + Send + 'static) -> bool {
        let offer = {
            let mut t = self.0.theirs.lock().unwrap();
            let Some(t) = t.as_mut().filter(|t| !t.ready && t.count == clipboard::count()) else { return false };
            if t.picture || t.offer.bytes.is_some_and(|b| b <= self.0.auto_fetch) {
                // On its way already; a moment's patience.
                t.then = Some(Box::new(press));
                return true;
            }
            t.offer.clone()
        };
        let me = self.clone();
        thread::spawn(move || me.paste_big(offer, Some(Box::new(press))));
        true
    }

    /// The Mac's menu entry: into the folder that is open in Finder.
    pub fn paste_here(&self) -> Result<()> {
        let offer = self.0.theirs.lock().unwrap().as_ref().filter(|t| !t.picture).map(|t| t.offer.clone()).context("No files were copied on the other laptop.")?;
        let me = self.clone();
        thread::spawn(move || me.paste_big(offer, None));
        Ok(())
    }

    fn paste_big(&self, offer: Offer, press: Option<Box<dyn FnOnce() + Send>>) {
        let app = platform::front_app();
        let folder = match platform::front_folder() {
            Some(f) => Some(f),
            // Finder is in front but does not say which folder, or the menu was used from elsewhere.
            None if press.is_none() || platform::is_file_manager(&app) => Some(platform::downloads()),
            None => None,
        };
        if let Some(folder) = folder {
            if let Err(e) = self.copy_to(offer, folder) {
                log!("paste: {e:#}");
            }
            return;
        }
        // Another program: it needs real files on the clipboard first.
        let Ok(job) = self.new_job(&offer) else { return };
        let started = Instant::now();
        let r = self.stage(offer.id, &job).and_then(|paths| {
            let mut t = self.0.theirs.lock().unwrap();
            let t = t.as_mut().filter(|t| t.offer.id == offer.id && t.count == clipboard::count()).context("something else was copied meanwhile")?;
            t.count = clipboard::set_files(&paths);
            t.ready = true;
            Ok(())
        });
        let ok = r.is_ok();
        job.finish(r.map(|_| "the clipboard; paste again".into()));
        (self.0.changed)();
        // After a longer wait, whoever sits there is probably doing something else by now.
        if ok && started.elapsed() < Duration::from_secs(5) && platform::front_app() == app {
            press.into_iter().for_each(|p| p());
        }
    }

    // ---- Copying into a folder, with progress ----

    fn new_job(&self, offer: &Offer) -> Result<Arc<Job>> {
        let mut j = self.0.job.lock().unwrap();
        if j.as_ref().is_some_and(|j| !j.status().finished) {
            bail!("Files are already being copied. `bridge cancel` stops that.");
        }
        let job = Arc::new(Job::default());
        {
            let mut st = job.st.lock().unwrap();
            st.0.name = offer.name.clone();
            st.0.bytes = offer.bytes.unwrap_or(0);
        }
        *j = Some(job.clone());
        drop(j);
        // Keeps the tray up to date while it lasts.
        let (me, watched) = (self.clone(), job.clone());
        thread::spawn(move || {
            while !watched.status().finished {
                (me.0.changed)();
                thread::sleep(Duration::from_secs(1));
            }
            (me.0.changed)();
        });
        Ok(job)
    }

    /// Copies in the background.
    fn copy_to(&self, offer: Offer, folder: PathBuf) -> Result<()> {
        let job = self.new_job(&offer)?;
        let me = self.clone();
        thread::spawn(move || {
            platform::lower_thread_priority();
            let r = get::copy_into(&me, offer.id, &folder, &job).and_then(|(new, left_out)| {
                for s in left_out.iter().take(20) {
                    log!("left out {s}");
                }
                match left_out.as_slice() {
                    [] => Ok(folder.display().to_string()),
                    [one] => bail!("copied to {}, except {one}", folder.display()),
                    [one, ..] if new.is_empty() => bail!("nothing could be copied, for example {one}"),
                    [one, ..] => bail!("copied to {}, except {} files, for example {one}", folder.display(), left_out.len()),
                }
            });
            job.finish(r);
        });
        Ok(())
    }

    /// `bridge paste`: asks what is on the other clipboard and copies it into `folder`.
    pub fn paste_into(&self, folder: PathBuf) -> Result<String> {
        if !folder.is_dir() {
            bail!("{} is not a folder", folder.display());
        }
        if !*self.0.up.lock().unwrap() {
            bail!("The other laptop is not connected. `bridge doctor` helps to find out why.");
        }
        let (tx, rx) = mpsc::channel();
        *self.0.answer.lock().unwrap() = Some(tx);
        self.send(Msg::AskOffer);
        let offer = rx.recv_timeout(Duration::from_secs(5)).context("the other laptop did not answer")?;
        let offer = offer.context("No files are copied on the other laptop. Copy some there first (Ctrl+C or Cmd+C).")?;
        let text = match offer.items {
            1 => offer.name.clone(),
            n => format!("{} and {} more", offer.name, n - 1),
        };
        self.copy_to(offer, folder)?;
        Ok(text)
    }

    pub fn cancel(&self) -> Result<()> {
        let j = self.0.job.lock().unwrap().clone();
        match j.filter(|j| !j.status().finished) {
            Some(j) => {
                j.cancel();
                Ok(())
            }
            None => bail!("No files are being copied."),
        }
    }

    pub fn status(&self) -> Option<JobStatus> {
        self.0.job.lock().unwrap().as_ref().map(|j| j.status())
    }

    // ---- Messages ----

    /// Handles file messages. Returns our clipboard's new counter if an offer took it over.
    pub fn receive(&self, m: Msg, allowed: bool) -> Option<u64> {
        let me = self.clone();
        match m {
            Msg::Offer(o) if !o.by_switch => {
                if let Some(a) = self.0.answer.lock().unwrap().take() {
                    let _ = a.send(Some(o));
                }
            }
            Msg::NoOffer => {
                if let Some(a) = self.0.answer.lock().unwrap().take() {
                    let _ = a.send(None);
                }
            }
            Msg::Offer(o) if allowed => return self.take_over(o),
            Msg::Picture(o) if allowed => return self.take_picture(o),
            Msg::AskOffer => {
                thread::spawn(move || {
                    // Files that came from the other laptop are not offered back to it.
                    let ours = allowed && !me.is_theirs(clipboard::count());
                    match clipboard::files().filter(|f| ours && !f.is_empty()) {
                        Some(f) => me.offer(f, false),
                        None => me.send(Msg::NoOffer),
                    }
                });
            }
            Msg::Listen { id } if self.0.is_mac => {
                thread::spawn(move || {
                    if let Ok(l) = me.listen(id) {
                        me.serve(l);
                    }
                });
            }
            Msg::Dial { id, port, key } if !self.0.is_mac => {
                thread::spawn(move || {
                    let line = me.peer().and_then(|a| Line::connect(SocketAddr::new(a.ip(), port), &key)).and_then(|l| me.register(l));
                    let Ok(line) = line else { return };
                    let waiting = me.0.waiting.lock().unwrap().remove(&id);
                    match waiting {
                        Some(w) => drop(w.send(line)),
                        // Not one of ours: the Mac wants something.
                        None => me.serve(line),
                    }
                });
            }
            _ => {}
        }
        None
    }
}

#[cfg(all(test, windows))]
mod tests;
