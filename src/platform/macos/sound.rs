//! Captures what the Mac plays, with Apple's audio tap (macOS 14.4 and later).
//!
//! The tap is attached to a private virtual device that contains nothing else: no speakers and, in
//! particular, no microphone. The mute mode used here silences the speakers only while someone
//! reads the tap, so they come back by themselves if this program ends in any way.
use crate::audio::Packetizer;
use crate::log;
use crate::net::link::Link;
use crate::net::wire::{AudioHealth, CH_INPUT, Msg};
use crate::desk::Sound;
use anyhow::{Result, bail};
use objc2::AllocAnyThread;
use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_core_audio::*;
use objc2_core_audio_types::{AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};

enum Cmd {
    Start(Arc<Link>, bool),
    Stop,
    /// Another output was chosen, or headphones were plugged in: the sample rate may differ now.
    OutputChanged,
}

pub struct MacSound {
    tx: Sender<Cmd>,
    health: Arc<Mutex<AudioHealth>>,
}

impl MacSound {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let health = Arc::new(Mutex::new(AudioHealth::Off));
        // Lives as long as the program.
        let listener = Box::into_raw(Box::new(tx.clone()));
        let mut a = address(kAudioHardwarePropertyDefaultOutputDevice);
        unsafe { AudioObjectAddPropertyListener(kAudioObjectSystemObject as AudioObjectID, NonNull::from(&mut a), Some(output_changed), listener.cast()) };
        let h = health.clone();
        // Its own thread, because the first start waits for the user to answer Apple's dialog.
        thread::Builder::new().name("sound".into()).spawn(move || run(rx, h))?;
        Ok(MacSound { tx, health })
    }
}

impl Sound for MacSound {
    fn start(&self, link: &Arc<Link>, mute_speakers: bool) {
        let _ = self.tx.send(Cmd::Start(link.clone(), mute_speakers));
    }

    fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    fn health(&self) -> AudioHealth {
        self.health.lock().unwrap().clone()
    }
}

unsafe extern "C-unwind" fn output_changed(_: AudioObjectID, _: u32, _: NonNull<AudioObjectPropertyAddress>, tx: *mut c_void) -> i32 {
    let _ = unsafe { &*(tx as *const Sender<Cmd>) }.send(Cmd::OutputChanged);
    0
}

/// Remembers the state and tells Windows, which shows it in `bridge status`.
fn report(link: &Link, health: &Mutex<AudioHealth>, audio: AudioHealth) {
    *health.lock().unwrap() = audio.clone();
    let input_ok = super::input::allowed();
    link.with(|c, _, _| c.send(CH_INPUT, &Msg::Health { input_ok, audio }));
}

fn run(rx: Receiver<Cmd>, health: Arc<Mutex<AudioHealth>>) {
    let mut wanted: Option<(Arc<Link>, bool)> = None;
    let mut _capture: Option<Capture> = None;
    for c in rx {
        match c {
            Cmd::Start(link, mute) => wanted = Some((link, mute)),
            Cmd::Stop => wanted = None,
            Cmd::OutputChanged if wanted.is_none() => continue,
            Cmd::OutputChanged => {}
        }
        _capture = None; // Ends the previous one first.
        *health.lock().unwrap() = AudioHealth::Off;
        let Some((link, mute)) = &wanted else { continue };
        *health.lock().unwrap() = AudioHealth::Silent;
        match autoreleasepool(|_| Capture::start(link.clone(), *mute, health.clone())) {
            Ok(c) => _capture = Some(c),
            Err(e) => {
                log!("sound capture: {e:#}");
                report(link, &health, AudioHealth::Failed(format!("{e:#}")));
            }
        }
    }
}

/// What the audio callback works with. Only the callback touches `out`.
struct Shared {
    out: rtrb::Producer<f32>,
    reader: Thread,
}

struct Capture {
    tap: AudioObjectID,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    shared: *mut Shared,
    running: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain }
}

fn check(what: &str, status: i32) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    // Core Audio errors are four letters.
    let b = status.to_be_bytes();
    if b.iter().all(|c| c.is_ascii_graphic()) {
        bail!("{what} failed ({})", String::from_utf8_lossy(&b));
    }
    bail!("{what} failed ({status})")
}

fn key(k: &CStr) -> objc2::rc::Retained<NSString> {
    NSString::from_str(k.to_str().unwrap_or_default())
}

impl Capture {
    fn start(link: Arc<Link>, mute: bool, health: Arc<Mutex<AudioHealth>>) -> Result<Capture> {
        let mut c = Capture { tap: 0, device: 0, proc_id: None, shared: std::ptr::null_mut(), running: Arc::new(AtomicBool::new(true)), reader: None };
        unsafe {
            // Everything the Mac plays, mixed to stereo.
            let nobody = NSArray::<NSNumber>::new();
            let d = CATapDescription::initStereoGlobalTapButExcludeProcesses(CATapDescription::alloc(), &nobody);
            d.setName(&NSString::from_str("Bridge"));
            d.setPrivate(true);
            d.setMuteBehavior(if mute { CATapMuteBehavior::MutedWhenTapped } else { CATapMuteBehavior::Unmuted });
            check("creating the audio tap", AudioHardwareCreateProcessTap(Some(&d), &mut c.tap))?;

            let mut format: AudioStreamBasicDescription = std::mem::zeroed();
            let mut size = size_of_val(&format) as u32;
            let mut a = address(kAudioTapPropertyFormat);
            check("reading the sound format", AudioObjectGetPropertyData(c.tap, NonNull::from(&mut a), 0, std::ptr::null(), NonNull::from(&mut size), NonNull::from(&mut format).cast()))?;
            let rate = format.mSampleRate as u32;

            // A private device with nothing in it, to which the tap is then added.
            let name = NSString::from_str("Bridge");
            let uid = NSUUID::UUID().UUIDString();
            let (yes, no) = (NSNumber::new_bool(true), NSNumber::new_bool(false));
            let empty = NSArray::<NSString>::new();
            let keys = [key(kAudioAggregateDeviceNameKey), key(kAudioAggregateDeviceUIDKey), key(kAudioAggregateDeviceSubDeviceListKey), key(kAudioAggregateDeviceIsPrivateKey), key(kAudioAggregateDeviceIsStackedKey)];
            let values: [&AnyObject; 5] = [&name, &uid, &empty, &yes, &no];
            let dict = NSDictionary::<NSString, AnyObject>::from_slices(&keys.each_ref().map(|k| &**k), &values);
            let dict = &*((&raw const *dict).cast::<CFDictionary>());
            check("creating the capture device", AudioHardwareCreateAggregateDevice(dict, NonNull::from(&mut c.device)))?;

            let taps = NSArray::from_retained_slice(&[d.UUID().UUIDString()]);
            let list: *const NSArray<NSString> = &*taps;
            let mut a = address(kAudioAggregateDevicePropertyTapList);
            check("attaching the audio tap", AudioObjectSetPropertyData(c.device, NonNull::from(&mut a), 0, std::ptr::null(), size_of_val(&list) as u32, NonNull::from(&list).cast()))?;

            // About 5 ms at a time instead of 10. Not every setup allows it, and either works.
            let frames = 256u32;
            let mut a = address(kAudioDevicePropertyBufferFrameSize);
            AudioObjectSetPropertyData(c.device, NonNull::from(&mut a), 0, std::ptr::null(), 4, NonNull::from(&frames).cast());

            let (out, mut input) = rtrb::RingBuffer::<f32>::new(rate as usize / 2);
            let running = c.running.clone();
            let reader = thread::Builder::new().name("sound sender".into()).spawn(move || {
                crate::platform::raise_thread_priority();
                let mut p = Packetizer::default();
                let mut buf = Vec::with_capacity(8192);
                let mut heard = false;
                while running.load(Relaxed) {
                    buf.clear();
                    while let Ok(s) = input.pop() {
                        buf.push(s);
                    }
                    if buf.is_empty() {
                        thread::park();
                        continue;
                    }
                    p.push(&buf, rate, |a| link.with(|c, now, out| c.send_audio(a, now, out)));
                    if p.heard_anything && !heard {
                        heard = true;
                        report(&link, &health, AudioHealth::Working);
                    }
                }
            })?;
            c.shared = Box::into_raw(Box::new(Shared { out, reader: reader.thread().clone() }));
            c.reader = Some(reader);
            check("connecting to the capture device", AudioDeviceCreateIOProcID(c.device, Some(on_sound), c.shared.cast(), NonNull::from(&mut c.proc_id)))?;
            check("starting the capture", AudioDeviceStart(c.device, c.proc_id))?;
            log!("capturing sound at {rate} Hz");
        }
        Ok(c)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            if self.proc_id.is_some() {
                // Returns only after a running callback has finished.
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            if self.device != 0 {
                AudioHardwareDestroyAggregateDevice(self.device);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
            self.running.store(false, Relaxed);
            if let Some(r) = self.reader.take() {
                r.thread().unpark();
                let _ = r.join();
            }
            if !self.shared.is_null() {
                drop(Box::from_raw(self.shared));
            }
        }
    }
}

/// Called by Core Audio on its real-time thread: copy, wake the reader, nothing else.
unsafe extern "C-unwind" fn on_sound(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    shared: *mut c_void,
) -> i32 {
    unsafe {
        let s = &mut *(shared as *mut Shared);
        let list = input.as_ref();
        let bufs = std::slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize);
        let Some(b) = bufs.first().filter(|b| !b.mData.is_null() && b.mNumberChannels > 0) else { return 0 };
        let ch = b.mNumberChannels as usize;
        let data = std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4);
        // Usually one buffer "LRLR"; one buffer per channel is also legal.
        let right = bufs.get(1).filter(|r| ch == 1 && !r.mData.is_null() && r.mDataByteSize == b.mDataByteSize);
        let right = right.map(|r| std::slice::from_raw_parts(r.mData as *const f32, data.len()));
        for (i, f) in data.chunks_exact(ch).enumerate() {
            if s.out.slots() < 2 {
                break;
            }
            let _ = s.out.push(f[0]);
            let _ = s.out.push(right.map_or(f[ch.min(2) - 1], |r| r[i]));
        }
        s.reader.unpark();
    }
    0
}
