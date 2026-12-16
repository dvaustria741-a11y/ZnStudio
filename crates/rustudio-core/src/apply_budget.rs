//! How long a frame may spend applying replicated changes: Roblox's client
//! packet budget, used by Play's replication (rustudio-engine
//! `replicate.rs`) and open to any other apply of replicated changes.
//!
//! The budget has two modes [verified: matches Roblox; values in
//! `mech::APPLY_*`]:
//!
//! - **Healthy:** a step takes `max(15 % of the average frame, 1.6 ms)`,
//!   frames counted up to 48 ms in the average.
//! - **Catch-up:** `min(min(waiting, 5) × max(steps, 1), 10) × 1/120 s`, at
//!   most 83 ms, where `steps` accrue at 60 a second, at most 5 a frame and
//!   15 carried.
//!
//! A step is unhealthy when data is still waiting after it, or when it ran
//! more than 0.5 ms over its allowance. After an unhealthy step, a healthy
//! budget turns to catch-up once the oldest waiting data is older than
//! 100 ms, or once unhealthy steps have taken more than 300 ms a second (a
//! leaky bucket of 0.3 s draining over 2 s). After a healthy step, catch-up
//! returns to healthy once healthy steps have filled a second bucket (0.75 s
//! draining over 2 s). A new budget starts in catch-up. A frame with nothing
//! waiting is no step: it
//! changes no mode, and its time is added to the next step's.

use crate::time::Duration;

use crate::mech;

/// A leaky bucket on a caller's clock (seconds): its level drains
/// at `capacity / APPLY_BUCKET_S` a second; an addition that would overflow
/// it is refused and leaves it as it was.
#[derive(Debug, Clone, Copy)]
struct Bucket {
    capacity: f64,
    level: f64,
    at: f64,
}

impl Bucket {
    fn new(capacity: f64) -> Self {
        Bucket { capacity, level: 0.0, at: 0.0 }
    }

    fn level(&self, now: f64) -> f64 {
        (self.level - self.capacity / mech::APPLY_BUCKET_S * (now - self.at)).max(0.0)
    }

    fn check_add(&mut self, amount: f64, now: f64) -> bool {
        let level = self.level(now) + amount;
        if level > self.capacity {
            return false;
        }
        self.level = level;
        self.at = now;
        true
    }

    fn reset(&mut self, now: f64) {
        self.level = 0.0;
        self.at = now;
    }
}

/// One replication apply's budget, frame by frame: [`ApplyBudget::start`]
/// before applying, [`ApplyBudget::finish`] after.
#[derive(Debug, Clone)]
pub struct ApplyBudget {
    /// The frame-time average (µs), once a step has sampled one.
    avg_us: Option<f64>,
    catching_up: bool,
    /// The last step's verdict.
    unhealthy: bool,
    /// The time of frames with nothing waiting since the last step.
    idle_s: f64,
    /// Catch-up steps carried between frames.
    steps_acc: f64,
    /// The buckets' clock: the sum of every frame's `dt`.
    clock: f64,
    healthy: Bucket,
    catch_up: Bucket,
    /// The step under way's allowance (Some between `start` and `finish`).
    allowance: Option<Duration>,
}

impl Default for ApplyBudget {
    fn default() -> Self {
        ApplyBudget {
            avg_us: None,
            catching_up: true,
            unhealthy: false,
            idle_s: 0.0,
            steps_acc: 0.0,
            clock: 0.0,
            healthy: Bucket::new(mech::APPLY_HEALTHY_MS_PER_S / 1000.0),
            catch_up: Bucket::new(mech::APPLY_CATCH_UP_MS_PER_S / 1000.0),
            allowance: None,
        }
    }
}

impl ApplyBudget {
    /// Starts a frame's step: `dt` is the frame's length (s), `waiting` how
    /// many units (packets, batches) are queued and `oldest` how long the
    /// oldest of them has waited. The step's allowance; zero, and no step,
    /// when nothing is waiting.
    pub fn start(&mut self, dt: f64, waiting: usize, oldest: Duration) -> Duration {
        let dt = dt.max(0.0);
        self.clock += dt;
        if waiting == 0 {
            self.idle_s += dt;
            self.allowance = None;
            return Duration::ZERO;
        }
        let span = dt + std::mem::take(&mut self.idle_s);
        let us = (dt * 1e6).min(mech::APPLY_MAX_FRAME_US);
        self.avg_us = Some(match self.avg_us {
            None => us,
            Some(avg) => mech::APPLY_FRAME_AVG_WEIGHT * us + (1.0 - mech::APPLY_FRAME_AVG_WEIGHT) * avg,
        });
        let now = self.clock;
        if self.unhealthy {
            let late = oldest.as_secs_f64() * 1000.0 > mech::APPLY_MAX_DELAY_MS;
            if !self.catching_up && (late || !self.healthy.check_add(span, now)) {
                self.catching_up = true;
                self.healthy.reset(now);
            }
        } else if !self.catch_up.check_add(span, now) {
            self.catch_up.reset(now);
            self.catching_up = false;
        }
        let secs = if self.catching_up {
            let steps = self.catch_up_steps(dt);
            let waiting = waiting.min(mech::APPLY_CATCH_UP_WAITING_MAX) as f64;
            (waiting * steps.max(1.0)).min(mech::APPLY_CATCH_UP_SCALING) * mech::APPLY_CATCH_UP_UNIT_S
        } else {
            let avg = self.avg_us.unwrap_or(us);
            (mech::APPLY_HEALTHY_PERCENT / 100.0 * avg).max(mech::APPLY_MIN_US) * 1e-6
        };
        let allowance = Duration::from_secs_f64(secs);
        self.allowance = Some(allowance);
        allowance
    }

    /// Ends the step `start` began: how long it took, and whether data is
    /// still waiting after it.
    pub fn finish(&mut self, used: Duration, backlog: bool) {
        let Some(allowance) = self.allowance.take() else { return };
        let excess_us = (used.as_secs_f64() - allowance.as_secs_f64()) * 1e6;
        self.unhealthy = backlog || excess_us > mech::APPLY_EXCESS_US;
    }

    /// Whether the budget is catching up (else healthy).
    pub fn catching_up(&self) -> bool {
        self.catching_up
    }

    /// Catch-up steps for a frame of `dt`: 60 a second, at most 5 a frame and
    /// 15 carried [verified: matches Roblox].
    fn catch_up_steps(&mut self, dt: f64) -> f64 {
        let acc = self.steps_acc + dt * mech::APPLY_CATCH_UP_RATE;
        let steps = acc.floor().min(mech::APPLY_CATCH_UP_STEPS_PER_FRAME);
        self.steps_acc = (acc - steps).min(mech::APPLY_CATCH_UP_STEPS_KEPT);
        steps.max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1.0 / 60.0;

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    /// Healthy frames (everything applied within the allowance) until the
    /// budget has settled into its healthy mode.
    fn settle(b: &mut ApplyBudget) {
        for _ in 0..600 {
            let a = b.start(FRAME, 1, Duration::ZERO);
            b.finish(a / 2, false);
        }
        assert!(!b.catching_up());
    }

    #[test]
    fn a_new_budget_catches_up_then_turns_healthy() {
        let mut b = ApplyBudget::default();
        assert!(b.catching_up());
        let first = b.start(FRAME, 3, Duration::ZERO);
        // one 60 Hz step, three packets: 3/120 s
        assert!((ms(first) - 25.0).abs() < 1e-6, "{first:?}");
        b.finish(Duration::from_millis(1), false);
        // healthy steps fill the 0.75 s bucket (draining 0.375 s a second) in
        // about 1.2 s
        let mut frames = 1;
        while b.catching_up() {
            let a = b.start(FRAME, 1, Duration::ZERO);
            b.finish(a / 2, false);
            frames += 1;
            assert!(frames < 200);
        }
        assert!((70..=76).contains(&frames), "{frames}");
        settle(&mut b);
        let a = b.start(FRAME, 10, Duration::ZERO);
        // 15 % of 16.7 ms
        assert!((ms(a) - 2.5).abs() < 1e-3, "{a:?}");
    }

    #[test]
    fn the_healthy_allowance_has_a_floor() {
        let mut b = ApplyBudget::default();
        let mut a = Duration::ZERO;
        for _ in 0..600 {
            a = b.start(1.0 / 240.0, 1, Duration::ZERO);
            b.finish(Duration::ZERO, false);
        }
        assert!(!b.catching_up());
        assert!((ms(a) - 1.6).abs() < 1e-9, "{a:?}");
    }

    #[test]
    fn late_data_after_an_unhealthy_step_catches_up_at_most_83_ms() {
        let mut b = ApplyBudget::default();
        settle(&mut b);
        // a step that left data waiting, not yet late: still healthy
        let a = b.start(FRAME, 8, Duration::from_millis(20));
        b.finish(a, true);
        let a = b.start(FRAME, 8, Duration::from_millis(50));
        assert!(!b.catching_up());
        b.finish(a, true);
        // older than 100 ms: catch-up, 5 packets × 1 step
        let a = b.start(FRAME, 8, Duration::from_millis(120));
        assert!(b.catching_up());
        assert!((ms(a) - 5.0 / 120.0 * 1000.0).abs() < 1e-6, "{a:?}");
        b.finish(a, true);
        // a long frame accrues 4 steps: 5 × 4 capped at 10 units, 83 ms
        let a = b.start(1.0 / 15.0, 8, Duration::from_millis(200));
        assert!((ms(a) - 10.0 / 120.0 * 1000.0).abs() < 1e-6, "{a:?}");
        b.finish(a, true);
        // unhealthy steps keep catching up
        let a = b.start(FRAME, 1, Duration::from_millis(50));
        assert!(b.catching_up());
        b.finish(a, false);
    }

    #[test]
    fn sustained_backlog_catches_up_once_its_bucket_is_full() {
        let mut b = ApplyBudget::default();
        settle(&mut b);
        // never late, but always leaving data behind: 0.3 s of capacity
        // filling at 1 − 0.15 s a second, about 0.35 s
        let mut frames = 0;
        while !b.catching_up() {
            let a = b.start(FRAME, 2, Duration::from_millis(30));
            b.finish(a, true);
            frames += 1;
            assert!(frames < 100);
        }
        assert!((20..=24).contains(&frames), "{frames}");
    }

    #[test]
    fn an_overrun_step_is_unhealthy() {
        let mut b = ApplyBudget::default();
        settle(&mut b);
        let a = b.start(FRAME, 1, Duration::ZERO);
        b.finish(a + Duration::from_micros(400), false);
        assert!(!b.unhealthy);
        let a = b.start(FRAME, 1, Duration::ZERO);
        b.finish(a + Duration::from_micros(600), false);
        assert!(b.unhealthy);
    }

    #[test]
    fn idle_frames_are_no_steps() {
        let mut b = ApplyBudget::default();
        settle(&mut b);
        let a = b.start(FRAME, 1, Duration::ZERO);
        b.finish(a, true);
        assert!(b.unhealthy);
        for _ in 0..30 {
            assert_eq!(b.start(FRAME, 0, Duration::ZERO), Duration::ZERO);
            b.finish(Duration::from_millis(5), false);
        }
        // the verdict stands and the idle half second goes into the next
        // step's span: more than the 0.3 s healthy bucket holds
        assert!(b.unhealthy);
        b.start(FRAME, 1, Duration::ZERO);
        assert!(b.catching_up());
    }
}
