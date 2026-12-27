//! The shared clipboard: text, pictures, and the offer of files. It travels when you switch laptops, not on every copy: less traffic, and nothing
//! you copy leaves the laptop unless you actually go to the other one.
use crate::net::link::Link;
use crate::net::wire::{CH_BULK, Msg};
use crate::clipboard;
use crate::files::Files;
use std::sync::{Arc, Mutex};
use std::thread;

const CHUNK: usize = 1000;
const MAX: usize = 1 << 20;

#[derive(Default)]
struct State {
    /// The system's change counter when we last sent or set the clipboard.
    seen: Option<u64>,
    next_id: u32,
    incoming: Option<(u32, usize, Vec<u8>)>,
}

#[derive(Clone)]
pub struct Clip {
    st: Arc<Mutex<State>>,
    files: Files,
}

impl Clip {
    pub fn new(files: Files) -> Self {
        Clip { st: Arc::default(), files }
    }

    /// Runs on its own thread, because another program may be holding the clipboard.
    pub fn send_if_changed(&self, link: &Arc<Link>) {
        let (me, link) = (self.clone(), link.clone());
        thread::spawn(move || {
            let count = clipboard::count();
            let mut st = me.st.lock().unwrap();
            if st.seen == Some(count) || me.files.is_theirs(count) {
                return;
            }
            st.seen = Some(count);
            // A copied file also counts as text to some programs (its name), so files come first.
            if let Some(f) = clipboard::files().filter(|f| !f.is_empty()) {
                me.files.offer(f, true);
                return;
            }
            let text = clipboard::text().unwrap_or_default().replace("\r\n", "\n");
            if text.is_empty() {
                // After text, because a spreadsheet offers its cells as a picture as well.
                if let Some(png) = clipboard::picture() {
                    me.files.offer_picture(png);
                }
                return;
            }
            if text.len() > MAX {
                return;
            }
            st.next_id += 1;
            let id = st.next_id;
            link.with(|c, _, _| {
                c.send(CH_BULK, &Msg::ClipStart { id, len: text.len() as u32 });
                for data in text.as_bytes().chunks(CHUNK) {
                    c.send(CH_BULK, &Msg::ClipData { id, data: data.to_vec() });
                }
            });
        });
    }

    /// Takes clipboard and file messages; sets the clipboard once a text is complete.
    /// `allowed` is the user's setting.
    pub fn receive(&self, m: Msg, allowed: bool) {
        if !matches!(m, Msg::ClipStart { .. } | Msg::ClipData { .. }) {
            if !matches!(m, Msg::Offer(_) | Msg::Picture(_)) {
                self.files.receive(m, allowed);
                return;
            }
            // Another program may be holding the clipboard, and sound must not wait for that.
            let me = self.clone();
            thread::spawn(move || {
                let mut st = me.st.lock().unwrap();
                if let Some(count) = me.files.receive(m, allowed) {
                    st.seen = Some(count);
                }
            });
            return;
        }
        if !allowed {
            return;
        }
        let mut st = self.st.lock().unwrap();
        match m {
            Msg::ClipStart { id, len } if len as usize <= MAX => st.incoming = Some((id, len as usize, vec![])),
            Msg::ClipData { id, data } => {
                let Some((want, len, buf)) = &mut st.incoming else { return };
                if *want != id || buf.len() + data.len() > *len {
                    return;
                }
                buf.extend_from_slice(&data);
                if buf.len() < *len {
                    return;
                }
                let (_, _, buf) = st.incoming.take().unwrap();
                let Ok(text) = String::from_utf8(buf) else { return };
                let me = self.clone();
                thread::spawn(move || {
                    let mut st = me.st.lock().unwrap();
                    me.files.forget_theirs();
                    st.seen = Some(clipboard::set_text(&text));
                });
            }
            _ => {}
        }
    }

    pub fn reset(&self) {
        self.st.lock().unwrap().incoming = None;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::net::core::{Core, Event, Setup};
    use crate::net::crypto;
    use crate::platform;
    use std::net::Ipv4Addr;
    use std::time::{Duration, Instant};
    use windows::Win32::System::StationsAndDesktops::*;

    /// Gives this process a clipboard of its own, so the user's stays untouched.
    fn private_clipboard() {
        unsafe {
            const ALL: u32 = 0x37F;
            let station = CreateWindowStationW(None, 0, ALL, None).unwrap();
            SetProcessWindowStation(station).unwrap();
        }
    }

    /// What a program such as Explorer gets when it pastes.
    fn read_first_file() -> Option<String> {
        use windows::Win32::System::Com::*;
        use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
        use windows::Win32::System::Ole::{OleGetClipboard, OleInitialize};
        use windows::Win32::UI::Shell::CFSTR_FILECONTENTS;
        unsafe {
            let _ = OleInitialize(None);
            let cf = RegisterClipboardFormatW(CFSTR_FILECONTENTS) as u16;
            let f = FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: 0, tymed: TYMED_ISTREAM.0 as u32 };
            let m = OleGetClipboard().ok()?.GetData(&f).ok()?;
            let s = std::mem::ManuallyDrop::into_inner(m.u.pstm)?;
            let (mut buf, mut n) = ([0u8; 100], 0);
            s.Read(buf.as_mut_ptr().cast(), 100, Some(&mut n)).ok().ok()?;
            Some(String::from_utf8_lossy(&buf[..n as usize]).into_owned())
        }
    }

    fn wait(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(5), "timed out: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    const ALONE: &str = "BRIDGE_CLIPBOARD_TEST";

    /// The private clipboard is a property of the whole process, and can cost the other tests their
    /// network access. So this test runs in a process of its own.
    #[test]
    fn clipboard_travels_through_a_real_connection() {
        let me = std::env::current_exe().unwrap();
        let out = std::process::Command::new(me).args(["clipboard_in_its_own_process", "--ignored"]).env(ALONE, "1").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }

    /// Two real links over the loopback address, sharing one clipboard.
    #[test]
    #[ignore = "started by the test above"]
    fn clipboard_in_its_own_process() {
        if std::env::var_os(ALONE).is_none() {
            return;
        }
        // Networking first: it does not always start inside the private session.
        drop(std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
        private_clipboard();
        const PORT: u16 = 47911;
        let side = |initiator: bool| {
            let (private, public) = crypto::generate_keypair().unwrap();
            let addr = initiator.then(|| (Ipv4Addr::LOCALHOST, PORT).into());
            let setup = Setup { initiator, private, public, name: String::new(), peer: None, addr, stamp: 0 };
            let link = Link::new(Core::new(setup, Instant::now()), !initiator, PORT).unwrap();
            let clip = Clip::new(Files::new(link.clone(), !initiator, &std::env::temp_dir().join(format!("bridge-clip-{}-{initiator}", std::process::id())), 0, || {}));
            let c = clip.clone();
            link.start(move |e| match e {
                Event::Up { .. } => c.files.set_up(true),
                Event::Msg(m) => c.receive(m, true),
                _ => {}
            });
            (link, clip)
        };
        let ((win, a), (mac, b)) = (side(true), side(false));
        let code = crypto::new_code();
        mac.with(|c, now, _| c.start_pairing(&code, now)).unwrap();
        win.with(|c, now, _| c.start_pairing(&code, now)).unwrap();
        wait("connection", || win.with(|c, _, _| c.is_up()) && mac.with(|c, _, _| c.is_up()));

        for text in ["héllo\nмир 🎉\n\tx".to_string(), "0123456789abcdef".repeat(32768)] {
            platform::set_clipboard_text(&text);
            let before = platform::clipboard_count();
            a.send_if_changed(&win);
            wait("clipboard", || platform::clipboard_count() != before);
            assert!(platform::clipboard_text().unwrap() == text.replace('\n', "\r\n"));
            // What just arrived must not bounce back.
            thread::sleep(Duration::from_millis(50));
        }
        let files = [std::path::PathBuf::from(r"C:\Users\é 🎉\a.txt"), r"D:\folder".into()];
        platform::set_clipboard_files(&files);
        assert_eq!(platform::clipboard_files().unwrap(), files);
        assert_eq!(platform::clipboard_text(), None);
        platform::clear_clipboard();
        assert_eq!(platform::clipboard_files(), None);

        // A picture, as a program that only knows bitmaps leaves it, and as one gets it back.
        let rgb: Vec<u8> = (0..101 * 60 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let png = crate::picture::encode(101, 60, &rgb).unwrap();
        platform::set_clipboard_picture(&png);
        assert_eq!(platform::clipboard_picture().unwrap(), png);
        platform::set_clipboard_bitmap_only(&png);
        let before = platform::clipboard_count();
        a.send_if_changed(&win);
        // Emptied first, then the picture arrives.
        wait("picture", || platform::clipboard_count() > before + 1 && platform::clipboard_picture().is_some());
        assert!(crate::picture::decode(&platform::clipboard_picture().unwrap()).unwrap() == crate::picture::decode(&png).unwrap(), "other pixels");
        assert_eq!(platform::clipboard_text(), None);

        // Copied files as other programs see them: an offer that is fetched when it is read.
        let dir = std::env::temp_dir().join(format!("bridge-clip-src-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("on the mac.txt"), "from the mac").unwrap();
        platform::set_clipboard_files(&[dir.join("on the mac.txt")]);
        b.send_if_changed(&mac);
        let mut text = None;
        wait("offer", || {
            text = read_first_file();
            text.is_some()
        });
        assert_eq!(text.unwrap(), "from the mac");
        platform::remote_files::withdraw();
        assert_eq!(read_first_file(), None, "nothing is promised once we quit");
        std::fs::remove_dir_all(&dir).unwrap();

        let before = platform::clipboard_count();
        a.st.lock().unwrap().seen = Some(before);
        a.send_if_changed(&win);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(platform::clipboard_count(), before, "unchanged text is not sent again");
    }
}
