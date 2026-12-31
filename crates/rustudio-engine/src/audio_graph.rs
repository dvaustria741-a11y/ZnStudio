//! The output device of the Audio* graph (AudioDeviceOutput): queues the
//! sessions fill once a frame and the device drains on its own clock.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use rodio::{ChannelCount, SampleRate, Source};
use rustudio_core::mech;
use rustudio_core::time::{Duration, Instant};

use crate::audio::{graph_fill, graph_peak, out_gain, GRAPH_LATENCY_MAX};
use crate::audio_dsp::{self as dsp, LimiterState};
use crate::audio_output;

/// AudioDeviceOutput's device: the Audio* graph's interleaved 48 kHz blocks
/// ([`graph_channels`] wide: stereo, or the surround layout the device has),
/// played on the default device (opened on first use, and again when it goes
/// away, by a thread of its own: audio_output.rs) or, with
/// RUSTUDIO_GRAPH_CAPTURE=path.wav, written to a float WAV by a thread that
/// pulls them in real time like a device (silent; for parity captures). Never opened with RUSTUDIO_NO_AUDIO and no capture.
/// Muted / master volume apply as for Sounds.
///
/// The graph runs on the device's clock, as Studio's mixer thread does: each
/// game frame asks [`GraphFeed::demand`] how much to render (the queue is kept
/// [`crate::audio::GRAPH_LATENCY`] ahead of the device), so slow or uneven frames neither
/// starve the device (dropouts and clicks every period) nor slow the sound
/// down. Time the device played as silence while the game stalled is
/// rendered and dropped, so a sound resumes where Studio's would be.
struct GraphDevice {
    /// The device plays their sum.
    feeds: Mutex<Vec<Arc<Feed>>>,
    /// True once the output device (or capture thread) is actively draining them.
    ready: AtomicBool,
    /// Channels in a frame of a queue: the device's when it has a layout of
    /// the graph's, else 2.
    channels: AtomicUsize,
}

#[derive(Default)]
struct Queue {
    /// Channel layout of `samples` (0 until fed for an open device).
    channels: usize,
    samples: std::collections::VecDeque<f32>,
}

#[derive(Default)]
struct Feed {
    q: Mutex<Queue>,
    /// Whole frames currently queued for the active device channel count
    /// (mirrored under `q` so the audio callback avoids extra lock passes).
    queued_frames: AtomicUsize,
    /// Frames the device took from the empty queue since the last demand.
    starved: AtomicU64,
    /// The game has fed the queue since it opened (startup silence isn't a stall).
    fed: AtomicBool,
    /// (last demand, recent peak frame time).
    last: Mutex<(Option<Instant>, f64)>,
    /// It has nothing but the voice spoken on this computer, as a client
    /// without the focus hears it.
    is_own_voice: AtomicBool,
}

/// One session's way to the device. Several can play at once: the clients of
/// a test with several players. Of those that have only the voice spoken on
/// this computer, the loudest plays: all have the same voice, each a little
/// later than the other, and together it would be hollow and too loud.
#[derive(Default)]
pub struct GraphFeed(Option<Arc<Feed>>);

fn graph_device() -> Option<&'static Arc<GraphDevice>> {
    static DEV: OnceLock<Option<Arc<GraphDevice>>> = OnceLock::new();
    DEV.get_or_init(|| {
        let capture = std::env::var_os("RUSTUDIO_GRAPH_CAPTURE").filter(|v| !v.is_empty());
        let off = std::env::var_os("RUSTUDIO_NO_AUDIO").is_some_and(|v| !v.is_empty() && v != "0");
        // Unit tests never open the speakers.
        if (off || cfg!(test)) && capture.is_none() {
            return None;
        }
        let dev = Arc::new(GraphDevice {
            feeds: Mutex::default(),
            ready: AtomicBool::new(false),
            channels: AtomicUsize::new(2),
        });
        let ok = match capture {
            Some(path) => {
                let src = GraphSource::new(dev.clone(), false);
                let (tx, rx) = mpsc::channel::<()>();
                // The sender lives as long as the process: the capture runs until exit
                // and the WAV header is rewritten every second.
                std::mem::forget(tx);
                dev.ready.store(true, Ordering::Release);
                std::thread::Builder::new()
                    .name("rustudio-graph-capture".into())
                    .spawn(move || {
                        if let Err(e) = crate::audio_capture::run(path.into(), src, rx) {
                            eprintln!("graph capture: {e}");
                        }
                    })
                    .is_ok()
            }
            None => {
                let device = dev.clone();
                std::thread::Builder::new()
                    .name("rustudio-graph-audio".into())
                    .spawn(move || {
                        // The sender lives as long as this thread: the process.
                        let (_hold, stop) = mpsc::channel::<()>();
                        audio_output::keep_open(audio_output::SystemDevices, &stop, Default::default(), |s| match s {
                            Ok(sink) => {
                                let has = sink.config().channel_count().get() as usize;
                                let ch = if device_order(has).is_some() { has } else { 2 };
                                device.open_channels(ch);
                                sink.mixer().add(GraphSource::new(device.clone(), true));
                                device.ready.store(true, Ordering::Release);
                            }
                            Err(why) => {
                                eprintln!("rustudio: {why}; the Audio* graph is silent until there is one");
                                device.close();
                            }
                        });
                    })
                    .is_ok()
            }
        };
        ok.then_some(dev)
    })
    .as_ref()
}

/// How many channels a frame of [`GraphFeed::output`] has: Left, Right and so on in
/// the order of the AudioChannelLayout with that many.
pub fn graph_channels() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_CHANNELS.get() {
        return n;
    }
    graph_device().filter(|d| d.ready.load(Ordering::Acquire)).map_or(2, |d| d.channels.load(Ordering::Relaxed))
}

#[cfg(test)]
thread_local! {
    /// The device's channels, for the graph's tests.
    pub(crate) static TEST_CHANNELS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Where each speaker of a device with `n` channels is in the graph's layout
/// with that many (media_dsp.rs `layout_of`), None when the graph has none.
/// ALSA puts the rear pair before the centre and the subwoofer, the others
/// follow the WAVE order (rears before the sides).
fn device_order(n: usize) -> Option<&'static [usize]> {
    const ALSA: bool = cfg!(any(target_os = "linux", target_os = "freebsd"));
    Some(match n {
        2 => &[0, 1],
        4 => &[0, 1, 2, 3],
        5 if ALSA => &[0, 1, 3, 4, 2],
        5 => &[0, 1, 2, 3, 4],
        6 if ALSA => &[0, 1, 4, 5, 2, 3],
        6 => &[0, 1, 2, 3, 4, 5],
        8 if ALSA => &[0, 1, 6, 7, 2, 3, 4, 5],
        8 => &[0, 1, 2, 3, 6, 7, 4, 5],
        12 if !ALSA => &[0, 1, 2, 3, 6, 7, 4, 5, 8, 9, 10, 11],
        _ => return None,
    })
}

impl GraphFeed {
    fn open(&mut self, dev: &GraphDevice) -> &Feed {
        self.0.get_or_insert_with(|| {
            let feed = Arc::<Feed>::default();
            if let Ok(mut feeds) = dev.feeds.lock() {
                feeds.push(feed.clone());
            }
            feed
        })
    }

    /// How many frames the graph renders this game frame for the device:
    /// `(drop, keep)`: render `drop + keep` frames, discard the first `drop`
    /// (the device already played that time as silence during a stall) and queue
    /// the rest. `None` without a device: the caller renders by game time.
    pub fn demand(&mut self) -> Option<(usize, usize)> {
        let dev = graph_device()?;
        if !dev.ready.load(Ordering::Acquire) {
            return None;
        }
        let feed = self.open(dev);
        let now = Instant::now();
        let (frame, peak) = {
            let mut last = feed.last.lock().ok()?;
            let f = last.0.map_or(0.0, |l| now.duration_since(l).as_secs_f64());
            last.1 = graph_peak(last.1, f);
            last.0 = Some(now);
            (f, last.1)
        };
        let channels = dev.channels.load(Ordering::Acquire).max(1);
        let queued = feed.q.lock().ok().map_or(0, |q| if q.channels == channels { q.samples.len() / channels } else { 0 });
        let starved = feed.starved.swap(0, Ordering::Relaxed) as usize;
        let fill = graph_fill(queued, starved, feed.fed.load(Ordering::Relaxed), frame, peak);
        if fill.0 > 0 && std::env::var_os("RUSTUDIO_GRAPH_CAPTURE").is_some() {
            // Parity captures: say where a gap comes from (a game-thread stall).
            eprintln!(
                "graph audio: the game stalled {:.0} ms; {:.1} ms the device played as silence were dropped",
                frame * 1000.0,
                fill.0 as f64 / dsp::RATE as f64 * 1000.0
            );
        }
        Some(fill)
    }

    /// Queues interleaved frames of `channels` for the device (see
    /// [`GraphFeed::demand`]). `is_own_voice`: they are only the voice spoken
    /// on this computer.
    pub fn output(&mut self, frames: &[f32], channels: usize, is_own_voice: bool) {
        let Some(dev) = graph_device() else { return };
        if channels == 0 || frames.len() % channels != 0 {
            return;
        }
        let feed = self.open(dev);
        dev.push_feed(feed, frames, channels, is_own_voice);
    }
}

struct GraphSource {
    dev: Arc<GraphDevice>,
    /// Samples taken from the queues in one lock (the device pulls per sample).
    buf: Vec<f32>,
    at: usize,
    loudest: Loudest,
    limit: bool,
    limiter: LimiterState,
    frames: u32,
    cur_gain: f32,
    step_gain: f32,
    ramp_left: u32,
    initialized: bool,
    /// The frame being given out, and how far it is.
    frame: Vec<f32>,
    given: usize,
}

impl GraphDevice {
    /// Prepares all queues for a newly opened device with `channels`.
    fn open_channels(&self, channels: usize) {
        self.ready.store(false, Ordering::Release);
        self.channels.store(channels, Ordering::Release);
        for feed in self.feeds.lock().iter().flat_map(|f| f.iter()) {
            feed.fed.store(false, Ordering::Relaxed);
            feed.starved.store(0, Ordering::Relaxed);
            if let Ok(mut q) = feed.q.lock() {
                q.samples.clear();
                q.channels = channels;
                feed.queued_frames.store(0, Ordering::Release);
            }
        }
    }

    /// Pushes interleaved frames rendered for `channels` if the device is
    /// still open with that exact layout, keeping the queue frame-aligned.
    fn push_feed(&self, feed: &Feed, frames: &[f32], channels: usize, is_own_voice: bool) {
        if channels == 0 || frames.len() % channels != 0 || !self.ready.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut q) = feed.q.lock() else { return };
        if !self.ready.load(Ordering::Acquire) || self.channels.load(Ordering::Acquire) != channels {
            // Rendered for a device that has just closed or changed layout.
            return;
        }
        if q.channels != channels {
            q.samples.clear();
            q.channels = channels;
        }
        feed.fed.store(true, Ordering::Relaxed);
        feed.is_own_voice.store(is_own_voice, Ordering::Relaxed);
        q.samples.extend(frames.iter().copied());
        // A stalled device must not grow it without bound; trim whole frames.
        let max = (GRAPH_LATENCY_MAX * 2.0 * dsp::RATE as f64) as usize * channels;
        let extra = q.samples.len().saturating_sub(max);
        if extra > 0 {
            let drop_samples = extra.div_ceil(channels) * channels;
            let n = drop_samples.min(q.samples.len());
            q.samples.drain(..n);
        }
        feed.queued_frames.store(q.samples.len() / channels, Ordering::Release);
    }

    /// The device is gone: the graph runs on game time until the next one,
    /// which starts with what is rendered then.
    fn close(&self) {
        self.ready.store(false, Ordering::Release);
        for feed in self.feeds.lock().iter().flat_map(|f| f.iter()) {
            feed.fed.store(false, Ordering::Relaxed);
            feed.starved.store(0, Ordering::Relaxed);
            if let Ok(mut q) = feed.q.lock() {
                q.samples.clear();
                q.channels = 0;
                feed.queued_frames.store(0, Ordering::Release);
            }
        }
    }

    /// The next frames of all queues (one of the voices': `loudest`) summed
    /// into `out`, at most `most`: a frame of silence when all are empty.
    fn take(&self, most: usize, ch: usize, loudest: &mut Loudest, out: &mut Vec<f32>) {
        let mut feeds = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        let frames = feeds
            .iter()
            .map(|f| f.queued_frames.load(Ordering::Acquire))
            .max()
            .unwrap_or(0)
            .clamp(1, most);
        out.clear();
        out.resize(frames * ch, 0.0);
        for feed in feeds.iter() {
            let Ok(mut q) = feed.q.lock() else { continue };
            let (has, left) = if q.channels == ch {
                let avail = q.samples.len() / ch;
                let take = avail.min(frames);
                (take, avail - take)
            } else {
                (0, 0)
            };
            let block = q.samples.drain(..has * ch);
            feed.queued_frames.store(left, Ordering::Release);
            if feed.is_own_voice.load(Ordering::Relaxed) {
                loudest.hear(Arc::as_ptr(feed) as usize, block);
            } else {
                for (o, s) in out.iter_mut().zip(block) {
                    *o += s;
                }
            }
            feed.starved.fetch_add((frames - has) as u64, Ordering::Relaxed);
        }
        loudest.play(out, ch);
        // (a session that ended still plays what it had queued)
        feeds.retain(|f| Arc::strong_count(f) > 1 || f.queued_frames.load(Ordering::Acquire) > 0);
    }
}

/// Chooses which of the feeds with the same voice plays.
#[derive(Default)]
struct Loudest {
    feeds: Vec<Heard>,
    /// The `Heard::id` that plays.
    now: usize,
}

struct Heard {
    id: usize,
    /// Its peak, falling slowly.
    level: f32,
    block: Vec<f32>,
    is_gone: bool,
}

impl Loudest {
    /// This block of feed `id`.
    fn hear(&mut self, id: usize, block: impl Iterator<Item = f32>) {
        let at = self.feeds.iter().position(|h| h.id == id).unwrap_or_else(|| {
            self.feeds.push(Heard { id, level: 0.0, block: Vec::new(), is_gone: false });
            self.feeds.len() - 1
        });
        let h = &mut self.feeds[at];
        h.block.extend(block);
        h.level = h.block.iter().fold(h.level * mech::VOICE_LOUDEST_FALL, |m, s| m.max(s.abs()));
        h.is_gone = false;
    }

    /// Adds the one that plays to `out`, gliding from the one before.
    fn play(&mut self, out: &mut [f32], ch: usize) {
        let level = |id| self.feeds.iter().find(|h| h.id == id && !h.is_gone).map_or(0.0, |h| h.level);
        let best = self.feeds.iter().filter(|h| !h.is_gone).max_by(|a, b| a.level.total_cmp(&b.level));
        let next = best.filter(|h| h.level > level(self.now) * mech::VOICE_LOUDEST_BY).map_or(self.now, |h| h.id);
        let frames = (out.len() / ch).max(1) as f32;
        for h in self.feeds.iter().filter(|h| h.id == next || h.id == self.now) {
            for (i, (o, s)) in out.iter_mut().zip(&h.block).enumerate() {
                let k = (i / ch + 1) as f32 / frames;
                *o += s * if next == self.now { 1.0 } else if h.id == next { k } else { 1.0 - k };
            }
        }
        self.now = next;
        self.feeds.retain(|h| !h.is_gone);
        for h in &mut self.feeds {
            h.block.clear();
            h.is_gone = true;
        }
    }
}

impl GraphSource {
    fn new(dev: Arc<GraphDevice>, limit: bool) -> Self {
        let channels = dev.channels.load(Ordering::Relaxed);
        GraphSource {
            dev,
            frame: vec![0.0; channels],
            given: channels,
            buf: Vec::new(),
            at: 0,
            loudest: Loudest::default(),
            limit,
            limiter: LimiterState::new(),
            frames: 0,
            cur_gain: 1.0,
            step_gain: 0.0,
            ramp_left: 0,
            initialized: false,
        }
    }

    /// The next frame of the queue into `frame`, the speakers in the
    /// device's order.
    #[inline]
    fn next_raw_frame(&mut self) {
        let ch = self.frame.len();
        if self.at + ch > self.buf.len() {
            self.at = 0;
            self.dev.take(128, ch, &mut self.loudest, &mut self.buf);
        }
        let from = &self.buf[self.at..self.at + ch];
        match device_order(ch) {
            Some(order) if ch > 2 => {
                for (o, &i) in self.frame.iter_mut().zip(order) {
                    *o = from[i];
                }
            }
            _ => self.frame.copy_from_slice(from),
        }
        self.at += ch;
    }
}

impl Iterator for GraphSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if let Some(&s) = self.frame.get(self.given) {
            self.given += 1;
            return Some(s);
        }
        const BLOCK: u32 = 128;
        if self.frames % BLOCK == 0 {
            let g = out_gain();
            let target = if g.is_finite() { g.max(0.0) } else { 0.0 };
            if !self.initialized {
                self.initialized = true;
                self.cur_gain = target;
                self.step_gain = 0.0;
                self.ramp_left = 0;
            } else {
                self.step_gain = (target - self.cur_gain) / BLOCK as f32;
                self.ramp_left = BLOCK;
            }
        }
        self.next_raw_frame();
        if self.ramp_left > 0 {
            self.cur_gain += self.step_gain;
            self.ramp_left -= 1;
        }
        for s in &mut self.frame {
            *s *= self.cur_gain;
        }
        if self.limit {
            self.limiter.process(&mut self.frame);
        }
        self.frames = self.frames.wrapping_add(1);
        self.given = 1;
        Some(self.frame[0])
    }
}

impl Source for GraphSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(self.frame.len() as u16).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(48000).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 5.1 device's speakers each get their own channel of the graph, and
    /// a stereo one the two samples as they are.
    #[test]
    fn graph_source_gives_each_speaker_its_channel() {
        for channels in [2usize, 6] {
            let feed = Arc::new(Feed {
                q: Mutex::new(Queue {
                    channels,
                    samples: (0..channels * 300).map(|i| (i % channels) as f32 / 10.0).collect(),
                }),
                queued_frames: AtomicUsize::new(300),
                ..Default::default()
            });
            let dev = Arc::new(GraphDevice {
                feeds: Mutex::new(vec![feed.clone()]),
                ready: AtomicBool::new(true),
                channels: AtomicUsize::new(channels),
            });
            let src = GraphSource::new(dev.clone(), true);
            assert_eq!(src.channels().get() as usize, channels);
            let got: Vec<f32> = src.take(channels * 301).collect();
            let order = device_order(channels).unwrap();
            let want: Vec<f32> = order.iter().map(|&i| i as f32 / 10.0).collect();
            assert!(got[..channels * 300].chunks(channels).all(|f| f == want), "{channels}: {:?}", &got[..channels]);
            assert!(got[channels * 300..].iter().all(|s| *s == 0.0));
            assert_eq!(feed.starved.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn channel_switch_drops_stale_layout_blocks_and_keeps_alignment() {
        let feed = Arc::new(Feed::default());
        let dev = Arc::new(GraphDevice {
            feeds: Mutex::new(vec![feed.clone()]),
            ready: AtomicBool::new(true),
            channels: AtomicUsize::new(6),
        });
        // A stereo block whose sample count (600 * 2 = 1200) is divisible by 6
        // must still be dropped when the device is 6-channel.
        dev.push_feed(&feed, &vec![0.5; 600 * 2], 2, false);
        assert!(feed.q.lock().unwrap().samples.is_empty());

        // Matching 6-channel frames are accepted and keep whole-frame alignment.
        let valid: Vec<f32> = (0..60).map(|i| (i % 6) as f32 / 10.0).collect();
        dev.push_feed(&feed, &valid, 6, false);
        assert_eq!(feed.q.lock().unwrap().samples.len(), 60);

        // Switching to stereo clears old 6-channel frames cleanly.
        dev.open_channels(2);
        dev.ready.store(true, Ordering::Release);
        assert!(feed.q.lock().unwrap().samples.is_empty());
        assert_eq!(feed.q.lock().unwrap().channels, 2);
    }

    /// The clients of one test play at the same time, each as far as it has
    /// something queued, and an ended one plays its rest.
    #[test]
    fn sessions_play_at_the_same_time() {
        let feed = |level: f32, frames: usize| {
            Arc::new(Feed {
                q: Mutex::new(Queue { channels: 2, samples: vec![level; frames * 2].into() }),
                queued_frames: AtomicUsize::new(frames),
                ..Default::default()
            })
        };
        let (long, short) = (feed(0.25, 200), feed(0.5, 100));
        let dev = Arc::new(GraphDevice {
            feeds: Mutex::new(vec![long.clone(), short.clone(), feed(0.125, 10)]),
            ready: AtomicBool::new(true),
            channels: AtomicUsize::new(2),
        });
        let got: Vec<f32> = GraphSource::new(dev.clone(), false).step_by(2).take(200).collect();
        assert!(got[..10].iter().all(|s| *s == 0.875), "{:?}", &got[..10]);
        assert!(got[10..100].iter().all(|s| *s == 0.75) && got[100..].iter().all(|s| *s == 0.25));
        let starved = |f: &Feed| f.starved.load(Ordering::Relaxed);
        assert_eq!((starved(&long), starved(&short)), (0, 100));
        assert_eq!(dev.feeds.lock().unwrap().len(), 2);
    }

    /// Two clients without the focus that hear the same voice don't add up:
    /// the louder one plays, without a click when that changes.
    #[test]
    fn the_same_voice_plays_once() {
        let tone = |i: usize| (i as f32 * 0.02).sin();
        let feed = |gain: fn(usize) -> f32, is_own_voice: bool| {
            let q = (0..14400).flat_map(|i| [tone(i) * gain(i); 2]).collect();
            Arc::new(Feed {
                q: Mutex::new(Queue { channels: 2, samples: q }),
                queued_frames: AtomicUsize::new(14400),
                is_own_voice: is_own_voice.into(),
                ..Default::default()
            })
        };
        // The first is louder until its player walks away.
        let feeds = vec![feed(|i| if i < 4800 { 0.4 } else { 0.05 }, true), feed(|_| 0.2, true), feed(|_| 0.0, false)];
        let dev = Arc::new(GraphDevice { feeds: Mutex::new(feeds), ready: AtomicBool::new(true), channels: AtomicUsize::new(2) });
        let got: Vec<f32> = GraphSource::new(dev, false).step_by(2).take(14400).collect();
        let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak(&got[..4800]) - 0.4).abs() < 0.01, "{}", peak(&got[..4800]));
        assert!((peak(&got[12000..]) - 0.2).abs() < 0.01, "{}", peak(&got[12000..]));
        let step = got.windows(2).enumerate().filter(|(i, _)| *i != 4799).map(|(_, w)| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.02, "a click of {step}");
    }
}
