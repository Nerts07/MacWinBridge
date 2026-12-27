mod hooks;
mod input;
mod sound;

use crate::desk::Desk;
use anyhow::{Context, Result, bail};
use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSPasteboardWriting, NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillPowerOffNotification, NSWorkspaceWillSleepNotification};
use objc2_foundation::{NSActivityOptions, NSArray, NSData, NSDictionary, NSProcessInfo, NSString, NSURL};
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn run_daemon() -> Result<()> {
    crate::app::run(true, |link, app| {
        input::ask_for_permission();
        let (tx, input) = std::sync::mpsc::channel();
        let capture = hooks::Hooks::start(tx)?;
        Ok(Box::new(Desk::new(true, link, app, input::MacInput::new()?, sound::MacSound::new()?, capture, input)?))
    })
}

/// The program itself, with links resolved.
fn exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.canonicalize()?)
}

/// `.../Bridge.app`, if we run from there. macOS grants permissions to the app, not to a bare file.
fn bundle() -> Option<PathBuf> {
    let app = exe().ok()?.ancestors().nth(3)?.to_path_buf();
    (app.extension()? == "app").then_some(app)
}

pub fn opened_from_desktop() -> bool {
    bundle().is_some() && std::env::args_os().len() == 1 && !std::io::stdin().is_terminal()
}

pub fn computer_name() -> String {
    let out = Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output();
    let name = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if name.is_empty() { "Mac".into() } else { name }
}

// ---- Process and threads ----

/// Keeps macOS from napping this program or grouping its timers.
pub fn init_process() {
    let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical;
    let token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &NSString::from_str("Mouse, keyboard and sound for another laptop"));
    // For as long as the program runs.
    std::mem::forget(token);
}

pub fn raise_thread_priority() {
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// Calls `changed` when the Mac goes to sleep, wakes up or shuts down; `input::present` has the
/// answer by then. Must be called on the main thread, which also receives the news.
pub fn watch_sleep(changed: impl Fn() + Send + Sync + 'static) {
    let changed = std::sync::Arc::new(changed);
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let news = unsafe { [(NSWorkspaceWillSleepNotification, true), (NSWorkspaceWillPowerOffNotification, true), (NSWorkspaceDidWakeNotification, false)] };
    for (name, asleep) in news {
        let changed = changed.clone();
        let block = block2::RcBlock::new(move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            input::set_asleep(asleep);
            changed();
        });
        // For as long as the program runs.
        std::mem::forget(unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) });
    }
}

/// macOS needs no help with this.
pub fn precise_timers(_: bool) {}

/// For copying files: whatever the user does comes first.
pub fn lower_thread_priority() {
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
}

pub fn cpu_time() -> Duration {
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
    let t = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    t(r.ru_utime) + t(r.ru_stime)
}

pub fn spawn_daemon() -> Result<()> {
    let mut c = match bundle() {
        Some(app) => {
            // Through `open`, so that the permissions are Bridge's and not the terminal's.
            let mut c = Command::new("/usr/bin/open");
            c.args(["-g", "-n"]).arg(app).args(["--args", "daemon"]);
            c
        }
        None => {
            let mut c = Command::new(exe()?);
            c.arg("daemon");
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                })
            };
            c
        }
    };
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().context("cannot start the background program")?;
    Ok(())
}

pub fn open_terminal() -> Result<()> {
    let script = crate::config::home().join("open.command");
    let exe = exe()?.display().to_string().replace('\'', r"'\''");
    fs::write(&script, format!("#!/bin/sh\nclear\nexec '{exe}'\n"))?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    Command::new("/usr/bin/open").arg(script).spawn()?;
    Ok(())
}

// ---- Network ----

/// Marks our packets as voice, which Wi-Fi sends ahead of downloads.
pub fn tune_socket(s: &UdpSocket) {
    const SO_NET_SERVICE_TYPE: i32 = 0x1116;
    const NET_SERVICE_TYPE_VO: i32 = 4;
    let v = NET_SERVICE_TYPE_VO;
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, SO_NET_SERVICE_TYPE, (&raw const v).cast(), size_of_val(&v) as u32) };
}

/// Makes macOS ask for the Local Network permission while the user is here to answer. Connecting a
/// UDP socket counts as access but sends nothing (Apple TN3179).
pub fn ask_for_local_network() {
    for n in crate::net::ifaces::home_networks() {
        let neighbour = std::net::Ipv4Addr::from(u32::from(n.ip) ^ 1);
        if let Ok(s) = UdpSocket::bind((n.ip, 0)) {
            let _ = s.connect((neighbour, 9));
        }
    }
}

pub fn answers_ping(ip: std::net::Ipv4Addr) -> bool {
    Command::new("/sbin/ping").args(["-c", "1", "-t", "1", &ip.to_string()]).output().is_ok_and(|o| o.status.success())
}

pub fn prefer_low_latency(_: &UdpSocket, _: SocketAddr) {}

// ---- Files and secrets ----

pub fn make_private_dir(p: &Path) -> Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    Ok(fs::set_permissions(p, fs::Permissions::from_mode(0o700))?)
}

pub fn write_private(p: &Path, data: &[u8]) -> Result<()> {
    let _ = fs::remove_file(p);
    Ok(OpenOptions::new().write(true).create_new(true).mode(0o600).open(p)?.write_all(data)?)
}

/// Bytes this user can still write there.
pub fn free_space(folder: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(folder.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(path.as_ptr(), &mut s) } == 0).then(|| s.f_bavail * s.f_bsize as u64)
}

// ---- Where to paste ----

const FINDER: &str = "com.apple.finder";

/// Identifier of the program that is in front.
pub fn front_app() -> String {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication();
        app.and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_default()
    })
}

pub fn is_file_manager(app: &str) -> bool {
    app == FINDER
}

/// The folder where Finder would paste, if Finder is in front. macOS asks the user once whether
/// Bridge may talk to Finder.
pub fn front_folder() -> Option<PathBuf> {
    if front_app() != FINDER {
        return None;
    }
    let script = r#"tell application "Finder" to POSIX path of (insertion location as alias)"#;
    let out = Command::new("/usr/bin/osascript").args(["-e", script]).stdin(Stdio::null()).output().ok()?;
    let path = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim_end_matches('\n'));
    if !path.is_dir() {
        crate::log!("Finder did not name a folder: {}", String::from_utf8_lossy(&out.stderr).trim());
        return None;
    }
    Some(path)
}

pub fn downloads() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Downloads")
}

/// The file is only readable by this user, and FileVault encrypts the disk.
pub fn seal(plain: &[u8]) -> Result<Vec<u8>> {
    Ok(plain.to_vec())
}

pub fn unseal(sealed: &[u8]) -> Result<Vec<u8>> {
    Ok(sealed.to_vec())
}

// ---- Local control channel ----

fn socket_path() -> PathBuf {
    crate::config::home().join("bridge.sock")
}

pub fn ipc_connect() -> Result<UnixStream> {
    let s = UnixStream::connect(socket_path())?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(s)
}

pub struct IpcServer(UnixListener);

impl IpcServer {
    /// `None` if Bridge is already running.
    pub fn bind() -> Result<Option<IpcServer>> {
        if ipc_connect().is_ok() {
            return Ok(None);
        }
        let p = socket_path();
        let _ = fs::remove_file(&p);
        let l = UnixListener::bind(&p).with_context(|| format!("cannot open the control channel {}", p.display()))?;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
        Ok(Some(IpcServer(l)))
    }

    pub fn run(self, mut client: impl FnMut(&mut dyn crate::ipc::Stream)) {
        for s in self.0.incoming() {
            let Ok(mut s) = s else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            autoreleasepool(|_| client(&mut s));
        }
    }
}

// ---- Start at login ----

const LABEL: &str = "local.bridge.agent";

fn agent_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("no home folder")?;
    Ok(Path::new(&home).join(format!("Library/LaunchAgents/{LABEL}.plist")))
}

pub fn autostart_enabled() -> bool {
    agent_path().is_ok_and(|p| p.exists())
}

pub fn set_autostart(on: bool) -> Result<()> {
    let p = agent_path()?;
    if !on {
        return match fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if bundle().is_none() {
        bail!("run scripts/install.sh first; macOS only remembers permissions for Bridge.app");
    }
    let exe = exe()?.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
    fs::create_dir_all(p.parent().unwrap())?;
    // Picked up at the next login. ProcessType keeps macOS from throttling it as a background job.
    fs::write(
        &p,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string></array>
    <key>AssociatedBundleIdentifiers</key><string>local.bridge</string>
    <key>RunAtLoad</key><true/>
    <key>ProcessType</key><string>Interactive</string>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#
        ),
    )?;
    Ok(())
}

// ---- Clipboard ----

pub fn clipboard_count() -> u64 {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u64)
}

/// Password managers mark what they copy.
fn is_private(b: &NSPasteboard) -> bool {
    let private = ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"];
    b.types().is_some_and(|t| t.iter().any(|t| private.contains(&t.to_string().as_str())))
}

/// A copied picture as PNG. Screenshots are PNG already; some programs offer only TIFF.
pub fn clipboard_picture() -> Option<Vec<u8>> {
    autoreleasepool(|_| {
        let b = NSPasteboard::generalPasteboard();
        if is_private(&b) {
            return None;
        }
        if let Some(png) = b.dataForType(unsafe { NSPasteboardTypePNG }) {
            return Some(png.to_vec());
        }
        let rep = NSBitmapImageRep::imageRepWithData(&*b.dataForType(unsafe { NSPasteboardTypeTIFF })?)?;
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
        Some(png.to_vec())
    })
}

pub fn set_clipboard_picture(png: &[u8]) {
    autoreleasepool(|_| {
        let b = NSPasteboard::generalPasteboard();
        let data = NSData::with_bytes(png);
        b.clearContents();
        b.setData_forType(Some(&data), unsafe { NSPasteboardTypePNG });
        // For older programs that only know TIFF.
        if let Some(tiff) = NSBitmapImageRep::imageRepWithData(&data).and_then(|r| r.TIFFRepresentation()) {
            b.setData_forType(Some(&tiff), unsafe { NSPasteboardTypeTIFF });
        }
    })
}

/// Leaves out what password managers mark as private.
pub fn clipboard_text() -> Option<String> {
    autoreleasepool(|_| {
        let b = NSPasteboard::generalPasteboard();
        if is_private(&b) {
            return None;
        }
        Some(b.stringForType(unsafe { NSPasteboardTypeString })?.to_string())
    })
}

pub fn set_clipboard_text(text: &str) {
    autoreleasepool(|_| {
        let b = NSPasteboard::generalPasteboard();
        b.clearContents();
        b.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    })
}

pub fn clear_clipboard() {
    autoreleasepool(|_| {
        NSPasteboard::generalPasteboard().clearContents();
    })
}

/// Copied files and folders.
pub fn clipboard_files() -> Option<Vec<PathBuf>> {
    autoreleasepool(|_| {
        let items = NSPasteboard::generalPasteboard().pasteboardItems()?;
        let path = |i: &objc2_app_kit::NSPasteboardItem| {
            let url = NSURL::URLWithString(&*i.stringForType(unsafe { NSPasteboardTypeFileURL })?)?;
            // Finder uses numbered references instead of paths; this resolves them.
            Some(PathBuf::from(url.filePathURL()?.path()?.to_string()))
        };
        Some(items.iter().filter_map(|i| path(&i)).collect())
    })
}

pub fn set_clipboard_files(paths: &[PathBuf]) {
    autoreleasepool(|_| {
        let urls: Vec<_> = paths.iter().map(|p| ProtocolObject::<dyn NSPasteboardWriting>::from_retained(NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())))).collect();
        let b = NSPasteboard::generalPasteboard();
        b.clearContents();
        b.writeObjects(&NSArray::from_retained_slice(&urls));
    })
}
