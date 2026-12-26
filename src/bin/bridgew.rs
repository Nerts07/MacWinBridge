//! Starts `bridge daemon` without a console window. Used at login on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    if let Ok(me) = std::env::current_exe() {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 8;
        let _ = std::process::Command::new(me.with_file_name("bridge.exe")).arg("daemon").creation_flags(DETACHED_PROCESS).spawn();
    }
}
