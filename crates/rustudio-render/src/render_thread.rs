//! The render thread: splits a frame's rendering between prepare (scene walk,
//! culling, and pass recording on the main thread) and perform (GPU command
//! encoding and submission on a dedicated render thread).
//!
//! Here the main thread prepares: it culls, uploads and records the frame's
//! passes. wgpu encodes the recorded passes into the driver's command
//! buffers in `CommandEncoder::finish`, the bulk of a frame's CPU cost, so
//! the perform half is `finish` and `Queue::submit`, on this thread, in the
//! order the work was handed over. `wait` joins it: before egui paints the
//! window (it shows the viewport texture the frame drew, so no frame of
//! latency is added), before a read-back, and so before the next frame's
//! first queue write (writes are staged on the queue and land at its next
//! submit, so one made while a frame's commands wait here would reach them
//! first). Between the hand-over and the join the main thread records the
//! rest of the frame and builds egui's.
//!
//! RUSTUDIO_RENDER_THREAD=0 performs on the calling thread.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

use egui_wgpu::wgpu;

type Job = Box<dyn FnOnce() + Send>;

struct Done {
    /// Jobs finished (or panicked).
    count: u64,
    /// The first panic of a job, raised again on the thread that waits.
    panic: Option<Box<dyn std::any::Any + Send>>,
    /// The time spent performing since the last `wait` (ms, jobs).
    perform: (f64, u64),
}

struct Thread {
    tx: Mutex<std::sync::mpsc::Sender<Job>>,
    done: Mutex<Done>,
    cv: Condvar,
}

static THREAD: LazyLock<Option<Thread>> = LazyLock::new(|| {
    // (the window's painter joins this thread / flushes HELD before egui's paint)
    egui_wgpu::prewarm::set_before_paint(wait);
    if cfg!(target_arch = "wasm32") || std::env::var("RUSTUDIO_RENDER_THREAD").is_ok_and(|v| v == "0") {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    let spawned = std::thread::Builder::new()
        .name("rustudio-render".into())
        .stack_size(crate::SHADER_STACK_SIZE)
        .spawn(move || {
        rustudio_core::thermal::register_current_render_thread();
        // (waits for this initializer to finish)
        let Some(me) = THREAD.as_ref() else { return };
        for job in rx {
            let t0 = rustudio_core::time::Instant::now();
            let span = rustudio_core::profiler::scope("render_perform", rustudio_core::profiler::Cat::Render);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            drop(span);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let mut d = me.done.lock().unwrap_or_else(|e| e.into_inner());
            d.count += 1;
            d.perform.0 += ms;
            d.perform.1 += 1;
            if let Err(p) = result {
                d.panic.get_or_insert(p);
            }
            me.cv.notify_all();
        }
    });
    spawned.ok().map(|_| Thread {
        tx: Mutex::new(tx),
        done: Mutex::new(Done { count: 0, panic: None, perform: (0.0, 0) }),
        cv: Condvar::new(),
    })
});
/// Jobs handed to the thread so far.
static SENT: AtomicU64 = AtomicU64::new(0);
/// Forces all jobs onto the calling thread (set on OpenGL / `Backend::Gl`,
/// where `wgpu-hal` guards the single GL context with a mutex that panics on
/// >1 s cross-thread contention on Windows WGL).
static INLINE: AtomicBool = AtomicBool::new(false);

/// Forces all future `run`/`finish`/`perform` work onto the calling thread.
/// Joins any already-queued jobs first so submission order is preserved.
pub fn set_inline(inline: bool) {
    if inline {
        egui_wgpu::prewarm::set_before_paint(wait);
        wait();
    }
    INLINE.store(inline, Ordering::Release);
}

/// Whether `run`/`finish`/`perform` execute synchronously on the calling thread.
pub fn is_inline() -> bool {
    INLINE.load(Ordering::Acquire)
}

/// Runs `job` on the render thread after the work handed over before it
/// (here, now, without one).
pub fn run(job: impl FnOnce() + Send + 'static) {
    if INLINE.load(Ordering::Acquire) {
        let _p = rustudio_core::bench::scope("render_inline_perform");
        job();
        return;
    }
    let Some(t) = THREAD.as_ref() else {
        let _p = rustudio_core::bench::scope("render_inline_perform");
        job();
        return;
    };
    SENT.fetch_add(1, Ordering::AcqRel);
    let sent = t.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Box::new(job));
    if let Err(std::sync::mpsc::SendError(job)) = sent {
        // (the thread is gone: perform here, and count it done)
        job();
        let mut d = t.done.lock().unwrap_or_else(|e| e.into_inner());
        d.count += 1;
    }
}

/// Command buffers finished ahead of their submit (`finish`) and what runs
/// after that submit: the next `perform` submits them first, in the same
/// `Queue::submit` (a submit costs wgpu ~0.5–1 ms of bookkeeping whatever
/// it carries: bench `r_submit` was 0.9 ms a frame for the scene alone).
/// Only the render thread (or, without one, the caller) touches it.
struct Held {
    owner: Option<Owner>,
    bufs: Vec<wgpu::CommandBuffer>,
    after: Vec<Job>,
}

/// Whose command buffers are held: the queue and the thread that handed
/// them over. wgpu compares queues by their id within their own instance
/// (`impl_eq_ord_hash_proxy!(CoreQueue => .id)`), so two instances' first
/// queues are equal; held buffers merged into another instance's submit
/// name ids in the wrong instance ("This command buffer has already been
/// submitted", the frame lost). Parallel tests each build their own
/// instance on their own thread; a player has one, on one thread.
#[derive(Clone)]
struct Owner {
    queue: wgpu::Queue,
    thread: std::thread::ThreadId,
}

impl Owner {
    fn of(queue: &wgpu::Queue) -> Self {
        Self { queue: queue.clone(), thread: std::thread::current().id() }
    }

    fn same(&self, other: &Self) -> bool {
        self.thread == other.thread && self.queue == other.queue
    }
}

static HELD: Mutex<Held> = Mutex::new(Held { owner: None, bufs: Vec::new(), after: Vec::new() });

/// Submits what is held for `owner` (another owner's on its own first)
/// with `bufs`, then runs the held and the given `after`s.
fn submit_with_held(owner: &Owner, bufs: Vec<wgpu::CommandBuffer>, after: Option<Job>) {
    let mut h = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let held_owner = h.owner.take();
    let held = std::mem::take(&mut h.bufs);
    let afters = std::mem::take(&mut h.after);
    drop(h);
    let all = match held_owner {
        Some(o) if !o.same(owner) => {
            o.queue.submit(held);
            bufs
        }
        _ => held.into_iter().chain(bufs).collect(),
    };
    owner.queue.submit(all);
    afters.into_iter().chain(after).for_each(|a| a());
}

/// Finishes `encoders` on the render thread and holds them for the next
/// `perform`'s submit; `after` runs after that submit.
pub fn finish(queue: &wgpu::Queue, encoders: Vec<wgpu::CommandEncoder>, after: Option<Job>) {
    let owner = Owner::of(queue);
    run(move || {
        let bufs: Vec<_> = encoders.into_iter().map(wgpu::CommandEncoder::finish).collect();
        let mut h = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = h.owner.take().filter(|o| !o.same(&owner)) {
            let held = std::mem::take(&mut h.bufs);
            let afters = std::mem::take(&mut h.after);
            o.queue.submit(held);
            afters.into_iter().for_each(|a| a());
        }
        h.owner = Some(owner);
        h.bufs.extend(bufs);
        h.after.extend(after);
    });
}

/// Finishes `encoders` and submits them, after anything held, as one batch
/// on the render thread, then runs `after` there (what must follow the
/// submit: a read-back's `map_async`).
pub fn perform(queue: &wgpu::Queue, encoders: Vec<wgpu::CommandEncoder>, after: Option<Job>) {
    let owner = Owner::of(queue);
    run(move || {
        let bufs: Vec<_> = encoders.into_iter().map(wgpu::CommandEncoder::finish).collect();
        submit_with_held(&owner, bufs, after);
    });
}

/// Blocks until everything handed over has been performed ("WaitForRenderThread"),
/// then submits anything still held (a `finish` no `perform` followed).
/// A job's panic is raised again here.
pub fn wait() {
    let sent = SENT.load(Ordering::Acquire);
    // (`sent` is 0 until a job went to the thread: no thread made here)
    if let Some(t) = (sent > 0).then(|| THREAD.as_ref()).flatten() {
        let mut d = t.done.lock().unwrap_or_else(|e| e.into_inner());
        if d.count < sent {
            let _w = rustudio_core::bench::scope("render_thread_wait");
            while d.count < sent {
                d = t.cv.wait(d).unwrap_or_else(|e| e.into_inner());
            }
        }
        let (ms, jobs) = std::mem::take(&mut d.perform);
        let panic = d.panic.take();
        drop(d);
        if jobs > 0 {
            // (the render thread's own time, in the bench as one call a job)
            rustudio_core::bench::add("render_thread_perform", ms, jobs);
        }
        if let Some(p) = panic {
            // (with its message: the render thread's own report went to that
            // thread's output, which a test harness hands to whichever test
            // first started the thread)
            let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned());
            match msg {
                Some(msg) => panic!("render thread: {msg}"),
                None => std::panic::resume_unwind(p),
            }
        }
    }
    let owner = HELD.lock().unwrap_or_else(|e| e.into_inner()).owner.clone();
    if let Some(owner) = owner {
        submit_with_held(&owner, Vec::new(), None);
    }
}

/// Worker threads that call into the GPU device off the render thread (the
/// light grid's upload, pipeline builds, world-GUI mips). Each holds a
/// [`GpuWork`] while it does; [`quiesce`] stops new ones and waits for the
/// rest before the process exits, as `wait` does for the render thread: an
/// exit tearing the driver down under a worker's `create_buffer` crashed the
/// process (SIGSEGV in libnvidia-glcore under `GridUpload::of_build`).
static WORKERS: Workers = Workers::new();

struct Workers {
    /// (workers holding the device, exiting)
    state: Mutex<(usize, bool)>,
    done: Condvar,
}

impl Workers {
    const fn new() -> Self {
        Workers { state: Mutex::new((0, false)), done: Condvar::new() }
    }

    fn enter(&'static self) -> Option<GpuWork> {
        let mut w = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if w.1 {
            return None;
        }
        w.0 += 1;
        Some(GpuWork(self))
    }

    fn quiesce(&self, limit: std::time::Duration) -> bool {
        let mut w = self.state.lock().unwrap_or_else(|e| e.into_inner());
        w.1 = true;
        let until = rustudio_core::time::Instant::now() + limit;
        while w.0 > 0 {
            let left = until.saturating_duration_since(rustudio_core::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            w = self.done.wait_timeout(w, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

/// One worker's hold on the device; dropping it lets an exit proceed.
pub struct GpuWork(&'static Workers);

impl Drop for GpuWork {
    fn drop(&mut self) {
        let mut w = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        w.0 -= 1;
        if w.0 == 0 {
            self.0.done.notify_all();
        }
    }
}

/// A hold for a worker about to use the device; None once the process is
/// exiting, and the worker skips its GPU work.
pub fn gpu_work() -> Option<GpuWork> {
    WORKERS.enter()
}

/// The process is exiting: a worker with much to do leaves the rest.
pub fn is_exiting() -> bool {
    WORKERS.state.lock().unwrap_or_else(|e| e.into_inner()).1
}

/// For the exits that don't call [`quiesce`], such as a test harness's. (Once
/// for each renderer, as exit handlers run last first: a driver loaded for a
/// later one would otherwise be taken down before its workers end.)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn quiesce_at_exit() {
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> std::ffi::c_int;
    }
    extern "C" fn end() {
        quiesce(std::time::Duration::from_secs(60));
    }
    // SAFETY: `end` only locks and waits, and is never unloaded.
    unsafe { atexit(end) };
}

/// Refuses new GPU work and waits, at most `limit`, for the workers holding
/// the device. True when none is left.
pub fn quiesce(limit: std::time::Duration) -> bool {
    WORKERS.quiesce(limit)
}

#[cfg(test)]
mod tests {
    use super::wgpu;
    use std::sync::{Arc, Mutex};

    /// Two wgpu instances' queues compare equal (wgpu compares ids within
    /// an instance); held command buffers must still go to their own.
    #[test]
    fn another_instances_queue_is_another_owner() {
        let queue = || {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
            pollster::block_on(adapter.request_device(&Default::default())).ok().map(|(_, q)| q)
        };
        let Some(a) = queue() else {
            eprintln!("no GPU adapter here: skipped");
            return;
        };
        let b = std::thread::spawn(move || queue().map(|q| super::Owner::of(&q))).join().unwrap().unwrap();
        let here = super::Owner::of(&a);
        assert!(here.same(&super::Owner::of(&a)));
        assert!(!here.same(&b), "a queue of another instance, handed over from another thread");
    }

    #[test]
    fn jobs_run_in_order_and_wait_joins_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..50 {
            let s = seen.clone();
            super::run(move || {
                std::thread::sleep(std::time::Duration::from_micros(50));
                s.lock().unwrap().push(i);
            });
        }
        super::wait();
        assert_eq!(*seen.lock().unwrap(), (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn quiesce_waits_for_a_worker_and_refuses_new_ones() {
        static W: super::Workers = super::Workers::new();
        let held = W.enter().expect("open before the exit");
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(held);
        });
        let t0 = std::time::Instant::now();
        assert!(W.quiesce(std::time::Duration::from_secs(5)));
        assert!(t0.elapsed() >= std::time::Duration::from_millis(40));
        assert!(W.enter().is_none());
        worker.join().unwrap();
    }

    #[test]
    fn quiesce_gives_up_on_a_stuck_worker() {
        static W: super::Workers = super::Workers::new();
        let held = W.enter().unwrap();
        assert!(!W.quiesce(std::time::Duration::from_millis(20)));
        drop(held);
    }

    #[test]
    fn inline_runs_on_calling_thread() {
        let caller = std::thread::current().id();
        super::set_inline(true);
        assert!(super::is_inline());
        let ran_on = Arc::new(Mutex::new(None));
        let slot = ran_on.clone();
        super::run(move || {
            *slot.lock().unwrap() = Some(std::thread::current().id());
        });
        super::set_inline(false);
        assert_eq!(*ran_on.lock().unwrap(), Some(caller));
    }
}
