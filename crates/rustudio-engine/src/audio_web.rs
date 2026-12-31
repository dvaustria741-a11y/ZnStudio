//! Sound in the browser (`rustudio_engine::audio` there), over the page's
//! `window.__rswAudio` (web/index.html).
//!
//! A `Sound` without effects is the browser's to play: it decodes the file and
//! mixes it on its audio thread, so it plays on however long a game frame
//! takes. One with effects, on itself or on its SoundGroups, goes through the
//! desktop's mixer (audio.rs), and so does a file the browser can't decode
//! (Ogg in Safari before 18.4). The mixer and the Audio* graph run on the
//! page's thread and play as streams of samples ([`Stream`]).
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use rodio::mixer::MixerSource;
use rodio::{ChannelCount, SampleRate};
use rustudio_core::time::Instant;
use wasm_bindgen::{JsCast as _, JsValue};

use crate::audio_dsp::{MasterStage, Settings, RATE};
use crate::audio_mixer as mixer;
use crate::audio_stream::{Demand, StreamClock};
pub use crate::audio_mixer::{
    decode_pcm, master_volume, muted, probe_duration_secs, volume_gain, Pcm, PcmDecode, Region, GRAPH_LATENCY,
};

fn call(method: &str, args: &[JsValue]) -> Option<JsValue> {
    let page = js_sys::Reflect::get(&web_sys::window()?.into(), &"__rswAudio".into()).ok()?;
    let f = js_sys::Reflect::get(&page, &method.into()).ok()?.dyn_into::<js_sys::Function>().ok()?;
    f.apply(&page, &args.iter().collect::<js_sys::Array>()).ok()
}

/// (Keys go as strings: a JS number doesn't hold 64 bits.)
fn js_key(key: u64) -> JsValue {
    key.to_string().into()
}

fn call_keys(method: &str) -> Vec<u64> {
    call(method, &[])
        .and_then(|v| v.dyn_into::<js_sys::Array>().ok())
        .map(|a| a.iter().filter_map(|k| k.as_string()?.parse().ok()).collect())
        .unwrap_or_default()
}

pub fn set_muted_global(on: bool) {
    mixer::set_muted_global(on);
    call("setMuted", &[on.into()]);
}

pub fn set_master_global(v: f32) {
    mixer::set_master_global(v);
    call("setMaster", &[master_volume().into()]);
}

pub fn set_studio_main(v: f32) {
    mixer::set_studio_main(v);
    call("setStudioMain", &[v.clamp(0.0, 1.0).into()]);
}

// ------------------------------------------------------------ sample streams

/// A run of samples made here and played by the browser: the output device of
/// audio.rs. Silent until the page may make sound (its first click or key).
#[derive(Default)]
struct Stream {
    /// The page's number for it and its place on the audio clock.
    open: Option<(JsValue, StreamClock)>,
    last: Option<Instant>,
}

impl Stream {
    /// What to render for this frame, and the seconds since the last call.
    /// `None` while no audio is running: time passes in silence.
    fn demand(&mut self) -> (Option<Demand>, f64) {
        let now = Instant::now();
        let frame = self.last.replace(now).map_or(0.0, |l| (now - l).as_secs_f64());
        if self.open.is_none() {
            // (0 while the page is still loading what plays it)
            if let Some(id) = call("streamOpen", &[]).filter(|id| id.as_f64().is_some_and(|n| n > 0.0)) {
                match call("streamRate", &[]).and_then(|r| r.as_f64()).filter(|r| r.is_finite() && *r > 0.0) {
                    Some(rate) => self.open = Some((id, StreamClock::new(rate))),
                    None => {
                        call("streamClose", &[id]);
                    }
                }
            }
        }
        let demand = self.open.as_mut().and_then(|(_, clock)| {
            let now = call("streamTime", &[]).and_then(|t| t.as_f64());
            if now.is_none() {
                clock.stopped();
            }
            Some(clock.demand(now?, frame))
        });
        (demand, frame)
    }

    /// Queues 48 kHz stereo.
    fn push(&mut self, mut stereo: Vec<f32>) {
        let Some((id, clock)) = &mut self.open else { return };
        if stereo.is_empty() {
            return;
        }
        let at = clock.place(&mut stereo);
        if stereo.is_empty() {
            return;
        }
        call("streamPush", &[id.clone(), at.into(), js_sys::Float32Array::from(stereo.as_slice()).into()]);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some((id, _)) = self.open.take() {
            call("streamClose", &[id]);
        }
    }
}

struct Graph {
    stream: Stream,
    master: MasterStage,
    running: bool,
}

thread_local! {
    static GRAPH: RefCell<Graph> = RefCell::new(Graph {
        stream: Stream::default(),
        master: MasterStage::new(Arc::new(AtomicBool::new(false)), mixer::out_gain, true),
        running: false,
    });
}

/// Channels in a frame of [`GraphFeed::output`]'s samples.
pub fn graph_channels() -> usize {
    2
}

/// A session's way to the device. (The page has one stream for all.)
#[derive(Default)]
pub struct GraphFeed;

impl GraphFeed {
    /// How many frames the Audio* graph renders this game frame, as on desktop:
    /// `(drop, keep)`, or `None` while there is no audio (it runs on game time).
    pub fn demand(&mut self) -> Option<(usize, usize)> {
        GRAPH.with_borrow_mut(|g| {
            let demand = g.stream.demand().0;
            g.running = demand.is_some();
            demand.map(|d| (d.drop, d.keep))
        })
    }

    /// Queues the graph's interleaved 48 kHz stereo (see [`GraphFeed::demand`]).
    pub fn output(&mut self, stereo: &[f32], _channels: usize, _is_own_voice: bool) {
        GRAPH.with_borrow_mut(|g| {
            if g.running {
                let out = stereo.chunks_exact(2).flat_map(|f| g.master.process([f[0], f[1]])).collect();
                g.stream.push(out);
            }
        });
    }
}

// ------------------------------------------------------------------- Sounds

/// Content hash for the page's cache of decoded files (length and FNV-1a over
/// sampled bytes).
fn hash_bytes(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325 ^ (bytes.len() as u64);
    let sampled = bytes.iter().step_by((bytes.len() / 512).max(1));
    for &b in sampled.chain(bytes.iter().rev().take(32)) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:x}_{:x}", bytes.len(), h)
}

thread_local! {
    /// Files the browser failed to decode, by `hash_bytes`.
    static UNDECODABLE: RefCell<HashSet<String>> = RefCell::default();
}

/// A playing or paused sound, with what it takes to move it to the mixer.
struct Sound {
    bytes: Arc<Vec<u8>>,
    hash: String,
    volume: f32,
    speed: f32,
    looped: bool,
    region: Region,
    paused: bool,
    /// Played by the mixer rather than the browser.
    mixed: bool,
}

pub struct Audio {
    sounds: HashMap<u64, Sound>,
    /// Sounds configured with an effect. One stays with the mixer until it
    /// ends, so effects switched on and off don't make it jump.
    effects: HashSet<u64>,
    /// Meters that a compressor's SideChain listens to: what they measure
    /// goes through the mixer too.
    sides: HashSet<u64>,
    mixer: mixer::Audio,
    /// The mixer's output, from the first sound that needs it.
    out: Option<(MixerSource, Stream)>,
    local_muted: bool,
}

impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

impl Audio {
    pub fn new() -> Audio {
        Audio {
            sounds: HashMap::new(),
            effects: HashSet::new(),
            sides: HashSet::new(),
            mixer: mixer::Audio::silent(),
            out: None,
            local_muted: false,
        }
    }

    /// Start (or restart) sound `key` from `bytes` at `start` seconds.
    #[allow(clippy::too_many_arguments)]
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
        let hash = hash_bytes(&bytes);
        let mixed = self.effects.contains(&key) || UNDECODABLE.with_borrow(|u| u.contains(&hash));
        if self.sounds.remove(&key).is_some_and(|s| s.mixed != mixed) {
            if mixed {
                call("stop", &[js_key(key)]);
            } else {
                self.mixer.stop(key);
            }
        }
        let sound = Sound { bytes, hash, volume, speed, looped, region, paused: false, mixed };
        if mixed {
            self.play_mixed(key, &sound, start)?;
        } else {
            let range = |r: Option<(f64, f64)>| r.unwrap_or((-1.0, -1.0));
            let ((ps, pe), (ls, le)) = (range(region.play), range(region.looped));
            call(
                "play",
                &[
                    js_key(key),
                    js_sys::Uint8Array::from(sound.bytes.as_slice()).into(),
                    sound.hash.as_str().into(),
                    volume_gain(volume).into(),
                    speed.max(0.01).into(),
                    looped.into(),
                    start.max(0.0).into(),
                    ps.into(),
                    pe.into(),
                    ls.into(),
                    le.into(),
                ],
            );
        }
        self.sounds.insert(key, sound);
        Ok(())
    }

    fn play_mixed(&mut self, key: u64, s: &Sound, start: f64) -> Result<(), String> {
        self.open_mixer();
        self.mixer.play(key, s.bytes.clone(), s.volume, s.speed, s.looped, start, s.region)?;
        if s.paused {
            self.mixer.pause(key);
        }
        Ok(())
    }

    fn open_mixer(&mut self) {
        if self.out.is_none() {
            let (m, source) =
                rodio::mixer::mixer(ChannelCount::new(2).unwrap(), SampleRate::new(RATE).unwrap());
            self.mixer.set_output(m);
            self.out = Some((source, Stream::default()));
        }
    }

    /// Hands a browser's sound to the mixer. The mixer is heard a queue's
    /// length later, which one that `sounds` already fills in.
    fn move_to_mixer(&mut self, key: u64, sounds: bool) -> Result<(), String> {
        let Some(mut s) = self.sounds.remove(&key) else { return Ok(()) };
        let at = self.browser_position(key);
        let ahead = if sounds && !s.paused { GRAPH_LATENCY } else { 0.0 };
        call("stop", &[js_key(key), ahead.into()]);
        s.mixed = true;
        self.play_mixed(key, &s, at + ahead * s.speed as f64)?;
        self.sounds.insert(key, s);
        Ok(())
    }

    fn browser_position(&self, key: u64) -> f64 {
        call("position", &[js_key(key)]).and_then(|v| v.as_f64()).unwrap_or(0.0)
    }

    pub fn configure(&mut self, key: u64, groups: Vec<(u64, Settings)>, settings: Settings) {
        let chain = || groups.iter().map(|(_, g)| g).chain([&settings]);
        for side in chain().flat_map(|s| &s.effects).filter_map(|e| e.side) {
            self.sides.insert(side);
        }
        let effects = chain()
            .any(|s| !s.effects.is_empty() || s.meter.is_some_and(|m| self.sides.contains(&m)));
        if effects && self.effects.insert(key) {
            self.open_mixer();
        }
        let mixed = self.sounds.get(&key).map(|s| s.mixed);
        if self.effects.contains(&key) || mixed == Some(true) {
            self.mixer.configure(key, groups, settings);
            if mixed == Some(false) && self.move_to_mixer(key, true).is_err() {
                self.stop(key);
            }
            return;
        }
        let gain: f32 = groups.iter().map(|(_, g)| g.gain.max(0.0)).product();
        let gain = if self.local_muted { 0.0 } else { (settings.gain.max(0.0) * gain).clamp(0.0, 10.0) };
        call("configure", &[js_key(key), gain.into(), settings.pan.unwrap_or(0.0).into()]);
    }

    pub fn seek(&mut self, key: u64, t: f64) -> bool {
        match self.sounds.get(&key) {
            Some(s) if s.mixed => self.mixer.seek(key, t),
            Some(_) => {
                call("seek", &[js_key(key), t.max(0.0).into()]);
                true
            }
            None => false,
        }
    }

    pub fn stop(&mut self, key: u64) {
        self.effects.remove(&key);
        self.mixer.stop(key);
        if self.sounds.remove(&key).is_none_or(|s| !s.mixed) {
            call("stop", &[js_key(key)]);
        }
    }

    pub fn stop_all(&mut self) {
        self.sounds.clear();
        self.effects.clear();
        self.sides.clear();
        self.mixer.stop_all();
        call("stopAll", &[]);
    }

    pub fn set_master(&mut self, v: f32) {
        set_master_global(v);
    }

    pub fn set_muted(&mut self, on: bool) {
        set_muted_global(on);
    }

    /// Silences this instance alone (a client that isn't the one viewed); a
    /// browser's voice follows at its next `configure`.
    pub fn set_local_muted(&mut self, on: bool) {
        self.local_muted = on;
        self.mixer.set_local_muted(on);
    }

    pub fn is_local_muted(&self) -> bool {
        self.local_muted
    }

    pub fn pause(&mut self, key: u64) {
        let Some(s) = self.sounds.get_mut(&key) else { return };
        s.paused = true;
        if s.mixed {
            self.mixer.pause(key);
        } else {
            call("pause", &[js_key(key)]);
        }
    }

    pub fn resume(&mut self, key: u64) {
        let Some(s) = self.sounds.get_mut(&key) else { return };
        s.paused = false;
        if s.mixed {
            self.mixer.resume(key);
        } else {
            call("resume", &[js_key(key)]);
        }
    }

    pub fn set_volume(&mut self, key: u64, v: f32) {
        let Some(s) = self.sounds.get_mut(&key) else { return };
        s.volume = v;
        if s.mixed {
            self.mixer.set_volume(key, v);
        } else {
            call("setVolume", &[js_key(key), volume_gain(v).into()]);
        }
    }

    pub fn set_speed(&mut self, key: u64, sp: f32) {
        let Some(s) = self.sounds.get_mut(&key) else { return };
        s.speed = sp;
        if s.mixed {
            self.mixer.set_speed(key, sp);
        } else {
            call("setSpeed", &[js_key(key), sp.max(0.01).into()]);
        }
    }

    pub fn set_looped(&mut self, key: u64, l: bool) {
        let Some(s) = self.sounds.get_mut(&key) else { return };
        s.looped = l;
        if s.mixed {
            self.mixer.set_looped(key, l);
        } else {
            call("setLooped", &[js_key(key), l.into()]);
        }
    }

    pub fn is_playing(&self, key: u64) -> bool {
        self.sounds.get(&key).is_some_and(|s| {
            if s.mixed {
                self.mixer.is_playing(key)
            } else {
                call("isPlaying", &[js_key(key)]).and_then(|v| v.as_bool()).unwrap_or(false)
            }
        })
    }

    pub fn position(&self, key: u64) -> f64 {
        match self.sounds.get(&key) {
            Some(s) if s.mixed => self.mixer.position(key),
            Some(_) => self.browser_position(key),
            None => 0.0,
        }
    }

    pub fn length(bytes: &[u8]) -> Option<f64> {
        mixer::Audio::length(bytes)
    }

    pub fn length_cached(&mut self, bytes: &Arc<Vec<u8>>) -> Option<f64> {
        self.mixer.length_cached(bytes)
    }

    /// Keys of sounds that ended since the last call (once a game frame, which
    /// is when the mixer's next samples are made).
    pub fn poll_finished(&mut self) -> Vec<u64> {
        self.pump();
        let mut done = self.mixer.poll_finished();
        done.extend(call_keys("pollFinished"));
        for key in call_keys("pollFailed") {
            let Some(s) = self.sounds.get(&key).filter(|s| !s.mixed) else { continue };
            UNDECODABLE.with_borrow_mut(|u| u.insert(s.hash.clone()));
            // (nor can the decoders here)
            if self.move_to_mixer(key, false).is_err() {
                done.push(key);
            }
        }
        for key in &done {
            self.sounds.remove(key);
            self.effects.remove(key);
        }
        done
    }

    /// Makes the mixer's samples for this frame.
    fn pump(&mut self) {
        let Some((source, stream)) = &mut self.out else { return };
        let demand = match stream.demand() {
            (Some(demand), _) => demand,
            // The page was hidden, and the game with it: nothing went on.
            (None, frame) if frame > 1.0 => Demand { held: frame, ..Demand::default() },
            // No audio yet: the sounds go on unheard, and are where they
            // should be when it starts.
            (None, frame) => Demand { drop: (frame * RATE as f64) as usize, ..Demand::default() },
        };
        if demand.held > 0.0 {
            self.mixer.hold(demand.held);
        }
        // (A mixer nothing has been added to yet ends rather than being silent.)
        for _ in 0..demand.drop * 2 {
            source.next();
        }
        stream.push((0..demand.keep * 2).map(|_| source.next().unwrap_or(0.0)).collect());
    }

    pub fn looped_since_poll(&mut self) -> Vec<(u64, u64)> {
        let mut out = self.mixer.looped_since_poll();
        let browser = call("pollLooped", &[]).and_then(|v| v.dyn_into::<js_sys::Array>().ok());
        out.extend(browser.iter().flat_map(|a| a.iter()).filter_map(|pair| {
            let pair = pair.dyn_into::<js_sys::Array>().ok()?;
            Some((pair.get(0).as_string()?.parse().ok()?, pair.get(1).as_f64()?.max(1.0) as u64))
        }));
        out
    }

    pub fn playing_count(&self) -> usize {
        self.sounds.keys().filter(|k| self.is_playing(**k)).count()
    }
}
