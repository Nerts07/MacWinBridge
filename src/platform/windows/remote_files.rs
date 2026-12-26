//! Files on the Windows clipboard that are still on the Mac.
//!
//! Explorer asks for the list when the user pastes, and then reads each file as a stream. So a paste
//! of any size starts at once, needs no space for a second copy, and shows Explorer's own progress
//! window with its Cancel button.
use crate::files::get::{self, Download, Listing, Piece};
use crate::files::{Files, Job};
use crate::log;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::{GetClipboardSequenceNumber, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::*;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, SetEvent};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HRESULT, Ref, Result, implement};

// ---- The thread that owns our clipboard ----

enum Cmd {
    Put(Files, u64, mpsc::Sender<Option<u64>>),
    Clear(mpsc::Sender<()>),
}

static COMMANDS: Mutex<VecDeque<Cmd>> = Mutex::new(VecDeque::new());

fn thread_id() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new().name("copied files".into()).spawn(move || unsafe {
            let ole = OleInitialize(None);
            let mut m = MSG::default();
            // Creates the message queue, so that nothing sent to it can get lost.
            let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
            let _ = tx.send(GetCurrentThreadId());
            if let Err(e) = ole {
                log!("no file clipboard: {e}");
                return;
            }
            let mut mine: Option<u32> = None;
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                loop {
                    let Some(c) = COMMANDS.lock().unwrap().pop_front() else { break };
                    match c {
                        Cmd::Put(files, offer, done) => {
                            mine = put(files, offer);
                            let _ = done.send(mine.map(u64::from));
                        }
                        Cmd::Clear(done) => {
                            // An empty promise once we are gone, unless something newer replaced it.
                            if mine.take().is_some_and(|n| n == GetClipboardSequenceNumber()) {
                                let _ = OleSetClipboard(None);
                            }
                            let _ = done.send(());
                        }
                    }
                }
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        });
        rx.recv().unwrap_or(0)
    })
}

fn command(c: Cmd) {
    let id = thread_id();
    COMMANDS.lock().unwrap().push_back(c);
    let _ = unsafe { PostThreadMessageW(id, WM_APP, WPARAM(0), LPARAM(0)) };
}

/// Returns the clipboard's new change counter.
pub fn put_on_clipboard(files: Files, offer: u64) -> Option<u64> {
    let (tx, rx) = mpsc::channel();
    command(Cmd::Put(files, offer, tx));
    rx.recv_timeout(Duration::from_secs(3)).ok()?
}

/// Before the program ends.
pub fn withdraw() {
    let (tx, rx) = mpsc::channel();
    command(Cmd::Clear(tx));
    let _ = rx.recv_timeout(Duration::from_secs(1));
}

unsafe fn put(files: Files, offer: u64) -> Option<u32> {
    let object = data_object(files, offer);
    for _ in 0..25 {
        // Fails while another program has the clipboard open.
        match unsafe { OleSetClipboard(&object) } {
            Ok(()) => return Some(unsafe { GetClipboardSequenceNumber() }),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    log!("another program is blocking the clipboard");
    None
}

pub fn data_object(files: Files, offer: u64) -> IDataObject {
    RemoteFiles { files, offer, shown: Mutex::new(None), flow: Mutex::new(None), in_background: AtomicBool::new(true), busy: AtomicBool::new(false) }.into()
}

// ---- What Explorer sees ----

/// Explorer cannot take longer paths this way.
const MAX_NAME: usize = 259;

struct Shown {
    list: Arc<Listing>,
    /// From Explorer's numbers to ours.
    index: Vec<u32>,
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct RemoteFiles {
    files: Files,
    offer: u64,
    shown: Mutex<Option<Arc<Shown>>>,
    flow: Mutex<Option<Arc<Flow>>>,
    in_background: AtomicBool,
    busy: AtomicBool,
}

fn format(name: windows::core::PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

struct Formats {
    list: u16,
    contents: u16,
    effect: u16,
}

fn formats() -> &'static Formats {
    static F: OnceLock<Formats> = OnceLock::new();
    F.get_or_init(|| Formats { list: format(CFSTR_FILEDESCRIPTORW), contents: format(CFSTR_FILECONTENTS), effect: format(CFSTR_PREFERREDDROPEFFECT) })
}

fn network_error() -> windows::core::Error {
    ERROR_UNEXP_NET_ERR.to_hresult().into()
}

/// Runs something slow without freezing: while waiting, other programs can still use the clipboard
/// and Explorer can still talk to us.
fn without_freezing<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let done = Arc::new(Event::new()?);
    let (tx, rx) = mpsc::channel();
    let d = done.clone();
    thread::spawn(move || {
        let _ = tx.send(f());
        d.set();
    });
    loop {
        done.wait(1000);
        match rx.try_recv() {
            Ok(v) => return Some(v),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => return None,
        }
    }
}

struct Event(HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Option<Event> {
        unsafe { CreateEventW(None, false, false, None) }.ok().map(Event)
    }

    fn set(&self) {
        unsafe { _ = SetEvent(self.0) };
    }

    /// Also returns early now and then; callers look at their data again.
    fn wait(&self, ms: u32) {
        let flags = COWAIT_DISPATCH_CALLS.0 | COWAIT_DISPATCH_WINDOW_MESSAGES.0;
        let r = unsafe { CoWaitForMultipleHandles(flags as u32, ms, &[self.0]) };
        if r.is_err_and(|e| e.code() != RPC_S_CALLPENDING) {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe { _ = CloseHandle(self.0) };
    }
}

fn global(data: &[u8]) -> Result<STGMEDIUM> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        p.copy_from_nonoverlapping(data.as_ptr(), data.len());
        let _ = GlobalUnlock(h);
        Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: h }, ..Default::default() })
    }
}

impl RemoteFiles {
    fn shown(&self) -> Result<Arc<Shown>> {
        if let Some(s) = self.shown.lock().unwrap().clone() {
            return Ok(s);
        }
        let (files, offer) = (self.files.clone(), self.offer);
        let list = match without_freezing(move || get::fetch_list(&files, offer)) {
            Some(Ok(l)) => l,
            Some(Err(e)) => {
                log!("paste: {e:#}");
                return Err(network_error());
            }
            None => return Err(E_FAIL.into()),
        };
        let fits = |i: &u32| list.paths[*i as usize].encode_utf16().count() <= MAX_NAME;
        let (index, long): (Vec<u32>, Vec<u32>) = (0..list.entries.len() as u32).partition(fits);
        for i in long.iter().take(20) {
            log!("left out, the path is too long for Explorer (use `bridge paste`): {}", list.paths[*i as usize]);
        }
        for s in list.skipped.iter().take(20) {
            log!("left out {s}");
        }
        let s = Arc::new(Shown { list: Arc::new(list), index });
        *self.shown.lock().unwrap() = Some(s.clone());
        Ok(s)
    }

    fn descriptors(&self) -> Result<STGMEDIUM> {
        let s = self.shown()?;
        let mut data = (s.index.len() as u32).to_ne_bytes().to_vec();
        for i in &s.index {
            let e = &s.list.entries[*i as usize];
            let mut d = FILEDESCRIPTORW { dwFlags: (FD_ATTRIBUTES.0 | FD_WRITESTIME.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32, ..Default::default() };
            if e.dir {
                d.dwFileAttributes = FILE_ATTRIBUTE_DIRECTORY.0;
            } else {
                d.dwFlags |= FD_FILESIZE.0 as u32;
                d.dwFileAttributes = FILE_ATTRIBUTE_NORMAL.0;
                (d.nFileSizeHigh, d.nFileSizeLow) = ((e.size >> 32) as u32, e.size as u32);
            }
            // Windows counts tenths of a microsecond since 1601.
            let t = e.modified * 10_000 + 116_444_736_000_000_000;
            d.ftLastWriteTime = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
            let mut name = [0u16; 260];
            for (to, c) in name.iter_mut().zip(s.list.paths[*i as usize].replace('/', "\\").encode_utf16()) {
                *to = c;
            }
            d.cFileName = name;
            data.extend_from_slice(unsafe { std::slice::from_raw_parts((&raw const d).cast::<u8>(), size_of_val(&d)) });
        }
        global(&data)
    }

    fn contents(&self, number: i32) -> Result<STGMEDIUM> {
        let s = self.shown()?;
        let i = *usize::try_from(number).ok().and_then(|n| s.index.get(n)).ok_or(DV_E_LINDEX)?;
        // One download serves all files of a paste, so many small ones do not each wait for a new connection.
        let flow = {
            let mut f = self.flow.lock().unwrap();
            match f.as_ref().filter(|f| f.is_alive()) {
                Some(f) => f.clone(),
                None => f.insert(Flow::start(self.files.clone(), self.offer, s.list.clone(), i, 0).ok_or(E_FAIL)?).clone(),
            }
        };
        let e = &s.list.entries[i as usize];
        let stream: IStream = FileStream::new(flow, i, e.size, 0).into();
        Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) }, ..Default::default() })
    }
}

impl IDataObject_Impl for RemoteFiles_Impl {
    fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(f).ok()?;
        let f = unsafe { &*f };
        let known = formats();
        if f.cfFormat == known.list {
            self.descriptors()
        } else if f.cfFormat == known.contents {
            self.contents(f.lindex)
        } else {
            global(&DROPEFFECT_COPY.0.to_ne_bytes())
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
        let Some(f) = (unsafe { f.as_ref() }) else { return E_INVALIDARG };
        let known = formats();
        let medium = if f.cfFormat == known.contents {
            TYMED_ISTREAM
        } else if f.cfFormat == known.list || f.cfFormat == known.effect {
            TYMED_HGLOBAL
        } else {
            return DV_E_FORMATETC;
        };
        if f.tymed & medium.0 as u32 == 0 { DV_E_TYMED } else { S_OK }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(o) = unsafe { out.as_mut() } {
            o.ptd = std::ptr::null_mut();
        }
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let known = formats();
        let f = |cf, tymed: TYMED| FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: tymed.0 as u32 };
        unsafe { SHCreateStdEnumFmtEtc(&[f(known.list, TYMED_HGLOBAL), f(known.contents, TYMED_ISTREAM), f(known.effect, TYMED_HGLOBAL)]) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Lets Explorer copy in the background, so its window stays usable.
impl IDataObjectAsyncCapability_Impl for RemoteFiles_Impl {
    fn SetAsyncMode(&self, on: BOOL) -> Result<()> {
        self.in_background.store(on.as_bool(), Relaxed);
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(self.in_background.load(Relaxed).into())
    }

    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.busy.store(true, Relaxed);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.busy.load(Relaxed).into())
    }

    fn EndOperation(&self, _: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.busy.store(false, Relaxed);
        if let Some(f) = self.flow.lock().unwrap().take() {
            f.close();
        }
        Ok(())
    }
}

// ---- One download, read by one stream after the other ----

/// How much is fetched before Explorer asks for it.
const AHEAD: usize = 8 << 20;
/// Going on to a later file, skip up to this much instead of opening a new connection.
const SKIP: u64 = 16 << 20;

struct Queue {
    pieces: VecDeque<Piece>,
    bytes: usize,
    /// Where the first piece belongs.
    at: u32,
    offset: u64,
    failed: Option<String>,
    closed: bool,
    used: Instant,
}

struct Flow {
    files: Files,
    offer: u64,
    list: Arc<Listing>,
    q: Mutex<Queue>,
    room: Condvar,
    fresh: Event,
    readers: AtomicU32,
    /// Changes when reading continues elsewhere; the old download then stops.
    turn: AtomicU32,
    job: Mutex<Arc<Job>>,
}

impl Flow {
    fn start(files: Files, offer: u64, list: Arc<Listing>, at: u32, offset: u64) -> Option<Arc<Flow>> {
        let q = Queue { pieces: VecDeque::new(), bytes: 0, at, offset, failed: None, closed: false, used: Instant::now() };
        let f = Arc::new(Flow { files, offer, list, q: Mutex::new(q), room: Condvar::new(), fresh: Event::new()?, readers: AtomicU32::new(0), turn: AtomicU32::new(0), job: Mutex::default() });
        f.fetch(at, offset);
        Some(f)
    }

    fn is_alive(&self) -> bool {
        let q = self.q.lock().unwrap();
        !q.closed && q.failed.is_none()
    }

    fn close(&self) {
        self.q.lock().unwrap().closed = true;
        self.room.notify_all();
        self.job.lock().unwrap().cancel();
        self.fresh.set();
    }

    /// Starts reading at a place, dropping what was there.
    fn seek(self: &Arc<Self>, at: u32, offset: u64) {
        self.job.lock().unwrap().cancel();
        {
            let mut q = self.q.lock().unwrap();
            q.pieces.clear();
            (q.bytes, q.at, q.offset, q.failed) = (0, at, offset, None);
        }
        self.fetch(at, offset);
    }

    fn fetch(self: &Arc<Self>, at: u32, offset: u64) {
        let turn = self.turn.fetch_add(1, SeqCst) + 1;
        let job = Arc::new(Job::default());
        *self.job.lock().unwrap() = job.clone();
        let me = self.clone();
        thread::spawn(move || {
            super::lower_thread_priority();
            let mut d = Download::new(me.files.clone(), me.offer, me.list.clone(), at, offset, Duration::from_secs(60), job);
            loop {
                let piece = d.next_piece();
                let mut q = me.q.lock().unwrap();
                while q.bytes >= AHEAD && !q.closed && me.turn.load(SeqCst) == turn {
                    q = me.room.wait_timeout(q, Duration::from_secs(1)).unwrap().0;
                    // Cancelled in Explorer: nobody reads any more.
                    if me.readers.load(Relaxed) == 0 && q.used.elapsed() > Duration::from_secs(10) {
                        q.closed = true;
                    }
                }
                if q.closed || me.turn.load(SeqCst) != turn {
                    return;
                }
                let last = !matches!(piece, Ok(Piece::Bytes(_) | Piece::End(_) | Piece::Failed(..)));
                match piece {
                    Ok(p) => {
                        if let Piece::Bytes(b) = &p {
                            q.bytes += b.len();
                        }
                        q.pieces.push_back(p);
                    }
                    Err(e) => {
                        log!("paste: {e:#}");
                        q.failed = Some(format!("{e:#}"));
                    }
                }
                drop(q);
                me.fresh.set();
                if last {
                    return;
                }
            }
        });
    }

    /// Reads file `i` at `pos`. Zero bytes mean its end.
    fn read(self: &Arc<Self>, i: u32, pos: u64, out: &mut [u8]) -> Result<usize> {
        loop {
            let mut elsewhere = false;
            {
                let mut q = self.q.lock().unwrap();
                q.used = Instant::now();
                if q.closed {
                    return Err(network_error());
                }
                // Leave behind what was not read of earlier files.
                while q.at < i {
                    let rest = self.list.entries[q.at as usize].size.saturating_sub(q.offset);
                    match q.pieces.front() {
                        Some(Piece::Bytes(b)) if rest <= SKIP || b.len() as u64 == rest => {
                            let n = b.len();
                            q.bytes -= n;
                            q.offset += n as u64;
                            q.pieces.pop_front();
                        }
                        Some(Piece::Bytes(_)) => {
                            elsewhere = true;
                            break;
                        }
                        Some(Piece::End(_) | Piece::Failed(..)) => {
                            q.pieces.pop_front();
                            q.at = self.list.file_from(q.at + 1).unwrap_or(u32::MAX);
                            q.offset = 0;
                        }
                        Some(Piece::Done) | None => break,
                    }
                }
                self.room.notify_all();
                if !elsewhere && q.at == i && q.offset == pos {
                    match q.pieces.front_mut() {
                        Some(Piece::Bytes(b)) => {
                            let n = b.len().min(out.len());
                            out[..n].copy_from_slice(&b[..n]);
                            if n == b.len() {
                                q.pieces.pop_front();
                            } else {
                                b.drain(..n);
                            }
                            q.bytes -= n;
                            q.offset += n as u64;
                            return Ok(n);
                        }
                        Some(Piece::End(_)) => return Ok(0),
                        Some(Piece::Failed(_, why)) => {
                            log!("cannot copy {}: {why}", self.list.paths[i as usize]);
                            return Err(ERROR_READ_FAULT.to_hresult().into());
                        }
                        _ => {}
                    }
                } else if q.at > i || (q.at == i && q.offset != pos) {
                    elsewhere = true;
                }
                if q.failed.is_some() {
                    return Err(network_error());
                }
            }
            if elsewhere {
                self.seek(i, pos);
            }
            self.fresh.wait(500);
        }
    }
}

#[implement(IStream)]
struct FileStream {
    flow: Arc<Flow>,
    file: u32,
    size: u64,
    pos: Mutex<u64>,
}

impl FileStream {
    fn new(flow: Arc<Flow>, file: u32, size: u64, pos: u64) -> Self {
        flow.readers.fetch_add(1, Relaxed);
        FileStream { flow, file, size, pos: Mutex::new(pos) }
    }

    fn read(&self, mut out: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while !out.is_empty() {
            // Not locked while waiting, because calls can come in meanwhile.
            let pos = *self.pos.lock().unwrap();
            if pos >= self.size {
                break;
            }
            let n = self.flow.read(self.file, pos, out)?;
            if n == 0 {
                break;
            }
            *self.pos.lock().unwrap() += n as u64;
            done += n;
            out = &mut out[n..];
        }
        Ok(done)
    }
}

impl Drop for FileStream {
    fn drop(&mut self) {
        self.flow.readers.fetch_sub(1, Relaxed);
        self.flow.q.lock().unwrap().used = Instant::now();
    }
}

impl ISequentialStream_Impl for FileStream_Impl {
    fn Read(&self, out: *mut c_void, n: u32, read: *mut u32) -> HRESULT {
        if out.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        let buf = unsafe { std::slice::from_raw_parts_mut(out.cast::<u8>(), n as usize) };
        let (done, r) = match self.read(buf) {
            Ok(d) => (d as u32, if d < n as usize { S_FALSE } else { S_OK }),
            Err(e) => (0, e.code()),
        };
        if let Some(p) = unsafe { read.as_mut() } {
            *p = done;
        }
        r
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for FileStream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let mut pos = self.pos.lock().unwrap();
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *pos as i64,
            STREAM_SEEK_END => self.size as i64,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *pos = u64::try_from(base + by).map_err(|_| STG_E_INVALIDFUNCTION)?;
        if let Some(n) = unsafe { new.as_mut() } {
            *n = *pos;
        }
        Ok(())
    }

    fn CopyTo(&self, to: Ref<IStream>, n: u64, read: *mut u64, written: *mut u64) -> Result<()> {
        let to = to.ok()?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        while done < n {
            let want = (n - done).min(buf.len() as u64) as usize;
            let got = self.read(&mut buf[..want])?;
            if got == 0 {
                break;
            }
            let mut put = 0;
            while put < got {
                let mut w = 0;
                unsafe { to.Write(buf[put..].as_ptr().cast(), (got - put) as u32, Some(&mut w)) }.ok()?;
                if w == 0 {
                    return Err(STG_E_MEDIUMFULL.into());
                }
                put += w as usize;
            }
            done += got as u64;
        }
        unsafe {
            if let Some(r) = read.as_mut() {
                *r = done;
            }
            if let Some(w) = written.as_mut() {
                *w = done;
            }
        }
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let out = unsafe { out.as_mut() }.ok_or(STG_E_INVALIDPOINTER)?;
        *out = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.size, ..Default::default() };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Ok(FileStream::new(self.flow.clone(), self.file, self.size, *self.pos.lock().unwrap()).into())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
}
