//! Lets the real Explorer copy engine paste from us, without going through the user's clipboard.
//! Shows Explorer's own progress window, so it only runs when asked for:
//! `cargo test --features sim explorer -- --ignored --nocapture`
use super::remote_files::data_object;
use crate::files::Files;
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HGLOBAL, POINTL};
use windows::Win32::System::Com::Marshal::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropTarget, OleInitialize};
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::UI::Shell::{BHID_SFUIObject, IDataObjectAsyncCapability, IShellItem, SHCreateItemFromParsingName};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
use windows::core::{HSTRING, Interface};

pub fn paste_with_explorer(files: Files, offer: u64, folder: &Path) -> Duration {
    unsafe { OleInitialize(None) }.unwrap();
    paste_object(data_object(files, offer), folder)
}

/// Offers files from this process to another one, the way the clipboard does. Never returns.
pub fn hand_over(files: Files, offer: u64, ticket: &Path) -> ! {
    unsafe {
        OleInitialize(None).unwrap();
        let o = data_object(files, offer);
        let s = CreateStreamOnHGlobal(HGLOBAL::default(), true).unwrap();
        CoMarshalInterface(&s, &IDataObject::IID, &o, MSHCTX_LOCAL.0 as u32, None, MSHLFLAGS_NORMAL.0 as u32).unwrap();
        let mut size = 0;
        s.Seek(0, STREAM_SEEK_CUR, Some(&mut size)).unwrap();
        s.Seek(0, STREAM_SEEK_SET, None).unwrap();
        let mut b = vec![0u8; size as usize];
        s.Read(b.as_mut_ptr().cast(), b.len() as u32, None).ok().unwrap();
        std::fs::write(ticket.with_extension("tmp"), b).unwrap();
        std::fs::rename(ticket.with_extension("tmp"), ticket).unwrap();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        std::process::exit(0)
    }
}

/// The receiving side of `hand_over`.
pub fn paste_ticket(ticket: &Path, folder: &Path) -> Duration {
    let o: IDataObject = unsafe {
        OleInitialize(None).unwrap();
        let s = CreateStreamOnHGlobal(HGLOBAL::default(), true).unwrap();
        let b = std::fs::read(ticket).unwrap();
        s.Write(b.as_ptr().cast(), b.len() as u32, None).ok().unwrap();
        s.Seek(0, STREAM_SEEK_SET, None).unwrap();
        CoUnmarshalInterface(&s).unwrap()
    };
    paste_object(o, folder)
}

fn paste_object(o: IDataObject, folder: &Path) -> Duration {
    unsafe {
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
