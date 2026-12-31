//! The fixed simulation clock (Workspace.UseFixedSimulation, and every
//! AuthorityMode Server place).
//!
//! "The Roblox simulation pipeline runs at 60 Hz" (Roblox's docs,
//! Enum.StepFrequency): each rendered frame runs as many whole 1/60 s
//! simulation frames as its time covers, a plain accumulator (Studio 0.749,
//! frames of 17 / 16 ms ran 2 / 0), at most
//! `mech::SIM_MAX_FRAMES_PER_TICK`, the rest dropped (Studio 0.749: frames of
//! 0.9-1.0 s ran 4 on the server). `time()` is the frame number / 60 in
//! single precision (measured in Studio 0.749). A BindToSimulation callback is due when the
//! global frame number is a multiple of its StepFrequency's period (measured in Studio 0.749).

use crate::mech;

#[derive(Default, Debug, Clone)]
pub struct FixedSim {
    acc: f64,
    frame: u64,
}

/// Rounding slack for summed frame times (1/144 s steps add up to a whole
/// 1/60 s a hair short).
const EPSILON: f64 = 1e-9;

impl FixedSim {
    /// Whole simulation frames due after `dt` seconds of wall time, at most
    /// mech::SIM_MAX_FRAMES_PER_TICK; time past the cap is dropped.
    pub fn advance(&mut self, dt: f64) -> u32 {
        self.advance_scaled(dt, 1.0)
    }

    /// Like `advance`, scaling wall time by `rate` (e.g. smooth client–server
    /// clock convergence in Server Authority / FixedSimulation).
    pub fn advance_scaled(&mut self, dt: f64, rate: f64) -> u32 {
        let step = 1.0 / mech::SIM_HZ;
        if rate <= 0.0 {
            return 0;
        }
        self.acc += dt.max(0.0) * rate;
        let whole = ((self.acc + EPSILON) / step).floor();
        let n = (whole as u64).min(u64::from(mech::SIM_MAX_FRAMES_PER_TICK)) as u32;
        if whole as u64 > u64::from(n) {
            // A hitch: the frames past the cap are not owed.
            self.acc = 0.0;
        } else {
            self.acc = (self.acc - f64::from(n) * step).max(0.0);
        }
        self.frame += u64::from(n);
        n
    }

    /// Sets the simulation frame directly and clears fractional remainder
    /// (client join sync or large hitch recovery).
    pub fn set_frame(&mut self, frame: u64) {
        self.frame = frame;
        self.acc = 0.0;
    }

    /// Simulation frames run so far.
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// The simulation time so far (frame / 60).
    pub fn time(&self) -> f64 {
        Self::time_of(self.frame)
    }

    /// `time()` at a frame: the frame times 1/60 in single precision, as
    /// Studio does (0.749: 0.7500000596 at frame 45).
    pub fn time_of(frame: u64) -> f64 {
        f64::from(frame as f32 * (1.0 / mech::SIM_HZ as f32))
    }

    /// Whether a callback at Enum.StepFrequency value `frequency` (Hz60 0 …
    /// Hz1 5) runs at `frame`.
    pub fn due(frame: u64, frequency: u8) -> bool {
        frame % u64::from(Self::period_frames(frequency)) == 0
    }

    /// Simulation frames between two calls at Enum.StepFrequency value
    /// `frequency`: 1, 2, 4, 6, 12, 60 (an unknown value runs as Hz30, the
    /// default).
    pub fn period_frames(frequency: u8) -> u32 {
        mech::SIM_STEP_FRAMES.get(usize::from(frequency)).copied().unwrap_or(mech::SIM_STEP_FRAMES[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixty_hz_frames_from_any_frame_length() {
        let mut s = FixedSim::default();
        let n: u32 = (0..144).map(|_| s.advance(1.0 / 144.0)).sum();
        assert_eq!(n, 60); // one second at 144 fps
        let mut s = FixedSim::default();
        assert_eq!((0..30).map(|_| s.advance(1.0 / 30.0)).sum::<u32>(), 60);
        let mut s = FixedSim::default();
        assert_eq!((0..60).map(|_| s.advance(1.0 / 60.0)).collect::<Vec<_>>(), vec![1; 60]);
    }

    #[test]
    fn a_hitch_runs_at_most_four_frames() {
        let mut s = FixedSim::default();
        assert_eq!(s.advance(0.5), 4);
        assert_eq!(s.advance(1.0 / 60.0), 1); // the rest was dropped, not owed
    }

    #[test]
    fn time_is_on_the_sixtieth_grid() {
        let mut s = FixedSim::default();
        for _ in 0..1000 {
            s.advance(0.0123);
        }
        assert!((s.time() - s.frame() as f64 / 60.0).abs() < 1e-5);
        assert_eq!(s.time(), f64::from(s.frame() as f32 * (1.0 / 60.0f32)));
        // Studio's single precision (measured in Studio 0.749).
        assert_eq!(FixedSim::time_of(45), 0.7500000596046448);
    }

    #[test]
    fn step_frequencies_divide_sixty() {
        assert_eq!((0..60u64).filter(|f| FixedSim::due(*f, 1)).count(), 30); // Hz30
        assert_eq!((0..60u64).filter(|f| FixedSim::due(*f, 5)).count(), 1); // Hz1
        assert_eq!(FixedSim::period_frames(3), 6); // Hz10
        assert_eq!([0, 1, 2, 3, 4, 5].map(FixedSim::period_frames), [1, 2, 4, 6, 12, 60]);
    }
}
