//! Lets the real Explorer copy engine paste from us, without going through the user's clipboard.
//! Shows Explorer's own progress window, so it only runs when asked for:
//! `cargo test --features sim explorer -- --ignored --nocapture`
use super::remote_files::data_object;
use crate::files::Files;
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropTarget, OleInitialize};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Shell::{BHID_SFUIObject, IDataObjectAsyncCapability, IShellItem, SHCreateItemFromParsingName};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
use windows::core::{HSTRING, Interface};

pub fn paste_with_explorer(files: Files, offer: u64, folder: &Path) -> Duration {
    unsafe {
        OleInitialize(None).unwrap();
        let o = data_object(files, offer);
        let background: IDataObjectAsyncCapability = o.cast().unwrap();
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None).unwrap();
        let target: IDropTarget = item.BindToHandler(None, &BHID_SFUIObject).unwrap();
        let t = Instant::now();
        let mut effect = DROPEFFECT_COPY;
        target.DragEnter(&o, MK_LBUTTON, POINTL::default(), &mut effect).unwrap();
        assert_eq!(effect, DROPEFFECT_COPY, "Explorer refuses our files");
        target.Drop(&o, MK_LBUTTON, POINTL::default(), &mut effect).unwrap();
        // It goes on in the background; we only keep answering its questions.
        let mut idle = Instant::now();
        while idle.elapsed() < Duration::from_millis(300) {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            if background.InOperation().unwrap().as_bool() {
                idle = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        t.elapsed() - Duration::from_millis(300)
    }
}
