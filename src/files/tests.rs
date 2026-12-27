use super::get::{Download, Piece, copy_into, fetch_list};
use super::*;
use crate::net::core::{Core, Event, Setup};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::Ipv4Addr;
use std::sync::atomic::AtomicU16;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL, TYMED_ISTREAM};

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("bridge-files-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, path: &str, data: &[u8]) -> PathBuf {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x9E3779B97F4A7C15u64 ^ n as u64;
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    v
}

/// Two connected laptops: (Windows, Mac).
fn pair() -> (Files, Files) {
    static PORT: AtomicU16 = AtomicU16::new(47920);
    let port = PORT.fetch_add(1, SeqCst);
    let side = |initiator: bool| {
        let (private, public) = crypto::generate_keypair().unwrap();
        let addr = initiator.then(|| (Ipv4Addr::LOCALHOST, port).into());
        let setup = Setup { initiator, private, public, name: String::new(), peer: None, addr, stamp: 0 };
        let link = Link::new(Core::new(setup, Instant::now()), !initiator, port).unwrap();
        let home = std::env::temp_dir().join(format!("bridge-home-{}-{port}-{initiator}", std::process::id()));
        let files = Files::new(link.clone(), !initiator, &home, 0, || {});
        let f = files.clone();
        link.start(move |e| match e {
            Event::Up { .. } => f.set_up(true),
            Event::Down(_) => f.set_up(false),
            Event::Msg(m) => drop(f.receive(m, true)),
            _ => {}
        });
        files
    };
    let (mac, win) = (side(false), side(true));
    let code = crypto::new_code();
    mac.link().with(|c, now, _| c.start_pairing(&code, now)).unwrap();
    win.link().with(|c, now, _| c.start_pairing(&code, now)).unwrap();
    let t = Instant::now();
    while !(*win.0.up.lock().unwrap() && *mac.0.up.lock().unwrap()) {
        assert!(t.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(5));
    }
    (win, mac)
}

fn offer(f: &Files, roots: Vec<PathBuf>) -> u64 {
    f.offer(roots, false);
    f.0.ours.lock().unwrap().back().unwrap().id
}

fn tree(at: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut v: Vec<_> = list::walk(&[at.to_path_buf()]).entries.into_iter().map(|(p, e)| (e.path.split_once('/').map_or(String::new(), |x| x.1.to_string()), (!e.dir).then(|| fs::read(p).unwrap()))).collect();
    v.sort();
    v
}

#[test]
fn folders_arrive_complete_in_both_directions() {
    let (win, mac) = pair();
    let src = Dir::new("tree");
    src.file("My Folder/нотатки 🎉.txt", "héllo".as_bytes());
    src.file("My Folder/empty.bin", b"");
    src.file("My Folder/a/b/c/deep.txt", b"deep");
    src.file("My Folder/big.bin", &noise(20_000_001));
    for i in 0..300 {
        src.file(&format!("My Folder/many/{i:03}.txt"), format!("file {i}").as_bytes());
    }
    fs::create_dir_all(src.0.join("My Folder/nothing in here")).unwrap();
    let single = src.file("single.jpg", &noise(70_000));
    let old = list::to_time(1_500_000_000_000);
    fs::File::options().write(true).open(&single).unwrap().set_modified(old).unwrap();

    for (from, to, name) in [(&win, &mac, "to-mac"), (&mac, &win, "to-win")] {
        let dst = Dir::new(name);
        dst.file("single.jpg", b"was here before");
        let id = offer(from, vec![src.0.join("My Folder"), single.clone()]);
        let job = Arc::new(Job::default());
        let (new, left_out) = copy_into(to, id, &dst.0, &job).unwrap();
        assert_eq!(left_out, Vec::<String>::new());
        assert_eq!(new, [dst.0.join("My Folder"), dst.0.join("single (2).jpg")]);
        assert_eq!(fs::read(dst.0.join("single.jpg")).unwrap(), b"was here before", "never replaces");
        assert_eq!(fs::read(&new[1]).unwrap(), fs::read(&single).unwrap());
        assert_eq!(fs::metadata(&new[1]).unwrap().modified().unwrap(), old);
        assert!(tree(&new[0]) == tree(&src.0.join("My Folder")), "contents differ");
        assert_eq!(fs::read_dir(&dst.0).unwrap().count(), 3, "nothing unfinished stays behind");
        let s = job.status();
        assert_eq!((s.files_done, s.files, s.bytes_done), (305, 305, s.bytes));
    }
}

#[test]
fn interruptions_do_not_damage_a_file() {
    let (win, mac) = pair();
    let (src, dst) = (Dir::new("cut-src"), Dir::new("cut-dst"));
    let data = noise(60_000_000);
    let f = src.file("video.mp4", &data);
    for (n, (from, to)) in [(&win, &mac), (&mac, &win)].into_iter().enumerate() {
        let id = offer(from, vec![f.clone()]);
        let job = Arc::new(Job::default());
        let (cutter, j) = (to.clone(), job.clone());
        let cuts = thread::spawn(move || {
            let mut cuts = 0;
            for part in 1..5 {
                while j.status().bytes_done < part * 10_000_000 {
                    thread::sleep(Duration::from_millis(1));
                }
                // The Wi-Fi drops: every file connection breaks, and later the laptops meet again.
                cutter.set_up(false);
                thread::sleep(Duration::from_millis(50));
                cutter.set_up(true);
                cuts += 1;
            }
            cuts
        });
        let (new, _) = copy_into(to, id, &dst.0, &job).unwrap();
        assert_eq!(cuts.join().unwrap(), 4);
        assert!(fs::read(&new[0]).unwrap() == data, "direction {n}: contents differ");
    }
}

#[test]
fn cancelling_leaves_nothing_unfinished() {
    let (win, mac) = pair();
    let (src, dst) = (Dir::new("stop-src"), Dir::new("stop-dst"));
    let f = src.file("video.mp4", &noise(60_000_000));
    let id = offer(&win, vec![f]);
    let job = Arc::new(Job::default());
    let j = job.clone();
    thread::spawn(move || {
        while j.status().bytes_done < 5_000_000 {
            thread::sleep(Duration::from_millis(1));
        }
        j.cancel();
    });
    assert_eq!(copy_into(&mac, id, &dst.0, &job).unwrap_err().to_string(), "stopped");
    assert_eq!(fs::read_dir(&dst.0).unwrap().count(), 0);
    let t = Instant::now();
    while !(win.0.socks.lock().unwrap().is_empty() && mac.0.socks.lock().unwrap().is_empty()) {
        assert!(t.elapsed() < Duration::from_secs(5), "connections stay open");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_file_that_cannot_be_copied_does_not_stop_the_others() {
    let (win, mac) = pair();
    let (src, dst) = (Dir::new("bad-src"), Dir::new("bad-dst"));
    let roots = ["1.txt", "2.txt", "3.txt", "4.txt"].map(|n| src.file(n, n.as_bytes()));
    let id = offer(&win, roots.to_vec());
    // The list is made now; afterwards one file changes and one disappears.
    assert_eq!(fetch_list(&mac, id).unwrap().entries.len(), 4);
    fs::write(&roots[1], "longer than before").unwrap();
    fs::remove_file(&roots[2]).unwrap();
    let (new, left_out) = copy_into(&mac, id, &dst.0, &Arc::default()).unwrap();
    assert_eq!(new, [dst.0.join("1.txt"), dst.0.join("4.txt")]);
    assert_eq!(left_out, ["2.txt: it changed while it was being copied", "3.txt: it is gone"]);
}

#[test]
fn only_offered_files_can_be_read() {
    let (_win, mac) = pair();
    let e = fetch_list(&mac, 12345).err().unwrap().to_string();
    assert!(e.contains("no longer offered"), "{e}");
}

#[test]
fn files_beyond_4_gigabytes() {
    let (win, mac) = pair();
    let src = Dir::new("huge");
    let f = src.file("huge.img", b"");
    // Sparse: claims 6 GB but takes almost no space.
    assert!(std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&f).output().unwrap().status.success());
    let size = 6_000_000_000u64;
    let mut h = fs::File::options().write(true).open(&f).unwrap();
    h.set_len(size).unwrap();
    let mark = noise(100_000);
    h.seek(SeekFrom::Start(size - 100_000)).unwrap();
    h.write_all(&mark).unwrap();
    drop(h);
    let id = offer(&win, vec![f]);
    let l = Arc::new(fetch_list(&mac, id).unwrap());
    assert_eq!(l.entries[0].size, size);
    // As if the connection had broken 5.99 GB in.
    let mut d = Download::new(mac.clone(), id, l, 0, size - 10_000_000, Duration::from_secs(5), Arc::default());
    let mut got = vec![];
    while let Piece::Bytes(b) = d.next_piece().unwrap() {
        got.extend(b);
    }
    assert_eq!(got.len(), 10_000_000);
    assert!(got[9_900_000..] == mark && got[..9_900_000].iter().all(|b| *b == 0));
}

#[test]
fn a_stranger_cannot_use_a_file_connection() {
    let key: Key = crypto::random();
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let at = l.local_addr().unwrap();
    let real = thread::spawn(move || {
        // First someone with the wrong key, then someone talking nonsense, then the real one.
        assert!(Line::connect(at, &crypto::random()).is_err());
        let mut s = TcpStream::connect(at).unwrap();
        s.write_all(b"\x20\x00GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        assert_eq!(s.read(&mut [0; 10]).unwrap_or(0), 0, "no answer");
        let mut line = Line::connect(at, &key).unwrap();
        line.send(b"hello").unwrap();
        line.finish();
    });
    let mut line = Line::accept(l, Ipv4Addr::LOCALHOST.into(), &key).unwrap();
    assert_eq!(line.recv().unwrap(), b"hello");
    drop(line);
    real.join().unwrap();
}

/// Reads through the very interface Explorer uses, in Explorer's order and out of order.
#[test]
fn windows_programs_can_read_the_stream() {
    unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.ok().unwrap();
    let (win, mac) = pair();
    let src = Dir::new("stream");
    let big = noise(30_000_000);
    src.file("d/a.bin", &big);
    src.file("d/b.txt", b"");
    src.file("d/c.txt", b"last");
    let id = offer(&mac, vec![src.0.join("d")]);
    let o: IDataObject = crate::platform::remote_files::data_object(win, id);
    let ask = |name, lindex, tymed: windows::Win32::System::Com::TYMED| {
        let cf = unsafe { windows::Win32::System::DataExchange::RegisterClipboardFormatW(name) } as u16;
        unsafe { o.GetData(&FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex, tymed: tymed.0 as u32 }) }
    };
    use windows::Win32::UI::Shell::{CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FILEDESCRIPTORW};
    assert_eq!(size_of::<FILEDESCRIPTORW>(), 592);
    let m = ask(CFSTR_FILEDESCRIPTORW, -1, TYMED_HGLOBAL).unwrap();
    let n = unsafe { *(windows::Win32::System::Memory::GlobalLock(m.u.hGlobal) as *const u32) };
    assert_eq!(n, 4);
    let read = |i: i32, from: i64, block: usize| {
        let m = ask(CFSTR_FILECONTENTS, i, TYMED_ISTREAM).unwrap();
        let s = std::mem::ManuallyDrop::into_inner(unsafe { m.u.pstm }).unwrap();
        unsafe { s.Seek(from, windows::Win32::System::Com::STREAM_SEEK_SET, None) }.unwrap();
        let (mut all, mut buf) = (vec![], vec![0u8; block]);
        loop {
            let mut n = 0;
            unsafe { s.Read(buf.as_mut_ptr().cast(), block as u32, Some(&mut n)) }.ok().unwrap();
            if n == 0 {
                return all;
            }
            all.extend_from_slice(&buf[..n as usize]);
        }
    };
    assert!(read(1, 0, 1 << 20) == big);
    assert!(read(2, 0, 4096).is_empty());
    assert_eq!(read(3, 0, 4096), b"last");
    // Backwards, in the middle, and again from the start.
    assert!(read(1, 29_000_000, 100_000) == big[29_000_000..]);
    assert_eq!(read(3, 1, 4096), b"ast");
    assert!(read(1, 0, 65536) == big);
}

#[test]
#[ignore = "opens Explorer's progress window"]
fn explorer_pastes_our_files() {
    let (win, mac) = pair();
    let (src, dst) = (Dir::new("exp-src"), Dir::new("exp-dst"));
    src.file("Фото 2024/big.bin", &noise(150_000_001));
    src.file("Фото 2024/empty.txt", b"");
    src.file("Фото 2024/sub/deeper/é.txt", b"deep");
    fs::create_dir_all(src.0.join("Фото 2024/empty folder")).unwrap();
    for i in 0..500 {
        src.file(&format!("Фото 2024/many/{i:03}.txt"), format!("file {i}").as_bytes());
    }
    let one = src.file("one.txt", b"one");
    let old = list::to_time(1_500_000_000_000);
    fs::File::options().write(true).open(&one).unwrap().set_modified(old).unwrap();
    let id = offer(&mac, vec![src.0.join("Фото 2024"), one]);
    let t = crate::platform::explorer_test::paste_with_explorer(win, id, &dst.0);
    println!("Explorer copied 504 files, 150 MB in {t:?}");
    assert!(tree(&dst.0.join("Фото 2024")) == tree(&src.0.join("Фото 2024")), "contents differ");
    assert_eq!(fs::read(dst.0.join("one.txt")).unwrap(), b"one");
    assert_eq!(fs::metadata(dst.0.join("one.txt")).unwrap().modified().unwrap(), old);
}

#[test]
#[ignore = "opens Explorer's progress window"]
fn explorer_pastes_beyond_4_gigabytes() {
    let (win, mac) = pair();
    let (src, dst) = (Dir::new("exp4-src"), Dir::new("exp4-dst"));
    let f = src.file("disk.img", b"");
    // Neither side needs the space: the source is sparse and the target folder compressed.
    assert!(std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&f).output().unwrap().status.success());
    assert!(std::process::Command::new("compact").arg("/c").arg(&dst.0).output().unwrap().status.success());
    let size = 4_400_000_000u64;
    let mark = noise(100_000);
    let mut h = fs::File::options().write(true).open(&f).unwrap();
    for at in [0, u32::MAX as u64 - 50_000, size - 100_000] {
        h.seek(SeekFrom::Start(at)).unwrap();
        h.write_all(&mark).unwrap();
    }
    drop(h);
    let id = offer(&mac, vec![f]);
    let t = crate::platform::explorer_test::paste_with_explorer(win, id, &dst.0);
    println!("Explorer copied {} in {t:?}", super::size(size));
    let mut h = fs::File::open(dst.0.join("disk.img")).unwrap();
    assert_eq!(h.metadata().unwrap().len(), size);
    for at in [0, u32::MAX as u64 - 50_000, size - 100_000] {
        let mut got = vec![0; mark.len()];
        h.seek(SeekFrom::Start(at)).unwrap();
        h.read_exact(&mut got).unwrap();
        assert!(got == mark, "wrong data at {at}");
    }
}

/// As in real life: Bridge is one program and Explorer another.
#[test]
#[ignore = "opens Explorer's progress window"]
fn explorer_pastes_a_folder_from_another_process() {
    use crate::platform::explorer_test::{hand_over, paste_ticket};
    const SOURCE: &str = "BRIDGE_TEST_SOURCE";
    if let Some(src) = std::env::var_os(SOURCE).map(PathBuf::from) {
        let (win, mac) = pair();
        let id = offer(&mac, vec![src.join("My Folder")]);
        hand_over(win, id, &src.join("ticket"));
    }
    let (src, dst) = (Dir::new("two-src"), Dir::new("two-dst"));
    src.file("My Folder/a.txt", b"a");
    src.file("My Folder/sub/b.bin", &noise(3_000_000));
    src.file("My Folder/sub/deeper/c.txt", b"");
    fs::create_dir_all(src.0.join("My Folder/empty")).unwrap();
    let mut other = std::process::Command::new(std::env::current_exe().unwrap()).args(["explorer_pastes_a_folder_from_another", "--ignored"]).env(SOURCE, &src.0).stdout(std::process::Stdio::null()).spawn().unwrap();
    let ticket = src.0.join("ticket");
    let t = Instant::now();
    while !ticket.exists() && t.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(20));
    }
    let took = paste_ticket(&ticket, &dst.0);
    let got = tree(&dst.0.join("My Folder"));
    let _ = other.kill();
    let _ = other.wait();
    println!("pasted in {took:?}: {:?}", got.iter().map(|g| &g.0).collect::<Vec<_>>());
    assert!(got == tree(&src.0.join("My Folder")), "contents differ");
}
