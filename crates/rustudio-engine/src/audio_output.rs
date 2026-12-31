//! Keeps sound on a working output device: opens the default one, tries
//! again while there is none, and moves when it is unplugged or another
//! becomes the default. Runs on a thread of its own, so the game never waits
//! for a device.
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(test, target_os = "android"))]
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
#[cfg(any(test, target_os = "android"))]
use std::sync::Mutex;
use std::sync::Arc;
use std::time::Duration;

use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::cpal::{self, ErrorKind};
use rodio::mixer::Mixer;
use rodio::{DeviceSinkBuilder, MixerDeviceSink};

use crate::audio::DeviceNews;
use rustudio_core::mech::{AUDIO_DEVICE_CHECK_SECS, AUDIO_DEVICE_RETRY_MAX_SECS, AUDIO_DEVICE_RETRY_SECS};

/// The output devices as [`keep_open`] sees them.
pub trait Devices {
    type Stream;
    /// Opens the default device. The stream sets `lost` when it has died.
    fn open(&mut self, lost: Arc<AtomicBool>) -> Result<Self::Stream, String>;
    /// Which device is the default now, if the system says.
    fn default_id(&mut self) -> Option<String>;
}

/// How often the default device is looked at and a failed open is repeated.
#[derive(Clone, Copy)]
pub struct Pace {
    pub check: Duration,
    pub retry: Duration,
    pub retry_max: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            check: Duration::from_secs_f64(AUDIO_DEVICE_CHECK_SECS),
            retry: Duration::from_secs_f64(AUDIO_DEVICE_RETRY_SECS),
            retry_max: Duration::from_secs_f64(AUDIO_DEVICE_RETRY_MAX_SECS),
        }
    }
}

/// Holds a device open until `stop`'s sender is gone. `change` hears of each
/// stream that opens, and why there is none: once when the first open fails,
/// and whenever the open one goes. Its stream is dropped after that.
pub fn keep_open<D: Devices>(
    mut devices: D,
    stop: &Receiver<()>,
    pace: Pace,
    mut change: impl FnMut(Result<&D::Stream, String>),
) {
    let stopped = |wait: Duration| !matches!(stop.recv_timeout(wait), Err(RecvTimeoutError::Timeout));
    let mut told = false;
    let mut retry = pace.retry;
    loop {
        let lost = Arc::new(AtomicBool::new(false));
        let id = devices.default_id();
        match devices.open(lost.clone()) {
            Ok(stream) => {
                (told, retry) = (true, pace.retry);
                change(Ok(&stream));
                // Android's legacy AAudio stream can abort the process when
                // it closes during a callback: it stays open for good there.
                if cfg!(target_os = "android") {
                    let _ = stop.recv();
                    return;
                }
                let why = loop {
                    if stopped(pace.check) {
                        return;
                    }
                    if lost.load(Ordering::Acquire) {
                        break "the audio output device is gone";
                    }
                    if id.is_some() && devices.default_id().is_some_and(|now| Some(&now) != id.as_ref()) {
                        break "the default audio output device changed";
                    }
                };
                change(Err(why.into()));
            }
            Err(e) => {
                if !std::mem::replace(&mut told, true) {
                    change(Err(format!("no audio output device: {e}")));
                }
                if stopped(retry) {
                    return;
                }
                retry = (retry * 2).min(pace.retry_max);
            }
        }
    }
}

/// The machine's own devices.
pub struct SystemDevices;

fn is_fatal(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::DeviceNotAvailable | ErrorKind::HostUnavailable | ErrorKind::StreamInvalidated | ErrorKind::DeviceBusy
    )
}

impl Devices for SystemDevices {
    type Stream = MixerDeviceSink;

    fn open(&mut self, lost: Arc<AtomicBool>) -> Result<MixerDeviceSink, String> {
        let on_error = move |e: cpal::Error| {
            if is_fatal(e.kind()) {
                lost.store(true, Ordering::Release);
            } else if e.kind() != ErrorKind::Xrun {
                eprintln!("audio stream error: {e}");
            }
        };
        let open = |b: DeviceSinkBuilder| b.with_error_callback(on_error.clone());
        // The default device (with fallback stream configs), else any other
        // non-null device in a format it takes (as rodio's open_default_sink).
        let opened = DeviceSinkBuilder::from_default_device()
            .and_then(|b| open(b).open_sink_or_fallback())
            .or_else(|first| {
                let others = cpal::default_host().output_devices().map_err(|_| ());
                others
                    .into_iter()
                    .flatten()
                    .filter(|d| d.description().map_or(true, |d| d.driver() != Some("null")))
                    .find_map(|d| open(DeviceSinkBuilder::from_device(d).ok()?).open_sink_or_fallback().ok())
                    .ok_or(first)
            });
        let mut sink = opened.map_err(|e| e.to_string())?;
        sink.log_on_drop(false);
        Ok(sink)
    }

    fn default_id(&mut self) -> Option<String> {
        cpal::default_host().default_output_device()?.id().ok().map(|id| id.to_string())
    }
}

/// Opens the device for an [`crate::audio::Audio`] on a thread, which tells
/// `news` of it and of what becomes of it until `held`'s sender is gone.
/// `Some`: a mixer that is there already.
pub fn spawn_mixer(news: Sender<DeviceNews>, held: Receiver<()>) -> Result<Option<Mixer>, String> {
    // Android's legacy AAudio backend (`AudioStreamLegacy`) can abort with
    // `__cxa_pure_virtual` in `AudioTrackThread` when `AAudioStream_close`
    // races an active callback on Play/Stop or place teardown. One
    // process-wide sink stays open there; dropping an `Audio` still drops
    // all its `Player`s and buses.
    #[cfg(target_os = "android")]
    {
        let _ = held;
        static ANDROID: Mutex<(Option<Mixer>, bool, Vec<Sender<DeviceNews>>)> =
            Mutex::new((None, false, Vec::new()));
        let mut g = ANDROID.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mixer) = g.0.clone() {
            return Ok(Some(mixer));
        }
        g.2.push(news);
        if g.1 {
            return Ok(None);
        }
        g.1 = true;
        drop(g);
        let run = move || {
            let (_forever, never) = mpsc::channel::<()>();
            keep_open(SystemDevices, &never, Pace::default(), |s| {
                let mixer = s.map(|sink| sink.mixer().clone());
                let mut g = ANDROID.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(m) = &mixer {
                    g.0 = Some(m.clone());
                }
                g.2.retain(|tx| tx.send(mixer.clone()).is_ok());
            });
        };
        let thread = std::thread::Builder::new().name("rustudio-audio".into()).spawn(run);
        if let Err(e) = thread {
            ANDROID.lock().unwrap_or_else(|e| e.into_inner()).1 = false;
            return Err(format!("cannot start audio thread: {e}"));
        }
        return Ok(None);
    }
    #[cfg(not(target_os = "android"))]
    {
        let run = move || {
            keep_open(SystemDevices, &held, Pace::default(), |s| {
                let _ = news.send(s.map(|sink| sink.mixer().clone()));
            });
        };
        let thread = std::thread::Builder::new().name("rustudio-audio".into()).spawn(run);
        thread.map(|_| None).map_err(|e| format!("cannot start audio thread: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Devices that follow a script: which is the default, and whether it
    /// opens.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<(Option<String>, Option<Arc<AtomicBool>>)>>);

    impl Devices for Fake {
        type Stream = String;
        fn open(&mut self, lost: Arc<AtomicBool>) -> Result<String, String> {
            let mut s = self.0.lock().unwrap();
            s.1 = Some(lost);
            s.0.clone().ok_or_else(|| "none".into())
        }
        fn default_id(&mut self) -> Option<String> {
            self.0.lock().unwrap().0.clone()
        }
    }

    #[test]
    fn output_comes_back_after_a_failure_an_unplug_and_a_new_default() {
        let fake = Fake::default();
        let (stop, stopped) = mpsc::channel::<()>();
        let (tell, told) = mpsc::channel();
        let ms = Duration::from_millis;
        let pace = Pace { check: ms(2), retry: ms(2), retry_max: ms(4) };
        let devices = fake.clone();
        let thread = std::thread::spawn(move || {
            keep_open(devices, &stopped, pace, |s| tell.send(s.cloned().map_err(|_| ())).unwrap());
        });
        let next = || told.recv_timeout(Duration::from_secs(5)).unwrap();
        // None at first, told once, then one is plugged in.
        assert_eq!(next(), Err(()));
        fake.0.lock().unwrap().0 = Some("speakers".into());
        assert_eq!(next(), Ok("speakers".into()));
        // Its stream dies.
        fake.0.lock().unwrap().1.as_ref().unwrap().store(true, Ordering::Release);
        assert_eq!(next(), Err(()));
        assert_eq!(next(), Ok("speakers".into()));
        // The user picks another.
        fake.0.lock().unwrap().0 = Some("headphones".into());
        assert_eq!(next(), Err(()));
        assert_eq!(next(), Ok("headphones".into()));
        drop(stop);
        thread.join().unwrap();
        assert!(told.try_recv().is_err());
    }
}
