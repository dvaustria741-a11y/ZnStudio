//! The guest shares one bounded window with the host. Callers above
//! the limit remain local until a reliable completion frees a slot.
use super::*;
use std::collections::VecDeque;

pub(super) const WINDOW: usize = 64;
type Waiters = Vec<Arc<AtomicBool>>;

#[derive(Default)]
pub(super) struct Requests {
    next: u64,
    pending: VecDeque<([f32; 3], Waiters)>,
    sent: HashMap<u64, Waiters>,
}

impl Requests {
    pub(super) fn queue(
        &mut self,
        requests: &mut Vec<replicate::StreamRequest>,
        local: Option<Ref>,
    ) {
        // Only coalesce calls made in the same tick. A new call in a
        // later tick can legitimately extend a region's hold time.
        let mut batch = rustc_hash::FxHashMap::default();
        let multiple = requests.len() > 1;
        for request in requests.drain(..) {
            if Some(request.player) != local || !request.position.is_finite() {
                // Same no-op as in-process Streaming::step. The host
                // never receives an invalid position or another player.
                request.complete.store(true, Ordering::Release);
                continue;
            }
            let point = request.position.to_array();
            if multiple {
                let i = *batch
                    .entry(point.map(f32::to_bits))
                    .or_insert(self.pending.len());
                if let Some((_, waiters)) = self.pending.get_mut(i) {
                    waiters.push(request.complete);
                    continue;
                }
            }
            self.pending.push_back((point, vec![request.complete]));
        }
    }

    pub(super) fn take(&mut self) -> Option<ToHost> {
        if self.sent.len() >= WINDOW {
            return None;
        }
        let (point, waiters) = loop {
            let (point, waiters) = self.pending.pop_front()?;
            if waiters.iter().any(|w| !w.load(Ordering::Relaxed)) {
                break (point, waiters);
            }
        };
        self.next += 1;
        self.sent.insert(self.next, waiters);
        Some(ToHost::Stream(self.next, point))
    }

    // Keep sent IDs until the host acknowledges them. Otherwise a
    // timeout can accidentally open more than WINDOW slots on the host.
    pub(super) fn cancellations(&mut self) -> impl Iterator<Item = u64> + '_ {
        self.sent.iter_mut().filter_map(|(&id, waiters)| {
            if waiters.is_empty() || waiters.iter().any(|w| !w.load(Ordering::Relaxed)) {
                return None;
            }
            waiters.clear();
            Some(id)
        })
    }

    pub(super) fn abandon(&mut self) {
        for (_, waiters) in self.pending.drain(..) {
            for waiter in waiters {
                waiter.store(true, Ordering::Release);
            }
        }
        // The reliable pressure message cancels these at the host too.
        for waiters in self.sent.values_mut() {
            for waiter in waiters.drain(..) {
                waiter.store(true, Ordering::Release);
            }
        }
    }

    pub(super) fn finish(&mut self, id: u64) {
        if let Some(waiters) = self.sent.remove(&id) {
            for done in waiters {
                done.store(true, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(player: Ref, x: f32) -> replicate::StreamRequest {
        replicate::StreamRequest {
            player,
            position: Vec3::X * x,
            complete: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn guest_cancels_only_the_last_waiter_and_keeps_the_slot_until_ack() {
        let local = Ref::new();
        let mut q = Requests::default();
        let mut calls = vec![request(local, 1.), request(local, 1.), request(local, 2.)];
        let flags: Vec<_> = calls.iter().map(|r| r.complete.clone()).collect();
        q.queue(&mut calls, Some(local));
        assert!(matches!(q.take(), Some(ToHost::Stream(1, _))));
        flags[0].store(true, Ordering::Relaxed);
        assert!(q.cancellations().next().is_none());
        flags[1].store(true, Ordering::Relaxed);
        assert_eq!(q.cancellations().collect::<Vec<_>>(), vec![1]);
        assert!(q.cancellations().next().is_none());
        assert_eq!(q.sent.len(), 1);
        flags[2].store(true, Ordering::Relaxed);
        assert!(q.take().is_none());
        q.finish(1);
        assert!(q.sent.is_empty());
    }

    #[test]
    fn guest_pressure_resumes_sent_and_queued_calls_without_reusing_ids() {
        let local = Ref::new();
        let mut q = Requests::default();
        let mut calls = vec![request(local, 1.), request(local, 2.)];
        let flags: Vec<_> = calls.iter().map(|r| r.complete.clone()).collect();
        q.queue(&mut calls, Some(local));
        assert!(matches!(q.take(), Some(ToHost::Stream(1, _))));
        q.abandon();
        assert!(flags.iter().all(|f| f.load(Ordering::Acquire)));
        assert!(q.take().is_none() && q.cancellations().next().is_none());
        assert_eq!(q.sent.len(), 1);
        let next = request(local, 1.);
        let flag = next.complete.clone();
        q.queue(&mut vec![next], Some(local));
        assert!(matches!(q.take(), Some(ToHost::Stream(2, _))));
        q.finish(1);
        assert!(!flag.load(Ordering::Acquire));
        q.finish(2);
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn guest_streaming_window_releases_only_the_acknowledged_callers() {
        let local = Ref::new();
        let mut q = Requests::default();
        let mut batch = (0..=WINDOW)
            .map(|i| request(local, i as f32))
            .collect::<Vec<_>>();
        batch.push(request(local, 1.0));
        batch.push(request(local, f32::NAN));
        batch.push(request(Ref::new(), 2.0));
        let done: Vec<_> = batch.iter().map(|r| r.complete.clone()).collect();
        let complete = |i: usize| done[i].load(Ordering::Acquire);
        q.queue(&mut batch, Some(local));
        assert!(batch.is_empty());
        assert!(complete(WINDOW + 2) && complete(WINDOW + 3));
        for i in 0..WINDOW {
            let Some(ToHost::Stream(id, point)) = q.take() else {
                panic!("missing request {i}")
            };
            assert_eq!((id, point[0]), (i as u64 + 1, i as f32));
        }
        assert!(q.take().is_none());
        q.finish(999);
        assert!(q.take().is_none());
        q.finish(2);
        assert!(complete(1) && complete(WINDOW + 1));
        assert!(!complete(0) && !complete(WINDOW));
        assert!(matches!(q.take(), Some(ToHost::Stream(id, _)) if id == WINDOW as u64 + 1));
        let next = request(local, 1.);
        let next_done = next.complete.clone();
        q.queue(&mut vec![next], Some(local));
        q.finish(2);
        assert!(q.take().is_none(), "duplicate ack granted a slot");
        for id in 1..=WINDOW as u64 + 1 {
            q.finish(id);
        }
        assert!((0..done.len()).all(complete));
        assert!(!next_done.load(Ordering::Acquire));
        let Some(ToHost::Stream(id, _)) = q.take() else {
            panic!("next tick lost its hold")
        };
        q.finish(id);
        assert!(next_done.load(Ordering::Acquire));
        assert!(q.take().is_none());
        assert!(q.sent.is_empty());
    }
}
