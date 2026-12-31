//! Android Dynamic Performance Framework (ADPF) native bridge.
//!
//! Dynamically loads `libandroid.so` symbols at runtime so the binary remains
//! compatible with `minSdkVersion = 28` while taking full advantage of newer
//! Android APIs when running on Android 11–15+ devices:
//!
//! - **Thermal API** (`AThermal_*`, API 30+/31+/35+):
//!   - Registers `AThermal_StatusCallback` for instant OS thermal status updates.
//!   - Queries device-specific headroom thresholds (`AThermal_getThermalHeadroomThresholds`, API 35+).
//!   - Polls 10-second forecasted thermal headroom (`AThermal_getThermalHeadroom`, API 31+,
//!     with JNI `PowerManager.getThermalHeadroom` fallback on API 30) strictly rate-limited
//!     to once every 2 seconds so Android never returns `NaN` from over-polling.
//! - **Performance Hint API** (`APerformanceHint_*`, API 33+/34+/35+):
//!   - Creates a hint session covering the main UI thread + dedicated `rustudio-render` thread.
//!   - Reports active CPU (and optional GPU on API 35+) work duration vs. frame target so
//!     Android's big.LITTLE scheduler clocks cores smoothly without over-volting idle frames.
//!   - Hints power-efficient scheduling (`APerformanceHint_setPreferPowerEfficiency`, API 35+)
//!     under elevated thermal pressure.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::thermal::{self, ThermalHeadroomThresholds, ThermalStatus};
use crate::time::{Duration, Instant};

const HEADROOM_FORECAST_SECONDS: i32 = 10;
/// `thermal.h`: calling `AThermal_getThermalHeadroom` faster than ~1 Hz may
/// return `NaN`. Poll every 2 s while foregrounded.
const HEADROOM_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Opaque NDK handles.
#[repr(C)]
struct AThermalManager {
    _private: [u8; 0],
}
#[repr(C)]
struct APerformanceHintManager {
    _private: [u8; 0],
}
#[repr(C)]
struct APerformanceHintSession {
    _private: [u8; 0],
}
#[repr(C)]
struct AWorkDuration {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AThermalHeadroomThreshold {
    headroom: f32,
    thermal_status: i32,
}

type AThermalStatusCallback = unsafe extern "C" fn(data: *mut c_void, status: i32);

struct ThermalFns {
    acquire_manager: unsafe extern "C" fn() -> *mut AThermalManager,
    #[allow(dead_code)]
    release_manager: unsafe extern "C" fn(*mut AThermalManager),
    get_current_status: unsafe extern "C" fn(*mut AThermalManager) -> i32,
    register_listener:
        unsafe extern "C" fn(*mut AThermalManager, AThermalStatusCallback, *mut c_void) -> i32,
    get_headroom: Option<unsafe extern "C" fn(*mut AThermalManager, i32) -> f32>,
    get_headroom_thresholds: Option<
        unsafe extern "C" fn(
            *mut AThermalManager,
            *mut *const AThermalHeadroomThreshold,
            *mut usize,
        ) -> i32,
    >,
}

struct PerfHintFns {
    get_manager: unsafe extern "C" fn() -> *mut APerformanceHintManager,
    create_session: unsafe extern "C" fn(
        *mut APerformanceHintManager,
        *const i32,
        usize,
        i64,
    ) -> *mut APerformanceHintSession,
    get_preferred_update_rate_nanos: unsafe extern "C" fn(*mut APerformanceHintManager) -> i64,
    update_target_work_duration: unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> i32,
    report_actual_work_duration: unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> i32,
    close_session: unsafe extern "C" fn(*mut APerformanceHintSession),
    set_threads:
        Option<unsafe extern "C" fn(*mut APerformanceHintSession, *const libc::pid_t, usize) -> i32>,
    set_prefer_power_efficiency:
        Option<unsafe extern "C" fn(*mut APerformanceHintSession, bool) -> i32>,
    report_actual_work_duration2:
        Option<unsafe extern "C" fn(*mut APerformanceHintSession, *mut AWorkDuration) -> i32>,
    work_duration_create: Option<unsafe extern "C" fn() -> *mut AWorkDuration>,
    work_duration_release: Option<unsafe extern "C" fn(*mut AWorkDuration)>,
    work_duration_set_start: Option<unsafe extern "C" fn(*mut AWorkDuration, i64)>,
    work_duration_set_total: Option<unsafe extern "C" fn(*mut AWorkDuration, i64)>,
    work_duration_set_cpu: Option<unsafe extern "C" fn(*mut AWorkDuration, i64)>,
    work_duration_set_gpu: Option<unsafe extern "C" fn(*mut AWorkDuration, i64)>,
}

struct AdpfSymbols {
    thermal: Option<ThermalFns>,
    perf_hint: Option<PerfHintFns>,
}

// SAFETY: Function pointers resolved from `libandroid.so` are process-global
// and valid for the lifetime of the process.
unsafe impl Send for AdpfSymbols {}
unsafe impl Sync for AdpfSymbols {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &std::ffi::CStr) -> Option<T> {
    let ptr = libc::dlsym(handle, name.as_ptr());
    if ptr.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&ptr))
    }
}

fn symbols() -> &'static AdpfSymbols {
    static SYMS: OnceLock<AdpfSymbols> = OnceLock::new();
    SYMS.get_or_init(|| unsafe {
        let handle = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            log::warn!(target: "rustudio::android", "ADPF: dlopen(libandroid.so) failed");
            return AdpfSymbols {
                thermal: None,
                perf_hint: None,
            };
        }

        let thermal = (|| {
            Some(ThermalFns {
                acquire_manager: load_sym(handle, c"AThermal_acquireManager")?,
                release_manager: load_sym(handle, c"AThermal_releaseManager")?,
                get_current_status: load_sym(handle, c"AThermal_getCurrentThermalStatus")?,
                register_listener: load_sym(handle, c"AThermal_registerThermalStatusListener")?,
                get_headroom: load_sym(handle, c"AThermal_getThermalHeadroom"),
                get_headroom_thresholds: load_sym(handle, c"AThermal_getThermalHeadroomThresholds"),
            })
        })();

        let perf_hint = (|| {
            Some(PerfHintFns {
                get_manager: load_sym(handle, c"APerformanceHint_getManager")?,
                create_session: load_sym(handle, c"APerformanceHint_createSession")?,
                get_preferred_update_rate_nanos: load_sym(
                    handle,
                    c"APerformanceHint_getPreferredUpdateRateNanos",
                )?,
                update_target_work_duration: load_sym(
                    handle,
                    c"APerformanceHint_updateTargetWorkDuration",
                )?,
                report_actual_work_duration: load_sym(
                    handle,
                    c"APerformanceHint_reportActualWorkDuration",
                )?,
                close_session: load_sym(handle, c"APerformanceHint_closeSession")?,
                set_threads: load_sym(handle, c"APerformanceHint_setThreads"),
                set_prefer_power_efficiency: load_sym(
                    handle,
                    c"APerformanceHint_setPreferPowerEfficiency",
                ),
                report_actual_work_duration2: load_sym(
                    handle,
                    c"APerformanceHint_reportActualWorkDuration2",
                ),
                work_duration_create: load_sym(handle, c"AWorkDuration_create"),
                work_duration_release: load_sym(handle, c"AWorkDuration_release"),
                work_duration_set_start: load_sym(
                    handle,
                    c"AWorkDuration_setWorkPeriodStartTimestampNanos",
                ),
                work_duration_set_total: load_sym(
                    handle,
                    c"AWorkDuration_setActualTotalDurationNanos",
                ),
                work_duration_set_cpu: load_sym(
                    handle,
                    c"AWorkDuration_setActualCpuDurationNanos",
                ),
                work_duration_set_gpu: load_sym(
                    handle,
                    c"AWorkDuration_setActualGpuDurationNanos",
                ),
            })
        })();

        AdpfSymbols { thermal, perf_hint }
    })
}

struct ThermalHandle {
    mgr: *mut AThermalManager,
}

// SAFETY: `AThermalManager*` is documented thread-safe by Android NDK and only
// accessed behind `THERMAL_STATE` or for its process lifetime once initialized.
unsafe impl Send for ThermalHandle {}
unsafe impl Sync for ThermalHandle {}

struct ThermalRuntime {
    handle: Option<ThermalHandle>,
    last_headroom_poll: Option<Instant>,
    headroom_unsupported: bool,
    java_nan_streak: u8,
}

static THERMAL_STATE: OnceLock<Mutex<ThermalRuntime>> = OnceLock::new();
static SUSPENDED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn on_ndk_thermal_status(_data: *mut c_void, status: i32) {
    thermal::on_platform_status_changed(status);
}

struct PerfHintRuntime {
    mgr: *mut APerformanceHintManager,
    session: *mut APerformanceHintSession,
    work_duration: *mut AWorkDuration,
    preferred_update_rate_ns: i64,
    target_ns: i64,
    prefer_power_efficiency: Option<bool>,
    session_tids: [i32; 2],
    session_tid_count: usize,
    last_report_ns: i64,
    disabled: bool,
}

// SAFETY: Guarded by `PERF_HINT_STATE` mutex.
unsafe impl Send for PerfHintRuntime {}

static PERF_HINT_STATE: OnceLock<Mutex<PerfHintRuntime>> = OnceLock::new();
static MAIN_TID: AtomicI32 = AtomicI32::new(0);
static RENDER_TID: AtomicI32 = AtomicI32::new(0);
static LAST_POLL_TICK_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn current_tid() -> i32 {
    // SAFETY: `SYS_gettid` takes no arguments and always returns the calling thread's kernel TID.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

fn boot_elapsed_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Initializes Android ADPF thermal monitoring and performance hint manager.
/// Safe to call multiple times; initializes once per process.
pub fn init() {
    let syms = symbols();

    THERMAL_STATE.get_or_init(|| {
        let mut handle = None;
        let mut has_ndk_headroom = false;
        let mut has_thresholds = false;
        let mut listener_ok = false;

        if let Some(tf) = &syms.thermal {
            unsafe {
                let mgr = (tf.acquire_manager)();
                if !mgr.is_null() {
                    let initial = (tf.get_current_status)(mgr);
                    thermal::on_platform_status_changed(initial);

                    if let Some(get_thresh) = tf.get_headroom_thresholds {
                        let mut ptr: *const AThermalHeadroomThreshold = std::ptr::null();
                        let mut count: usize = 0;
                        let rc = get_thresh(mgr, &mut ptr, &mut count);
                        if rc == 0 && !ptr.is_null() && count > 0 {
                            let slice = std::slice::from_raw_parts(ptr, count);
                            let pairs: Vec<(ThermalStatus, f32)> = slice
                                .iter()
                                .filter_map(|e| {
                                    Some((ThermalStatus::from_android(e.thermal_status)?, e.headroom))
                                })
                                .collect();
                            if !pairs.is_empty() {
                                let thresholds = ThermalHeadroomThresholds::from_device_pairs(&pairs);
                                thermal::set_platform_thresholds(thresholds);
                                has_thresholds = true;
                            }
                        }
                    }

                    let reg_rc = (tf.register_listener)(mgr, on_ndk_thermal_status, std::ptr::null_mut());
                    listener_ok = reg_rc == 0;
                    has_ndk_headroom = tf.get_headroom.is_some();
                    handle = Some(ThermalHandle { mgr });
                }
            }
        }

        log::info!(
            target: "rustudio::android",
            "ADPF thermal init: ndk_mgr={} listener={} ndk_headroom={} thresholds={} initial_status={}",
            handle.is_some(),
            listener_ok,
            has_ndk_headroom,
            has_thresholds,
            thermal::snapshot().status.as_str(),
        );

        Mutex::new(ThermalRuntime {
            handle,
            last_headroom_poll: None,
            headroom_unsupported: false,
            java_nan_streak: 0,
        })
    });

    PERF_HINT_STATE.get_or_init(|| {
        let mut mgr = std::ptr::null_mut();
        let mut preferred_rate: i64 = -1;
        let mut disabled = true;

        if let Some(pf) = &syms.perf_hint {
            unsafe {
                mgr = (pf.get_manager)();
                if !mgr.is_null() {
                    preferred_rate = (pf.get_preferred_update_rate_nanos)(mgr);
                    // Per Android ADPF docs, preferredUpdateRateNanos == -1 indicates
                    // the device Power HAL does not support hint sessions.
                    if preferred_rate > 0 {
                        disabled = false;
                    }
                }
            }
        }

        log::info!(
            target: "rustudio::android",
            "ADPF perf_hint init: available={} preferred_update_ns={} set_threads={} power_eff={} work_dur2={}",
            !disabled,
            preferred_rate,
            syms.perf_hint.as_ref().is_some_and(|p| p.set_threads.is_some()),
            syms.perf_hint
                .as_ref()
                .is_some_and(|p| p.set_prefer_power_efficiency.is_some()),
            syms.perf_hint
                .as_ref()
                .is_some_and(|p| p.report_actual_work_duration2.is_some()),
        );

        Mutex::new(PerfHintRuntime {
            mgr,
            session: std::ptr::null_mut(),
            work_duration: std::ptr::null_mut(),
            preferred_update_rate_ns: preferred_rate,
            target_ns: 0,
            prefer_power_efficiency: None,
            session_tids: [0; 2],
            session_tid_count: 0,
            last_report_ns: 0,
            disabled,
        })
    });
}

/// Polls thermal headroom at most once every [`HEADROOM_POLL_INTERVAL`] (2 s).
/// Fast-path atomic check avoids locking on 99%+ of frames.
#[inline]
pub fn tick() {
    if SUSPENDED.load(Ordering::Relaxed) {
        return;
    }
    let now_ms = boot_elapsed_ms();
    let prev_ms = LAST_POLL_TICK_MS.load(Ordering::Relaxed);
    if prev_ms != 0 && now_ms.saturating_sub(prev_ms) < HEADROOM_POLL_INTERVAL.as_millis() as u64 {
        return;
    }
    if LAST_POLL_TICK_MS
        .compare_exchange(prev_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    poll_headroom_now();
}

fn poll_headroom_now() {
    let Some(cell) = THERMAL_STATE.get() else {
        return;
    };
    let Ok(mut st) = cell.try_lock() else {
        return;
    };
    if st.headroom_unsupported {
        return;
    }
    let now = Instant::now();
    if st
        .last_headroom_poll
        .is_some_and(|last| now.duration_since(last) < HEADROOM_POLL_INTERVAL)
    {
        return;
    }
    st.last_headroom_poll = Some(now);

    let syms = symbols();
    if let (Some(tf), Some(h)) = (&syms.thermal, &st.handle) {
        if let Some(get_headroom) = tf.get_headroom {
            // SAFETY: `h.mgr` is valid for process lifetime; rate-limited to <= 0.5 Hz.
            let val = unsafe { get_headroom(h.mgr, HEADROOM_FORECAST_SECONDS) };
            if val.is_finite() && val >= 0.0 {
                thermal::on_platform_headroom(val);
            }
            return;
        }
    }

    // API 30 fallback: `PowerManager.getThermalHeadroom` existed in Java one API
    // level before NDK `AThermal_getThermalHeadroom` (API 31).
    if let Some(val) = crate::android_ffi::thermal_headroom(HEADROOM_FORECAST_SECONDS) {
        st.java_nan_streak = 0;
        thermal::on_platform_headroom(val);
    } else {
        st.java_nan_streak = st.java_nan_streak.saturating_add(1);
        if st.java_nan_streak >= 3 {
            st.headroom_unsupported = true;
        }
    }
}

/// Registers the dedicated `rustudio-render` thread TID with ADPF so both UI
/// and render threads belong to the same performance hint session.
pub fn register_render_thread(tid: i32) {
    if tid > 0 {
        RENDER_TID.store(tid, Ordering::Release);
    }
}

pub fn on_resumed() {
    SUSPENDED.store(false, Ordering::Release);
    // Refresh current thermal status immediately upon returning to foreground.
    if let (Some(tf), Some(cell)) = (&symbols().thermal, THERMAL_STATE.get()) {
        if let Ok(st) = cell.try_lock() {
            if let Some(h) = &st.handle {
                let status = unsafe { (tf.get_current_status)(h.mgr) };
                thermal::on_platform_status_changed(status);
            }
        }
    }
}

pub fn on_suspended() {
    SUSPENDED.store(true, Ordering::Release);
    close_perf_hint_session();
}

fn close_perf_hint_session() {
    let Some(pf) = &symbols().perf_hint else {
        return;
    };
    let Some(cell) = PERF_HINT_STATE.get() else {
        return;
    };
    if let Ok(mut rt) = cell.lock() {
        unsafe {
            if !rt.session.is_null() {
                (pf.close_session)(rt.session);
                rt.session = std::ptr::null_mut();
            }
            if !rt.work_duration.is_null() {
                if let Some(release) = pf.work_duration_release {
                    release(rt.work_duration);
                }
                rt.work_duration = std::ptr::null_mut();
            }
        }
        rt.target_ns = 0;
        rt.prefer_power_efficiency = None;
        rt.session_tid_count = 0;
    }
}

fn desired_tids() -> ([i32; 2], usize) {
    let mut main = MAIN_TID.load(Ordering::Acquire);
    if main <= 0 {
        main = current_tid();
        if main > 0 {
            MAIN_TID.store(main, Ordering::Release);
        }
    }
    let render = RENDER_TID.load(Ordering::Acquire);
    if main > 0 && render > 0 && render != main {
        ([main, render], 2)
    } else if main > 0 {
        ([main, 0], 1)
    } else {
        ([0, 0], 0)
    }
}

/// Reports active frame work duration to Android's ADPF `APerformanceHintSession`.
pub fn report_frame_work(
    work_start_mono_ns: i64,
    cpu_work_ms: f32,
    gpu_work_ms: Option<f32>,
    target_frame_ms: f32,
    prefer_power_efficiency: bool,
) {
    if SUSPENDED.load(Ordering::Relaxed) {
        return;
    }
    if !cpu_work_ms.is_finite() || cpu_work_ms <= 0.0 || !target_frame_ms.is_finite() || target_frame_ms <= 0.0 {
        return;
    }
    let Some(pf) = &symbols().perf_hint else {
        return;
    };
    let Some(cell) = PERF_HINT_STATE.get() else {
        return;
    };
    let Ok(mut rt) = cell.try_lock() else {
        return;
    };
    if rt.disabled || rt.mgr.is_null() {
        return;
    }

    let (tids, tid_count) = desired_tids();
    if tid_count == 0 {
        return;
    }

    let gpu_ns = gpu_work_ms
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|ms| ((ms * 1_000_000.0) as i64).clamp(100_000, 500_000_000));
    let cpu_ns = ((cpu_work_ms * 1_000_000.0) as i64).clamp(100_000, 500_000_000);

    // When reporting CPU-only work (no GPU timing), leave ~15% budget headroom
    // for eframe tessellation + swapchain submit so ADPF boosts before vsync miss.
    let raw_target_ns = (target_frame_ms * 1_000_000.0) as i64;
    let target_ns = if gpu_ns.is_some() && pf.report_actual_work_duration2.is_some() {
        raw_target_ns.clamp(4_000_000, 100_000_000)
    } else {
        ((raw_target_ns * 85) / 100).clamp(4_000_000, 100_000_000)
    };

    // Ensure session exists and tracks the current thread set.
    let tids_changed = rt.session_tid_count != tid_count
        || rt.session_tids[..tid_count] != tids[..tid_count];

    unsafe {
        if rt.session.is_null() {
            let session = (pf.create_session)(rt.mgr, tids.as_ptr(), tid_count, target_ns);
            if session.is_null() {
                rt.disabled = true;
                log::warn!(target: "rustudio::android", "ADPF: APerformanceHint_createSession returned null; disabling");
                return;
            }
            rt.session = session;
            rt.target_ns = target_ns;
            rt.session_tids = tids;
            rt.session_tid_count = tid_count;
            rt.prefer_power_efficiency = None;
            if rt.work_duration.is_null() {
                if let Some(create_wd) = pf.work_duration_create {
                    rt.work_duration = create_wd();
                }
            }
        } else if tids_changed {
            if let Some(set_threads) = pf.set_threads {
                let rc = set_threads(rt.session, tids.as_ptr() as *const libc::pid_t, tid_count);
                if rc == 0 {
                    rt.session_tids = tids;
                    rt.session_tid_count = tid_count;
                }
            } else {
                // API 33: recreate session to include newly spawned render thread.
                (pf.close_session)(rt.session);
                rt.session = (pf.create_session)(rt.mgr, tids.as_ptr(), tid_count, target_ns);
                if rt.session.is_null() {
                    rt.disabled = true;
                    return;
                }
                rt.target_ns = target_ns;
                rt.session_tids = tids;
                rt.session_tid_count = tid_count;
                rt.prefer_power_efficiency = None;
            }
        }

        // Update target only when it changes meaningfully (>2%).
        if rt.target_ns <= 0 || target_ns.abs_diff(rt.target_ns) * 50 > rt.target_ns as u64 {
            let rc = (pf.update_target_work_duration)(rt.session, target_ns);
            if rc == 0 {
                rt.target_ns = target_ns;
            }
        }

        // API 35+: hint power-efficient scheduling when thermally warm.
        if let Some(set_pe) = pf.set_prefer_power_efficiency {
            if rt.prefer_power_efficiency != Some(prefer_power_efficiency) {
                let _ = set_pe(rt.session, prefer_power_efficiency);
                rt.prefer_power_efficiency = Some(prefer_power_efficiency);
            }
        }

        // Rate-limit reports to the device's preferred update rate.
        let now_ns = if work_start_mono_ns > 0 {
            work_start_mono_ns.saturating_add(cpu_ns)
        } else {
            thermal::monotonic_clock_ns()
        };
        let min_step = rt.preferred_update_rate_ns.clamp(1_000_000, 50_000_000);
        if rt.last_report_ns > 0 && now_ns.saturating_sub(rt.last_report_ns) < min_step {
            return;
        }
        rt.last_report_ns = now_ns;

        let rc = if let (
            Some(report2),
            Some(set_start),
            Some(set_total),
            Some(set_cpu),
            Some(set_gpu),
        ) = (
            pf.report_actual_work_duration2,
            pf.work_duration_set_start,
            pf.work_duration_set_total,
            pf.work_duration_set_cpu,
            pf.work_duration_set_gpu,
        ) {
            if !rt.work_duration.is_null() && work_start_mono_ns > 0 {
                let gpu_val = gpu_ns.unwrap_or(0);
                let total_val = cpu_ns.max(gpu_val);
                set_start(rt.work_duration, work_start_mono_ns);
                set_cpu(rt.work_duration, cpu_ns);
                set_gpu(rt.work_duration, gpu_val);
                set_total(rt.work_duration, total_val);
                report2(rt.session, rt.work_duration)
            } else {
                (pf.report_actual_work_duration)(rt.session, cpu_ns)
            }
        } else {
            (pf.report_actual_work_duration)(rt.session, cpu_ns)
        };

        if rc == libc::EPIPE {
            log::warn!(target: "rustudio::android", "ADPF: perf_hint report returned EPIPE; closing session");
            (pf.close_session)(rt.session);
            rt.session = std::ptr::null_mut();
            rt.disabled = true;
        }
    }
}
