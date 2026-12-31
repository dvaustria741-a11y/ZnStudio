//! CPU work for assets off the render path: mesh parsing, skinned mesh
//! bases and the clothing / SurfaceAppearance composites. The render path
//! asks, gets "pending" and holds the part back (a mesh) or draws it
//! without (a composite); the finished result is uploaded later under a
//! per-frame budget (assets.rs `MeshCache`, `TextureCache`).
//!
//! As in Roblox's client: meshes are parsed on async worker tasks and only
//! their GPU buffers are built on the render thread; textures decode the same
//! way and upload under a 4 ms per-frame budget. Clothing and SurfaceAppearance
//! composites stay on CPU here (`assets.rs` `r15_composite`, `composite_over`),
//! run on these workers instead of on the main frame thread.

use std::sync::{mpsc, Arc, LazyLock, Mutex};

type Job = Box<dyn FnOnce() + Send>;

/// The pool: half the cores (at least one, at most four), shared by every
/// cache. Decodes have their own (texture.rs `decode_async`).
static POOL: LazyLock<Mutex<mpsc::Sender<Job>>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    let n = if cfg!(any(target_os = "ios", target_os = "android")) {
        1
    } else {
        (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2)
            .clamp(1, crate::mech::ASSET_WORK_THREADS)
    };
    for i in 0..n {
        let rx = rx.clone();
        let _ = std::thread::Builder::new().name(format!("asset-work-{i}")).spawn(move || loop {
            let job = rx.lock().ok().and_then(|r| r.recv().ok());
            let Some(job) = job else { return };
            let _p = crate::profiler::scope("asset_work", crate::profiler::Cat::Assets);
            job();
        });
    }
    Mutex::new(tx)
});

/// Runs `job` on the asset workers (on `wasm32`, paced asynchronously on the
/// main event loop so bursts of mesh parses / composites never spawn OS
/// threads or freeze the browser tab).
pub fn spawn(job: impl FnOnce() + Send + 'static) {
    let job = crate::loading::counted(job);
    #[cfg(target_arch = "wasm32")]
    {
        use std::cell::RefCell;
        use std::collections::VecDeque;
        thread_local! {
            static QUEUE: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
            static RUNNING: RefCell<bool> = const { RefCell::new(false) };
        }
        QUEUE.with(|q| q.borrow_mut().push_back(Box::new(job)));
        let should_start = RUNNING.with(|r| {
            let mut b = r.borrow_mut();
            if *b {
                false
            } else {
                *b = true;
                true
            }
        });
        if should_start {
            wasm_bindgen_futures::spawn_local(async {
                loop {
                    let t0 = crate::time::Instant::now();
                    let mut ran = false;
                    while let Some(job) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
                        ran = true;
                        job();
                        // Yield back to the browser once ~4 ms of CPU work ran.
                        if t0.elapsed().as_secs_f32() * 1000.0 >= 4.0 {
                            break;
                        }
                    }
                    if !ran || QUEUE.with(|q| q.borrow().is_empty()) {
                        RUNNING.with(|r| *r.borrow_mut() = false);
                        return;
                    }
                    crate::studio_vfs::sleep_ms(0).await;
                }
            });
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(tx) = POOL.lock() {
        let _ = tx.send(Box::new(job));
    }
}

/// Results of background jobs keyed by what asked for them, each with the
/// ticket it was started under: a result whose key was forgotten (or
/// started again) since is dropped on arrival.
pub struct Jobs<T> {
    running: std::collections::HashMap<String, u64>,
    next: u64,
    done: std::collections::HashMap<String, T>,
    chan: (mpsc::Sender<(String, u64, T)>, mpsc::Receiver<(String, u64, T)>),
}

impl<T> Default for Jobs<T> {
    fn default() -> Self {
        Jobs { running: Default::default(), next: 0, done: Default::default(), chan: mpsc::channel() }
    }
}

impl<T: Send + 'static> Jobs<T> {
    /// Starts `work` for `key` unless it is running or finished already.
    pub fn start(&mut self, key: &str, work: impl FnOnce() -> T + Send + 'static) {
        if self.running.contains_key(key) || self.done.contains_key(key) {
            return;
        }
        self.next += 1;
        let ticket = self.next;
        self.running.insert(key.to_string(), ticket);
        let tx = self.chan.0.clone();
        let key = key.to_string();
        spawn(move || {
            let _ = tx.send((key, ticket, work()));
        });
    }

    /// Collects finished jobs; true when any arrived.
    pub fn poll(&mut self) -> bool {
        let mut any = false;
        while let Ok((key, ticket, r)) = self.chan.1.try_recv() {
            if self.running.get(&key) == Some(&ticket) {
                self.running.remove(&key);
                self.done.insert(key, r);
                any = true;
            }
        }
        any
    }

    pub fn running(&self, key: &str) -> bool {
        self.running.contains_key(key)
    }

    /// A result is waiting to be taken.
    pub fn finished(&self, key: &str) -> bool {
        self.done.contains_key(key)
    }

    /// A finished result, taken.
    pub fn take(&mut self, key: &str) -> Option<T> {
        self.done.remove(key)
    }

    /// Puts a taken result back (its upload waits for the next frame).
    pub fn put_back(&mut self, key: String, r: T) {
        self.done.insert(key, r);
    }

    /// Drops `key`'s job and result: a running one's result is ignored.
    pub fn forget(&mut self, key: &str) {
        self.running.remove(key);
        self.done.remove(key);
    }

    /// Keys running or finished and not taken.
    pub fn len(&self) -> usize {
        self.running.len() + self.done.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait<T: Send + 'static>(jobs: &mut Jobs<T>) {
        let t0 = std::time::Instant::now();
        while !jobs.running.is_empty() && t0.elapsed().as_secs() < 10 {
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn a_forgotten_job_result_is_dropped() {
        let mut jobs: Jobs<u32> = Jobs::default();
        let (go, gate) = mpsc::channel::<()>();
        jobs.start("a", move || {
            let _ = gate.recv();
            1
        });
        jobs.forget("a");
        jobs.start("a", || 2);
        let _ = go.send(());
        wait(&mut jobs);
        // (the first job's 1 arrives under an old ticket)
        assert_eq!(jobs.take("a"), Some(2));
        assert!(jobs.is_empty());
    }
}
