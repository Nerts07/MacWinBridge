//! Plays the Mac's sound on the default output. The device is only open while there is sound.
use crate::audio::jitter::{Jitter, Stats};
use crate::desk::Sound;
use crate::ipc::Status;
use crate::log;
use crate::net::wire::Audio;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::core::{Result, w};

/// The receiving half of the Mac's sound.
pub struct Speakers(Arc<Player>);

impl Speakers {
    pub fn start(max_delay_ms: u32, volume: u8) -> std::io::Result<Speakers> {
        Ok(Speakers(Player::start(max_delay_ms, volume)?))
    }
}

impl Sound for Speakers {
    fn packet(&self, a: &Audio) -> Vec<u32> {
        self.0.push(a)
    }

    fn set_volume(&self, percent: u8) {
        self.0.set_volume(percent);
    }

    fn status(&self, s: &mut Status) {
        let (delay, st) = self.0.stats();
        s.audio_delay_ms = delay;
        (s.audio_lost, s.audio_resent, s.audio_gaps) = (st.lost, st.resent, st.underruns);
    }
}

struct State {
    jitter: Jitter,
    volume: f32,
    fresh: bool,
    playing: bool,
}

struct Player {
    st: Mutex<State>,
    wake: Condvar,
    epoch: Instant,
}

impl Player {
    fn start(max_delay_ms: u32, volume: u8) -> std::io::Result<Arc<Player>> {
        let p = Arc::new(Player {
            st: Mutex::new(State { jitter: Jitter::new(max_delay_ms), volume: volume as f32 / 100.0, fresh: false, playing: false }),
            wake: Condvar::new(),
            epoch: Instant::now(),
        });
        let me = p.clone();
        thread::Builder::new().name("sound".into()).spawn(move || me.run())?;
        Ok(p)
    }

    /// Returns packets that should be asked for again.
    fn push(&self, a: &Audio) -> Vec<u32> {
        let mut st = self.st.lock().unwrap();
        let ask = st.jitter.push(a, self.epoch.elapsed().as_micros() as u64);
        st.fresh = true;
        if !st.playing {
            self.wake.notify_one();
        }
        ask
    }

    fn set_volume(&self, percent: u8) {
        self.st.lock().unwrap().volume = percent as f32 / 100.0;
    }

    /// Buffered milliseconds if playing, and totals.
    fn stats(&self) -> (Option<u32>, Stats) {
        let st = self.st.lock().unwrap();
        (st.playing.then(|| st.jitter.delay_ms()), st.jitter.stats)
    }

    fn run(&self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0);
        }
        let mut complained = false;
        loop {
            {
                let mut st = self.st.lock().unwrap();
                st.playing = false;
                while !st.fresh {
                    st = self.wake.wait(st).unwrap();
                }
                st.playing = true;
            }
            match unsafe { self.play() } {
                Ok(()) => complained = false,
                Err(e) => {
                    // Usually headphones were unplugged; the next attempt finds the new default.
                    if !std::mem::replace(&mut complained, true) {
                        log!("sound output: {}", e.message());
                    }
                    thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }

    /// Plays until two seconds pass without sound, or the default output changes.
    unsafe fn play(&self) -> Result<()> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let id = device_id(&device)?;
            let client: IAudioClient3 = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            let (rate, channels) = ((*format).nSamplesPerSec, (*format).nChannels as usize);

            // The smallest period the driver offers, for the least delay.
            let (mut usual, mut unit, mut min, mut max) = (0, 0, 0, 0);
            let started = client
                .GetSharedModeEnginePeriod(format, &mut usual, &mut unit, &mut min, &mut max)
                .and_then(|_| client.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, min, format, None));
            let client = if started.is_ok() {
                client
            } else {
                let plain: IAudioClient3 = device.Activate(CLSCTX_ALL, None)?;
                plain.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 200_000, 0, format, None)?;
                plain
            };
            CoTaskMemFree(Some(format as *const _));

            let event = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(event.0)?;
            let size = client.GetBufferSize()?;
            let out: IAudioRenderClient = client.GetService()?;
            let mut stereo = vec![0f32; size as usize * 2];
            client.Start()?;
            let (mut last_sound, mut last_check) = (Instant::now(), Instant::now());
            loop {
                if WaitForSingleObject(event.0, 2000) != WAIT_OBJECT_0 {
                    break;
                }
                let n = size - client.GetCurrentPadding()?;
                if n > 0 {
                    let part = &mut stereo[..n as usize * 2];
                    let (sound, volume) = {
                        let mut st = self.st.lock().unwrap();
                        st.fresh = false;
                        (st.jitter.pull(part, rate), st.volume)
                    };
                    // In shared mode Windows always mixes 32-bit float.
                    let data = std::slice::from_raw_parts_mut(out.GetBuffer(n)? as *mut f32, n as usize * channels);
                    if channels == 1 {
                        for (d, s) in data.iter_mut().zip(part.chunks_exact(2)) {
                            *d = (s[0] + s[1]) * 0.5 * volume;
                        }
                    } else {
                        data.fill(0.0);
                        for (d, s) in data.chunks_exact_mut(channels).zip(part.chunks_exact(2)) {
                            (d[0], d[1]) = (s[0] * volume, s[1] * volume);
                        }
                    }
                    out.ReleaseBuffer(n, 0)?;
                    if sound {
                        last_sound = Instant::now();
                    }
                }
                if last_sound.elapsed() > Duration::from_secs(2) {
                    break;
                }
                if last_check.elapsed() > Duration::from_secs(1) {
                    last_check = Instant::now();
                    if device_id(&devices.GetDefaultAudioEndpoint(eRender, eConsole)?)? != id {
                        break;
                    }
                }
            }
            client.Stop()
        }
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe { _ = CloseHandle(self.0) };
    }
}

unsafe fn device_id(d: &IMMDevice) -> Result<Vec<u16>> {
    unsafe {
        let p = d.GetId()?;
        let v = p.as_wide().to_vec();
        CoTaskMemFree(Some(p.0.cast()));
        Ok(v)
    }
}
