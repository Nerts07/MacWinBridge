//! Terminal commands and the live view. All of them only talk to the background program.
use crate::ipc::{self, Request, Status};
use crate::net::core::PAIRING_TIME;
use crate::net::ifaces;
use crate::net::wire::{AudioHealth, Side};
use crate::{config, platform};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::Stylize;
use crossterm::{cursor, execute, queue, terminal};
use std::io::{self, IsTerminal, Write};
use std::net::Ipv4Addr;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "bridge", version, about = "Use a MacBook from a Windows laptop: mouse, keyboard, sound and clipboard over your own Wi-Fi.", after_help = "Run `bridge` alone to open the live view. You can close the terminal any time; Bridge keeps running in the tray.\nHotkey: Ctrl+Alt+B on Windows, Control+Option+B on the Mac.")]
struct Args {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

impl OnOff {
    fn on(self) -> bool {
        matches!(self, OnOff::On)
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Connect the two laptops, once. The Mac shows what to type on Windows
    Pair {
        /// The code and address that the Mac shows. Only the address, if the Mac has a new one
        code: Vec<String>,
        /// The Mac's address, for those who prefer to name it
        #[arg(long)]
        ip: Option<Ipv4Addr>,
    },
    /// Forget the other laptop
    Unpair,
    /// Where the Mac sits: left, right, top or bottom
    Side { side: Side },
    /// Move mouse and keyboard to the other laptop
    Switch,
    /// Mac sound on Windows: on, off, or a volume from 0 to 100
    Audio { value: String },
    /// Copy the files from the other laptop's clipboard into this folder
    Paste { folder: Option<std::path::PathBuf> },
    /// Stop copying files
    Cancel,
    /// Shared clipboard for text and files
    Clipboard { value: OnOff },
    /// Disconnect until `bridge resume`
    Pause,
    /// Connect again after `bridge pause`
    Resume,
    /// Start Bridge when you log in
    Autostart { value: OnOff },
    /// One look at what is going on
    Status,
    /// Check permissions, network and delay, and explain how to fix problems
    Doctor,
    /// Quit completely
    Stop,
    /// Start in the background without opening the live view
    Start,
    #[command(hide = true)]
    Daemon,
    /// Test only: pretend to be the Mac
    #[cfg(all(feature = "sim", windows))]
    #[command(hide = true)]
    SimMac,
}

/// Prints a line, without colours if it goes to a file or another program.
macro_rules! say {
    ($($t:tt)*) => { say_line(format!($($t)*)) };
}

fn say_line(mut s: String) {
    if !io::stdout().is_terminal() {
        while let Some(i) = s.find('\x1b') {
            let end = s[i..].find('m').map_or(s.len(), |e| i + e + 1);
            s.replace_range(i..end, "");
        }
    }
    println!("{s}");
}

pub fn main() -> i32 {
    let r = match Args::parse().cmd {
        Some(Cmd::Daemon) => platform::run_daemon(),
        #[cfg(all(feature = "sim", windows))]
        Some(Cmd::SimMac) => crate::sim::run(),
        // Bridge.app was opened from Finder: there is no terminal to show anything in.
        None if platform::opened_from_desktop() => platform::run_daemon(),
        cmd => command(cmd),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            if io::stderr().is_terminal() {
                eprintln!("{} {e:#}", "Problem:".red().bold());
            } else {
                eprintln!("Problem: {e:#}");
            }
            1
        }
    }
}

fn command(cmd: Option<Cmd>) -> Result<()> {
    if let Some(Cmd::Stop) = cmd {
        if !ipc::is_running() {
            say!("Bridge is not running.");
            return Ok(());
        }
        ipc::call(&Request::Stop)?;
        let t = Instant::now();
        while ipc::is_running() {
            if t.elapsed() > Duration::from_secs(5) {
                bail!("Bridge did not stop within 5 seconds");
            }
            sleep(Duration::from_millis(50));
        }
        say!("Bridge stopped.");
        return Ok(());
    }
    if let Some(Cmd::Status) = cmd
        && !ipc::is_running()
    {
        say!("Bridge is not running. Start it with `bridge`.");
        return Ok(());
    }
    ensure_running()?;
    let done = |r: Request, text: &str| -> Result<()> {
        ipc::call(&r)?;
        say!("{} {text}", "✓".green());
        Ok(())
    };
    match cmd {
        None => {
            if io::stdout().is_terminal() && io::stdin().is_terminal() {
                live()
            } else {
                say!("{}", describe(&ipc::status()?).join("\n"));
                Ok(())
            }
        }
        Some(Cmd::Start) => {
            say!("{} Bridge is running in the tray.", "✓".green());
            Ok(())
        }
        Some(Cmd::Pair { code, ip }) => pair(code, ip),
        Some(Cmd::Unpair) => done(Request::Unpair, "Forgotten. Run `bridge pair` on both laptops to connect again."),
        Some(Cmd::Side { side }) => done(Request::Side(side), &format!("The Mac is on the {}, Windows on the {}.", side.name(), side.opposite().name())),
        Some(Cmd::Switch) => done(Request::Switch, "Switched."),
        Some(Cmd::Audio { value }) => match value.to_ascii_lowercase().as_str() {
            "on" => done(Request::Audio(true), "Mac sound plays on Windows."),
            "off" => done(Request::Audio(false), "Mac sound stays on the Mac."),
            v => match v.trim_end_matches('%').parse::<u8>() {
                Ok(v @ 0..=100) => done(Request::Volume(v), &format!("Volume {v}%.")),
                _ => bail!("use `bridge audio on`, `bridge audio off`, or a volume like `bridge audio 60`"),
            },
        },
        Some(Cmd::Clipboard { value }) => done(Request::Clipboard(value.on()), if value.on() { "Copied text and files follow you when you switch." } else { "Clipboards are separate." }),
        Some(Cmd::Paste { folder }) => paste(folder),
        Some(Cmd::Cancel) => done(Request::CancelFiles, "Stopped."),
        Some(Cmd::Pause) => done(Request::Pause(true), "Paused. `bridge resume` continues."),
        Some(Cmd::Resume) => done(Request::Pause(false), "Resumed."),
        Some(Cmd::Autostart { value }) => done(Request::Autostart(value.on()), if value.on() { "Bridge starts when you log in." } else { "Bridge no longer starts by itself." }),
        Some(Cmd::Status) => {
            say!("{}", describe(&ipc::status()?).join("\n"));
            Ok(())
        }
        Some(Cmd::Doctor) => doctor(),
        _ => unreachable!("handled above"),
    }
}

fn ensure_running() -> Result<()> {
    if ipc::is_running() {
        return Ok(());
    }
    platform::spawn_daemon()?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(8) {
        sleep(Duration::from_millis(50));
        if ipc::is_running() {
            return Ok(());
        }
    }
    let log = config::home().join("bridge.log");
    let last = std::fs::read_to_string(&log).ok().and_then(|s| s.lines().last().map(str::to_string)).unwrap_or_default();
    bail!("Bridge did not start.\n{last}\nFull log: {}", log.display())
}

/// The code may come in pieces, with the address anywhere among them.
fn code_and_address(words: &[String]) -> (String, Option<Ipv4Addr>) {
    let words = words.iter().flat_map(|w| w.split_whitespace());
    let (ips, code): (Vec<&str>, Vec<&str>) = words.filter(|w| !["bridge", "pair"].contains(w)).partition(|w| w.parse::<Ipv4Addr>().is_ok());
    (code.concat(), ips.first().and_then(|i| i.parse().ok()))
}

fn pair(words: Vec<String>, ip: Option<Ipv4Addr>) -> Result<()> {
    let s = ipc::status()?;
    let is_mac = s.is_mac;
    let (mut code, mut addr) = code_and_address(&words);
    addr = ip.or(addr);
    if !is_mac && code.is_empty() && addr.is_none() {
        say!("Run {} on the Mac. It shows a code and an address.", "bridge pair".bold());
        print!("Type both here: ");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        (code, addr) = code_and_address(&[line]);
    }
    let only_address = code.is_empty() && addr.is_some();
    let shown = ipc::call(&Request::Pair { code: (!code.is_empty()).then_some(code), ip: addr })?.text;
    if is_mac {
        let at = s.address.map(|a| format!(" {a}")).unwrap_or_default();
        say!("\nOn the Windows laptop, run:\n\n    {}\n", format!("bridge pair {shown}{at}").bold());
        say!("The code works once, for five minutes. If macOS asks about devices on your local network, choose Allow.");
        if s.address.is_none() {
            say!("{} This Mac is not connected to a network.", "!".yellow());
        }
    } else {
        say!("Looking for the Mac{}...", addr.map(|a| format!(" at {a}")).unwrap_or_default());
    }

    let started = Instant::now();
    let mut explained = false;
    loop {
        sleep(Duration::from_millis(200));
        let s = ipc::status()?;
        if s.connected && !s.pairing {
            say!("{} Connected to {}.", "✓".green(), s.paired_with.unwrap_or_default().bold());
            if is_mac {
                say!("macOS will ask for permissions now. `bridge doctor` tells you if one is missing.");
            } else {
                say!("Push the mouse over the {} edge of the screen to go to the Mac, and back.", s.side.unwrap_or(Side::Right).name());
            }
            return Ok(());
        }
        let waited = started.elapsed();
        if !is_mac && !explained && waited > Duration::from_secs(6) {
            explained = true;
            say!("{} {}\n  Still trying. Ctrl+C stops waiting.", "!".yellow(), why_not_found(addr));
        }
        let given_up = !s.pairing && waited > Duration::from_secs(if only_address { 30 } else { 8 });
        if given_up || waited > PAIRING_TIME + Duration::from_secs(10) {
            bail!(if is_mac {
                "Nobody used the code in time. Run `bridge pair` again for a new one."
            } else {
                "The Mac did not answer. Run `bridge pair` on the Mac again and type everything it shows here."
            });
        }
    }
}

/// The most likely reason, judged from what this laptop can see.
fn why_not_found(addr: Option<Ipv4Addr>) -> String {
    let nets = ifaces::home_networks();
    let Some(a) = addr else {
        return "Not found by itself. Add the Mac's address: `bridge pair <code> <address>`.\n  The Mac shows it after its code, or as \"This laptop\" in `bridge status`.".into();
    };
    let near = nets.iter().any(|n| n.contains(a));
    let mine = nets.iter().map(|n| n.ip.to_string()).collect::<Vec<_>>().join(", ");
    match (platform::answers_ping(a), near) {
        (true, _) => format!("{a} is there, but Bridge on it does not answer. On the Mac:\n  - Is this the newest code? Each `bridge pair` replaces the one before.\n  - System Settings > Privacy & Security > Local Network: is Bridge on?\n  - System Settings > Network > Firewall: is Bridge allowed?"),
        (false, true) => format!("Nothing answers at {a}. Is the address right and the Mac awake?\n  Some Wi-Fi networks, guest networks above all, keep devices apart."),
        (false, false) => format!("The Mac ({a}) is on another network than this laptop ({mine}), and nothing answers there.\n  Connect both to the same one, or let the Mac join this laptop's own hotspot:\n  Settings > Network & internet > Mobile hotspot. Then run `bridge pair` on both again."),
    }
}

fn paste(folder: Option<std::path::PathBuf>) -> Result<()> {
    // The background program has its own idea of the current folder.
    let folder = std::path::absolute(folder.unwrap_or(".".into()))?;
    let what = ipc::call(&Request::Paste(folder.clone()))?.text;
    say!("Copying {what} to {}", folder.display());
    let tty = io::stdout().is_terminal();
    if tty {
        say!("{}", "You can close the terminal; it goes on. `bridge cancel` stops it.".dim());
    }
    loop {
        sleep(Duration::from_millis(150));
        let Some(f) = ipc::status()?.files else { return Ok(()) };
        if tty {
            let line: String = f.describe().chars().take(terminal::size().map_or(80, |s| s.0) as usize - 3).collect();
            execute!(io::stdout(), cursor::MoveToColumn(0), terminal::Clear(terminal::ClearType::CurrentLine))?;
            if !f.finished {
                print!("  {line}");
                io::stdout().flush()?;
            }
        }
        if let Some(e) = f.error {
            bail!(e);
        }
        if f.finished {
            let files = if f.files == 1 { "1 file".to_string() } else { format!("{} files", f.files) };
            say!("{} Copied {files}, {}.", "✓".green(), crate::files::size(f.bytes));
            return Ok(());
        }
    }
}

struct Delay {
    typical: f64,
    slow: f64,
    worst: f64,
}

fn delay(s: &Status) -> Option<Delay> {
    let mut v = s.rtts_us.clone();
    if v.is_empty() {
        return None;
    }
    v.sort();
    let at = |q: usize| v[(v.len() - 1) * q / 100] as f64 / 1000.0;
    Some(Delay { typical: at(50), slow: at(95), worst: at(100) })
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn describe(s: &Status) -> Vec<String> {
    let mut l = vec![];
    let mut row = |k: &str, v: String| l.push(format!("  {}{v}", format!("{k:<12}").dim()));
    let other = s.paired_with.clone();
    let link = if s.paused {
        "paused, run `bridge resume`".yellow().to_string()
    } else if s.pairing {
        "waiting for the other laptop to pair".yellow().to_string()
    } else if s.connected {
        format!("{} {} ({})", "connected to".green(), other.unwrap_or_default().bold(), s.peer_addr.clone().unwrap_or_default())
    } else if let (true, Some(o)) = (s.other_asleep, &other) {
        format!("{} until {o} wakes up", "asleep".blue())
    } else if let Some(o) = other {
        format!("{} {o}", "looking for".yellow())
    } else {
        "not paired, run `bridge pair`".yellow().to_string()
    };
    row("Link", link);
    if let Some(d) = delay(s).filter(|_| s.connected) {
        row("Round trip", format!("{:.1} ms typical, {:.0} ms worst", d.typical, d.worst));
    }
    let (here, there) = if s.is_mac { ("this Mac", "Windows") } else { ("this laptop", "the Mac") };
    row("Controlling", if s.away { there.blue().to_string() } else { here.to_string() });
    if s.connected && s.other_closed {
        row("", format!("{there} is locked, the mouse stays here"));
    }
    if s.visited {
        row("", format!("{} {there}", "controlled from".blue()));
    }
    if let Some(side) = s.side {
        let (what, side, keys) = if s.is_mac { ("Windows is", side.opposite(), "Control+Option+B") } else { ("Mac is", side, "Ctrl+Alt+B") };
        row(what, format!("on the {}  (or press {keys})", side.name()));
    }
    let sound = if s.is_mac {
        match (&s.mac_audio, s.audio) {
            (AudioHealth::Failed(e), _) => format!("not working: {e}").red().to_string(),
            (AudioHealth::Working, true) => "playing on Windows".to_string(),
            (AudioHealth::Silent, true) => "ready, nothing heard yet".to_string(),
            _ => "stays on this Mac".to_string(),
        }
    } else {
        let mut t = format!("{}, volume {}%", on_off(s.audio), s.volume);
        if let Some(d) = s.audio_delay_ms {
            t += &format!(", playing with {d} ms buffer");
        }
        if s.audio_gaps + s.audio_lost > 0 {
            t += &format!(", {} short gaps", s.audio_gaps + s.audio_lost);
        }
        t
    };
    row("Mac sound", sound);
    row("Clipboard", on_off(s.clipboard).into());
    if let Some(f) = &s.files {
        row("Files", if f.error.is_some() { f.describe().red().to_string() } else { f.describe() });
    }
    row("Autostart", on_off(s.autostart).into());
    row("This laptop", if s.networks.is_empty() { "no network".red().to_string() } else { s.networks.join(", ") });
    row("CPU", format!("{:.1}% on average since start", s.cpu_ms as f64 * 100.0 / s.uptime_ms.max(1) as f64));
    for n in problems(s) {
        l.push(format!("  {} {n}", "!".yellow().bold()));
    }
    l
}

const ACCESSIBILITY: &str = "System Settings > Privacy & Security > Accessibility, switch on Bridge. Already on? Remove it with the minus button and add it again.";

fn problems(s: &Status) -> Vec<String> {
    let mut p = s.notes.clone();
    if s.is_mac && !s.input_ok {
        p.push(format!("macOS does not let Bridge use mouse and keyboard yet: {ACCESSIBILITY}"));
    }
    if !s.is_mac && s.other_input_ok == Some(false) {
        p.push(format!("The Mac cannot be controlled yet. On the Mac: {ACCESSIBILITY}"));
    }
    if let AudioHealth::Failed(e) = &s.mac_audio
        && !s.is_mac
    {
        p.push(format!("Mac sound is not working: {e}"));
    }
    p
}

/// Puts the terminal back in order, even after an error.
struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn live() -> Result<()> {
    terminal::enable_raw_mode()?;
    let _restore = Screen;
    let mut out = io::stdout();
    execute!(out, terminal::EnterAlternateScreen, cursor::Hide)?;
    let mut message = String::new();
    let mut last: Option<(u64, u64)> = None;
    loop {
        let s = ipc::status()?;
        let mut lines = vec![String::new(), format!("  {}  {}", "Bridge".bold(), s.version.clone().dim()), String::new()];
        let mut body = describe(&s);
        if let Some((cpu, up)) = last
            && let Some(row) = body.iter_mut().find(|l| l.contains("on average since start"))
        {
            let now = s.cpu_ms.saturating_sub(cpu) as f64 * 100.0 / s.uptime_ms.saturating_sub(up).max(1) as f64;
            *row = format!("  {}{now:.1}%", format!("{:<12}", "CPU").dim());
        }
        last = Some((s.cpu_ms, s.uptime_ms));
        lines.append(&mut body);
        lines.push(String::new());
        if s.files.as_ref().is_some_and(|f| !f.finished) {
            lines.push(format!("  {}", "c stop copying files".dim()));
        }
        lines.push(format!("  {}", "s switch   a sound   p pause   x quit Bridge completely   q close this view".dim()));
        lines.push(format!("  {}", "Closing this view or the terminal leaves Bridge running in the tray.".dim()));
        if !message.is_empty() {
            lines.push(format!("\r\n  {}", message.clone().yellow()));
        }
        queue!(out, cursor::MoveTo(0, 0))?;
        for l in &lines {
            queue!(out, terminal::Clear(terminal::ClearType::CurrentLine))?;
            write!(out, "{l}\r\n")?;
        }
        queue!(out, terminal::Clear(terminal::ClearType::FromCursorDown))?;
        out.flush()?;

        if !event::poll(Duration::from_secs(1))? {
            continue;
        }
        let Event::Key(k) = event::read()? else { continue };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
        let request = match k.code {
            _ if ctrl_c => return Ok(()),
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('s') => Request::Switch,
            KeyCode::Char('a') if !s.is_mac => Request::Audio(!s.audio),
            KeyCode::Char('c') if s.files.as_ref().is_some_and(|f| !f.finished) => Request::CancelFiles,
            KeyCode::Char('p') => Request::Pause(!s.paused),
            KeyCode::Char('x') => {
                drop(_restore);
                return command(Some(Cmd::Stop));
            }
            _ => continue,
        };
        message = ipc::call(&request).err().map(|e| format!("{e:#}")).unwrap_or_default();
    }
}

fn doctor() -> Result<()> {
    let good = |t: String| say!("{} {t}", "✓".green());
    let bad = |t: &str, fix: &str| say!("{} {t}\n    {fix}", "✗".red());
    let hint = |t: &str| say!("{} {t}", "!".yellow());
    let mut s = ipc::status()?;
    good(format!("Bridge {} is running", s.version));
    if s.networks.is_empty() {
        bad("No home network found", "Connect to Wi-Fi or plug in the cable. VPN adapters are ignored on purpose.");
    } else {
        good(format!("Network: {}", s.networks.join(", ")));
    }
    if s.is_mac {
        if s.input_ok {
            good("Mouse and keyboard control is allowed".into());
        } else {
            bad("Mouse and keyboard control is not allowed, in either direction", &format!("{ACCESSIBILITY}\n    Bridge notices by itself. If not, run `bridge stop` and `bridge`."));
        }
        match &s.mac_audio {
            AudioHealth::Working => good("Sound capture works".into()),
            AudioHealth::Failed(e) => bad(&format!("Sound capture failed: {e}"), "System Settings > Privacy & Security > Screen & System Audio Recording: allow Bridge\n    under \"System Audio Recording Only\"."),
            AudioHealth::Silent => hint("Sound capture is on but has heard nothing yet. Play something and run this again.\n    Still nothing? System Settings > Privacy & Security > Screen & System Audio Recording:\n    allow Bridge under \"System Audio Recording Only\"."),
            AudioHealth::Off => hint("Sound capture is off (it starts when Windows is connected and wants sound)"),
        }
    }
    if s.paused {
        bad("Paused", "Run `bridge resume`.");
        return Ok(());
    }
    if s.paired_with.is_none() {
        bad("Not paired", "Run `bridge pair` on the Mac, then type its code on Windows.");
        return Ok(());
    }
    if s.other_asleep {
        hint(&format!("{} is asleep. Bridge connects by itself when it wakes.", s.paired_with.as_deref().unwrap_or("The other laptop")));
        return Ok(());
    }
    if !s.connected {
        bad(
            &format!("{} does not answer", s.paired_with.as_deref().unwrap_or("The other laptop")),
            "Is it awake, on the same router, and running Bridge? Guest Wi-Fi networks often block this.\n    On the Mac, check System Settings > Privacy & Security > Local Network, and Network > Firewall.",
        );
        return Ok(());
    }
    good(format!("Connected to {} ({})", s.paired_with.clone().unwrap_or_default(), s.peer_addr.clone().unwrap_or_default()));
    if s.is_mac {
        say!("  Run `bridge doctor` on Windows to measure the delay.");
        return Ok(());
    }

    print!("  Measuring the network for 5 seconds...");
    io::stdout().flush()?;
    ipc::call(&Request::Measure)?;
    sleep(Duration::from_millis(5000));
    s = ipc::status()?;
    say!("");
    if let Some(d) = delay(&s) {
        let text = format!("Round trip {:.1} ms typical, {:.0} ms for the slowest 5%, {:.0} ms worst ({} samples)", d.typical, d.slow, d.worst, s.rtts_us.len());
        let late = s.rtts_us.iter().filter(|r| **r > 30_000).count() * 100 / s.rtts_us.len();
        if d.typical > 15.0 {
            bad(&text, "The Wi-Fi is slow. Move closer to the router, or use the 5 GHz or 6 GHz network.");
        } else if late >= 2 {
            bad(&text, &format!("{late}% of packets are late. On a Mac this is usually AirDrop leaving the Wi-Fi channel.\n    Turn it off there: System Settings > General > AirDrop & Handoff > AirDrop: No One, and Handoff off."));
        } else {
            good(text);
        }
    }
    if s.on_wifi {
        hint("This laptop is on Wi-Fi. A network cable to the router removes half of the radio traffic.");
    }
    for p in problems(&s) {
        bad(&p, "Run `bridge doctor` on the Mac for details.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_takes_whatever_was_copied() {
        let ip = Some(Ipv4Addr::new(192, 168, 2, 34));
        let split = |w: &[&str]| code_and_address(&w.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(split(&["ABCD-EFGH-JKMN-PQRS", "192.168.2.34"]), ("ABCD-EFGH-JKMN-PQRS".into(), ip));
        assert_eq!(split(&["192.168.2.34", "ABCD", "EFGH", "JKMN", "PQRS"]), ("ABCDEFGHJKMNPQRS".into(), ip));
        assert_eq!(split(&["  bridge pair ABCD-EFGH-JKMN-PQRS 192.168.2.34\n"]), ("ABCD-EFGH-JKMN-PQRS".into(), ip));
        assert_eq!(split(&["ABCD-EFGH-JKMN-PQRS"]), ("ABCD-EFGH-JKMN-PQRS".into(), None));
        assert_eq!(split(&["192.168.2.34"]), (String::new(), ip));
    }
}
