//! When the samples made here play in the browser: the clock and the sample
//! rate of one stream of audio_web.rs. Kept apart from the browser calls so
//! the arithmetic is tested on the desktop.
//!
//! Every block is placed at an absolute frame of the AudioContext's own
//! timeline, so this side always knows how much is still queued without the
//! audio thread reporting back, and nothing drifts however late a block's
//! message arrives.
use crate::audio_dsp::RATE;
use rustudio_core::mech;

#[cfg(not(target_arch = "wasm32"))]
use crate::audio::{graph_fill, graph_peak};
#[cfg(target_arch = "wasm32")]
use crate::audio_mixer::{graph_fill, graph_peak};

/// What a stream wants this game frame, in frames at 48 kHz.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Demand {
    /// Render and throw away: the device already played this time as silence.
    pub drop: usize,
    /// Render and queue.
    pub keep: usize,
    /// Seconds that went by and are not made up for by `drop`.
    pub held: f64,
}

pub struct StreamClock {
    /// The AudioContext's sample rate.
    rate: f64,
    /// Context frame up to which audio is queued.
    end: f64,
    /// Context frame of the last call.
    last: f64,
    fed: bool,
    peak: f64,
    resample: Resample,
}

impl StreamClock {
    pub fn new(rate: f64) -> StreamClock {
        StreamClock { rate, end: 0.0, last: 0.0, fed: false, peak: 0.0, resample: Resample::new(RATE as f64 / rate) }
    }

    /// `now` is the context's time, `frame` the seconds since the last call.
    pub fn demand(&mut self, now: f64, frame: f64) -> Demand {
        let now = now * self.rate;
        // An empty queue starts again a little ahead, for the block to arrive.
        let start = if self.end > now { self.end } else { (now + mech::AUDIO_WEB_LEAD_S * self.rate).round() };
        let to_48k = RATE as f64 / self.rate;
        let starved = if self.fed { ((start - self.end) * to_48k).round() as usize } else { 0 };
        // After over a second the page was hidden, its audio clock standing
        // still, or stuck: only what was queued may have played.
        let played = (now.min(self.end) - self.last).max(0.0) / self.rate;
        self.last = now;
        self.end = start;
        self.peak = graph_peak(self.peak, frame);
        let queued = ((start - now) * to_48k) as usize;
        let (drop, keep) = graph_fill(queued, starved, self.fed, frame, self.peak);
        let held = if frame > 1.0 { frame - played } else { (starved - drop) as f64 / RATE as f64 };
        Demand { drop, keep, held }
    }

    /// The audio clock stands still and the game doesn't wait for it: what it
    /// skips when it goes on has been rendered.
    pub fn stopped(&mut self) {
        self.fed = false;
    }

    /// Places a block of 48 kHz stereo at the end of the queue: the context
    /// frame it starts at, with `stereo` turned into the context's rate.
    pub fn place(&mut self, stereo: &mut Vec<f32>) -> f64 {
        self.fed = true;
        self.resample.run(stereo);
        let at = self.end;
        self.end += (stereo.len() / 2) as f64;
        at
    }
}

/// 48 kHz stereo to another rate, a block at a time without a seam
/// (Catmull-Rom). Contexts are asked for 48 kHz, so this only runs in a
/// browser that refuses.
struct Resample {
    /// Input frames per output frame.
    step: f64,
    /// Where the next output frame lies, from the first of `tail`.
    at: f64,
    /// The last three input frames.
    tail: [[f32; 2]; 3],
}

impl Resample {
    fn new(step: f64) -> Resample {
        Resample { step, at: 0.0, tail: [[0.0; 2]; 3] }
    }

    fn run(&mut self, stereo: &mut Vec<f32>) {
        if self.step == 1.0 {
            return;
        }
        let n = stereo.len() / 2;
        let tail = self.tail;
        let frame = |i: usize| match i.checked_sub(3) {
            None => tail[i],
            Some(i) => [stereo[i * 2], stereo[i * 2 + 1]],
        };
        let mut out = Vec::with_capacity((n as f64 / self.step) as usize * 2 + 4);
        while (self.at as usize) < n {
            let i = self.at as usize;
            let t = (self.at - i as f64) as f32;
            let (a, b, c, d) = (frame(i), frame(i + 1), frame(i + 2), frame(i + 3));
            for k in 0..2 {
                let (a, b, c, d) = (a[k], b[k], c[k], d[k]);
                out.push(b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a))));
            }
            self.at += self.step;
        }
        self.at -= n as f64;
        self.tail = [frame(n), frame(n + 1), frame(n + 2)];
        *stereo = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 440 Hz tone fed in uneven frames, as a page's frames come, plays
    /// without a gap or a seam at any context rate, and a stall is skipped,
    /// not played late.
    #[test]
    fn stream_stays_on_the_context_clock() {
        for rate in [48000.0, 44100.0, 96000.0] {
            let mut s = StreamClock::new(rate);
            let mut played = vec![0.0f32; (rate * 4.0) as usize];
            let mut covered = vec![false; played.len()];
            let (mut now, mut made, mut k) = (0.5f64, 0usize, 7u32);
            let mut last_dt = 0.0;
            while now < 3.0 {
                let d = s.demand(now, last_dt);
                assert_eq!(d.held, 0.0, "a stall this short is made up for");
                made += d.drop;
                let mut block: Vec<f32> = (0..d.keep)
                    .flat_map(|i| {
                        let v = ((made + i) as f64 * 440.0 / 48000.0 * std::f64::consts::TAU).sin() as f32;
                        [v, v]
                    })
                    .collect();
                made += d.keep;
                let at = s.place(&mut block) as usize;
                assert!(at as f64 >= now * rate, "a block starts in the past");
                for (i, f) in block.chunks(2).enumerate() {
                    assert!(!covered[at + i], "two blocks overlap");
                    covered[at + i] = true;
                    played[at + i] = f[0];
                }
                // 7 to 33 ms frames and one 250 ms stall.
                k = k.wrapping_mul(1103515245).wrapping_add(12345);
                last_dt = if (1.5..1.52).contains(&now) { 0.25 } else { 0.007 + (k >> 16) as f64 % 26.0 / 1000.0 };
                now += last_dt;
            }
            // The tone's phase follows the context's clock from the first
            // sample to the last, across the stall.
            let first = covered.iter().position(|c| *c).unwrap();
            let gap = covered[first..(2.9 * rate) as usize].iter().filter(|c| !**c).count() as f64 / rate;
            assert!((0.05..0.2).contains(&gap), "{rate}: silent for {gap} s, not just the stall");
            for i in first + 8..(2.9 * rate) as usize {
                // (not at the jump itself, which the resampler rounds off)
                if covered[i - 8..=i].iter().all(|c| *c) {
                    // (the resampler is two input frames late)
                    let late = if rate == 48000.0 { 0.0 } else { 2.0 / 48000.0 };
                    let t = (i - first) as f64 / rate - late;
                    let want = (t * 440.0 * std::f64::consts::TAU).sin() as f32;
                    // (half a frame of rounding at the stall is 0.03)
                    assert!((played[i] - want).abs() < 0.04, "{rate}: frame {i} is {} not {want}", played[i]);
                }
            }
        }
    }

    /// A hidden tab's audio clock stands still and a stuck page's doesn't:
    /// either way what didn't play is held, and nothing is dropped.
    #[test]
    fn a_page_that_stood_still_holds_its_sounds() {
        for clock_ran in [false, true] {
            let mut s = StreamClock::new(48000.0);
            s.demand(1.0, 0.016);
            s.place(&mut vec![0.0; 2 * 4800]);
            // (0.02 s of lead and the block)
            let queued = 0.12;
            let d = s.demand(if clock_ran { 6.0 } else { 1.0 }, 5.0);
            let held = if clock_ran { 5.0 - queued } else { 5.0 };
            assert!(d.drop == 0 && (d.held - held).abs() < 1e-3, "{d:?}");
        }
    }
}
