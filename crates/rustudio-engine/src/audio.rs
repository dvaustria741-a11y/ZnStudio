//! Audio engine for Roblox `Sound` instances, built on rodio (symphonia decoders: Ogg Vorbis,
//! MP3, WAV, FLAC; output through cpal/ALSA, which PipeWire serves). In the browser this is
//! the mixer and the decoders only: `audio_web.rs` gives it an output and is what the rest
//! of the program sees as `audio`.
//!
//! Every sound is keyed by a caller-chosen `u64` (normally the Sound instance's id). Each key
//! owns one rodio `Player` connected to a shared mixer. The output device is opened lazily on
//! the first `play()` from a helper thread, so `Audio::new()` never blocks or panics. When
//! `RUSTUDIO_NO_AUDIO` is set, or no device can be opened, the engine runs silently: it still
//! opens and pulls the same stream a device would play (so a sound that can't play fails the
//! same way in headless runs), tracks pause/speed/loop state and times every sound with
//! its decoded length and `Instant`, so `TimePosition`, `IsPlaying`, `Ended` and `DidLoop` keep
//! working in tests and headless runs.
//!
//! Timing model: each sound keeps a clock in source seconds
//! (`base + wall_elapsed * PlaybackSpeed`, frozen while paused). With a device, the end of a
//! sound is also detected from the player draining, whichever comes first (the clock gets a
//! small slack so it does not cut off audio that is still buffered).
#![allow(dead_code)] // parts of the API are not wired into the app yet

#[cfg(not(target_arch = "wasm32"))]
pub use crate::audio_graph::{graph_channels, GraphFeed};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use crate::audio_graph::TEST_CHANNELS;
use crate::audio_dsp::{self as dsp, Control, MasterOut, Process, Resample, Settings};
use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_1_SQRT_2;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use rustudio_core::time::{Duration, Instant};

use rodio::mixer::Mixer;
use rodio::source::SeekError;
use rodio::{ChannelCount, Decoder, Player, SampleRate, Source};

/// How long the first `play()` waits for the output device to open. Later calls never wait;
/// sounds started before the device is ready are timed silently.
const OPEN_WAIT: Duration = Duration::from_millis(1500);
/// With a device, the clock only declares a sound ended this long after its nominal end, so
/// the player draining (the real end) normally wins.
const DEVICE_SLACK: f64 = 0.25;
const MAX_SPEED: f32 = 100.0;

/// Maximum source duration (seconds) eligible for the decoded-PCM short-sound cache.
/// Long BGM tracks stay on the streaming decoder path.
const PCM_CACHE_MAX_SECS: f64 =
    if cfg!(target_arch = "wasm32") { rustudio_core::mech::AUDIO_WEB_SHORT_SOUND_S } else { 10.0 };
/// Maximum decoded stereo f32 PCM size per cached sound (~4 MiB ≈ 10.9 s at 48 kHz stereo).
const PCM_CACHE_MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Total decoded-PCM cache memory budget across all cached short sounds (48 MiB).
const PCM_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
/// Maximum number of tracked cache entries (decoded + stream-only markers).
const PCM_CACHE_MAX_ENTRIES: usize = 1024;

/// Roblox volume is linear amplitude (individual properties clamp at the caller).
pub fn volume_gain(volume: f32) -> f32 {
    if volume.is_nan() {
        0.
    } else {
        volume.max(0.)
    }
}

fn sane_speed(s: f32) -> f32 {
    if s.is_nan() {
        0.0
    } else {
        s.clamp(0.0, MAX_SPEED)
    }
}

/// Shared, cheaply clonable byte buffer for the decoder's `Cursor`.
#[derive(Clone)]
struct Bytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

type Dec = Decoder<Cursor<Bytes>>;

/// Best-effort description of what the bytes look like, for error messages.
fn sniff(b: &[u8]) -> &'static str {
    let t = b.trim_ascii_start();
    if b.starts_with(b"OggS") {
        "Ogg"
    } else if b.starts_with(b"ID3") || (b.len() > 1 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0) {
        "MP3"
    } else if b.starts_with(b"RIFF") {
        "RIFF/WAV"
    } else if b.starts_with(b"fLaC") {
        "FLAC"
    } else if b.len() > 8 && &b[4..8] == b"ftyp" {
        "MP4/M4A, which is not enabled"
    } else if t.starts_with(b"<") || t.starts_with(b"{") {
        "text/HTML/JSON, not audio (an error page from the asset fetch?)"
    } else {
        "unknown format"
    }
}

fn decoder(bytes: &Arc<Vec<u8>>) -> Result<Dec, String> {
    if bytes.is_empty() {
        return Err("cannot decode sound: the data is empty".into());
    }
    Decoder::builder()
        .with_data(Cursor::new(Bytes(bytes.clone())))
        .with_byte_len(bytes.len() as u64)
        .with_gapless(true)
        .build()
        .map_err(|e| {
            format!(
                "cannot decode sound ({} bytes, looks like {}): {e}",
                bytes.len(),
                sniff(bytes)
            )
        })
}

/// Length from the container headers, or by decoding and counting frames when the headers
/// don't say (e.g. MP3 without a Xing/Info frame).
fn length_of(dec: Dec) -> Option<f64> {
    let rate = dec.sample_rate().get().max(1) as f64;
    if let Some(d) = dec.total_duration() {
        let secs = d.as_secs_f64();
        return Some((secs * rate).round() / rate);
    }
    let ch = dec.channels().get() as f64;
    let rate = dec.sample_rate().get() as f64;
    let n = dec.count();
    (n > 0).then(|| n as f64 / ch / rate)
}

/// Lazily computed length shared by all plays of the same byte buffer.
struct LenCell {
    secs: OnceLock<f64>,
    scanning: AtomicBool,
}

/// Sound.PlaybackRegion / LoopRegion in source seconds (with
/// PlaybackRegionsEnabled): the sound plays `play` (min..max) and, looped,
/// wraps over `looped` (or `play` when there is no loop region). Games keep
/// many clips in one long asset and pick one this way (Place A's SoundBank).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Region {
    pub play: Option<(f64, f64)>,
    pub looped: Option<(f64, f64)>,
}

impl Region {
    fn valid(r: Option<(f64, f64)>) -> Option<(f64, f64)> {
        r.filter(|(a, b)| a.is_finite() && b.is_finite() && *b > *a && *b > 0.0)
            .map(|(a, b)| (a.max(0.0), b))
    }
    pub fn play_range(&self) -> Option<(f64, f64)> {
        Self::valid(self.play)
    }
    /// Where a looped sound wraps: the loop region, else the playback region.
    pub fn loop_range(&self) -> Option<(f64, f64)> {
        Self::valid(self.looped).or_else(|| self.play_range())
    }
}

/// Puts `dec` at `t` seconds (exact seek, else by skipping samples); returns
/// the interleaved sample index it now stands at.
fn seek_to(dec: &mut Dec, t: f64) -> u64 {
    if t <= 0.0 {
        return 0;
    }
    let ch = dec.channels().get() as u64;
    let frames = (t * dec.sample_rate().get() as f64) as u64;
    if dec.try_seek(Duration::from_secs_f64(t)).is_err() {
        for _ in 0..frames * ch {
            if dec.next().is_none() {
                break;
            }
        }
    }
    frames * ch
}

/// Loop control shared with the audio thread.
struct Ctl {
    looped: AtomicBool,
    loops: AtomicU64,
}

/// Decoder wrapper whose looping can be switched while it plays (Sound.Looped
/// is mutable); it stops at the playback region's end and wraps over the loop
/// region on whole-frame boundaries so stereo channels never swap.
struct LoopSource {
    inner: Dec,
    bytes: Arc<Vec<u8>>,
    ctl: Arc<Ctl>,
    region: Region,
    /// Interleaved samples from the start of the file.
    pos: u64,
    /// Source sample rate (Hz) and channel count.
    rate: f64,
    channels: u64,
}

impl LoopSource {
    fn wrap_or_end(&mut self) -> Option<rodio::Sample> {
        if !self.ctl.looped.load(Ordering::Relaxed) {
            return None;
        }
        // Rebuild instead of seeking back: symphonia's MP3/Ogg seeks are not always exact.
        let mut dec = decoder(&self.bytes).ok()?;
        let at = self.region.loop_range().map_or(0.0, |r| r.0);
        self.pos = seek_to(&mut dec, at);
        self.inner = dec;
        self.ctl.loops.fetch_add(1, Ordering::Relaxed);
        let s = self.inner.next();
        if s.is_some() {
            self.pos += 1;
        }
        s
    }
}

impl Iterator for LoopSource {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        let end = if self.ctl.looped.load(Ordering::Relaxed) {
            self.region.loop_range()
        } else {
            self.region.play_range()
        }
        .map(|r| r.1);
        if end.is_some_and(|e| self.pos >= (e * self.rate).round().max(0.0) as u64 * self.channels)
        {
            return self.wrap_or_end();
        }
        match self.inner.next() {
            Some(s) => {
                self.pos += 1;
                Some(s)
            }
            None => self.wrap_or_end(),
        }
    }
}

/// Scales mono sources by 1/sqrt(2) before rodio's 1->2 channel duplication,
/// matching Studio's constant-power mono-to-stereo upmix (instead of +3 dB).
struct ConstantPowerMono<S> {
    inner: S,
    scale: f32,
}

impl<S: Source> ConstantPowerMono<S> {
    fn new(inner: S) -> Self {
        let scale = if inner.channels().get() == 1 {
            FRAC_1_SQRT_2
        } else {
            1.0
        };
        Self { inner, scale }
    }
}

impl<S: Source> Iterator for ConstantPowerMono<S> {
    type Item = rodio::Sample;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|s| s * self.scale)
    }
}

impl<S: Source> Source for ConstantPowerMono<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

impl Source for LoopSource {
    // One span for the whole stream: a file keeps its channels and rate, and the
    // decoder's own figure is wrong for a converter downstream. rodio's
    // symphonia decoder reports its whole packet buffer (not what is left of
    // it), and Some(0) before the first packet is decoded, which Ogg Vorbis
    // always is (its first audio packet has no output frames):
    // UniformSourceIterator then reads a zero-length span and ends the sound
    // at once, so every .ogg was silent and its Sound stopped at 0.0.
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None // may loop
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

/// Continuous single-span decoder adapter for eager PCM decoding.
/// Keeps `current_span_len() == None` so `UniformSourceIterator` does not treat
/// Ogg Vorbis's initial 0-frame setup packet as end-of-stream, and optionally
/// stops at an exact sample count (e.g., Ogg Vorbis last granule position).
struct ContinuousDec {
    inner: Dec,
    remaining_samples: Option<usize>,
}

impl Iterator for ContinuousDec {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(rem) = &mut self.remaining_samples {
            if *rem == 0 {
                return None;
            }
            *rem -= 1;
        }
        self.inner.next()
    }
}

impl Source for ContinuousDec {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Decoded interleaved stereo PCM at [`dsp::RATE`] (48 kHz) shared across
/// repeated and overlapping plays of short sound effects.
struct DecodedPcm {
    samples: Arc<[f32]>,
    duration_secs: f64,
}

impl DecodedPcm {
    fn byte_len(&self) -> usize {
        self.samples.len().saturating_mul(std::mem::size_of::<f32>())
    }
}

#[inline]
fn time_to_stereo_sample(t: f64) -> usize {
    if !t.is_finite() || t <= 0.0 {
        return 0;
    }
    let frames = (t * dsp::RATE as f64).round();
    if frames <= 0.0 {
        0
    } else if frames >= (usize::MAX / 2) as f64 {
        usize::MAX & !1
    } else {
        (frames as usize).saturating_mul(2)
    }
}

/// Lightweight playback voice reading directly from a shared [`DecodedPcm`]
/// buffer (zero probe/decoder/resampler setup on cache hit).
struct PcmLoopSource {
    samples: Arc<[f32]>,
    ctl: Arc<Ctl>,
    pos: usize,
    play_end: usize,
    loop_start: usize,
    loop_end: usize,
}

impl PcmLoopSource {
    fn new(pcm: &DecodedPcm, start: f64, ctl: Arc<Ctl>, region: Region) -> Self {
        let len = pcm.samples.len() & !1;
        let play_end = region
            .play_range()
            .map_or(len, |r| time_to_stereo_sample(r.1))
            .min(len);
        let loop_start = region
            .loop_range()
            .map_or(0, |r| time_to_stereo_sample(r.0))
            .min(len);
        let loop_end = region
            .loop_range()
            .map_or(len, |r| time_to_stereo_sample(r.1))
            .min(len);
        let pos = time_to_stereo_sample(start).min(len);
        Self {
            samples: pcm.samples.clone(),
            ctl,
            pos,
            play_end,
            loop_start,
            loop_end,
        }
    }
}

impl Iterator for PcmLoopSource {
    type Item = rodio::Sample;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // Only check end/wrap on stereo frame boundaries (even sample index) so a live
        // `Looped` toggle between Left and Right samples never inverts L/R channels.
        if self.pos & 1 == 0 {
            let looped = self.ctl.looped.load(Ordering::Relaxed);
            let end = if looped { self.loop_end } else { self.play_end };
            if self.pos >= end {
                if !looped || self.loop_start >= end {
                    return None;
                }
                self.pos = self.loop_start;
                self.ctl.loops.fetch_add(1, Ordering::Relaxed);
            }
        }
        let s = *self.samples.get(self.pos)?;
        self.pos += 1;
        Some(s)
    }
}

impl Source for PcmLoopSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(dsp::RATE).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let len = self.samples.len() & !1;
        self.pos = time_to_stereo_sample(pos.as_secs_f64()).min(len);
        Ok(())
    }
}

/// Content-addressed key for encoded audio buffers (length + 128-bit hash).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PcmContentKey {
    len: usize,
    h0: u64,
    h1: u64,
}

impl PcmContentKey {
    fn of(bytes: &[u8]) -> Self {
        // Two independent 64-bit FNV-1a / splitmix passes over 8-byte chunks
        // for fast, collision-resistant content keying without extra crates.
        const FNV_OFFSET_0: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_OFFSET_1: u64 = 0x8422_2325_cbf2_9ce4;
        const PRIME_0: u64 = 0x0000_0100_0000_01b3;
        const PRIME_1: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut h0 = FNV_OFFSET_0 ^ (bytes.len() as u64);
        let mut h1 = FNV_OFFSET_1 ^ (bytes.len() as u64).rotate_left(29);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            h0 = (h0 ^ word).wrapping_mul(PRIME_0);
            h1 = (h1.rotate_left(13) ^ word.wrapping_mul(PRIME_1)).wrapping_mul(PRIME_0);
        }
        for &b in chunks.remainder() {
            h0 = (h0 ^ b as u64).wrapping_mul(PRIME_0);
            h1 = (h1.rotate_left(7) ^ b as u64).wrapping_mul(PRIME_1);
        }
        Self {
            len: bytes.len(),
            h0,
            h1,
        }
    }
}

enum PcmCacheEntry {
    Decoded(Arc<DecodedPcm>),
    /// Sound exceeds the short-sound duration or byte cap; always stream.
    StreamOnly,
}

struct PcmCacheSlot {
    entry: PcmCacheEntry,
    bytes_used: usize,
    last_used: u64,
}

/// Bounded LRU cache of decoded stereo 48 kHz PCM buffers for short sounds.
/// Uses a pointer fast-index (`by_ptr`) for O(1) zero-hash lookup on repeated
/// plays of the same `Arc<Vec<u8>>` and falls back to `PcmContentKey` so
/// identical bytes in distinct `Arc` allocations still share one PCM buffer.
struct PcmCache {
    by_ptr: HashMap<usize, (Weak<Vec<u8>>, PcmContentKey)>,
    entries: HashMap<PcmContentKey, PcmCacheSlot>,
    total_bytes: usize,
    max_bytes: usize,
    max_entry_bytes: usize,
    max_secs: f64,
    tick: u64,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
    #[cfg(test)]
    evictions: u64,
    #[cfg(test)]
    stream_only_marks: u64,
}

impl PcmCache {
    fn new() -> Self {
        Self::with_limits(PCM_CACHE_MAX_BYTES, PCM_CACHE_MAX_ENTRY_BYTES, PCM_CACHE_MAX_SECS)
    }

    fn with_limits(max_bytes: usize, max_entry_bytes: usize, max_secs: f64) -> Self {
        Self {
            by_ptr: HashMap::new(),
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes,
            max_entry_bytes,
            max_secs,
            tick: 0,
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
            #[cfg(test)]
            evictions: 0,
            #[cfg(test)]
            stream_only_marks: 0,
        }
    }

    fn content_key(&mut self, bytes: &Arc<Vec<u8>>) -> PcmContentKey {
        let ptr = Arc::as_ptr(bytes) as usize;
        if let Some((w, key)) = self.by_ptr.get(&ptr) {
            if w.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes)) {
                return *key;
            }
        }
        if self.by_ptr.len() >= 512 {
            self.by_ptr.retain(|_, (w, _)| w.strong_count() > 0);
        }
        let key = PcmContentKey::of(bytes);
        self.by_ptr.insert(ptr, (Arc::downgrade(bytes), key));
        key
    }

    /// Looks up a previously resolved entry:
    /// - `Some(Some(pcm))` => cached short sound ready for zero-decode playback
    /// - `Some(None)` => known oversized sound (skip PCM decode, stream directly)
    /// - `None` => cache miss
    fn lookup(&mut self, key: PcmContentKey) -> Option<Option<Arc<DecodedPcm>>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let slot = self.entries.get_mut(&key)?;
        slot.last_used = tick;
        match &slot.entry {
            PcmCacheEntry::Decoded(pcm) => {
                #[cfg(test)]
                {
                    self.hits += 1;
                }
                Some(Some(pcm.clone()))
            }
            PcmCacheEntry::StreamOnly => Some(None),
        }
    }

    fn insert_decoded(&mut self, key: PcmContentKey, pcm: Arc<DecodedPcm>) {
        let bytes_used = pcm.byte_len();
        if bytes_used > self.max_entry_bytes || bytes_used > self.max_bytes {
            self.insert_stream_only(key);
            return;
        }
        self.tick = self.tick.wrapping_add(1);
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes_used);
        }
        self.entries.insert(
            key,
            PcmCacheSlot {
                entry: PcmCacheEntry::Decoded(pcm),
                bytes_used,
                last_used: self.tick,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes_used);
        self.evict_if_needed(key);
    }

    fn insert_stream_only(&mut self, key: PcmContentKey) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes_used);
        }
        #[cfg(test)]
        {
            self.stream_only_marks += 1;
        }
        self.entries.insert(
            key,
            PcmCacheSlot {
                entry: PcmCacheEntry::StreamOnly,
                bytes_used: 0,
                last_used: self.tick,
            },
        );
        self.evict_if_needed(key);
    }

    fn evict_if_needed(&mut self, keep: PcmContentKey) {
        while self.total_bytes > self.max_bytes || self.entries.len() > PCM_CACHE_MAX_ENTRIES {
            let victim = self
                .entries
                .iter()
                .filter(|(k, slot)| {
                    **k != keep
                        && (self.total_bytes <= self.max_bytes || slot.bytes_used > 0)
                })
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(k, _)| *k);
            let Some(victim) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes_used);
                #[cfg(test)]
                {
                    self.evictions += 1;
                }
            }
        }
    }
}

/// Outcome of attempting to decode a short sound into stereo 48 kHz PCM.
enum DecodeShort {
    Cached(Arc<DecodedPcm>),
    /// Sound exceeds the cache cap; carries the untouched decoder when rejected
    /// from headers alone so the streaming path avoids probing a second time.
    TooLong(Option<Dec>),
}

/// Attempts to decode an already-opened [`Dec`] into a stereo [`dsp::RATE`]
/// [`DecodedPcm`] if it fits within `max_secs` and `max_entry_bytes`.
fn try_decode_short_pcm(
    bytes: &Arc<Vec<u8>>,
    dec: Dec,
    max_secs: f64,
    max_entry_bytes: usize,
) -> Result<DecodeShort, String> {
    let src_rate = dec.sample_rate().get().max(1) as f64;
    let src_ch = dec.channels().get().max(1) as usize;
    let ogg_frames = ogg_vorbis_frames(bytes);
    let header_secs = if let Some(frames) = ogg_frames {
        Some(frames as f64 / src_rate)
    } else {
        dec.total_duration()
            .map(|d| (d.as_secs_f64() * src_rate).round() / src_rate)
    };
    if header_secs.is_some_and(|s| s > max_secs) {
        return Ok(DecodeShort::TooLong(Some(dec)));
    }
    let max_samples = (max_entry_bytes / std::mem::size_of::<f32>()) & !1;
    if max_samples < 2 {
        return Ok(DecodeShort::TooLong(Some(dec)));
    }
    let est_samples = header_secs
        .map(|s| ((s * dsp::RATE as f64).ceil() as usize).saturating_mul(2).min(max_samples))
        .unwrap_or(0);
    if header_secs.is_some_and(|s| (s * dsp::RATE as f64 * 2.0) > max_samples as f64 + 64.0) {
        return Ok(DecodeShort::TooLong(Some(dec)));
    }
    let remaining_samples = ogg_frames.map(|f| f.saturating_mul(src_ch));
    let mut conv = rodio::source::UniformSourceIterator::new(
        ConstantPowerMono::new(ContinuousDec {
            inner: dec,
            remaining_samples,
        }),
        ChannelCount::new(2).unwrap(),
        SampleRate::new(dsp::RATE).unwrap(),
    );
    let mut samples = Vec::with_capacity(est_samples);
    for s in &mut conv {
        if samples.len() >= max_samples {
            return Ok(DecodeShort::TooLong(None));
        }
        samples.push(s);
    }
    // Keep even stereo framing.
    if samples.len() & 1 != 0 {
        samples.pop();
    }
    if samples.is_empty() {
        return Err(format!(
            "cannot decode sound ({} bytes, looks like {}): the stream has no audio frames",
            bytes.len(),
            sniff(bytes)
        ));
    }
    let decoded_secs = (samples.len() / 2) as f64 / dsp::RATE as f64;
    if decoded_secs > max_secs {
        return Ok(DecodeShort::TooLong(None));
    }
    let duration_secs = header_secs.filter(|s| *s > 0.0).unwrap_or(decoded_secs);
    Ok(DecodeShort::Cached(Arc::new(DecodedPcm {
        samples: Arc::from(samples.into_boxed_slice()),
        duration_secs,
    })))
}

/// A stream with its first sample already pulled (to check it plays).
struct Primed<S> {
    first: Option<rodio::Sample>,
    inner: S,
}

impl<S: Source> Iterator for Primed<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        self.first.take().or_else(|| self.inner.next())
    }
}

impl<S: Source> Source for Primed<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// What the device thread says: a device opened, or there is none (for now).
pub(crate) type DeviceNews = Result<Mixer, String>;

enum Output {
    /// RUSTUDIO_NO_AUDIO or a test: silent forever.
    Disabled,
    Unopened,
    Opening {
        rx: Receiver<DeviceNews>,
        waited: bool,
    },
    /// `rx`: the device thread goes on watching it (none for a capture).
    Ready {
        mixer: Mixer,
        rx: Option<Receiver<DeviceNews>>,
    },
    /// No device; `rx` hears of one that comes later.
    Failed {
        why: String,
        rx: Option<Receiver<DeviceNews>>,
    },
}

struct Sound {
    bytes: Arc<Vec<u8>>,
    len: Arc<LenCell>,
    volume: f32,
    speed: f32,
    looped: bool,
    paused: bool,
    /// Source-seconds position at `anchor` (already wrapped when looped).
    base: f64,
    anchor: Instant,
    /// Wraps folded into `base` by `rebase`.
    wraps: u64,
    wraps_reported: u64,
    region: Region,
    player: Option<Player>,
    ctl: Option<Arc<Ctl>>,
    speed_ctl: Option<Arc<AtomicU32>>,
}

impl Sound {
    fn length(&self) -> Option<f64> {
        self.len.secs.get().copied().filter(|l| *l > 0.0)
    }

    fn raw(&self, now: Instant) -> f64 {
        let rate = if self.paused { 0.0 } else { self.speed as f64 };
        self.base + now.saturating_duration_since(self.anchor).as_secs_f64() * rate
    }

    /// Where a non-looped sound ends: its playback region's end, else the file's.
    fn end(&self) -> Option<f64> {
        self.region
            .play_range()
            .map(|r| r.1)
            .or_else(|| self.length())
    }

    /// The span a looped sound wraps over.
    fn loop_span(&self) -> Option<(f64, f64)> {
        self.region
            .loop_range()
            .or_else(|| self.length().map(|l| (0.0, l)))
    }

    /// (wraps, position) for raw clock time `raw` of a looped sound.
    fn wrapped(&self, raw: f64) -> (u64, f64) {
        match self.loop_span() {
            Some((a, b)) if raw >= b => {
                let w = ((raw - a) / (b - a)).floor().max(1.0);
                (w as u64, raw - w * (b - a))
            }
            _ => (0, raw),
        }
    }

    /// Fold elapsed time into `base` so speed/pause/loop changes apply from `now` on.
    fn rebase(&mut self, now: Instant) {
        let raw = self.raw(now);
        self.base = if self.looped {
            let (w, p) = self.wrapped(raw);
            self.wraps += w;
            p
        } else {
            self.end().map_or(raw, |e| raw.min(e))
        };
        self.anchor = now;
    }

    fn position(&self, now: Instant) -> f64 {
        let raw = self.raw(now);
        if self.looped {
            self.wrapped(raw).1
        } else {
            self.end().map_or(raw, |e| raw.min(e))
        }
    }

    fn clock_wraps(&self, now: Instant) -> u64 {
        if self.looped {
            self.wraps + self.wrapped(self.raw(now)).0
        } else {
            self.wraps
        }
    }

    fn finished(&self, now: Instant) -> bool {
        if let Some(p) = &self.player {
            if p.empty() {
                return true; // the device drained it (also covers unknown lengths)
            }
            return !self.looped
                && self
                    .end()
                    .is_some_and(|e| self.raw(now) >= e + DEVICE_SLACK);
        }
        !self.looped && self.end().is_some_and(|e| self.raw(now) >= e)
    }

    fn apply(&self) {
        if let Some(sc) = &self.speed_ctl {
            sc.store(self.speed.max(0.01).to_bits(), Ordering::Relaxed);
        }
        if let Some(p) = &self.player {
            p.set_volume(volume_gain(self.volume));
            if self.paused || self.speed <= 0.0 {
                p.pause();
            } else {
                p.play();
            }
        }
    }
}

/// View > Mute: every sound plays silently (timing goes on).
static MUTED: AtomicBool = AtomicBool::new(false);

pub fn muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

/// Mute before any sound exists (sounds read it as they start).
pub fn set_muted_global(on: bool) {
    MUTED.store(on, Ordering::Relaxed);
}

/// The in-game menu's Volume (UserGameSettings.MasterVolume, 0..1) as f32 bits.
static MASTER: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn set_master_global(v: f32) {
    let v = if v.is_nan() { 1.0 } else { v.clamp(0.0, 1.0) };
    MASTER.store(v.to_bits(), Ordering::Relaxed);
}

pub fn master_volume() -> f32 {
    f32::from_bits(MASTER.load(Ordering::Relaxed))
}

/// Studio Settings > Audio > Main Volume (0..1) as f32 bits.
static STUDIO_MAIN: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn set_studio_main(v: f32) {
    let v = if v.is_nan() { 1.0 } else { v.clamp(0.0, 1.0) };
    STUDIO_MAIN.store(v.to_bits(), Ordering::Relaxed);
}

/// What every sound's own volume is multiplied by: 0 when muted, else the
/// master volume times Studio's Main Volume.
pub(crate) fn out_gain() -> f32 {
    if muted() {
        0.0
    } else {
        master_volume() * f32::from_bits(STUDIO_MAIN.load(Ordering::Relaxed))
    }
}

struct Bus {
    mixer: Mixer,
    control: Control,
    parent: u64,
    stop: Arc<AtomicBool>,
}

pub struct Audio {
    sounds: HashMap<u64, Sound>,
    out: Output,
    /// Post-bus master mixer feeding `out` through `MasterOut` (live master volume + limiter).
    master: Option<Mixer>,
    /// True for live speakers, false for unclipped offline WAV capture.
    limit_output: bool,
    /// Keeps the device thread (and its output stream) alive; dropped with `Audio`.
    hold: Option<Sender<()>>,
    /// Length cache keyed by the byte buffer's address (validated through the `Weak`).
    lengths: HashMap<usize, (Weak<Vec<u8>>, Arc<LenCell>)>,
    /// Bounded LRU decoded-PCM cache for short sounds (eliminates per-play Symphonia probe/decode).
    pcm_cache: PcmCache,
    capture_thread: Option<std::thread::JoinHandle<()>>,
    routes: HashMap<u64, (u64, Control)>,
    buses: HashMap<u64, Bus>,
    /// Per-instance mute (multi-client: non-viewed clients keep exact timing
    /// and playback state without outputting audible audio).
    local_muted: Arc<AtomicBool>,
}

impl Drop for Audio {
    fn drop(&mut self) {
        for bus in self.buses.values() {
            bus.stop.store(true, Ordering::Relaxed);
        }
        self.hold.take();
        if let Some(t) = self.capture_thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

impl Audio {
    /// Never blocks or panics: the device is opened on the first `play()`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new() -> Audio {
        let off = std::env::var_os("RUSTUDIO_NO_AUDIO").is_some_and(|v| !v.is_empty() && v != "0");
        let mut a = Audio::silent();
        if let Some(path) = std::env::var_os("RUSTUDIO_AUDIO_CAPTURE") {
            let (m, source) = rodio::mixer::mixer(
                ChannelCount::new(2).unwrap(),
                SampleRate::new(dsp::RATE).unwrap(),
            );
            let (tx, rx) = mpsc::channel();
            a.hold = Some(tx);
            a.out = Output::Ready { mixer: m, rx: None };
            a.limit_output = false;
            a.capture_thread = Some(std::thread::spawn(move || {
                if let Err(e) = crate::audio_capture::run(path.into(), source, rx) {
                    eprintln!("audio capture: {e}");
                }
            }));
        } else if !off {
            a.out = Output::Unopened;
            a.limit_output = true;
        }
        a
    }

    /// An engine that never touches an output device (state and timing still work).
    pub fn silent() -> Audio {
        Audio {
            sounds: HashMap::new(),
            out: Output::Disabled,
            master: None,
            limit_output: true,
            hold: None,
            lengths: HashMap::new(),
            pcm_cache: PcmCache::new(),
            capture_thread: None,
            routes: HashMap::new(),
            buses: HashMap::new(),
            local_muted: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Per-instance mute: silences this `Audio` instance without touching the
    /// global `View > Mute` state (used so non-viewed multi-client slots stay
    /// silent while preserving sound timing, `IsPlaying`, `Ended` and `DidLoop`).
    pub fn set_local_muted(&mut self, on: bool) {
        self.local_muted.store(on, Ordering::Relaxed);
    }

    pub fn is_local_muted(&self) -> bool {
        self.local_muted.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn with_mixer(mixer: Mixer) -> Audio {
        let mut a = Audio::silent();
        a.out = Output::Ready { mixer, rx: None };
        a
    }

    /// Plays into `mixer` from now on; whoever holds its source pulls it.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn set_output(&mut self, mixer: Mixer) {
        self.out = Output::Ready { mixer, rx: None };
    }

    /// `secs` went by that nobody pulled samples for (the browser stopped the
    /// page): the sounds' clocks leave it out, as their audio did.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn hold(&mut self, secs: f64) {
        let gap = Duration::from_secs_f64(secs);
        for s in self.sounds.values_mut() {
            s.anchor += gap;
        }
    }

    /// The post-bus master mixer feeding the output sink through `MasterOut`.
    fn master_mixer(&mut self) -> Option<Mixer> {
        if let Some(m) = &self.master {
            return Some(m.clone());
        }
        let dev = self.mixer()?;
        let (m, source) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        dev.add(MasterOut::new(
            source,
            self.local_muted.clone(),
            out_gain,
            self.limit_output,
        ));
        self.master = Some(m.clone());
        Some(m)
    }

    /// False when audio is disabled or the device failed to open. Before the first `play()`
    /// the device has not been tried yet, so this is optimistic.
    pub fn available(&self) -> bool {
        !matches!(self.out, Output::Disabled | Output::Failed { .. })
    }

    /// Why output is unavailable, if it failed to open.
    pub fn output_error(&self) -> Option<&str> {
        match &self.out {
            Output::Failed { why, .. } => Some(why),
            _ => None,
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn_open(&mut self) -> Output {
        Output::Disabled
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_open(&mut self) -> Output {
        let (tx, rx) = mpsc::channel();
        let (hold, held) = mpsc::channel::<()>();
        match crate::audio_output::spawn_mixer(tx, held) {
            Ok(Some(mixer)) => Output::Ready { mixer, rx: None },
            Ok(None) => {
                self.hold = Some(hold);
                Output::Opening { rx, waited: false }
            }
            Err(why) => Output::Failed { why, rx: None },
        }
    }

    /// The device mixer if it is (or becomes) ready; `None` means time the sound silently.
    fn mixer(&mut self) -> Option<Mixer> {
        if matches!(self.out, Output::Unopened) {
            self.out = self.spawn_open();
        }
        if let Output::Opening { rx, waited } = &mut self.out {
            let got = if std::mem::replace(waited, true) {
                rx.try_recv().map_err(|e| matches!(e, TryRecvError::Empty))
            } else {
                rx.recv_timeout(OPEN_WAIT).map_err(|e| matches!(e, RecvTimeoutError::Timeout))
            };
            self.device_news(match got {
                Ok(news) => Ok(Some(news)),
                Err(true) => Ok(None),
                Err(false) => Err("audio thread exited".into()),
            });
        }
        match &self.out {
            Output::Ready { mixer, .. } => Some(mixer.clone()),
            _ => None,
        }
    }

    /// Takes what the device thread said (`Ok(None)`: nothing).
    fn device_news(&mut self, news: Result<Option<DeviceNews>, String>) {
        let rx = |out: &mut Output| match std::mem::replace(out, Output::Disabled) {
            Output::Opening { rx, .. } => Some(rx),
            Output::Ready { rx, .. } | Output::Failed { rx, .. } => rx,
            _ => None,
        };
        match news {
            Ok(None) => {}
            Ok(Some(Ok(mixer))) => self.out = Output::Ready { mixer, rx: rx(&mut self.out) },
            Ok(Some(Err(why))) => {
                eprintln!("rustudio: {why}; sounds are silent until there is one");
                self.detach();
                self.out = Output::Failed { why, rx: rx(&mut self.out) };
            }
            Err(why) => {
                self.detach();
                self.hold = None;
                self.out = Output::Failed { why, rx: None };
            }
        }
    }

    /// Follows the device once a frame: a lost one leaves the sounds running
    /// on their clocks, and a new one picks them up where they are.
    fn follow_device(&mut self) {
        while let Output::Ready { rx: Some(rx), .. } | Output::Failed { rx: Some(rx), .. } = &self.out {
            match rx.try_recv() {
                Ok(news) => self.device_news(Ok(Some(news))),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.device_news(Err("audio thread exited".into())),
            }
        }
    }

    /// Takes every sound off a device that is gone.
    fn detach(&mut self) {
        let now = rustudio_core::sim_clock::now();
        self.master = None;
        for bus in self.buses.drain() {
            bus.1.stop.store(true, Ordering::Relaxed);
        }
        for route in self.routes.values_mut() {
            // (`configure` makes its bus again and moves the sound there)
            route.0 = 0;
        }
        for s in self.sounds.values_mut() {
            s.rebase(now);
            (s.player, s.ctl, s.speed_ctl) = (None, None, None);
        }
    }

    fn length_cell(&mut self, bytes: &Arc<Vec<u8>>) -> Arc<LenCell> {
        let ptr = Arc::as_ptr(bytes) as usize;
        if let Some((w, cell)) = self.lengths.get(&ptr) {
            if w.upgrade().is_some_and(|b| Arc::ptr_eq(&b, bytes)) {
                return cell.clone();
            }
        }
        if self.lengths.len() >= 256 {
            self.lengths.retain(|_, (w, _)| w.strong_count() > 0);
        }
        let cell = Arc::new(LenCell {
            secs: OnceLock::new(),
            scanning: AtomicBool::new(false),
        });
        self.lengths
            .insert(ptr, (Arc::downgrade(bytes), cell.clone()));
        cell
    }

    /// Start (or restart) sound `key` from `bytes` at `start` seconds.
    pub fn play(
        &mut self,
        key: u64,
        bytes: Arc<Vec<u8>>,
        volume: f32,
        speed: f32,
        looped: bool,
        start: f64,
        region: Region,
    ) -> Result<(), String> {
        self.play_inner(key, bytes, volume, speed, looped, start, region, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn play_inner(
        &mut self,
        key: u64,
        bytes: Arc<Vec<u8>>,
        volume: f32,
        speed: f32,
        looped: bool,
        start: f64,
        region: Region,
        paused: bool,
    ) -> Result<(), String> {
        self.sounds.remove(&key);
        let start = if start.is_finite() {
            start.max(0.0)
        } else {
            0.0
        };
        // With a playback region the sound starts at its beginning unless
        // TimePosition already lies inside it.
        let start = match region.play_range() {
            Some((a, b)) if !(start >= a && start < b) => a,
            _ => start,
        };
        let speed = sane_speed(speed);
        let len = self.length_cell(&bytes);
        let content_key = self.pcm_cache.content_key(&bytes);
        let (cached_pcm, reusable_dec) = match self.pcm_cache.lookup(content_key) {
            Some(hit) => (hit, None),
            None => {
                #[cfg(test)]
                {
                    self.pcm_cache.misses += 1;
                }
                let dec = decoder(&bytes)?;
                if let Some(d) = dec.total_duration() {
                    let _ = len.secs.set(d.as_secs_f64());
                }
                match try_decode_short_pcm(
                    &bytes,
                    dec,
                    self.pcm_cache.max_secs,
                    self.pcm_cache.max_entry_bytes,
                )? {
                    DecodeShort::Cached(pcm) => {
                        let _ = len.secs.set(pcm.duration_secs);
                        self.pcm_cache.insert_decoded(content_key, pcm.clone());
                        (Some(pcm), None)
                    }
                    DecodeShort::TooLong(untouched) => {
                        self.pcm_cache.insert_stream_only(content_key);
                        (None, untouched)
                    }
                }
            }
        };

        let ctl = Arc::new(Ctl {
            looped: AtomicBool::new(looped),
            loops: AtomicU64::new(0),
        });
        let (bus, control) = self
            .routes
            .get(&key)
            .cloned()
            .unwrap_or_else(|| (0, Arc::new(Mutex::new(Settings::default()))));

        let (player, ctl, speed_ctl) = if let Some(pcm) = cached_pcm {
            let _ = len.secs.set(pcm.duration_secs);
            match self.master_mixer() {
                None => (None, None, None),
                Some(mixer) => {
                    let target = self.buses.get(&bus).map(|b| &b.mixer).unwrap_or(&mixer);
                    let (player, output) = Player::new();
                    let speed_ctl = Arc::new(AtomicU32::new(speed.max(0.01).to_bits()));
                    player.set_volume(volume_gain(volume));
                    if paused || speed <= 0.0 {
                        player.pause();
                    }
                    let source = PcmLoopSource::new(&pcm, start, ctl.clone(), region);
                    let resampled = Resample::new(source, speed_ctl.clone());
                    player.append(Process::new(resampled, control, false).tagged(key));
                    target.add(output);
                    (Some(player), Some(ctl), Some(speed_ctl))
                }
            }
        } else {
            let mut dec = match reusable_dec {
                Some(d) => d,
                None => decoder(&bytes)?,
            };
            if let Some(frames) = ogg_vorbis_frames(&bytes) {
                let rate = dec.sample_rate().get().max(1) as f64;
                let _ = len.secs.set(frames as f64 / rate);
            } else if let Some(d) = dec.total_duration() {
                let _ = len.secs.set(d.as_secs_f64());
            }
            // The same stream (decoder, seek, loop wrapper, resampler, effects)
            // is opened with or without a device and must yield audio, so a
            // sound that would play nothing fails here, and headless runs
            // (RUSTUDIO_NO_AUDIO) fail the same way a real run does.
            let rate = dec.sample_rate().get() as f64;
            let channels = dec.channels().get() as u64;
            let pos = seek_to(&mut dec, start);
            let mut source = rodio::source::UniformSourceIterator::new(
                ConstantPowerMono::new(LoopSource {
                    inner: dec,
                    bytes: bytes.clone(),
                    ctl: ctl.clone(),
                    region,
                    pos,
                    rate,
                    channels,
                }),
                ChannelCount::new(2).unwrap(),
                SampleRate::new(dsp::RATE).unwrap(),
            );
            let first = source.next();
            if first.is_none() && start <= 0.0 {
                return Err(format!(
                    "cannot decode sound ({} bytes, looks like {}): the stream has no audio frames",
                    bytes.len(),
                    sniff(&bytes)
                ));
            }
            match self.master_mixer() {
                None => {
                    if len.secs.get().is_none() {
                        // Silent timing needs the length now: count the decoded frames.
                        match decoder(&bytes).ok().and_then(length_of) {
                            Some(l) => {
                                let _ = len.secs.set(l);
                            }
                            None => {
                                return Err(format!(
                                    "cannot decode sound ({} bytes, looks like {}): no audio frames",
                                    bytes.len(),
                                    sniff(&bytes)
                                ))
                            }
                        }
                    }
                    (None, None, None)
                }
                Some(mixer) => {
                    #[cfg(not(target_arch = "wasm32"))]
                    if len.secs.get().is_none() && !len.scanning.swap(true, Ordering::AcqRel) {
                        let (cell, data) = (len.clone(), bytes.clone());
                        let _ = std::thread::Builder::new()
                            .name("rustudio-audio-len".into())
                            .spawn(move || {
                                if let Some(l) = decoder(&data).ok().and_then(length_of) {
                                    let _ = cell.secs.set(l);
                                }
                            });
                    }
                    let target = self.buses.get(&bus).map(|b| &b.mixer).unwrap_or(&mixer);
                    let (player, output) = Player::new();
                    let speed_ctl = Arc::new(AtomicU32::new(speed.max(0.01).to_bits()));
                    player.set_volume(volume_gain(volume));
                    if paused || speed <= 0.0 {
                        player.pause();
                    }
                    let source = Primed {
                        first,
                        inner: source,
                    };
                    let resampled = Resample::new(source, speed_ctl.clone());
                    player.append(Process::new(resampled, control, false).tagged(key));
                    target.add(output);
                    (Some(player), Some(ctl), Some(speed_ctl))
                }
            }
        };

        let sound = Sound {
            bytes,
            len,
            volume,
            speed,
            looped,
            paused,
            base: start,
            anchor: rustudio_core::sim_clock::now(),
            wraps: 0,
            wraps_reported: 0,
            region,
            player,
            ctl,
            speed_ctl,
        };
        sound.apply();
        self.sounds.insert(key, sound);
        Ok(())
    }

    /// Retires bus `root` and any descendant buses so topology changes (e.g. toggling
    /// AmbientReverb or reparenting a SoundGroup) never leave stale buses attached.
    fn retire_bus_subtree(&mut self, root: u64, retired: &mut HashSet<u64>) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !retired.insert(id) {
                continue;
            }
            if let Some(b) = self.buses.remove(&id) {
                b.stop.store(true, Ordering::Relaxed);
            }
            let children: Vec<u64> = self
                .buses
                .iter()
                .filter_map(|(&cid, b)| (b.parent == id).then_some(cid))
                .collect();
            stack.extend(children);
        }
    }

    fn prune_unused_buses(&mut self) {
        loop {
            let used_as_parent: HashSet<u64> = self.buses.values().map(|b| b.parent).collect();
            let used_by_route: HashSet<u64> = self.routes.values().map(|(b, _)| *b).collect();
            let stale: Vec<u64> = self
                .buses
                .keys()
                .copied()
                .filter(|id| !used_as_parent.contains(id) && !used_by_route.contains(id))
                .collect();
            if stale.is_empty() {
                break;
            }
            for id in stale {
                if let Some(b) = self.buses.remove(&id) {
                    b.stop.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    fn reattach_sound(&mut self, key: u64) {
        let now = rustudio_core::sim_clock::now();
        let Some((bytes, volume, speed, looped, position, region, paused, wraps, wraps_reported)) =
            self.sounds.get(&key).map(|s| {
                (
                    s.bytes.clone(),
                    s.volume,
                    s.speed,
                    s.looped,
                    s.position(now),
                    s.region,
                    s.paused,
                    s.clock_wraps(now),
                    s.wraps_reported,
                )
            })
        else {
            return;
        };
        if self
            .play_inner(key, bytes, volume, speed, looped, position, region, paused)
            .is_ok()
        {
            if let Some(s) = self.sounds.get_mut(&key) {
                s.wraps = wraps;
                s.wraps_reported = wraps_reported;
                if let Some(ctl) = &s.ctl {
                    ctl.loops.store(wraps, Ordering::Relaxed);
                }
            }
        }
    }

    /// Configure buses root-first, then the sound; shared buses process the sum once.
    pub fn configure(&mut self, key: u64, groups: Vec<(u64, Settings)>, settings: Settings) {
        if !self.routes.contains_key(&key) {
            if let Some(path) = std::env::var_os("RUSTUDIO_AUDIO_RMS") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(f, "graph key={key} groups={groups:?} sound={settings:?}");
                }
            }
        }
        let mut parent = self.master_mixer();
        let mut parent_id = 0u64;
        let mut bus = 0u64;
        let mut retired = HashSet::new();
        for (id, g_settings) in groups {
            if self.buses.get(&id).is_some_and(|b| b.parent != parent_id) {
                self.retire_bus_subtree(id, &mut retired);
            }
            if !self.buses.contains_key(&id) {
                if let Some(target) = &parent {
                    let (m, source) = rodio::mixer::mixer(
                        ChannelCount::new(2).unwrap(),
                        SampleRate::new(dsp::RATE).unwrap(),
                    );
                    let ctl = Arc::new(Mutex::new(g_settings.clone()));
                    let stop = Arc::new(AtomicBool::new(false));
                    target.add(Process::new(source, ctl.clone(), true).stoppable(stop.clone()));
                    self.buses.insert(
                        id,
                        Bus {
                            mixer: m,
                            control: ctl,
                            parent: parent_id,
                            stop,
                        },
                    );
                }
            }
            if let Some(b) = self.buses.get(&id) {
                *b.control.lock().unwrap_or_else(|e| e.into_inner()) = g_settings;
                parent = Some(b.mixer.clone());
                parent_id = id;
                bus = id;
            }
        }
        let previous_bus = self.routes.get(&key).map(|e| e.0);
        let entry = self
            .routes
            .entry(key)
            .or_insert_with(|| (bus, Arc::new(Mutex::new(Settings::default()))));
        entry.0 = bus;
        *entry.1.lock().unwrap_or_else(|e| e.into_inner()) = settings;
        let mut to_reattach: Vec<u64> = Vec::new();
        if !retired.is_empty() {
            for (&k, &(b, _)) in &self.routes {
                if retired.contains(&b) {
                    to_reattach.push(k);
                }
            }
        }
        if previous_bus.is_some_and(|previous| previous != bus) && !to_reattach.contains(&key) {
            to_reattach.push(key);
        }
        for k in to_reattach {
            self.reattach_sound(k);
        }
        if !retired.is_empty() || previous_bus.is_some_and(|p| p != 0 && p != bus) {
            self.prune_unused_buses();
        }
    }

    /// Sound.TimePosition set while it plays or is paused: go on from `t`
    /// (a paused sound stays paused). False when `key` isn't playing here.
    pub fn seek(&mut self, key: u64, t: f64) -> bool {
        let Some((bytes, volume, speed, looped, region, paused)) = self
            .sounds
            .get(&key)
            .map(|s| (s.bytes.clone(), s.volume, s.speed, s.looped, s.region, s.paused))
        else {
            return false;
        };
        self.play_inner(key, bytes, volume, speed, looped, t, region, paused).is_ok()
    }

    pub fn stop(&mut self, key: u64) {
        self.routes.remove(&key);
        self.sounds.remove(&key); // dropping the Player stops it
    }

    /// View > Mute: silences every sound now and later (they keep time).
    /// The menu's Volume: every sound, playing or not, follows it at once via `MasterOut`.
    pub fn set_master(&mut self, v: f32) {
        set_master_global(v);
    }

    pub fn set_muted(&mut self, on: bool) {
        MUTED.store(on, Ordering::Relaxed);
    }

    pub fn pause(&mut self, key: u64) {
        if let Some(s) = self.sounds.get_mut(&key) {
            if !s.paused {
                s.rebase(rustudio_core::sim_clock::now());
                s.paused = true;
                s.apply();
            }
        }
    }

    /// Resume a paused sound. Unknown keys are ignored (use `play`).
    pub fn resume(&mut self, key: u64) {
        if let Some(s) = self.sounds.get_mut(&key) {
            if s.paused {
                s.rebase(rustudio_core::sim_clock::now());
                s.paused = false;
                s.apply();
            }
        }
    }

    /// Roblox Sound.Volume (0..10); see [`volume_gain`] for the gain mapping.
    pub fn set_volume(&mut self, key: u64, v: f32) {
        if let Some(s) = self.sounds.get_mut(&key) {
            s.volume = v;
            s.apply();
        }
    }

    /// Roblox Sound.PlaybackSpeed (also shifts pitch, like Roblox). 0 holds the sound in place.
    pub fn set_speed(&mut self, key: u64, sp: f32) {
        if let Some(s) = self.sounds.get_mut(&key) {
            s.rebase(rustudio_core::sim_clock::now());
            s.speed = sane_speed(sp);
            s.apply();
        }
    }

    pub fn set_looped(&mut self, key: u64, l: bool) {
        if let Some(s) = self.sounds.get_mut(&key) {
            s.rebase(rustudio_core::sim_clock::now());
            s.looped = l;
            if let Some(c) = &s.ctl {
                c.looped.store(l, Ordering::Relaxed);
            }
        }
    }

    pub fn is_playing(&self, key: u64) -> bool {
        let now = rustudio_core::sim_clock::now();
        self.sounds
            .get(&key)
            .is_some_and(|s| !s.paused && !s.finished(now))
    }

    /// Seconds into the sound (Sound.TimePosition); 0 for stopped/unknown/finished-and-polled.
    pub fn position(&self, key: u64) -> f64 {
        self.sounds
            .get(&key)
            .map_or(0.0, |s| s.position(rustudio_core::sim_clock::now()))
    }

    /// Sound.TimeLength: from the container headers, or by decoding when they don't say.
    pub fn length(bytes: &[u8]) -> Option<f64> {
        decoder(&Arc::new(bytes.to_vec())).ok().and_then(length_of)
    }

    /// `length` of a buffer this mixer plays, remembered with it (the length
    /// `play` and its scan find): a sound played again doesn't copy its bytes
    /// and build a decoder to read the length (measured: 1.4 % of the game
    /// thread in a game that plays sounds every few frames).
    pub fn length_cached(&mut self, bytes: &Arc<Vec<u8>>) -> Option<f64> {
        let cell = self.length_cell(bytes);
        if let Some(l) = cell.secs.get() {
            return Some(*l);
        }
        let l = decoder(bytes).ok().and_then(length_of)?;
        let _ = cell.secs.set(l);
        Some(l)
    }

    /// Keys of sounds that reached their end (not looped) since the last call, for
    /// Sound.Ended. Finished sounds are dropped, so they read as stopped afterwards.
    pub fn poll_finished(&mut self) -> Vec<u64> {
        self.follow_device();
        let now = rustudio_core::sim_clock::now();
        let mut done: Vec<u64> = self
            .sounds
            .iter()
            .filter(|(_, s)| s.finished(now))
            .map(|(k, _)| *k)
            .collect();
        done.sort_unstable();
        for k in &done {
            self.sounds.remove(k);
            self.routes.remove(k);
        }
        // A slow device may have missed OPEN_WAIT. Rejoin the live timeline
        // when it opens, including when another sound picked up the mixer.
        if matches!(self.out, Output::Opening { waited: true, .. } | Output::Ready { .. })
            && self.sounds.values().any(|s| s.player.is_none())
            && self.mixer().is_some()
        {
            let pending: Vec<_> = self.sounds.iter()
                .filter_map(|(&k, s)| s.player.is_none().then_some(k))
                .collect();
            let mut pushed = false;
            for key in pending {
                let old = self.sounds.remove(&key).unwrap();
                let position = old.position(now);
                let wraps = old.clock_wraps(now);
                if self.play_inner(key, old.bytes, old.volume, old.speed, old.looped, position, old.region, old.paused).is_ok() {
                    let s = self.sounds.get_mut(&key).unwrap();
                    s.wraps = wraps;
                    s.wraps_reported = old.wraps_reported;
                    if let Some(ctl) = &s.ctl {
                        ctl.loops.store(wraps, Ordering::Relaxed);
                    }
                    s.apply();
                } else {
                    self.routes.remove(&key);
                    done.push(key);
                    pushed = true;
                }
            }
            if pushed {
                done.sort_unstable();
            }
        }
        done
    }

    /// Each newly completed wrap, as (sound key, cumulative loop count).
    /// The decoder counts wraps with a device, and the clock counts in silent mode.
    pub fn looped_since_poll(&mut self) -> Vec<(u64, u64)> {
        self.looped_at(rustudio_core::sim_clock::now())
    }

    fn looped_at(&mut self, now: Instant) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for (k, s) in self.sounds.iter_mut() {
            let total = match &s.ctl {
                Some(c) => c.loops.load(Ordering::Relaxed),
                None => s.clock_wraps(now),
            };
            if total > s.wraps_reported {
                out.extend((s.wraps_reported + 1..=total).map(|count| (*k, count)));
                s.wraps_reported = total;
            }
        }
        out.sort_unstable();
        out
    }

    /// How many sounds are playing now (measurement).
    pub fn playing_count(&self) -> usize {
        let now = rustudio_core::sim_clock::now();
        self.sounds
            .values()
            .filter(|s| !s.paused && !s.finished(now))
            .count()
    }

    pub fn stop_all(&mut self) {
        self.sounds.clear();
        self.routes.clear();
        for bus in self.buses.values() {
            bus.stop.store(true, Ordering::Relaxed);
        }
        self.buses.clear();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::thread::sleep;

    /// 16-bit mono PCM WAV of `secs` seconds (a quiet square wave).
    pub(crate) fn wav(secs: f64, rate: u32) -> Arc<Vec<u8>> {
        let n = (secs * rate as f64).round() as u32;
        let data_len = n * 2;
        let mut b = Vec::with_capacity(44 + data_len as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
        b.extend_from_slice(&2u16.to_le_bytes()); // block align
        b.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..n {
            let v: i16 = if (i / 20) % 2 == 0 { 3000 } else { -3000 };
            b.extend_from_slice(&v.to_le_bytes());
        }
        Arc::new(b)
    }

    /// Laser Tag's blaster clips (Ogg Vorbis): TimeLength / Ended stop at the
    /// last page's granule position like Studio, not after the padded packet.
    #[test]
    fn ogg_vorbis_stops_at_the_last_granule() {
        let b = Arc::new(include_bytes!("../../../tests/fixtures/tail-padded-22050.ogg").to_vec());
        assert_eq!(ogg_vorbis_frames(&b), Some(2212));
        let p = decode_pcm(&b).expect("decode");
        assert_eq!(p.rate, 22050);
        assert_eq!(p.chans[0].len(), 2212, "ffprobe duration_ts of the fixture");
        assert_eq!(ogg_vorbis_frames(&wav(0.1, 8000)), None);
    }

    /// The Audio* graph feeds the device on the device's clock: a device
    /// pulling 10 ms periods while game frames arrive every 7..33 ms (and
    /// once after a 150 ms stall) never runs dry except during the stall, and
    /// the graph's time stays locked to the device's (the stall is rendered
    /// and dropped, not played late).
    #[test]
    fn graph_feed_follows_the_device_clock() {
        let rate = dsp::RATE as usize;
        let (mut queued, mut starved, mut fed) = (0usize, 0usize, false);
        let (mut rendered, mut played, mut dry_outside_stall) = (0usize, 0usize, 0usize);
        let mut device_t = 0.0f64;
        let mut t = 0.0f64;
        let mut last = None::<f64>;
        let mut peak = 0.0f64;
        let mut k = 0u32;
        while t < 10.0 {
            // Next game frame: a fixed pseudo-random 7..33 ms, one 150 ms stall at 5 s.
            k = k.wrapping_mul(1103515245).wrapping_add(12345);
            let dt = if (5.0..5.02).contains(&t) { 0.150 } else { 0.007 + (k >> 16) as f64 % 26.0 / 1000.0 };
            let stall = dt > 0.1;
            t += dt;
            // The device takes 480-frame periods up to now.
            while device_t + 0.01 <= t {
                device_t += 0.01;
                let take = queued.min(480);
                queued -= take;
                let dry = 480 - take;
                starved += dry;
                if !stall && fed {
                    dry_outside_stall += dry;
                }
                played += 480;
            }
            let frame = last.map_or(0.0, |l| t - l);
            peak = graph_peak(peak, frame);
            last = Some(t);
            let (drop, keep) = graph_fill(queued, std::mem::take(&mut starved), fed, frame, peak);
            rendered += drop + keep;
            queued += keep;
            fed = true;
        }
        assert_eq!(dry_outside_stall, 0, "device ran dry between frames");
        // Graph time = device time + what's queued (≤ the latency cap).
        let ahead = rendered as f64 - played as f64;
        assert!(ahead >= 0.0 && ahead <= GRAPH_LATENCY_CAP * rate as f64, "graph {ahead} frames ahead of the device");
    }

    #[test]
    fn audio_length_of_wav() {
        let l = Audio::length(&wav(0.5, 8000)).expect("length");
        assert!((l - 0.5).abs() < 0.01, "{l}");
        assert_eq!(Audio::length(b"not audio at all, just text"), None);
        assert_eq!(Audio::length(&[]), None);
    }

    #[test]
    fn audio_rejects_garbage() {
        let mut a = Audio::silent();
        let err = a.play(
            1,
            Arc::new(b"<html>403 Forbidden</html>".to_vec()),
            0.5,
            1.0,
            false,
            0.0,
            Region::default(),
        );
        let err = err.unwrap_err();
        assert!(err.contains("cannot decode"), "{err}");
        assert!(err.contains("HTML"), "{err}");
        assert!(a
            .play(
                1,
                Arc::new(Vec::new()),
                0.5,
                1.0,
                false,
                0.0,
                Region::default()
            )
            .is_err());
        assert!(!a.is_playing(1));
    }

    #[test]
    fn audio_env_disables_output() {
        std::env::set_var("RUSTUDIO_NO_AUDIO", "1");
        let a = Audio::new();
        assert!(!a.available());
        assert!(!Audio::silent().available());
    }

    #[test]
    fn audio_silent_play_pause_resume_finish() {
        let mut a = Audio::silent();
        a.play(7, wav(0.3, 8000), 0.5, 1.0, false, 0.0, Region::default())
            .unwrap();
        assert!(a.is_playing(7));
        sleep(Duration::from_millis(60));
        a.pause(7);
        let p = a.position(7);
        assert!(p > 0.04 && p < 0.3, "{p}");
        assert!(!a.is_playing(7));
        sleep(Duration::from_millis(400)); // well past the length, but paused
        assert_eq!(a.position(7), p);
        assert!(a.poll_finished().is_empty());
        a.resume(7);
        assert!(a.is_playing(7));
        sleep(Duration::from_millis(350));
        assert!(!a.is_playing(7));
        assert!((a.position(7) - 0.3).abs() < 0.01);
        assert_eq!(a.poll_finished(), vec![7]);
        assert!(a.poll_finished().is_empty()); // reported once
        assert_eq!(a.position(7), 0.0);
    }

    #[test]
    fn audio_silent_start_speed_stop() {
        let mut a = Audio::silent();
        // Starts 0.25 s into a 0.3 s sound at double speed: ends after ~25 ms.
        a.play(1, wav(0.3, 8000), 1.0, 2.0, false, 0.25, Region::default())
            .unwrap();
        assert!(a.position(1) >= 0.25);
        a.play(2, wav(1.0, 8000), 1.0, 1.0, false, 0.0, Region::default())
            .unwrap();
        sleep(Duration::from_millis(80));
        assert_eq!(a.poll_finished(), vec![1]);
        a.stop(2);
        assert!(!a.is_playing(2));
        assert_eq!(a.position(2), 0.0);
        assert!(a.poll_finished().is_empty());
        // Restart keeps one entry per key.
        a.play(3, wav(1.0, 8000), 1.0, 1.0, false, 0.0, Region::default())
            .unwrap();
        a.play(3, wav(1.0, 8000), 1.0, 1.0, false, 0.5, Region::default())
            .unwrap();
        assert!(a.position(3) >= 0.5 && a.position(3) < 0.9);
        a.stop_all();
        assert!(!a.is_playing(3));
    }

    #[test]
    fn audio_silent_loop_and_unloop() {
        let mut a = Audio::silent();
        a.play(5, wav(0.1, 8000), 0.5, 1.0, true, 0.0, Region::default())
            .unwrap();
        let start = a.sounds[&5].anchor;
        let first_poll = start + Duration::from_millis(250);
        assert!(a.is_playing(5));
        assert!(a.position(5) < 0.1);
        assert_eq!(a.looped_at(first_poll), vec![(5, 1), (5, 2)]);
        assert!(a.looped_at(first_poll).is_empty());
        assert_eq!(a.looped_at(start + Duration::from_millis(350)), vec![(5, 3)]);
        assert!(a.poll_finished().is_empty());
        a.set_looped(5, false);
        a.sounds.get_mut(&5).unwrap().anchor -= Duration::from_millis(150);
        assert_eq!(a.poll_finished(), vec![5]);
    }

    #[test]
    fn audio_volume_mapping() {
        assert_eq!(volume_gain(0.0), 0.0);
        assert_eq!(volume_gain(-1.0), 0.0);
        assert_eq!(volume_gain(f32::NAN), 0.0);
        assert_eq!(volume_gain(0.5), 0.5);
        assert_eq!(volume_gain(1.0), 1.0);
        assert_eq!(volume_gain(10.0), 10.0);
        assert_eq!(volume_gain(50.0), 50.0);
    }

    /// Drives the real rodio path with an in-memory mixer instead of a sound card.
    #[test]
    fn audio_nested_bus_gain_and_live_pan() {
        let (m, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut a = Audio::with_mixer(m);
        let groups = vec![
            (
                10,
                Settings {
                    gain: 0.5,
                    ..Default::default()
                },
            ),
            (
                11,
                Settings {
                    gain: 0.25,
                    ..Default::default()
                },
            ),
        ];
        a.configure(
            1,
            groups.clone(),
            Settings {
                pan: Some(1.),
                ..Default::default()
            },
        );
        a.play(1, wav(1., dsp::RATE), 1., 1., true, 0., Region::default())
            .unwrap();
        let mut peak = 0f32;
        for _ in 0..2000 {
            let l = out.next().unwrap();
            let r = out.next().unwrap();
            assert!(l.abs() < 1e-6, "left={l} right={r}");
            peak = peak.max(r.abs());
        }
        assert!(peak > 0.001 && peak < 0.126, "{peak}");
        a.configure(
            1,
            groups,
            Settings {
                pan: Some(-1.),
                ..Default::default()
            },
        );
        for _ in 0..1000 {
            out.next();
        }
        let mut left = 0f32;
        for _ in 0..1000 {
            left = left.max(out.next().unwrap().abs());
            assert!(out.next().unwrap().abs() < 1e-6);
        }
        assert!(left > 0.001);
    }

    #[test]
    fn audio_late_device_resumes_live_sounds_only() {
        let (tx, rx) = mpsc::channel();
        let mut a = Audio::silent();
        a.out = Output::Opening { rx, waited: true };
        for key in 1..=3 {
            a.play(key, wav(2.0, 8000), 0.5, 1.0, true, 0.5, Region::default()).unwrap();
        }
        a.pause(2);
        a.stop(3);
        assert!(a.poll_finished().is_empty());
        assert!(a.sounds[&1].player.is_none());
        let (mixer, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(), SampleRate::new(dsp::RATE).unwrap(),
        );
        assert!(tx.send(Ok(mixer)).is_ok());
        assert!(a.poll_finished().is_empty());
        assert!(a.sounds[&1].player.is_some());
        assert!(a.position(1) >= 0.5);
        assert!(a.sounds[&2].paused);
        assert!(!a.sounds.contains_key(&3));
        assert!(out.by_ref().take(2048).any(|v| v.abs() > 0.001));
    }

    /// A compressor with a SideChain turns its sound down by how loud the
    /// other one is, whatever its own level, and lets go when that stops.
    #[test]
    fn audio_side_chain_ducks_under_another_sound() {
        let (mixer, mut out) = rodio::mixer::mixer(ChannelCount::new(2).unwrap(), SampleRate::new(dsp::RATE).unwrap());
        let mut a = Audio::with_mixer(mixer);
        let sound = |meter: u64, pan: f32, effects| Settings { pan: Some(pan), meter: Some(meter), effects, gain: 1.0 };
        let duck = dsp::Effect {
            id: 1,
            kind: "CompressorSoundEffect".into(),
            p: vec![-40.0, 40.0, 0.01, 0.01, 0.0],
            side: Some(7702),
        };
        // The music on the left, the voice on the right.
        for (key, effects, pan) in [(7701, vec![duck], -1.0), (7702, vec![], 1.0)] {
            a.configure(key, vec![], sound(key, pan, effects));
            let secs = if key == 7702 { 0.5 } else { 3.0 };
            a.play(key, wav(secs, 8000), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        }
        let mut left = |secs: f64| -> f32 {
            let block: Vec<f32> = out.by_ref().take((secs * 48000.0) as usize * 2).collect();
            block.chunks(2).skip(block.len() / 4).map(|f| f[0].abs()).fold(0.0, f32::max)
        };
        let ducked = left(0.4);
        left(0.4);
        let free = left(0.4);
        assert!(free > 0.02 && ducked < free * 0.2, "{ducked} while the voice plays, {free} after");
    }

    /// An unplugged device leaves the sounds running silently, and the next
    /// one plays them from where they are, through their group again.
    #[test]
    fn audio_moves_to_the_next_device() {
        let speakers = || rodio::mixer::mixer(ChannelCount::new(2).unwrap(), SampleRate::new(dsp::RATE).unwrap());
        let loud = |out: &mut rodio::mixer::MixerSource| out.by_ref().take(4096).any(|v| v.abs() > 0.001);
        let (tx, rx) = mpsc::channel();
        let mut a = Audio::silent();
        a.out = Output::Opening { rx, waited: true };
        let (first, mut first_out) = speakers();
        tx.send(Ok(first)).unwrap();
        a.play(1, wav(2.0, 8000), 0.5, 1.0, true, 0.5, Region::default()).unwrap();
        let group = |gain: f32| vec![(7, Settings { gain, ..Default::default() })];
        a.configure(1, group(1.0), Settings::default());
        assert!(loud(&mut first_out));
        tx.send(Err("unplugged".into())).unwrap();
        assert!(a.poll_finished().is_empty());
        assert!(a.sounds[&1].player.is_none() && a.is_playing(1) && !a.available());
        let (next, mut next_out) = speakers();
        tx.send(Ok(next)).unwrap();
        assert!(a.poll_finished().is_empty());
        a.configure(1, group(1.0), Settings::default());
        assert!(a.position(1) >= 0.5 && loud(&mut next_out));
        a.configure(1, group(0.0), Settings::default());
        next_out.by_ref().take(9600).for_each(drop);
        assert!(!loud(&mut next_out), "its group still turns it down");
    }

    #[test]
    fn audio_device_path_with_test_mixer() {
        let rate = 8000u32;
        let (mixer, mut out) = rodio::mixer::mixer(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(rate).unwrap(),
        );
        let mut a = Audio::with_mixer(mixer);
        assert!(a.available());
        a.play(1, wav(0.05, rate), 0.5, 1.0, false, 0.0, Region::default())
            .unwrap();
        a.play(2, wav(0.05, rate), 0.5, 1.0, true, 0.0, Region::default())
            .unwrap();
        assert!(a.is_playing(1) && a.is_playing(2));
        let mut loud = 0usize;
        for _ in 0..(rate as usize / 4) {
            if out.next().is_some_and(|s| s.abs() > 0.01) {
                loud += 1;
            }
        }
        assert!(loud > 0, "mixer produced only silence");
        // Sound 1 drained from the device even though its clock has barely moved.
        assert_eq!(a.poll_finished(), vec![1]);
        assert!(a.is_playing(2));
        let wraps = a.looped_since_poll();
        // A quarter second of output contains four completed wraps and can
        // include a fifth if the mixer reads ahead at the boundary.
        assert!((4..=5).contains(&wraps.len()), "{wraps:?}");
        assert!(wraps.iter().copied().eq((1..=wraps.len() as u64).map(|n| (2, n))), "{wraps:?}");
        assert!(a.looped_since_poll().is_empty());
        a.stop(2);
        assert!(a.poll_finished().is_empty());
    }

    /// A clip picked out of a sheet by PlaybackRegion ends at the region's
    /// end (Place A's SoundBank), not at the end of the file.
    /// Ogg Vorbis through the device path (decoder, loop wrapper, resampler):
    /// the decoder reports a zero-length span before its first packet, which
    /// once ended every .ogg before its first sample.
    #[test]
    fn audio_ogg_vorbis_plays_on_the_device_path() {
        let ogg = Arc::new(include_bytes!("../../../tests/fixtures/tail-padded-22050.ogg").to_vec());
        let (mixer, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut a = Audio::with_mixer(mixer);
        a.play(1, ogg.clone(), 1.0, 1.0, false, 0.0, Region::default()).unwrap();
        a.play(2, ogg, 1.0, 1.0, true, 0.03, Region::default()).unwrap();
        let mut loud = 0usize;
        for _ in 0..(dsp::RATE as usize / 25) * 2 {
            if out.next().is_some_and(|s| s.abs() > 1e-4) {
                loud += 1;
            }
        }
        assert!(loud > 0, "the Ogg produced only silence");
        assert!(a.poll_finished().is_empty(), "the Ogg drained at once");
        assert!(a.is_playing(1) && a.is_playing(2));
    }

    /// The silent engine opens the same stream: an Ogg with headers and no
    /// audio fails there as it would with a device.
    #[test]
    fn audio_silent_engine_rejects_an_empty_ogg() {
        let ogg = include_bytes!("../../../tests/fixtures/tail-padded-22050.ogg");
        let pages: Vec<usize> = ogg.windows(4).enumerate().filter(|(_, w)| *w == b"OggS").map(|(i, _)| i).collect();
        // Page 0: identification header; page 1: comment + setup headers.
        let headers = Arc::new(ogg[..pages[2]].to_vec());
        let mut a = Audio::silent();
        let e = a.play(1, headers.clone(), 1.0, 1.0, false, 0.0, Region::default()).unwrap_err();
        assert!(e.starts_with("cannot decode sound"), "{e}");
        let (mixer, _out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut d = Audio::with_mixer(mixer);
        assert!(d.play(1, headers, 1.0, 1.0, false, 0.0, Region::default()).is_err());
    }

    #[test]
    fn audio_playback_region_ends_at_region_end() {
        let mut a = Audio::silent();
        let r = Region {
            play: Some((0.5, 0.6)),
            looped: None,
        };
        a.play(9, wav(2.0, 8000), 0.5, 1.0, false, 0.0, r).unwrap();
        assert!(
            (a.position(9) - 0.5).abs() < 0.02,
            "starts at the region: {}",
            a.position(9)
        );
        sleep(Duration::from_millis(150));
        assert!(!a.is_playing(9), "still playing past the region end");
        assert_eq!(a.poll_finished(), vec![9]);
        assert!(a.poll_finished().is_empty(), "Ended reported twice");
    }

    /// Looped with a LoopRegion it wraps over that span, once per pass.
    #[test]
    fn audio_loop_region_wraps_inside_region() {
        let mut a = Audio::silent();
        let r = Region {
            play: Some((0.5, 0.6)),
            looped: Some((0.5, 0.6)),
        };
        a.play(4, wav(2.0, 8000), 0.5, 1.0, true, 0.0, r).unwrap();
        sleep(Duration::from_millis(250));
        let p = a.position(4);
        assert!((0.5..0.6).contains(&p), "position {p} left the loop region");
        let w = a.looped_since_poll();
        assert!(w.starts_with(&[(4, 1), (4, 2)]), "{w:?}");
        assert!(a.is_playing(4));
        assert!(a.poll_finished().is_empty());
    }

    /// The decoder side: a region yields exactly its samples; looped, it
    /// wraps back to the loop start and counts each wrap.
    #[test]
    fn audio_loop_source_respects_regions() {
        let bytes = wav(2.0, 8000);
        let make = |looped: bool, region: Region| {
            let mut dec = decoder(&bytes).unwrap();
            let rate = dec.sample_rate().get() as f64;
            let channels = dec.channels().get() as u64;
            let per_sec = rate * channels as f64;
            let start = region.play_range().map_or(0.0, |r| r.0);
            let pos = seek_to(&mut dec, start);
            let ctl = Arc::new(Ctl {
                looped: AtomicBool::new(looped),
                loops: AtomicU64::new(0),
            });
            (
                LoopSource {
                    inner: dec,
                    bytes: bytes.clone(),
                    ctl: ctl.clone(),
                    region,
                    pos,
                    rate,
                    channels,
                },
                ctl,
                per_sec,
            )
        };
        let r = Region {
            play: Some((0.5, 0.6)),
            looped: None,
        };
        let (src, _, per_sec) = make(false, r);
        let n = src.count() as f64;
        assert!(
            (n - 0.1 * per_sec).abs() <= 2.0,
            "{n} samples for a 0.1 s region"
        );
        let (src, ctl, per_sec) = make(true, r);
        let n = src.take((0.35 * per_sec) as usize).count();
        assert_eq!(n, (0.35 * per_sec) as usize);
        assert_eq!(
            ctl.loops.load(Ordering::Relaxed),
            3,
            "3 wraps in 0.35 s of a 0.1 s loop"
        );
    }

    /// Stereo WAV with constant +0.25 on L and -0.5 on R for channel-alignment testing.
    fn stereo_wav(secs: f64, rate: u32) -> Arc<Vec<u8>> {
        let n = (secs * rate as f64).round() as u32;
        let data_len = n * 4;
        let mut b = Vec::with_capacity(44 + data_len as usize);
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        let l: i16 = 8192;
        let r: i16 = -16384;
        for _ in 0..n {
            b.extend_from_slice(&l.to_le_bytes());
            b.extend_from_slice(&r.to_le_bytes());
        }
        Arc::new(b)
    }

    #[test]
    fn audio_loop_source_stereo_wrap_preserves_channels() {
        let bytes = stereo_wav(1.0, 8000);
        let mut dec = decoder(&bytes).unwrap();
        let rate = dec.sample_rate().get() as f64;
        let channels = dec.channels().get() as u64;
        // Choose a region end whose raw `e * rate * channels` would be odd (0.0100625 * 16000 = 161).
        let region = Region {
            play: Some((0.0, 0.0100625)),
            looped: Some((0.0, 0.0100625)),
        };
        let pos = seek_to(&mut dec, 0.0);
        let ctl = Arc::new(Ctl {
            looped: AtomicBool::new(true),
            loops: AtomicU64::new(0),
        });
        let mut src = LoopSource {
            inner: dec,
            bytes,
            ctl: ctl.clone(),
            region,
            pos,
            rate,
            channels,
        };
        for frame in 0..400 {
            let l = src.next().unwrap();
            let r = src.next().unwrap();
            assert!(
                l > 0.1 && r < -0.2,
                "stereo channels swapped at frame {frame}: L={l} R={r}"
            );
        }
        assert!(ctl.loops.load(Ordering::Relaxed) >= 4);
    }

    #[test]
    fn audio_mono_constant_power_and_centered_3d_matches_2d() {
        let (m, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut a = Audio::with_mixer(m);
        // 2D mono sound: constant-power upmix is s / sqrt(2) per channel (~0.0647).
        a.play(1, wav(0.5, dsp::RATE), 1.0, 1.0, false, 0.0, Region::default())
            .unwrap();
        let mut peak_2d = 0.0f32;
        for _ in 0..512 {
            peak_2d = peak_2d.max(out.next().unwrap().abs());
            let _ = out.next().unwrap();
        }
        let expected = (3000.0 / 32768.0) * FRAC_1_SQRT_2;
        assert!(
            (peak_2d - expected).abs() < 0.002,
            "2D mono peak {peak_2d} should match constant-power {expected}"
        );
        a.stop(1);
        // Drain past rodio::Player's 5 ms (480 stereo samples) PeriodicAccess poll so voice 1 stops.
        for _ in 0..1024 {
            let _ = out.next();
        }
        // Centered 3D mono sound (pan = 0.0) should match 2D level (0 dB difference).
        a.configure(
            2,
            vec![],
            Settings {
                gain: 1.0,
                pan: Some(0.0),
                effects: vec![], meter: None },
        );
        a.play(2, wav(0.5, dsp::RATE), 1.0, 1.0, false, 0.0, Region::default())
            .unwrap();
        let mut peak_3d = 0.0f32;
        for _ in 0..512 {
            peak_3d = peak_3d.max(out.next().unwrap().abs());
            let _ = out.next().unwrap();
        }
        assert!(
            (peak_3d - peak_2d).abs() < 0.002,
            "centered 3D mono peak {peak_3d} should match 2D {peak_2d}"
        );
    }

    #[test]
    fn audio_master_limiter_and_bus_reparent_cleanup() {
        let (m, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut a = Audio::with_mixer(m);
        // 4 overlapping voices at Volume = 5.0 would sum well past 1.0 without limiting.
        for key in 1..=4 {
            a.play(key, wav(0.5, dsp::RATE), 5.0, 1.0, false, 0.0, Region::default())
                .unwrap();
        }
        let mut peak = 0.0f32;
        for _ in 0..1024 {
            peak = peak.max(out.next().unwrap().abs());
        }
        assert!(
            peak > 0.5 && peak <= dsp::LIMITER_CEILING + 1e-4,
            "master limiter must prevent clipping: peak={peak}"
        );
        a.stop_all();
        assert!(a.buses.is_empty());

        // Bus topology change: attach SoundGroup 20 under AmbientReverb 10, then turn AmbientReverb off.
        let amb = (
            10,
            Settings {
                gain: 1.0,
                pan: None,
                effects: vec![dsp::Effect {
                    id: 99,
                    kind: "ReverbSoundEffect".into(),
                    p: vec![2.0, 1.0, 1.0, -6.0, 0.0], side: None }], meter: None },
        );
        let grp = (20, Settings { gain: 0.5, pan: None, effects: vec![], meter: None });
        a.configure(7, vec![amb, grp.clone()], Settings::default());
        assert_eq!(a.buses[&20].parent, 10);
        // Disable AmbientReverb: group 20 reparents to master (0) and unused reverb bus 10 is retired.
        a.configure(7, vec![grp], Settings::default());
        assert_eq!(a.buses[&20].parent, 0);
        assert!(!a.buses.contains_key(&10), "unused AmbientReverb bus must be pruned");
        a.stop_all();
        assert!(a.buses.is_empty(), "stop_all must retire all buses");
    }

    #[test]
    fn pcm_cache_hits_supports_overlapping_plays_and_preserves_timing_and_regions() {
        let ogg = Arc::new(include_bytes!("../../../tests/fixtures/tail-padded-22050.ogg").to_vec());
        let (mixer, mut out) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut a = Audio::with_mixer(mixer);

        // First play misses and populates the PCM cache; repeated and overlapping
        // plays (same Arc and cloned identical bytes) must hit O(1).
        a.play(1, ogg.clone(), 0.8, 1.0, false, 0.0, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.misses, 1);
        assert_eq!(a.pcm_cache.hits, 0);
        let len1 = a.length_cached(&ogg).expect("cached length");
        assert!((len1 - (2212.0 / 22050.0)).abs() < 0.002, "len1={len1}");

        // Overlapping simultaneous play with non-zero start + looped, plus cloned Arc.
        let ogg_clone = Arc::new((*ogg).clone());
        a.play(2, ogg.clone(), 0.6, 1.25, true, 0.03, Region::default()).unwrap();
        a.play(3, ogg_clone, 0.5, 1.0, false, 0.02, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.misses, 1);
        assert_eq!(a.pcm_cache.hits, 2);
        assert!(a.is_playing(1) && a.is_playing(2) && a.is_playing(3));
        assert!(a.position(2) >= 0.03);
        assert!(a.position(3) >= 0.02);

        // Pull 0.25 s of stereo 48 kHz output: non-looped keys 1 & 3 drain cleanly,
        // looped key 2 keeps playing and records wraps.
        let mut loud = 0usize;
        for _ in 0..(dsp::RATE as usize / 4) * 2 {
            if out.next().is_some_and(|s| s.abs() > 1e-4) {
                loud += 1;
            }
        }
        assert!(loud > 0, "cached PCM voice produced only silence");
        let done = a.poll_finished();
        assert!(done.contains(&1) && done.contains(&3), "expected 1 and 3 finished, got {done:?}");
        assert!(a.is_playing(2), "looped cached voice must keep playing");
        let wraps = a.looped_since_poll();
        assert!(!wraps.is_empty(), "looped cached voice must report wraps");

        // Region clamping & wrapping on PcmLoopSource directly.
        let wav_buf = wav(1.0, 8000);
        let dec = decoder(&wav_buf).unwrap();
        let DecodeShort::Cached(pcm) =
            try_decode_short_pcm(&wav_buf, dec, PCM_CACHE_MAX_SECS, PCM_CACHE_MAX_ENTRY_BYTES).unwrap()
        else {
            panic!("1 s wav must fit in PCM cache");
        };
        let r = Region {
            play: Some((0.2, 0.3)),
            looped: None,
        };
        let ctl_once = Arc::new(Ctl {
            looped: AtomicBool::new(false),
            loops: AtomicU64::new(0),
        });
        let n_once = PcmLoopSource::new(&pcm, 0.2, ctl_once, r).count();
        let expected_samples = (0.1 * dsp::RATE as f64 * 2.0) as usize;
        assert!(
            n_once.abs_diff(expected_samples) <= 4,
            "region samples {n_once} vs expected {expected_samples}"
        );
        let ctl_loop = Arc::new(Ctl {
            looped: AtomicBool::new(true),
            loops: AtomicU64::new(0),
        });
        let take_n = (0.35 * dsp::RATE as f64 * 2.0) as usize;
        let pulled = PcmLoopSource::new(&pcm, 0.2, ctl_loop.clone(), r).take(take_n).count();
        assert_eq!(pulled, take_n);
        assert_eq!(ctl_loop.loops.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn pcm_cache_evicts_lru_within_budget_and_skips_oversized_tracks() {
        let mut a = Audio::silent();
        // Tight 200 KiB total cache cap and 1.0 s max duration for deterministic testing.
        a.pcm_cache = PcmCache::with_limits(200 * 1024, 150 * 1024, 1.0);

        // Oversized track (> 1.0 s) must skip PCM caching and stream cleanly.
        let long_bgm = wav(1.5, 8000);
        a.play(10, long_bgm.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.total_bytes, 0, "oversized track must not consume PCM cache");
        assert_eq!(a.pcm_cache.stream_only_marks, 1);
        assert!(a.is_playing(10));
        // Second play of the oversized track hits StreamOnly without re-attempting PCM decode.
        a.play(11, long_bgm, 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.misses, 1);
        assert_eq!(a.pcm_cache.total_bytes, 0);

        // Three distinct 0.25 s clips (~96 KiB decoded stereo 48 kHz each) exceed the 200 KiB cap:
        // clip 1 is touched again so clip 2 becomes the LRU victim when clip 3 is inserted.
        let s1 = wav(0.25, 8000);
        let mut s2_raw = (*wav(0.25, 8000)).clone();
        s2_raw[44] ^= 0x55;
        let s2 = Arc::new(s2_raw);
        let mut s3_raw = (*wav(0.25, 8000)).clone();
        s3_raw[44] ^= 0xaa;
        let s3 = Arc::new(s3_raw);

        a.play(1, s1.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        a.play(2, s2.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert!(a.pcm_cache.total_bytes <= 200 * 1024);
        // Touch s1 so s2 is LRU.
        a.play(3, s1.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        let hits_before = a.pcm_cache.hits;
        a.play(4, s3.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert!(a.pcm_cache.total_bytes <= 200 * 1024, "cache exceeded budget: {}", a.pcm_cache.total_bytes);
        assert!(a.pcm_cache.evictions >= 1, "expected LRU eviction");

        // s1 must still be cached (hit), while evicted s2 misses when replayed.
        a.play(5, s1, 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.hits, hits_before + 1, "MRU s1 must remain cached");
        let misses_before = a.pcm_cache.misses;
        a.play(6, s2, 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        assert_eq!(a.pcm_cache.misses, misses_before + 1, "LRU s2 must have been evicted");
    }

    #[test]
    fn pcm_cache_repeated_ogg_play_microbenchmark() {
        let ogg = Arc::new(include_bytes!("../../../tests/fixtures/tail-padded-22050.ogg").to_vec());
        const ITERS: u64 = 50;

        // Baseline: uncached (streaming decode path: max_secs = 0.0 forces StreamOnly).
        let (mixer_uncached, _out_u) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut uncached = Audio::with_mixer(mixer_uncached);
        uncached.pcm_cache = PcmCache::with_limits(0, 0, 0.0);
        let t_uncached = Instant::now();
        for i in 0..ITERS {
            uncached.play(100 + i, ogg.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        }
        let uncached_us = t_uncached.elapsed().as_micros();
        uncached.stop_all();

        // Cached: 1 warm-up play + 50 cached plays.
        let (mixer_cached, _out_c) = rodio::mixer::mixer(
            ChannelCount::new(2).unwrap(),
            SampleRate::new(dsp::RATE).unwrap(),
        );
        let mut cached = Audio::with_mixer(mixer_cached);
        cached.play(0, ogg.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        let t_cached = Instant::now();
        for i in 0..ITERS {
            cached.play(100 + i, ogg.clone(), 0.5, 1.0, false, 0.0, Region::default()).unwrap();
        }
        let cached_us = t_cached.elapsed().as_micros();
        assert_eq!(cached.pcm_cache.misses, 1);
        assert_eq!(cached.pcm_cache.hits, ITERS);
        eprintln!(
            "audio pcm_cache bench ({ITERS} OGG plays): uncached={uncached_us}us ({:.1}us/play) vs cached={cached_us}us ({:.1}us/play), speedup={:.1}x",
            uncached_us as f64 / ITERS as f64,
            cached_us as f64 / ITERS as f64,
            uncached_us as f64 / cached_us.max(1) as f64,
        );
        assert!(
            cached_us < uncached_us,
            "cached OGG plays ({cached_us}us) should be faster than uncached ({uncached_us}us)"
        );
        cached.stop_all();
    }
}

/// Decoded audio for the Audio* graph (media domain): every channel at the
/// file's own rate, f32.
pub struct Pcm {
    pub rate: u32,
    pub chans: Vec<Vec<f32>>,
}

impl Pcm {
    pub fn len_secs(&self) -> f64 {
        self.chans.first().map_or(0.0, |c| c.len() as f64 / self.rate.max(1) as f64)
    }

    pub fn bytes(&self) -> usize {
        self.chans
            .iter()
            .map(|c| c.capacity().saturating_mul(std::mem::size_of::<f32>()))
            .sum()
    }
}

/// Probes an audio asset's duration in seconds without retaining decoded PCM
/// samples in RAM. Ogg Vorbis reads the last page's granule position plus the
/// header sample rate; WAV/FLAC/MP3-with-Xing read container metadata; raw
/// streams without headers count samples in O(1) memory.
pub fn probe_duration_secs(bytes: &Arc<Vec<u8>>) -> Result<f64, String> {
    let dec = decoder(bytes)?;
    if let Some(frames) = ogg_vorbis_frames(bytes) {
        let rate = dec.sample_rate().get().max(1) as f64;
        return Ok(frames as f64 / rate);
    }
    Ok(length_of(dec).unwrap_or(0.0))
}

/// Decodes a whole asset (Ogg / MP3 / WAV / FLAC) to planar f32.
pub fn decode_pcm(bytes: &Arc<Vec<u8>>) -> Result<Pcm, String> {
    let mut d = PcmDecode::new(bytes)?;
    while !d.advance(usize::MAX) {}
    Ok(d.finish())
}

/// `decode_pcm` a slice at a time: the browser has no thread to do it on.
pub struct PcmDecode {
    dec: Dec,
    rate: u32,
    chans: Vec<Vec<f32>>,
    /// Where an Ogg Vorbis stream ends, in frames.
    end: Option<usize>,
}

impl PcmDecode {
    pub fn new(bytes: &Arc<Vec<u8>>) -> Result<PcmDecode, String> {
        let dec = decoder(bytes)?;
        let rate = dec.sample_rate().get();
        let end = ogg_vorbis_frames(bytes);
        // What the headers say, but no more than an 8 kbit/s file of this
        // size holds: they can claim anything.
        let frames = end
            .or_else(|| dec.total_duration().map(|d| (d.as_secs_f64() * rate as f64).ceil() as usize))
            .unwrap_or(0)
            .min(bytes.len().saturating_mul(64));
        let chans = (0..dec.channels().get()).map(|_| Vec::with_capacity(frames)).collect();
        Ok(PcmDecode { dec, rate, chans, end })
    }

    /// Decodes up to `frames` more frames; true once there are no more.
    pub fn advance(&mut self, frames: usize) -> bool {
        for _ in 0..frames {
            for c in &mut self.chans {
                let Some(s) = self.dec.next() else { return true };
                c.push(s);
            }
        }
        false
    }

    pub fn finish(mut self) -> Pcm {
        let n = self.chans.iter().map(|c| c.len()).min().unwrap_or(0);
        let n = self.end.map_or(n, |end| n.min(end));
        for c in &mut self.chans {
            c.truncate(n);
        }
        Pcm { rate: self.rate, chans: self.chans }
    }
}

/// Ogg Vorbis: the last page's granule position is the stream's length in
/// frames; the final packet is padded past it. Studio (TimeLength, Ended)
/// and ffmpeg stop there, lewton returns the padded packet whole (MagIn of
/// the Laser Tag blaster: 24448 frames, lewton 25027, 6 ms too long).
fn ogg_vorbis_frames(b: &[u8]) -> Option<usize> {
    let head = &b[..b.len().min(256)];
    if !b.starts_with(b"OggS") || !head.windows(7).any(|w| w == b"\x01vorbis") {
        return None;
    }
    // The last page of the first logical stream: the decoder plays only that
    // one, and a chained file's later streams count at their own rates.
    let serial = b.get(14..18)?;
    let mut end = b.len();
    while let Some(i) = b[..end].windows(4).rposition(|w| w == b"OggS") {
        if b.get(i + 14..i + 18) == Some(serial) {
            let g = i64::from_le_bytes(b.get(i + 6..i + 14)?.try_into().ok()?);
            if g != -1 {
                return (g > 0).then_some(g as usize);
            }
        }
        end = i;
    }
    None
}

/// How far ahead of the device the graph renders: at least FMOD's default
/// mixer buffer (4 × 1024 frames at 48 kHz, 85 ms; Roblox's mixer is FMOD),
/// so an ordinary hitch (equipping spawns a viewmodel: ~90 ms frames) plays
/// through, and 1.5× the longest recent game frame when frames are slower,
/// up to 200 ms (a longer stall is rendered and dropped instead). The recent
/// peak decays over about a second, so the render-ahead (and with it when
/// Ended fires) stays steady through ordinary jitter.
pub const GRAPH_LATENCY: f64 = 4.0 * 1024.0 / 48000.0;
pub(crate) const GRAPH_LATENCY_CAP: f64 = 0.2;
/// The longest stall made up for by rendering and dropping (and the queue's
/// bound when the device stalls).
pub(crate) const GRAPH_LATENCY_MAX: f64 = 0.25;

/// The recent peak frame time: jumps to a longer frame, decays ~2 %/frame.
pub(crate) fn graph_peak(peak: f64, frame: f64) -> f64 {
    (peak * 0.98).max(frame.min(1.0))
}

/// [`GraphFeed::demand`]'s arithmetic: `queued` frames waiting, `starved` frames
/// the device played from an empty queue, `frame` seconds since the last
/// call, `peak` the recent peak frame time ([`graph_peak`]).
pub(crate) fn graph_fill(queued: usize, starved: usize, fed: bool, frame: f64, peak: f64) -> (usize, usize) {
    let target = (1.5 * peak).clamp(GRAPH_LATENCY, GRAPH_LATENCY_CAP);
    let target = (target * dsp::RATE as f64) as usize;
    // A gap over a second is a new session (or a paused one), not a stall.
    let drop = if fed && frame <= 1.0 {
        starved.min((GRAPH_LATENCY_MAX * dsp::RATE as f64) as usize)
    } else {
        0
    };
    (drop, target.saturating_sub(queued))
}

#[cfg(test)]
mod pcm_loop_source_tests {
    use super::*;

    #[test]
    fn live_looped_toggle_mid_frame_preserves_stereo_channel_alignment() {
        // 4 stereo frames: Left = +1.0, Right = -1.0.
        let samples: Arc<[f32]> = Arc::from([1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0]);
        let ctl = Arc::new(Ctl {
            looped: AtomicBool::new(false),
            loops: AtomicU64::new(0),
        });
        // play_end = 8 (4 frames), loop region = frames 0..2 (samples 0..4).
        let mut src = PcmLoopSource {
            samples,
            ctl: ctl.clone(),
            pos: 4, // start at frame 2 (past loop_end=4, before play_end=8)
            play_end: 8,
            loop_start: 0,
            loop_end: 4,
        };
        // Pull Left sample of frame 2 (pos 4 -> 5, now odd!).
        assert_eq!(src.next(), Some(1.0));
        // Toggle Looped ON mid-frame while pos == 5 >= loop_end (4).
        ctl.looped.store(true, Ordering::Relaxed);
        // Must finish Right sample of frame 2 (-1.0) before wrapping to loop_start (0),
        // rather than wrapping immediately and emitting Left (+1.0) in the Right slot!
        assert_eq!(src.next(), Some(-1.0));
        assert_eq!(ctl.loops.load(Ordering::Relaxed), 0);
        // Next frame boundary wraps cleanly to loop_start=0: Left (+1.0), Right (-1.0).
        assert_eq!(src.next(), Some(1.0));
        assert_eq!(ctl.loops.load(Ordering::Relaxed), 1);
        assert_eq!(src.next(), Some(-1.0));
    }
}
