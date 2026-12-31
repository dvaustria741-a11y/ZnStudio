//! Counts the background work a picture may still change with: downloads,
//! image decodes, mesh parses, fonts, the sky and the light grid. A
//! `--headless --screenshot` run waits for it (`Game::loading`).

use std::sync::atomic::{AtomicUsize, Ordering};

static JOBS: AtomicUsize = AtomicUsize::new(0);

struct Job;

impl Drop for Job {
    fn drop(&mut self) {
        JOBS.fetch_sub(1, Ordering::Release);
    }
}

/// `job`, counted from now until it has run (or is dropped without running).
pub fn counted<R>(job: impl FnOnce() -> R) -> impl FnOnce() -> R {
    JOBS.fetch_add(1, Ordering::Relaxed);
    let running = Job;
    move || {
        let _running = running;
        job()
    }
}

/// Whether any of that work is queued or running.
pub fn busy() -> bool {
    JOBS.load(Ordering::Acquire) > 0
}
