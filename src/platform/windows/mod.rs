#[cfg(test)]
pub mod explorer_test;
pub mod hooks;
pub mod inject;
pub mod remote_files;
pub mod render;

use anyhow::{Context, Result, bail};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::NetworkManagement::QoS::*;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN, SOCKET};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW};
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, GetDiskFreeSpaceExW, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::{CFSTR_PREFERREDDROPEFFECT, DROPFILES, DragQueryFileW, HDROP};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

pub fn run_daemon() -> Result<()> {
    crate::app::run(false, |link, app| {
        let cfg = app.upgrade().map(|a| a.config()).unwrap_or_default();
        let (tx, input) = std::sync::mpsc::channel();
        let capture = std::sync::Arc::new(hooks::Hooks::start(tx)?);
        let sound = render::Speakers::start(cfg.max_audio_delay_ms, cfg.volume)?;
        Ok(Box::new(crate::desk::Desk::new(false, link, app, inject::WinActor, sound, capture, input)?))
    })
}

pub fn opened_from_desktop() -> bool {
    false
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into())
}

// ---- Process and threads ----

/// Tells Windows this program is latency-sensitive: precise timers, no efficiency throttling.
pub fn init_process() {
    unsafe {
        let st = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const st).cast(), size_of_val(&st) as u32);
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
        // Screen coordinates in real pixels on every monitor.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Only the Mac pauses for sleep. When Windows sleeps, the connection simply ends.
pub fn watch_sleep(_: impl Fn() + Send + Sync + 'static) {}

/// 1 ms timers cost battery, so they are only on while one laptop controls the other.
pub fn precise_timers(on: bool) {
    static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ON.swap(on, std::sync::atomic::Ordering::SeqCst) == on {
        return;
    }
    unsafe {
        if on { timeBeginPeriod(1) } else { windows::Win32::Media::timeEndPeriod(1) };
    }
}

pub fn raise_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// For copying files: whatever the user does comes first.
pub fn lower_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

pub fn cpu_time() -> Duration {
    let (mut a, mut b, mut kernel, mut user) = Default::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user);
    }
    let ticks = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

/// Starts the background program free of this terminal, so closing the terminal cannot stop it.
pub fn spawn_daemon() -> Result<()> {
    let exe = std::env::current_exe()?;
    // Otherwise the background program would hold on to our output, and whoever reads it would wait forever.
    for h in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(h) = GetStdHandle(h) {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
    let flags = DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0;
    let start = |extra: u32| {
        use std::process::Stdio;
        Command::new(&exe).arg("daemon").creation_flags(flags | extra).current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    };
    // Some terminals put their programs in a job that ends with them; leaving it is not always allowed.
    start(CREATE_BREAKAWAY_FROM_JOB.0).or_else(|_| start(0)).context("cannot start the background program")?;
    Ok(())
}

pub fn open_terminal() -> Result<()> {
    Command::new(std::env::current_exe()?).creation_flags(CREATE_NEW_CONSOLE.0).spawn()?;
    Ok(())
}

// ---- Network ----

pub fn tune_socket(_: &UdpSocket) {}

/// Only the Mac needs permission for this.
pub fn ask_for_local_network() {}

/// Whether anything answers at an address. "Unreachable" also comes back as an answer, but without a TTL.
pub fn answers_ping(ip: std::net::Ipv4Addr) -> bool {
    let out = Command::new("ping").args(["-n", "1", "-w", "1000", &ip.to_string()]).output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("TTL="))
}

/// Marks our packets as voice, which Wi-Fi sends ahead of downloads.
pub fn prefer_low_latency(sock: &UdpSocket, to: SocketAddr) {
    static QOS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let SocketAddr::V4(to) = to else { return };
    unsafe {
        let handle = *QOS.get_or_init(|| {
            let mut h = HANDLE::default();
            let ok = QOSCreateHandle(&QOS_VERSION { MajorVersion: 1, MinorVersion: 0 }, &mut h);
            if ok.as_bool() { h.0 as usize } else { 0 }
        });
        if handle == 0 {
            return;
        }
        let mut addr = SOCKADDR_IN { sin_family: AF_INET, sin_port: to.port().to_be(), ..Default::default() };
        addr.sin_addr.S_un.S_addr = u32::from_ne_bytes(to.ip().octets());
        let mut flow = 0;
        let _ = QOSAddSocketToFlow(
            HANDLE(handle as *mut c_void),
            SOCKET(sock.as_raw_socket() as usize),
            Some((&raw const addr).cast::<SOCKADDR>()),
            QOSTrafficTypeVoice,
            Some(QOS_NON_ADAPTIVE_FLOW),
            &mut flow,
        );
    }
}

// ---- Files and secrets ----

/// Folders below the user's profile are already closed to other users.
pub fn make_private_dir(p: &Path) -> Result<()> {
    Ok(fs::create_dir_all(p)?)
}

pub fn write_private(p: &Path, data: &[u8]) -> Result<()> {
    Ok(fs::write(p, data)?)
}

/// Bytes this user can still write there.
pub fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

// ---- Where to paste. Windows leaves that to Explorer; these exist for the stand-in Mac. ----

pub fn front_app() -> String {
    std::env::var("BRIDGE_SIM_APP").unwrap_or_default()
}

pub fn is_file_manager(_: &str) -> bool {
    false
}

pub fn front_folder() -> Option<PathBuf> {
    std::env::var_os("BRIDGE_SIM_FOLDER").map(Into::into)
}

pub fn downloads() -> PathBuf {
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Downloads")
}

/// Encrypts with a key that only this Windows user has.
pub fn seal(plain: &[u8]) -> Result<Vec<u8>> {
    crypt(plain, |i, o| unsafe { CryptProtectData(i, w!("Bridge"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o) })
}

pub fn unseal(sealed: &[u8]) -> Result<Vec<u8>> {
    crypt(sealed, |i, o| unsafe { CryptUnprotectData(i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o) })
}

fn crypt(data: &[u8], f: impl Fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> windows::core::Result<()>) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    f(&input, &mut out)?;
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(v)
    }
}

// ---- Local control channel ----

fn user_sid() -> Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut buf = [0u64; 32];
        let mut n = 0;
        let r = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), size_of_val(&buf) as u32, &mut n);
        let _ = CloseHandle(token);
        r?;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s)?;
        let sid = s.to_string()?;
        LocalFree(Some(HLOCAL(s.0.cast())));
        Ok(sid)
    }
}

/// One pipe per user and settings folder.
fn pipe_name() -> Result<String> {
    use blake2::{Blake2s256, Digest};
    let h = Blake2s256::digest(format!("{}|{}", user_sid()?, crate::config::home().display()));
    Ok(format!(r"\\.\pipe\bridge-{}", h[..8].iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

pub fn ipc_connect() -> Result<File> {
    let name = pipe_name()?;
    for _ in 0..100 {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => return Ok(f),
            // Busy with another command for a moment.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("the running program is busy")
}

pub struct IpcServer {
    pipe: HANDLE,
}

unsafe impl Send for IpcServer {}

impl IpcServer {
    /// `None` if Bridge is already running.
    pub fn bind() -> Result<Option<IpcServer>> {
        let sid = user_sid()?;
        unsafe {
            // Only this user may open the pipe, and never over the network.
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(format!("D:P(A;;GA;;;{sid})")), 1, &mut sd, None)?;
            let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
            let pipe = CreateNamedPipeW(
                &HSTRING::from(pipe_name()?),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16384,
                16384,
                0,
                Some(&sa),
            );
            let err = GetLastError();
            LocalFree(Some(HLOCAL(sd.0)));
            if pipe == INVALID_HANDLE_VALUE {
                if matches!(err, ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY) {
                    return Ok(None);
                }
                bail!("cannot open the control channel: {}", err.to_hresult().message());
            }
            Ok(Some(IpcServer { pipe }))
        }
    }

    pub fn run(self, mut client: impl FnMut(&mut dyn crate::ipc::Stream)) {
        struct Pipe(std::mem::ManuallyDrop<File>);
        impl Read for Pipe {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Pipe {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                // Waits until the client has read the answer.
                self.0.sync_all()
            }
        }
        let mut pipe = Pipe(std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(self.pipe.0) }));
        loop {
            match unsafe { ConnectNamedPipe(self.pipe, None) } {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
                Err(_) => {
                    unsafe { _ = DisconnectNamedPipe(self.pipe) };
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
            }
            client(&mut pipe);
            unsafe { _ = DisconnectNamedPipe(self.pipe) };
        }
    }
}

// ---- Start at login ----

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("Bridge");

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, RUN_NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_autostart(on: bool) -> Result<()> {
    let r = unsafe {
        if on {
            let exe = std::env::current_exe()?.with_file_name("bridgew.exe");
            if !exe.exists() {
                bail!("{} is missing; run scripts\\install.ps1 again", exe.display());
            }
            let v: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, RUN_NAME, REG_SZ.0, Some(v.as_ptr().cast()), v.len() as u32 * 2)
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, RUN_NAME) {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                r => r,
            }
        }
    };
    r.ok().context("cannot change the login programs")
}

// ---- Clipboard ----

const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const PNG: PCWSTR = w!("PNG");

/// Windows keeps other programs out while the clipboard is open, but not our own threads.
static CLIPBOARD: Mutex<()> = Mutex::new(());

struct OpenClip(#[allow(dead_code)] MutexGuard<'static, ()>);
impl OpenClip {
    fn new() -> Option<OpenClip> {
        let ours = CLIPBOARD.lock().unwrap();
        for _ in 0..20 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(OpenClip(ours));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}
impl Drop for OpenClip {
    fn drop(&mut self) {
        unsafe { _ = CloseClipboard() };
    }
}

pub fn clipboard_count() -> u64 {
    unsafe { GetClipboardSequenceNumber() as u64 }
}

/// Password managers mark what they copy. The clipboard must be open.
unsafe fn is_private() -> bool {
    [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("Clipboard Viewer Ignore")].iter().any(|f| unsafe { IsClipboardFormatAvailable(RegisterClipboardFormatW(*f)) }.is_ok())
}

/// Some programs put a PNG on the clipboard. For the others, Windows itself turns whatever there is
/// into a bitmap.
pub fn clipboard_picture() -> Option<Vec<u8>> {
    let (width, height, bgrx) = {
        let _open = OpenClip::new()?;
        unsafe {
            if is_private() {
                return None;
            }
            if let Ok(h) = GetClipboardData(RegisterClipboardFormatW(PNG)) {
                let h = HGLOBAL(h.0);
                let p = GlobalLock(h) as *const u8;
                if !p.is_null() {
                    let data = std::slice::from_raw_parts(p, GlobalSize(h)).to_vec();
                    let _ = GlobalUnlock(h);
                    if crate::picture::decode(&data).is_ok() {
                        return Some(data);
                    }
                }
            }
            let bitmap = HGDIOBJ(GetClipboardData(CF_BITMAP).ok()?.0);
            let mut b = BITMAP::default();
            if GetObjectW(bitmap, size_of_val(&b) as i32, Some((&raw mut b).cast())) == 0 || b.bmWidth <= 0 || b.bmHeight <= 0 || b.bmWidth as u64 * b.bmHeight as u64 > 100_000_000 {
                return None;
            }
            // A negative height asks for the top row first.
            let head = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: b.bmWidth, biHeight: -b.bmHeight, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
            let mut info = BITMAPINFO { bmiHeader: head, ..Default::default() };
            let mut px = vec![0u8; b.bmWidth as usize * b.bmHeight as usize * 4];
            let dc = GetDC(None);
            let rows = GetDIBits(dc, HBITMAP(bitmap.0), 0, b.bmHeight as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            if rows != b.bmHeight {
                return None;
            }
            (b.bmWidth as u32, b.bmHeight as u32, px)
        }
    };
    // With the clipboard closed again, because this takes a moment.
    let rgb: Vec<u8> = bgrx.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    crate::picture::encode(width, height, &rgb).ok()
}

pub fn set_clipboard_picture(png: &[u8]) {
    let dib = match crate::picture::decode(png) {
        Ok(p) => p.to_dib(),
        Err(e) => return crate::log!("cannot read the copied picture: {e:#}"),
    };
    let Some(_open) = OpenClip::new() else { return };
    unsafe { _ = EmptyClipboard() };
    // The exact picture for programs that know PNG, plain pixels for all others.
    set_clipboard_data(unsafe { RegisterClipboardFormatW(PNG) }, png);
    set_clipboard_data(CF_DIB, &dib);
}

#[cfg(test)]
pub fn set_clipboard_bitmap_only(png: &[u8]) {
    let _open = OpenClip::new().unwrap();
    unsafe { _ = EmptyClipboard() };
    set_clipboard_data(CF_DIB, &crate::picture::decode(png).unwrap().to_dib());
}

/// Leaves out what password managers mark as private.
pub fn clipboard_text() -> Option<String> {
    let _open = OpenClip::new()?;
    unsafe {
        if is_private() {
            return None;
        }
        let h = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
        let text = String::from_utf16_lossy(all.split(|c| *c == 0).next().unwrap_or_default());
        let _ = GlobalUnlock(h);
        Some(text)
    }
}

pub fn set_clipboard_text(text: &str) {
    // Prepared first, so that the clipboard is open only briefly.
    let data: Vec<u8> = text.replace('\n', "\r\n").encode_utf16().chain([0]).flat_map(u16::to_ne_bytes).collect();
    let Some(_open) = OpenClip::new() else { return };
    unsafe { _ = EmptyClipboard() };
    set_clipboard_data(CF_UNICODETEXT, &data);
}

/// The clipboard must be open.
fn set_clipboard_data(format: u32, data: &[u8]) {
    unsafe {
        let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return };
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return;
        }
        p.copy_from_nonoverlapping(data.as_ptr(), data.len());
        let _ = GlobalUnlock(h);
        // On success the system owns the memory.
        if SetClipboardData(format, Some(HANDLE(h.0))).is_err() {
            let _ = GlobalFree(Some(h));
        }
    }
}

pub fn clear_clipboard() {
    let Some(_open) = OpenClip::new() else { return };
    unsafe { _ = EmptyClipboard() };
}

/// Copied files and folders.
pub fn clipboard_files() -> Option<Vec<PathBuf>> {
    let _open = OpenClip::new()?;
    unsafe {
        let h = HDROP(GetClipboardData(CF_HDROP).ok()?.0);
        let n = DragQueryFileW(h, u32::MAX, None);
        let path = |i| {
            let mut buf = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
            let len = DragQueryFileW(h, i, Some(&mut buf)) as usize;
            PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&buf[..len]))
        };
        Some((0..n).map(path).collect())
    }
}

pub fn set_clipboard_files(paths: &[PathBuf]) {
    use std::os::windows::ffi::OsStrExt;
    let head = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    let mut data = unsafe { std::slice::from_raw_parts((&raw const head).cast::<u8>(), size_of_val(&head)) }.to_vec();
    // Every path ends with a zero, and so does the list.
    for c in paths.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).chain([0]) {
        data.extend_from_slice(&c.to_ne_bytes());
    }
    let Some(_open) = OpenClip::new() else { return };
    unsafe { _ = EmptyClipboard() };
    set_clipboard_data(CF_HDROP, &data);
    const COPY: u32 = 1;
    set_clipboard_data(unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) }, &COPY.to_ne_bytes());
}
