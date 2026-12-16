//! Cross-platform monotonic and wall-clock time types.
//!
//! On native targets these re-export `std::time`. On `wasm32-unknown-unknown`,
//! `std::time::Instant::now()` panics at runtime, so this module re-exports
//! `web_time` (backed by `performance.now()` and `Date.now()`).

#[cfg(not(target_arch = "wasm32"))]
pub use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_arch = "wasm32")]
pub use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_is_monotonic() {
        let a = Instant::now();
        let b = Instant::now();
        assert!(b >= a);
    }

    #[test]
    fn system_time_after_unix_epoch() {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after UNIX_EPOCH");
        assert!(elapsed.as_secs() > 0);
    }
}
