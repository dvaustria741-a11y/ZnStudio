//! The browser's stand-in for media.rs's decode workers. A page has one
//! thread, so its assets are decoded there a slice at a time.
use super::{DecodeInput, DecodeJob, ProbeJob, pcm_cached};
use crate::audio::PcmDecode;
use rustudio_core::mech;
use rustudio_core::time::{Duration, Instant};
use std::cell::RefCell;

#[derive(Default)]
struct Jobs {
    probes: Vec<ProbeJob>,
    decodes: Vec<(DecodeJob, Option<PcmDecode>)>,
    /// No slice before this.
    rest_until: Option<Instant>,
}

thread_local! {
    static JOBS: RefCell<Jobs> = RefCell::default();
}

pub(super) fn queue_decode(job: DecodeJob) -> bool {
    JOBS.with_borrow_mut(|j| j.decodes.push((job, None)));
    true
}

pub(super) fn queue_probe(job: ProbeJob) -> bool {
    JOBS.with_borrow_mut(|j| j.probes.push(job));
    true
}

/// Most decoded audio kept for reuse, in bytes.
pub(super) fn pcm_cache_bytes() -> usize {
    if rustudio_core::studio_vfs::constrained_memory_browser() {
        mech::AUDIO_WEB_PCM_BYTES_SMALL
    } else {
        mech::AUDIO_WEB_PCM_BYTES
    }
}

/// One slice of the queued work.
pub(super) fn run_jobs() {
    JOBS.with_borrow_mut(|j| {
        if j.probes.is_empty() && j.decodes.is_empty() {
            return;
        }
        let start = Instant::now();
        if j.rest_until.is_some_and(|t| start < t) {
            return;
        }
        let end = start + Duration::from_millis(mech::AUDIO_WEB_DECODE_SLICE_MS);
        while j.work() && Instant::now() < end {}
        j.rest_until = Some(Instant::now() + Duration::from_millis(mech::AUDIO_WEB_DECODE_REST_MS));
    });
}

impl Jobs {
    /// A small piece of work; false when there is none left.
    fn work(&mut self) -> bool {
        if let Some(probe) = self.probes.pop() {
            probe.run();
            return true;
        }
        // The smallest file first: a game's sounds don't wait for its music.
        let smallest = |(_, (job, _)): &(usize, &(DecodeJob, _))| match &job.input {
            DecodeInput::Bytes(b) => b.len(),
        };
        let Some((i, _)) = self.decodes.iter().enumerate().min_by_key(smallest) else {
            return false;
        };
        let (job, decode) = &mut self.decodes[i];
        if let Some(d) = decode {
            if d.advance(1024) {
                if let (job, Some(d)) = self.decodes.swap_remove(i) {
                    job.done(Ok(d.finish()));
                }
            }
            return true;
        }
        // (another player of the same asset may have had it decoded)
        if let Some(p) = pcm_cached(&job.id) {
            let _ = job.result.send(Ok(p));
            self.decodes.swap_remove(i);
            return true;
        }
        let DecodeInput::Bytes(bytes) = &job.input;
        match PcmDecode::new(bytes) {
            Ok(d) => *decode = Some(d),
            Err(e) => self.decodes.swap_remove(i).0.done(Err(e)),
        }
        true
    }
}
