//! Stereo DSP graph used by both the device and the silent WAV renderer.
//! Reverb is a Schroeder approximation, not FMOD's proprietary SFX implementation.
use rodio::{ChannelCount, SampleRate, Source};
use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_4};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub const RATE: u32 = 48000;
/// Master limiter ceiling (-0.5 dBFS). Signals with peak <= CEILING pass through
/// bit-for-bit unchanged; hotter sums are smoothly gain-reduced instead of hard-clipping.
pub const LIMITER_CEILING: f32 = 0.9440609;

/// Transparent linked peak limiter (instant attack, ~50 ms release).
#[derive(Clone, Debug, Default)]
pub struct LimiterState {
    env: f32,
}

impl LimiterState {
    pub fn new() -> Self {
        Self { env: 0.0 }
    }

    #[inline]
    pub fn process_frame(&mut self, mut x: [f32; 2]) -> [f32; 2] {
        self.process(&mut x);
        x
    }

    /// One frame of any number of channels, all turned down alike.
    #[inline]
    pub fn process(&mut self, x: &mut [f32]) {
        // (-1.0 / (0.05 * 48000.0)).exp()
        const RELEASE: f32 = 0.9995834;
        let mut peak = 0.0f32;
        for s in x.iter_mut() {
            if !s.is_finite() {
                *s = 0.0;
            }
            peak = peak.max(s.abs());
        }
        self.env = if peak > self.env {
            peak
        } else {
            self.env * RELEASE + peak * (1.0 - RELEASE)
        };
        if self.env > LIMITER_CEILING {
            let g = LIMITER_CEILING / self.env;
            for s in x {
                *s = (*s * g).clamp(-1.0, 1.0);
            }
        }
    }
}

/// Studio-fitted 3D pan amount in `[-1, 1]` for a source at local right offset `dir_x`
/// and distance `distance` (matches `media_dsp::pan`, including near-field collapse below 8 studs).
pub fn pan_amount(dir_x: f32, distance: f32) -> f32 {
    if !dir_x.is_finite() || !distance.is_finite() || distance <= 1e-6 {
        return 0.0;
    }
    let interp = |pts: &[(f32, f32)], x: f32| -> f32 {
        if x <= pts[0].0 {
            return pts[0].1;
        }
        for w in pts.windows(2) {
            if x <= w[1].0 {
                let t = (x - w[0].0) / (w[1].0 - w[0].0).max(1e-9);
                return w[0].1 + (w[1].1 - w[0].1) * t;
            }
        }
        pts[pts.len() - 1].1
    };
    let s = (dir_x / distance).clamp(-1.0, 1.0);
    let f = interp(&[(0.0, 0.0), (0.5, 0.46), (0.866, 0.84), (1.0, 1.0)], s.abs()) * s.signum();
    let g = interp(
        &[
            (0.0, 0.0),
            (0.25, 0.056),
            (0.5, 0.21),
            (1.0, 0.596),
            (2.0, 0.92),
            (4.0, 0.993),
            (8.0, 1.0),
        ],
        distance,
    );
    (f * g).clamp(-1.0, 1.0)
}
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub id: u64,
    pub kind: String,
    pub p: Vec<f32>,
    /// CompressorSoundEffect.SideChain: whose level it follows (that Sound's
    /// or SoundGroup's `Settings::meter`), instead of its own input's.
    pub side: Option<u64>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub gain: f32,
    pub pan: Option<f32>,
    pub effects: Vec<Effect>,
    /// The Sound or SoundGroup this is, for a compressor that follows it.
    pub meter: Option<u64>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            gain: 1.,
            pan: None,
            effects: vec![],
            meter: None,
        }
    }
}

/// The level of a Sound or SoundGroup some compressor follows, set by its
/// source for each frame. All sources of a device are pulled frame by
/// frame together, so it is at most a frame old.
#[derive(Default)]
struct Level {
    peak: AtomicU32,
    /// Moves with every frame: a paused or finished source's stands still.
    frame: AtomicU32,
}

/// The followed levels by meter id: empty (and never looked into) while no
/// compressor has a SideChain.
static LEVELS: Mutex<Vec<(u64, std::sync::Weak<Level>)>> = Mutex::new(Vec::new());
static FOLLOWED: AtomicU32 = AtomicU32::new(0);

/// The level `id` sets, made for the compressor that asks for it.
fn follow(id: u64) -> Arc<Level> {
    let mut all = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(_, l)| l.strong_count() > 0);
    if let Some(l) = all.iter().find(|(i, _)| *i == id).and_then(|(_, l)| l.upgrade()) {
        return l;
    }
    let level = Arc::new(Level::default());
    all.push((id, Arc::downgrade(&level)));
    FOLLOWED.fetch_add(1, Ordering::Release);
    level
}

fn followed(id: u64) -> Option<Arc<Level>> {
    let all = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    all.iter().find(|(i, _)| *i == id).and_then(|(_, l)| l.upgrade())
}

/// A compressor's hold on the level it follows.
struct Side {
    level: Arc<Level>,
    seen: u32,
    still: u32,
}

impl Side {
    fn peak(&mut self) -> f32 {
        let frame = self.level.frame.load(Ordering::Relaxed);
        self.still = if frame == self.seen { self.still.saturating_add(1) } else { 0 };
        self.seen = frame;
        // (a few frames of slack for the order the sources are pulled in)
        if self.still > 8 { 0.0 } else { f32::from_bits(self.level.peak.load(Ordering::Relaxed)) }
    }
}

pub type Control = Arc<Mutex<Settings>>;
pub fn db(v: f32) -> f32 {
    10f32.powf(v / 20.)
}
/// Roblox enum: Inverse=0, Linear=1, LinearSquare=2, InverseTapered=3.
pub fn rolloff(mode: u32, distance: f32, min: f32, max: f32, scale: f32) -> f32 {
    let min = min.max(0.001);
    let max = max.max(min);
    if distance >= max {
        return 0.;
    }
    if distance <= min {
        return 1.;
    }
    let linear = ((max - distance) / (max - min)).clamp(0., 1.);
    let inverse = min / (min + (distance - min) * scale.max(0.));
    match mode {
        1 => linear,
        2 => linear * linear,
        3 => inverse.min(linear * linear),
        _ => inverse,
    }
}
struct State {
    spec: Effect,
    delay: Vec<[f32; 2]>,
    cursor: usize,
    env: f32,
    low: [f32; 2],
    high: [f32; 2],
    phase: f32,
    side: Option<Side>,
}
impl State {
    fn new(spec: Effect) -> Self {
        let n = match spec.kind.as_str() {
            "EchoSoundEffect" => {
                let delay_s = spec.p.first().copied().unwrap_or(1.0).clamp(0.001, 5.0);
                ((delay_s * RATE as f32).ceil() as usize + 2).min(RATE as usize * 5 + 2)
            }
            "ReverbSoundEffect" => RATE as usize / 5 * 4,
            "ChorusSoundEffect" | "FlangeSoundEffect" | "PitchShiftSoundEffect" => {
                RATE as usize / 10
            }
            _ => 0,
        };
        Self {
            spec,
            delay: vec![[0.; 2]; n],
            cursor: 0,
            env: 0.,
            low: [0.; 2],
            high: [0.; 2],
            phase: 0.,
            side: None,
        }
        .sided()
    }
    /// Follows the level its spec names, with the hold it has when that
    /// stays the same.
    fn sided(mut self) -> Self {
        self.side = self.spec.side.map(|id| Side { level: follow(id), seen: 0, still: u32::MAX });
        self
    }
    fn process(&mut self, mut x: [f32; 2]) -> [f32; 2] {
        let p = &self.spec.p;
        let v = |i: usize, d: f32| p.get(i).copied().unwrap_or(d);
        match self.spec.kind.as_str() {
            "EchoSoundEffect" => {
                let n = (v(0, 1.).clamp(0.001, 5.) * RATE as f32) as usize;
                let need = (n + 2).min(RATE as usize * 5 + 2);
                if self.delay.len() < need {
                    self.delay.resize(need, [0.; 2]);
                }
                let j = (self.cursor + self.delay.len() - n.min(self.delay.len() - 1))
                    % self.delay.len();
                let old = self.delay[j];
                for c in 0..2 {
                    self.delay[self.cursor][c] = x[c] + old[c] * v(1, 0.5).clamp(0., 0.99);
                    x[c] = x[c] * db(v(3, 0.)) + old[c] * db(v(2, -6.));
                }
                self.cursor = (self.cursor + 1) % self.delay.len();
            }
            "ReverbSoundEffect" => {
                let decay = v(0, 1.5).clamp(0.1, 20.0);
                let density = v(1, 1.).clamp(0., 1.);
                let diffusion = v(2, 1.).clamp(0., 1.);
                let dry = db(v(4, -6.).clamp(-80., 20.));
                let wet = db(v(3, -6.).clamp(-80., 20.));
                let mut sum = [0.; 2];
                for (i, t) in [0.0297, 0.0371, 0.0411, 0.0437].iter().enumerate() {
                    let n = ((*t * RATE as f32 * (0.7 + 0.3 * density)) as usize).max(1);
                    let j = i * (RATE as usize / 5) + self.cursor % n;
                    let g = 10f32.powf(-3. * *t / decay).clamp(0., 0.995);
                    // Normalize comb-filter input energy so long DecayTime / wet presets
                    // produce a smooth tail instead of +20..30 dB resonant clipping.
                    let in_scale = (1.0 - g * g).max(0.01).sqrt() * 0.5;
                    for c in 0..2 {
                        let y = self.delay[j][c];
                        sum[c] += y * 0.25;
                        self.delay[j][c] = x[c] * in_scale
                            + g * (y * (1. - 0.15 * diffusion) + self.low[c] * 0.15 * diffusion);
                    }
                }
                for c in 0..2 {
                    self.low[c] += 0.2 * (sum[c] - self.low[c]);
                    x[c] = x[c] * dry + sum[c] * wet;
                }
                self.cursor = self.cursor.wrapping_add(1);
            }
            "EqualizerSoundEffect" => {
                let a = 1. - (-std::f32::consts::TAU * 400. / RATE as f32).exp();
                let b = 1. - (-std::f32::consts::TAU * 4000. / RATE as f32).exp();
                let low_g = db(v(0, 0.).clamp(-80., 10.));
                let mid_g = db(v(1, 0.).clamp(-80., 10.));
                let high_g = db(v(2, 0.).clamp(-80., 10.));
                for c in 0..2 {
                    self.low[c] += a * (x[c] - self.low[c]);
                    self.high[c] += b * (x[c] - self.high[c]);
                    x[c] = self.low[c] * low_g
                        + (self.high[c] - self.low[c]) * mid_g
                        + (x[c] - self.high[c]) * high_g;
                }
            }
            "CompressorSoundEffect" => {
                let peak = match &mut self.side {
                    Some(side) => side.peak(),
                    None => x[0].abs().max(x[1].abs()),
                }
                .max(1e-12);
                let seconds = if peak > self.env {
                    v(2, 0.1)
                } else {
                    v(3, 0.1)
                }
                .max(0.0001);
                let a = (-1. / (seconds * RATE as f32)).exp();
                self.env = a * self.env + (1. - a) * peak;
                let level = 20. * self.env.max(1e-12).log10();
                let reduction = (level - v(0, -40.)).max(0.) * (1. - 1. / v(1, 40.).max(1.));
                let gain = db(v(4, 0.) - reduction);
                x = x.map(|s| s * gain);
            }
            "ChorusSoundEffect" | "FlangeSoundEffect" => {
                self.phase = (self.phase + v(0, 0.5).clamp(0., 20.) / RATE as f32).fract();
                let flange = self.spec.kind == "FlangeSoundEffect";
                let base = if flange { 0.002 } else { 0.02 };
                let depth = v(1, 0.15).clamp(0., 1.);
                let mix = v(2, 0.5).clamp(0., 1.);
                for c in 0..2 {
                    let phase =
                        self.phase * std::f32::consts::TAU + c as f32 * std::f32::consts::FRAC_PI_2;
                    let delay = base * (1. + depth * phase.sin()) * RATE as f32;
                    let at = (self.cursor as f32 + self.delay.len() as f32 - delay)
                        .rem_euclid(self.delay.len() as f32);
                    let a = at as usize;
                    let b = (a + 1) % self.delay.len();
                    let wet = self.delay[a][c] * (1. - at.fract()) + self.delay[b][c] * at.fract();
                    self.delay[self.cursor][c] = x[c] + if flange { wet * 0.5 } else { 0. };
                    x[c] = x[c] * (1. - mix) + wet * mix;
                }
                self.cursor = (self.cursor + 1) % self.delay.len();
            }
            "PitchShiftSoundEffect" => {
                let pitch = v(0, 1.).clamp(0.5, 2.);
                let window = (self.delay.len() / 2) as f32;
                self.phase = (self.phase + (1. - pitch) / window).rem_euclid(1.);
                for c in 0..2 {
                    self.delay[self.cursor][c] = x[c];
                    let mut wet = 0.;
                    for phase in [self.phase, (self.phase + 0.5).fract()] {
                        let at =
                            (self.cursor as f32 + self.delay.len() as f32 - 1. - phase * window)
                                .rem_euclid(self.delay.len() as f32);
                        let i = at as usize;
                        let y = self.delay[i][c] * (1. - at.fract())
                            + self.delay[(i + 1) % self.delay.len()][c] * at.fract();
                        wet += y * (1. - (2. * phase - 1.).abs());
                    }
                    x[c] = if (pitch - 1.).abs() < 1e-6 { x[c] } else { wet };
                }
                self.cursor = (self.cursor + 1) % self.delay.len();
            }
            "DistortionSoundEffect" => {
                // FMOD_DSP_TYPE_DISTORTION waveshaper: level in 0..1 maps to
                // k = 2*level/(1-level), keeping mild levels (e.g. 0.25) warm
                // rather than boosting quiet tails by +25 dB into square waves.
                let level = v(0, 0.5).clamp(0., 0.9999);
                if level > 0. {
                    let k = 2. * level / (1. - level);
                    x = x.map(|s| (1. + k) * s / (1. + k * s.abs()));
                }
            }
            "TremoloSoundEffect" => {
                self.phase = (self.phase + v(0, 5.) / RATE as f32).fract();
                let g = 1.
                    - v(1, 1.).clamp(0., 1.)
                        * (0.5 + 0.5 * (self.phase * std::f32::consts::TAU).sin());
                x = x.map(|s| s * g);
            }
            _ => {}
        }
        x
    }
}
/// Variable-speed stereo linear resampler at `RATE` Hz. Reads `speed`
/// (`f32::to_bits()` in an `AtomicU32`) live on every frame so initial
/// `PlaybackSpeed` is exact from sample 0, live speed changes never click or
/// reset phase, downstream `SoundEffect` DSPs run at true `RATE` Hz, and
/// `rodio::SampleRateConverter` (which starts at speed 1.0 for the first 512
/// samples and can overflow `u32` on coprime rates) is bypassed.
pub struct Resample<S> {
    inner: S,
    speed: Arc<AtomicU32>,
    cur: Option<[f32; 2]>,
    next: Option<[f32; 2]>,
    phase: f64,
    started: bool,
    right: Option<f32>,
}

impl<S> Resample<S> {
    pub fn new(inner: S, speed: Arc<AtomicU32>) -> Self {
        Self {
            inner,
            speed,
            cur: None,
            next: None,
            phase: 0.0,
            started: false,
            right: None,
        }
    }
}

impl<S: Iterator<Item = f32>> Resample<S> {
    #[inline]
    fn read_frame(inner: &mut S) -> Option<[f32; 2]> {
        let l = inner.next()?;
        let r = inner.next().unwrap_or(0.0);
        Some([l, r])
    }
}

impl<S: Source> Iterator for Resample<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some(r) = self.right.take() {
            return Some(r);
        }
        if !self.started {
            self.started = true;
            self.cur = Self::read_frame(&mut self.inner);
            self.next = if self.cur.is_some() {
                Self::read_frame(&mut self.inner)
            } else {
                None
            };
        }
        let c = self.cur?;
        let out = match self.next {
            Some(n) => {
                let t = self.phase as f32;
                [c[0] + (n[0] - c[0]) * t, c[1] + (n[1] - c[1]) * t]
            }
            None => c,
        };
        let sp = f32::from_bits(self.speed.load(Ordering::Relaxed));
        let step = if sp.is_finite() { sp.clamp(0.01, 100.0) } else { 1.0 } as f64;
        self.phase += step;
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.cur = self.next;
            if self.cur.is_some() {
                self.next = Self::read_frame(&mut self.inner);
            } else {
                break;
            }
        }
        self.right = Some(out[1]);
        Some(out[0])
    }
}

impl<S: Source> Source for Resample<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

/// Always stereo/48 kHz. A bus remains alive when its input mixer is empty
/// until retired via `stop`.
pub struct Process<S> {
    inner: S,
    control: Control,
    settings: Settings,
    states: Vec<State>,
    right: Option<f32>,
    frames: u32,
    continuous: bool,
    stop: Option<Arc<AtomicBool>>,
    key: Option<u64>,
    energy: f64,
    peak: f32,
    // Per-sample smoothed gain and 3D pan (avoids 375 Hz zipper clicks).
    cur_gain: f32,
    step_gain: f32,
    cur_pan_mix: f32,
    step_pan_mix: f32,
    cur_pan_l: f32,
    step_pan_l: f32,
    cur_pan_r: f32,
    step_pan_r: f32,
    ramp_left: u32,
    initialized: bool,
    /// The level a compressor follows here, and how many were followed when
    /// it was last looked up.
    level: Option<Arc<Level>>,
    followed: u32,
}
impl<S> Process<S> {
    pub fn new(inner: S, control: Control, continuous: bool) -> Self {
        Self {
            inner,
            control,
            settings: Settings::default(),
            states: vec![],
            right: None,
            frames: 0,
            continuous,
            stop: None,
            key: None,
            energy: 0.,
            peak: 0.,
            cur_gain: 1.0,
            step_gain: 0.0,
            cur_pan_mix: 0.0,
            step_pan_mix: 0.0,
            cur_pan_l: FRAC_1_SQRT_2,
            step_pan_l: 0.0,
            cur_pan_r: FRAC_1_SQRT_2,
            step_pan_r: 0.0,
            ramp_left: 0,
            initialized: false,
            level: None,
            followed: 0,
        }
    }
    pub fn tagged(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }
    pub fn stoppable(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }
}
impl<S: Source> Iterator for Process<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if let Some(r) = self.right.take() {
            return Some(r);
        }
        if self.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
            return None;
        }
        const BLOCK: u32 = 128;
        if self.frames % BLOCK == 0 {
            let settings = self.control.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if settings.effects != self.settings.effects {
                let mut old = std::mem::take(&mut self.states);
                self.states = settings
                    .effects
                    .iter()
                    .map(|e| {
                        if let Some(i) = old
                            .iter()
                            .position(|s| s.spec.id == e.id && s.spec.kind == e.kind)
                        {
                            let mut state = old.remove(i);
                            let same_side = state.spec.side == e.side;
                            state.spec = e.clone();
                            if same_side { state } else { state.sided() }
                        } else {
                            State::new(e.clone())
                        }
                    })
                    .collect();
            }
            let target_gain = if settings.gain.is_finite() {
                settings.gain.max(0.0)
            } else {
                0.0
            };
            let (target_pan_mix, target_pan_l, target_pan_r) = match settings.pan {
                Some(pan) => {
                    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * FRAC_PI_4;
                    (1.0, angle.cos(), angle.sin())
                }
                None => (0.0, FRAC_1_SQRT_2, FRAC_1_SQRT_2),
            };
            if !self.initialized {
                self.initialized = true;
                self.cur_gain = target_gain;
                self.cur_pan_mix = target_pan_mix;
                self.cur_pan_l = target_pan_l;
                self.cur_pan_r = target_pan_r;
                self.step_gain = 0.0;
                self.step_pan_mix = 0.0;
                self.step_pan_l = 0.0;
                self.step_pan_r = 0.0;
                self.ramp_left = 0;
            } else {
                let inv = 1.0 / BLOCK as f32;
                self.step_gain = (target_gain - self.cur_gain) * inv;
                self.step_pan_mix = (target_pan_mix - self.cur_pan_mix) * inv;
                self.step_pan_l = (target_pan_l - self.cur_pan_l) * inv;
                self.step_pan_r = (target_pan_r - self.cur_pan_r) * inv;
                self.ramp_left = BLOCK;
            }
            let followers = FOLLOWED.load(Ordering::Acquire);
            if followers != self.followed || settings.meter != self.settings.meter {
                self.followed = followers;
                self.level = settings.meter.and_then(followed);
            }
            self.settings = settings;
        }
        let left = match self.inner.next() {
            Some(s) => s,
            None if self.continuous => 0.,
            None => return None,
        };
        let mut x = [left, self.inner.next().unwrap_or(0.)];
        if self.ramp_left > 0 {
            self.cur_gain += self.step_gain;
            self.cur_pan_mix += self.step_pan_mix;
            self.cur_pan_l += self.step_pan_l;
            self.cur_pan_r += self.step_pan_r;
            self.ramp_left -= 1;
        }
        for s in &mut self.states {
            x = s.process(x);
        }
        if self.cur_pan_mix > 0.0 {
            // Studio-parity stereo→mono constant-power fold (L+R)/sqrt(2), so centered
            // 3D panning (cos=sin=1/sqrt(2)) preserves unity gain vs 2D playback.
            let mono = (x[0] + x[1]) * FRAC_1_SQRT_2;
            let panned = [mono * self.cur_pan_l, mono * self.cur_pan_r];
            let m = self.cur_pan_mix;
            x = [
                x[0] * (1.0 - m) + panned[0] * m,
                x[1] * (1.0 - m) + panned[1] * m,
            ];
        }
        x = x.map(|s| s * self.cur_gain);
        if let Some(level) = &self.level {
            level.peak.store(x[0].abs().max(x[1].abs()).to_bits(), Ordering::Relaxed);
            level.frame.fetch_add(1, Ordering::Relaxed);
        }
        self.energy += x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
        self.peak = self.peak.max(x[0].abs()).max(x[1].abs());
        if self.frames % RATE == RATE - 1 {
            if let (Some(key), Some(path)) = (self.key, std::env::var_os("RUSTUDIO_AUDIO_RMS")) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(
                        f,
                        "key={key} frames={} rms={} peak={} gain={} pan={:?} effects={:?}",
                        self.frames + 1,
                        (self.energy / (2. * RATE as f64)).sqrt(),
                        self.peak,
                        self.settings.gain,
                        self.settings.pan,
                        self.settings.effects
                    );
                }
            }
            self.energy = 0.;
            self.peak = 0.;
        }
        self.frames = self.frames.wrapping_add(1);
        self.right = Some(x[1]);
        Some(x[0])
    }
}
impl<S: Source> Source for Process<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

/// Master output stage (stereo/48 kHz) placed after all SoundGroup / AmbientReverb buses:
/// applies live master volume + mute smoothly on the audio thread and runs the peak limiter.
pub struct MasterOut<S> {
    inner: S,
    stage: MasterStage,
    right: Option<f32>,
}

impl<S> MasterOut<S> {
    pub fn new(
        inner: S,
        local_muted: Arc<AtomicBool>,
        gain_fn: fn() -> f32,
        limit: bool,
    ) -> Self {
        Self { inner, stage: MasterStage::new(local_muted, gain_fn, limit), right: None }
    }
}

/// [`MasterOut`]'s gain and limiter, a stereo frame at a time.
pub struct MasterStage {
    local_muted: Arc<AtomicBool>,
    gain_fn: fn() -> f32,
    limit: bool,
    limiter: LimiterState,
    frames: u32,
    cur_gain: f32,
    step_gain: f32,
    ramp_left: u32,
    initialized: bool,
}

impl MasterStage {
    pub fn new(local_muted: Arc<AtomicBool>, gain_fn: fn() -> f32, limit: bool) -> Self {
        Self {
            local_muted,
            gain_fn,
            limit,
            limiter: LimiterState::new(),
            frames: 0,
            cur_gain: 1.0,
            step_gain: 0.0,
            ramp_left: 0,
            initialized: false,
        }
    }

    #[inline]
    pub fn process(&mut self, x: [f32; 2]) -> [f32; 2] {
        const BLOCK: u32 = 128;
        if self.frames % BLOCK == 0 {
            let target = if self.local_muted.load(Ordering::Relaxed) {
                0.0
            } else {
                let g = (self.gain_fn)();
                if g.is_finite() { g.max(0.0) } else { 0.0 }
            };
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
        if self.ramp_left > 0 {
            self.cur_gain += self.step_gain;
            self.ramp_left -= 1;
        }
        self.frames = self.frames.wrapping_add(1);
        let x = [x[0] * self.cur_gain, x[1] * self.cur_gain];
        if self.limit {
            self.limiter.process_frame(x)
        } else {
            x
        }
    }
}

impl<S: Source> Iterator for MasterOut<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some(r) = self.right.take() {
            return Some(r);
        }
        let left = self.inner.next().unwrap_or(0.0);
        let right = self.inner.next().unwrap_or(0.0);
        let x = self.stage.process([left, right]);
        self.right = Some(x[1]);
        Some(x[0])
    }
}

impl<S: Source> Source for MasterOut<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_rolloff_curves() {
        for m in 0..4 {
            assert_eq!(rolloff(m, 0., 6., 120., 1.), 1.);
            assert_eq!(rolloff(m, 120., 6., 120., 1.), 0.);
            let mut prev = 1.;
            for d in 6..120 {
                let g = rolloff(m, d as f32, 6., 120., 1.);
                assert!(g <= prev);
                prev = g;
            }
        }
        assert!((rolloff(3, 60., 6., 120., 1.) - 0.1).abs() < 1e-6);
        assert!((rolloff(2, 63., 6., 120., 1.) - 0.25).abs() < 1e-6);
    }
    #[test]
    fn audio_echo_impulse() {
        let mut s = State::new(Effect {
            id: 1,
            kind: "EchoSoundEffect".into(),
            p: vec![0.01, 0.5, 0., 0.], side: None });
        assert_eq!(s.process([1.; 2]), [1.; 2]);
        for _ in 1..480 {
            assert_eq!(s.process([0.; 2]), [0.; 2]);
        }
        assert_eq!(s.process([0.; 2]), [1.; 2]);
        for _ in 481..960 {
            s.process([0.; 2]);
        }
        assert_eq!(s.process([0.; 2]), [0.5; 2]);
    }
    #[test]
    fn audio_compressor_settles() {
        let mut s = State::new(Effect {
            id: 1,
            kind: "CompressorSoundEffect".into(),
            p: vec![-20., 2., 0.01, 0.1, 0.], side: None });
        let mut y = [0.; 2];
        for _ in 0..48000 {
            y = s.process([1.; 2]);
        }
        assert!((y[0] - db(-10.)).abs() < 0.001);
    }
    #[test]
    fn audio_reverb_has_tail_and_is_stable() {
        let mut s = State::new(Effect {
            id: 1,
            kind: "ReverbSoundEffect".into(),
            p: vec![1.5, 1., 0.9, 0., -80.], side: None });
        s.process([1.; 2]);
        let mut energy = 0.;
        for _ in 0..RATE * 5 {
            let y = s.process([0.; 2]);
            assert!(y[0].is_finite() && y[0].abs() < 2.);
            energy += y[0] * y[0];
        }
        assert!(energy > 0.01);
    }

    #[test]
    fn audio_distortion_fmod_curve_and_gain_bounds() {
        let mut bypass = State::new(Effect {
            id: 1,
            kind: "DistortionSoundEffect".into(),
            p: vec![0.0], side: None });
        assert_eq!(bypass.process([0.25, -0.5]), [0.25, -0.5]);

        let mut mild = State::new(Effect {
            id: 2,
            kind: "DistortionSoundEffect".into(),
            p: vec![0.25], side: None });
        let q = mild.process([0.01, -0.01]);
        assert!(q[0] > 0.01 && q[0] < 0.02, "quiet tail must not blow up: {q:?}");
        let m = mild.process([0.25, -0.25]);
        assert!((m[0] - 0.35714).abs() < 1e-3 && (m[1] + 0.35714).abs() < 1e-3, "{m:?}");

        let mut heavy = State::new(Effect {
            id: 3,
            kind: "DistortionSoundEffect".into(),
            p: vec![0.95], side: None });
        let h = heavy.process([0.25, -1.0]);
        assert!(h[0] > m[0] && h[0] <= 1.0 && h[1] >= -1.0 && h[1] < -0.99, "{h:?}");
    }

    #[test]
    fn audio_resample_exact_from_sample_zero_and_live_speed() {
        use rodio::buffer::SamplesBuffer;
        use std::num::NonZero;
        // 100 stereo frames: linear ramp 0.0..1.0 on L, -0.0..-1.0 on R.
        let mut data = Vec::with_capacity(200);
        for i in 0..100 {
            let v = i as f32 / 100.0;
            data.push(v);
            data.push(-v);
        }
        let buf = || SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(RATE).unwrap(), data.clone());

        // Speed 1.0: exact pass-through.
        let sp = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let out1: Vec<f32> = Resample::new(buf(), sp).collect();
        assert_eq!(out1.len(), 200);
        assert!((out1[20] - 0.1).abs() < 1e-6);

        // Speed 2.0: exact from sample 0 (50 frames = 100 samples, stepping by 2 frames).
        let sp2 = Arc::new(AtomicU32::new(2.0f32.to_bits()));
        let out2: Vec<f32> = Resample::new(buf(), sp2).collect();
        assert_eq!(out2.len(), 100);
        assert!((out2[0] - 0.0).abs() < 1e-6);
        assert!((out2[2] - 0.02).abs() < 1e-6);

        // Speed 0.5: 200 frames = 400 samples, linear midpoint at frame 1.
        let sp_half = Arc::new(AtomicU32::new(0.5f32.to_bits()));
        let out_half: Vec<f32> = Resample::new(buf(), sp_half.clone()).collect();
        assert_eq!(out_half.len(), 400);
        assert!((out_half[2] - 0.005).abs() < 1e-6);

        // Live speed change mid-stream takes effect immediately without clicks or NaN.
        let sp_live = Arc::new(AtomicU32::new(0.8f32.to_bits()));
        let mut r = Resample::new(buf(), sp_live.clone());
        let first_l = r.next().unwrap();
        let _first_r = r.next().unwrap();
        let second_l = r.next().unwrap();
        let _second_r = r.next().unwrap();
        assert!((first_l - 0.0).abs() < 1e-6);
        assert!((second_l - 0.008).abs() < 1e-5, "speed 0.8 must apply on frame 1, got {second_l}");
        sp_live.store(2.0f32.to_bits(), Ordering::Relaxed);
        let rest: Vec<f32> = r.collect();
        assert!(rest.iter().all(|s| s.is_finite()));
        assert!(rest.len() < 120, "live speedup should shorten remaining stream: {}", rest.len());
    }

    #[test]
    fn audio_limiter_preserves_quiet_and_clamps_hot_sums() {
        let mut lim = LimiterState::new();
        assert_eq!(lim.process_frame([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(lim.process_frame([0.9, -0.9]), [0.9, -0.9]);
        let hot = lim.process_frame([4.0, -2.0]);
        assert!(hot[0] <= LIMITER_CEILING + 1e-6 && hot[0] > 0.9, "{hot:?}");
        assert!(hot[1] >= -LIMITER_CEILING && hot[1] < 0.0, "{hot:?}");
        let bad = lim.process_frame([f32::NAN, f32::INFINITY]);
        assert_eq!(bad, [0.0, 0.0]);
    }

    #[test]
    fn audio_reverb_long_decay_does_not_blow_up() {
        // Hangar-like 10s decay with steady sine input must stay bounded (not +30 dB).
        let mut s = State::new(Effect {
            id: 1,
            kind: "ReverbSoundEffect".into(),
            p: vec![10.0, 1.0, 1.0, -7.4, 0.0], side: None });
        let mut peak = 0.0f32;
        for i in 0..RATE * 2 {
            let v = 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / RATE as f32).sin();
            let y = s.process([v, v]);
            assert!(y[0].is_finite() && y[1].is_finite());
            peak = peak.max(y[0].abs()).max(y[1].abs());
        }
        assert!(peak < 1.5, "long-decay reverb blew up: peak={peak}");
    }

    #[test]
    fn audio_pan_amount_collapses_near_field() {
        assert_eq!(pan_amount(0.0, 10.0), 0.0);
        assert!((pan_amount(20.0, 20.0) - 1.0).abs() < 1e-6);
        assert!((pan_amount(-20.0, 20.0) + 1.0).abs() < 1e-6);
        // At 0.25 studs right of listener, pan must collapse near center rather than hard-right.
        let near = pan_amount(0.25, 0.25);
        assert!(near > 0.0 && near < 0.1, "near-field pan should collapse: {near}");
    }
}
