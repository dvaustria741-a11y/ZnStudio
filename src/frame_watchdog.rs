//! Independent frame progress diagnostics; never holds a lock across editor work.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

const DEFAULT_IN_FRAME_LIMIT: Duration = Duration::from_secs(3);

struct Progress {
    completed: Instant,
    frame_started: Instant,
    in_frame_limit: Duration,
    in_frame: bool,
    frame_seq: u64,
    stage: &'static str,
    pending: String,
    active: bool,
}

impl Progress {
    /// Stalled either when:
    /// - A single `frame()` call has been executing on the main thread past
    ///   `in_frame_limit` (default 3 s; catches infinite loops / hangs in Edit
    ///   mode as well as Play mode), or
    /// - Continuous frames are expected (Play / screenshot) and > 5 s passed
    ///   since the last completed frame.
    fn stalled(&self, now: Instant) -> bool {
        (self.in_frame && now.saturating_duration_since(self.frame_started) > self.in_frame_limit)
            || (self.active && now.saturating_duration_since(self.completed) > Duration::from_secs(5))
    }

    fn stall_elapsed(&self, now: Instant) -> Duration {
        if self.in_frame {
            now.saturating_duration_since(self.frame_started)
        } else {
            now.saturating_duration_since(self.completed)
        }
    }
}

pub struct Watchdog {
    state: Arc<Mutex<Progress>>,
    stop: Arc<AtomicBool>,
}

impl Watchdog {
    pub fn new(ctx: egui::Context) -> Self {
        let now = Instant::now();
        let state = Arc::new(Mutex::new(Progress {
            completed: now,
            frame_started: now,
            in_frame_limit: DEFAULT_IN_FRAME_LIMIT,
            in_frame: false,
            frame_seq: 0,
            stage: "startup",
            pending: String::new(),
            active: false,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let main_thread = linux_stack::arm_main_thread();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let main_tid = linux_cpu::current_tid();
        let (s, done) = (state.clone(), stop.clone());
        std::thread::Builder::new()
            .name("frame watchdog".into())
            .spawn(move || {
                let mut reported = false;
                #[cfg(any(target_os = "linux", target_os = "android"))]
                let mut cpu_watch = linux_cpu::CpuSpinWatch::new(main_tid);
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    let (base_stalled, in_frame, frame_seq, elapsed_s, stage, pending) = {
                        let p = s.lock().unwrap();
                        let now = Instant::now();
                        (
                            p.stalled(now),
                            p.in_frame,
                            p.frame_seq,
                            p.stall_elapsed(now).as_secs_f32(),
                            p.stage,
                            p.pending.clone(),
                        )
                    };
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    let cpu_spin_secs = cpu_watch.tick(frame_seq);
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    let cpu_spin_secs: u32 = 0;
                    let cpu_spinning = cpu_spin_secs >= 3;
                    let stalled = base_stalled || cpu_spinning;
                    if stalled && !reported {
                        let kind = if in_frame {
                            "in-frame stall"
                        } else if cpu_spinning {
                            "main-thread CPU spin"
                        } else {
                            "frame stall"
                        };
                        let msg = format!(
                            "rustudio {kind}: {elapsed_s:.1}s (cpu_spin={cpu_spin_secs}s); last completed stage={stage}; pending={pending}"
                        );
                        eprintln!("{msg}");
                        log::error!("{msg}");
                        dump_waits();
                        #[cfg(all(target_os = "linux", target_env = "gnu"))]
                        if in_frame || cpu_spinning {
                            if let Some(path) = linux_stack::sample_main_thread(main_thread) {
                                let note = format!("rustudio stall backtrace written to {path}");
                                eprintln!("{note}");
                                log::error!("{note}");
                            }
                        }
                    }
                    reported = stalled;
                    // A fresh cross-thread repaint event recovers an event loop whose
                    // previous redraw was consumed without delivering another frame.
                    if stalled && !in_frame && !cpu_spinning {
                        ctx.request_repaint();
                    }
                }
            })
            .expect("frame watchdog");
        Self { state, stop }
    }

    pub fn stage(&self, stage: &'static str, pending: &str) {
        let mut p = self.state.lock().unwrap();
        p.stage = stage;
        p.pending = pending.into();
    }

    pub fn begin(&self, active: bool) {
        let mut p = self.state.lock().unwrap();
        p.active = active;
        p.in_frame = true;
        p.frame_seq = p.frame_seq.wrapping_add(1);
        p.frame_started = Instant::now();
        p.in_frame_limit = DEFAULT_IN_FRAME_LIMIT;
        p.stage = "previous frame";
        p.pending = "asset polling".into();
    }

    /// Temporarily raises the in-frame stall budget for an expected blocking
    /// operation (such as synchronous Play startup waiting on account/avatar
    /// settlement in headless/harness runs), then resets the frame timer and
    /// restores the default 3 s limit when `f` returns or unwinds.
    pub fn with_in_frame_budget<R>(
        &self,
        stage: &'static str,
        pending: &str,
        budget: Duration,
        f: impl FnOnce() -> R,
    ) -> R {
        struct Guard<'a> {
            state: &'a Mutex<Progress>,
            prev_stage: &'static str,
            prev_pending: String,
            prev_limit: Duration,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let mut p = self.state.lock().unwrap();
                p.stage = self.prev_stage;
                p.pending = std::mem::take(&mut self.prev_pending);
                p.in_frame_limit = self.prev_limit;
                p.frame_started = Instant::now();
                p.frame_seq = p.frame_seq.wrapping_add(1);
            }
        }
        let guard = {
            let mut p = self.state.lock().unwrap();
            let prev_stage = p.stage;
            let prev_pending = std::mem::replace(&mut p.pending, pending.into());
            let prev_limit = p.in_frame_limit;
            p.stage = stage;
            p.in_frame_limit = budget.max(DEFAULT_IN_FRAME_LIMIT);
            p.frame_started = Instant::now();
            p.frame_seq = p.frame_seq.wrapping_add(1);
            Guard { state: &self.state, prev_stage, prev_pending, prev_limit }
        };
        let out = f();
        drop(guard);
        out
    }

    /// The compositor isn't drawing the window (app.rs hidden_tick): no
    /// frames are expected until it shows again, when `begin` re-arms this.
    pub fn hidden(&self) {
        let mut p = self.state.lock().unwrap();
        p.active = false;
        p.in_frame = false;
        p.in_frame_limit = DEFAULT_IN_FRAME_LIMIT;
    }

    pub fn complete(&self) {
        let mut p = self.state.lock().unwrap();
        p.completed = Instant::now();
        p.in_frame = false;
        p.in_frame_limit = DEFAULT_IN_FRAME_LIMIT;
        p.frame_seq = p.frame_seq.wrapping_add(1);
        p.stage = "UI frame";
        p.pending = "eframe GPU submission/presentation or next redraw event".into();
    }
}

/// Linux exposes wait channels without ptrace, even when attaching is restricted.
fn dump_waits() {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return;
    };
    for task in tasks.flatten() {
        let path = task.path();
        let name = std::fs::read_to_string(path.join("comm")).unwrap_or_default();
        let wait = std::fs::read_to_string(path.join("wchan")).unwrap_or_default();
        let stat = std::fs::read_to_string(path.join("stat")).unwrap_or_default();
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("?");
        let line = format!(
            "rustudio thread: tid={} name={} state={} wchan={}",
            task.file_name().to_string_lossy(),
            name.trim(),
            state,
            wait.trim()
        );
        eprintln!("{line}");
        log::error!("{line}");
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_cpu {
    pub fn current_tid() -> i64 {
        unsafe { libc::syscall(libc::SYS_gettid) as i64 }
    }

    pub fn parse_stat_cpu_ticks(stat: &str) -> Option<u64> {
        let (_, rest) = stat.rsplit_once(')')?;
        let mut fields = rest.split_whitespace();
        let utime: u64 = fields.nth(11)?.parse().ok()?;
        let stime: u64 = fields.next()?.parse().ok()?;
        Some(utime.saturating_add(stime))
    }

    pub struct CpuSpinWatch {
        stat_path: String,
        threshold_ticks: u64,
        last_seq: u64,
        last_ticks: Option<u64>,
        consecutive_secs: u32,
    }

    impl CpuSpinWatch {
        pub fn new(tid: i64) -> Self {
            let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            let ticks_per_sec = if clk_tck > 0 { clk_tck as u64 } else { 100 };
            let stat_path = format!("/proc/self/task/{tid}/stat");
            let last_ticks = std::fs::read_to_string(&stat_path)
                .ok()
                .and_then(|s| parse_stat_cpu_ticks(&s));
            Self {
                stat_path,
                // >= 70% of one CPU core over a 1s sample with no frame progress.
                threshold_ticks: (ticks_per_sec * 7 / 10).max(1),
                last_seq: 0,
                last_ticks,
                consecutive_secs: 0,
            }
        }

        pub fn tick(&mut self, frame_seq: u64) -> u32 {
            let cur_ticks = std::fs::read_to_string(&self.stat_path)
                .ok()
                .and_then(|s| parse_stat_cpu_ticks(&s));
            let spinning_now = match (self.last_ticks, cur_ticks) {
                (Some(prev), Some(cur)) if frame_seq == self.last_seq => {
                    cur.saturating_sub(prev) >= self.threshold_ticks
                }
                _ => false,
            };
            self.last_seq = frame_seq;
            self.last_ticks = cur_ticks;
            if spinning_now {
                self.consecutive_secs = self.consecutive_secs.saturating_add(1);
            } else {
                self.consecutive_secs = 0;
            }
            self.consecutive_secs
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod linux_stack {
    use std::ffi::CString;
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn backtrace(buffer: *mut *mut libc::c_void, size: libc::c_int) -> libc::c_int;
        fn backtrace_symbols_fd(
            buffer: *const *mut libc::c_void,
            size: libc::c_int,
            fd: libc::c_int,
        );
    }

    static STALL_PATH: OnceLock<CString> = OnceLock::new();

    extern "C" fn sigusr2_handler(_sig: libc::c_int) {
        let Some(path) = STALL_PATH.get() else {
            return;
        };
        let mut frames = [std::ptr::null_mut::<libc::c_void>(); 64];
        unsafe {
            let n = backtrace(frames.as_mut_ptr(), frames.len() as libc::c_int);
            let fd = libc::open(
                path.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                0o644,
            );
            if fd >= 0 {
                let hdr = b"=== rustudio main-thread stall backtrace ===\n";
                let _ = libc::write(fd, hdr.as_ptr().cast(), hdr.len());
                if n > 0 {
                    backtrace_symbols_fd(frames.as_ptr(), n, fd);
                }
                let _ = libc::close(fd);
            }
        }
    }

    /// Pre-loads libgcc_s unwind tables, prepares the stall dump path, installs
    /// the SIGUSR2 handler, and returns the calling (main) thread handle.
    pub fn arm_main_thread() -> libc::pthread_t {
        let mut dummy = [std::ptr::null_mut::<libc::c_void>(); 4];
        unsafe {
            let _ = backtrace(dummy.as_mut_ptr(), dummy.len() as libc::c_int);
        }
        let dir = rustudio_core::assets::cache_dir().join("crash");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("stall-{}.txt", std::process::id()));
        if let Ok(cstr) = CString::new(file.to_string_lossy().as_bytes()) {
            let _ = STALL_PATH.set(cstr);
        }
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = sigusr2_handler as *const () as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGUSR2, &sa, std::ptr::null_mut());
            libc::pthread_self()
        }
    }

    /// Sends SIGUSR2 to the main thread so it writes its live stack trace to disk.
    pub fn sample_main_thread(main_thread: libc::pthread_t) -> Option<String> {
        let path = STALL_PATH.get()?.to_string_lossy().into_owned();
        unsafe {
            libc::pthread_kill(main_thread, libc::SIGUSR2);
        }
        Some(path)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_stall_only_when_frames_are_expected() {
        let now = Instant::now();
        let mut p = Progress {
            completed: now,
            frame_started: now,
            in_frame_limit: DEFAULT_IN_FRAME_LIMIT,
            in_frame: false,
            frame_seq: 0,
            stage: "UI frame",
            pending: String::new(),
            active: true,
        };
        assert!(!p.stalled(now + Duration::from_secs(5)));
        assert!(p.stalled(now + Duration::from_secs(6)));
        p.active = false;
        assert!(!p.stalled(now + Duration::from_secs(60)));
        p.active = true;
        p.completed = now + Duration::from_secs(60);
        assert!(!p.stalled(now + Duration::from_secs(60)));
    }

    #[test]
    fn detects_in_frame_stall_in_edit_mode_without_idle_false_positives() {
        let now = Instant::now();
        let mut p = Progress {
            completed: now,
            frame_started: now,
            in_frame_limit: DEFAULT_IN_FRAME_LIMIT,
            in_frame: false,
            frame_seq: 0,
            stage: "UI frame",
            pending: String::new(),
            active: false,
        };
        // Idle between Edit-mode frames must never report a stall.
        assert!(!p.stalled(now + Duration::from_secs(300)));
        // Entering a frame that runs past 3s in Edit mode triggers a stall.
        p.in_frame = true;
        p.frame_started = now + Duration::from_secs(300);
        assert!(!p.stalled(now + Duration::from_secs(303)));
        assert!(p.stalled(now + Duration::from_secs(304)));
        // Extending the in-frame budget (e.g. synchronous Play startup) defers the stall.
        p.in_frame_limit = Duration::from_secs(25);
        assert!(!p.stalled(now + Duration::from_secs(320)));
        assert!(p.stalled(now + Duration::from_secs(326)));
        // Completing the frame clears the stall.
        p.in_frame = false;
        p.completed = now + Duration::from_secs(304);
        assert!(!p.stalled(now + Duration::from_secs(310)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_proc_stat_cpu_ticks() {
        let sample = "1675174 (rustudio) R 1 1675174 1675174 0 -1 4194304 123 0 0 0 3579 42 0 0 20 0";
        assert_eq!(linux_cpu::parse_stat_cpu_ticks(sample), Some(3621));
    }
}
