//! Platform thermal state, headroom forecasting, and proactive scaling policy.
//!
//! - **Android**: backed by `android_adpf` (NDK `AThermal_*` API 30+/31+/35+,
//!   `APerformanceHint_*` API 33+/34+/35+, and Java `PowerManager` fallbacks for
//!   API 29–30).
//! - **iOS**: backed by `ProcessInfo.processInfo.thermalState`,
//!   `ProcessInfo.thermalStateDidChangeNotification`, Low Power Mode
//!   (`NSProcessInfoPowerStateDidChange`), and `QOS_CLASS_USER_INTERACTIVE` on
//!   the dedicated render thread.
//! - **Other platforms**: all hooks are zero-cost no-ops that report
//!   [`ThermalPressure::Nominal`].
//!
//! Per-frame readers ([`pressure`], [`snapshot`], [`quality_cap`],
//! [`render_dpr_cap`], [`fps_cap`]) are pure atomic loads with zero locks or
//! JNI/binder/ObjC overhead.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

/// Hysteresis margin applied to thermal headroom when stepping *down* pressure
/// so small sensor fluctuations near a boundary never oscillate quality.
pub const HEADROOM_HYSTERESIS: f32 = 0.05;

/// Minimum interval (seconds) between automatic loose-cache trims triggered by
/// entering `Severe` / `Critical` thermal pressure.
const MEMORY_TRIM_COOLDOWN_MS: u64 = 30_000;

/// Device thermal status matching Android `PowerManager.THERMAL_STATUS_*` /
/// NDK `AThermalStatus`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ThermalStatus {
    #[default]
    None = 0,
    Light = 1,
    Moderate = 2,
    Severe = 3,
    Critical = 4,
    Emergency = 5,
    Shutdown = 6,
}

impl ThermalStatus {
    /// Converts a raw Android `PowerManager` / `AThermalStatus` integer.
    /// Negative values (`ATHERMAL_STATUS_ERROR = -1`) return `None`.
    pub const fn from_android(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Light),
            2 => Some(Self::Moderate),
            3 => Some(Self::Severe),
            4 => Some(Self::Critical),
            5 => Some(Self::Emergency),
            6 => Some(Self::Shutdown),
            _ => None,
        }
    }

    /// Converts a raw Apple `ProcessInfo.ThermalState` integer (`0..=3`):
    /// - `0` (`nominal`) -> `None`
    /// - `1` (`fair`) -> `Light` (mild warmth: step off L15 uber-shader, keep full DPR/FPS)
    /// - `2` (`serious`) -> `Severe` (Apple recommends lowering resolution/effects & capping FPS)
    /// - `3` (`critical`) -> `Critical` (extreme throttling / imminent thermal limit)
    pub const fn from_ios(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Light),
            2 => Some(Self::Severe),
            3 => Some(Self::Critical),
            _ => None,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::Light,
            2 => Self::Moderate,
            3 => Self::Severe,
            4 => Self::Critical,
            5 => Self::Emergency,
            _ => Self::Shutdown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Light => "light",
            Self::Moderate => "moderate",
            Self::Severe => "severe",
            Self::Critical => "critical",
            Self::Emergency => "emergency",
            Self::Shutdown => "shutdown",
        }
    }
}

/// Normalized proactive thermal pressure tier derived from both the current
/// [`ThermalStatus`] and forecasted thermal headroom (where `1.0` = SEVERE).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ThermalPressure {
    #[default]
    Nominal = 0,
    Light = 1,
    Moderate = 2,
    Severe = 3,
    Critical = 4,
}

impl ThermalPressure {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Nominal,
            1 => Self::Light,
            2 => Self::Moderate,
            3 => Self::Severe,
            _ => Self::Critical,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Light => "light",
            Self::Moderate => "moderate",
            Self::Severe => "severe",
            Self::Critical => "critical",
        }
    }

    /// Maximum render quality level (`1..=21`) allowed under this thermal tier.
    ///
    /// - `Nominal`: uncapped (`21`, platform cap still applies).
    /// - `Light`: `14` (steps down from the L15 desktop PBR uber-shader to the
    ///   low-detail fast shader path before the SoC hard-clamps clocks).
    /// - `Moderate`: `10` (half-res shadows, tighter draw distance).
    /// - `Severe`: `6` (low detail, clouds off).
    /// - `Critical`: `3` (shadows and bloom off).
    pub const fn quality_cap(self) -> u8 {
        match self {
            Self::Nominal => 21,
            Self::Light => 14,
            Self::Moderate => 10,
            Self::Severe => 6,
            Self::Critical => 3,
        }
    }

    /// Optional 3D viewport native DPR ceiling under this thermal tier.
    /// UI/HUD remains at full native DPR; only the 3D scene target scales down.
    pub const fn render_dpr_cap(self) -> Option<f32> {
        match self {
            Self::Nominal | Self::Light => None,
            Self::Moderate => Some(1.5),
            Self::Severe => Some(1.25),
            Self::Critical => Some(1.0),
        }
    }

    /// Optional proactive frame-rate cap (Hz) under sustained heavy heat.
    /// Only activates at `Severe` / `Critical` so normal warm sessions keep
    /// full display refresh.
    pub const fn fps_cap(self) -> Option<f32> {
        match self {
            Self::Nominal | Self::Light | Self::Moderate => None,
            Self::Severe | Self::Critical => Some(30.0),
        }
    }

    /// Effective FPS ceiling combining the pressure tier with the actual OS
    /// [`ThermalStatus`]. Noisy Android `getThermalHeadroom` forecasts can
    /// briefly cross `0.95` while the OS itself only reports `Light` or
    /// `Moderate` (even on an empty Baseplate); proactive quality & DPR
    /// scaling still engage, while the hard 30 FPS cap waits for actual OS
    /// `Severe` throttling or `Critical` pressure.
    pub const fn fps_cap_for(self, status: ThermalStatus) -> Option<f32> {
        match self {
            Self::Nominal | Self::Light | Self::Moderate => None,
            Self::Severe => {
                if matches!(
                    status,
                    ThermalStatus::Severe
                        | ThermalStatus::Critical
                        | ThermalStatus::Emergency
                        | ThermalStatus::Shutdown
                ) {
                    Some(30.0)
                } else {
                    None
                }
            }
            Self::Critical => Some(30.0),
        }
    }

    /// Whether ADPF performance hint sessions should hint power-efficient
    /// scheduling (`APerformanceHint_setPreferPowerEfficiency`, API 35+).
    pub const fn prefer_power_efficiency(self) -> bool {
        matches!(self, Self::Moderate | Self::Severe | Self::Critical)
    }
}

/// Thermal headroom thresholds mapping forecasted headroom (`0.0..=1.0+`, where
/// `1.0` is `ATHERMAL_STATUS_SEVERE`) to [`ThermalPressure`] tiers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThermalHeadroomThresholds {
    pub light: f32,
    pub moderate: f32,
    pub severe: f32,
    pub critical: f32,
}

impl Default for ThermalHeadroomThresholds {
    fn default() -> Self {
        Self {
            light: 0.75,
            moderate: 0.85,
            severe: 0.95,
            critical: 1.08,
        }
    }
}

impl ThermalHeadroomThresholds {
    /// Builds thresholds from device-reported `(ThermalStatus, headroom)` pairs
    /// returned by `AThermal_getThermalHeadroomThresholds` (Android API 35+).
    /// Falls back to defaults for any status not published by the device and
    /// guarantees monotonic ordering.
    pub fn from_device_pairs(pairs: &[(ThermalStatus, f32)]) -> Self {
        let mut t = Self::default();
        let mut dev_light: Option<f32> = None;
        let mut dev_moderate: Option<f32> = None;
        let mut dev_severe: Option<f32> = None;
        let mut dev_critical: Option<f32> = None;

        for &(status, headroom) in pairs {
            if !headroom.is_finite() || headroom <= 0.0 {
                continue;
            }
            match status {
                ThermalStatus::Light => dev_light = Some(headroom),
                ThermalStatus::Moderate => dev_moderate = Some(headroom),
                ThermalStatus::Severe => dev_severe = Some(headroom),
                ThermalStatus::Critical => dev_critical = Some(headroom),
                _ => {}
            }
        }

        if let Some(v) = dev_light {
            t.light = v.clamp(0.50, 0.85);
        }
        if let Some(v) = dev_moderate {
            t.moderate = v.clamp(t.light + 0.03, 0.95);
        } else {
            t.moderate = t.moderate.max(t.light + 0.05);
        }
        // Step into `Severe` slightly (0.05) ahead of the device's SEVERE
        // threshold (guaranteed 1.0) so we shed load before the OS slams clocks.
        if let Some(v) = dev_severe {
            t.severe = (v - 0.05).clamp(t.moderate + 0.02, 0.98);
        } else {
            t.severe = t.severe.max(t.moderate + 0.05);
        }
        if let Some(v) = dev_critical {
            t.critical = v.clamp(t.severe + 0.05, 1.50);
        } else {
            t.critical = t.critical.max(t.severe + 0.08);
        }
        t
    }
}

/// Snapshot of the latest platform thermal readings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ThermalSnapshot {
    pub status: ThermalStatus,
    pub headroom: Option<f32>,
    pub pressure: ThermalPressure,
    pub low_power_mode: bool,
}

/// Applies an optional OS Low Power Mode floor (e.g. iOS Battery Saver) so
/// heavy shaders step down gently (`Light` = L14, keeping full DPR and 60 FPS)
/// without overriding higher thermal escalation tiers.
pub const fn apply_low_power_floor(
    pressure: ThermalPressure,
    low_power_mode: bool,
) -> ThermalPressure {
    if low_power_mode && matches!(pressure, ThermalPressure::Nominal) {
        ThermalPressure::Light
    } else {
        pressure
    }
}

/// Maps current [`ThermalStatus`] + optional forecasted headroom into a
/// [`ThermalPressure`] tier with downward hysteresis (`HEADROOM_HYSTERESIS`).
pub fn classify_pressure(
    status: ThermalStatus,
    headroom: Option<f32>,
    thresholds: ThermalHeadroomThresholds,
    prev: ThermalPressure,
) -> ThermalPressure {
    let from_status = match status {
        ThermalStatus::None => ThermalPressure::Nominal,
        ThermalStatus::Light => ThermalPressure::Light,
        ThermalStatus::Moderate => ThermalPressure::Moderate,
        ThermalStatus::Severe => ThermalPressure::Severe,
        ThermalStatus::Critical | ThermalStatus::Emergency | ThermalStatus::Shutdown => {
            ThermalPressure::Critical
        }
    };

    let Some(h) = headroom.filter(|v| v.is_finite() && *v >= 0.0) else {
        return from_status;
    };

    let mut from_headroom = if h >= thresholds.critical {
        ThermalPressure::Critical
    } else if h >= thresholds.severe {
        ThermalPressure::Severe
    } else if h >= thresholds.moderate {
        ThermalPressure::Moderate
    } else if h >= thresholds.light {
        ThermalPressure::Light
    } else {
        ThermalPressure::Nominal
    };

    // Apply downward hysteresis: only relax below `prev` when headroom has
    // dropped by at least `HEADROOM_HYSTERESIS` below the tier's entry threshold.
    if from_headroom < prev {
        let held = match prev {
            ThermalPressure::Critical if h >= thresholds.critical - HEADROOM_HYSTERESIS => {
                ThermalPressure::Critical
            }
            ThermalPressure::Severe if h >= thresholds.severe - HEADROOM_HYSTERESIS => {
                ThermalPressure::Severe
            }
            ThermalPressure::Moderate if h >= thresholds.moderate - HEADROOM_HYSTERESIS => {
                ThermalPressure::Moderate
            }
            ThermalPressure::Light if h >= thresholds.light - HEADROOM_HYSTERESIS => {
                ThermalPressure::Light
            }
            _ => from_headroom,
        };
        from_headroom = from_headroom.max(held);
    }

    from_status.max(from_headroom)
}

static STATUS: AtomicU8 = AtomicU8::new(ThermalStatus::None as u8);
static PRESSURE: AtomicU8 = AtomicU8::new(ThermalPressure::Nominal as u8);
static LOW_POWER_MODE: AtomicBool = AtomicBool::new(false);
/// Encoded `f32::to_bits()` (`f32::NAN` when unavailable).
static HEADROOM_BITS: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());
static MEMORY_TRIM_PENDING: AtomicBool = AtomicBool::new(false);
static LAST_TRIM_MS: AtomicU64 = AtomicU64::new(0);

struct PolicyState {
    thresholds: ThermalHeadroomThresholds,
    last_logged_status: ThermalStatus,
    last_logged_pressure: ThermalPressure,
    last_logged_low_power: bool,
}

static POLICY: Mutex<PolicyState> = Mutex::new(PolicyState {
    thresholds: ThermalHeadroomThresholds {
        light: 0.75,
        moderate: 0.85,
        severe: 0.95,
        critical: 1.08,
    },
    last_logged_status: ThermalStatus::None,
    last_logged_pressure: ThermalPressure::Nominal,
    last_logged_low_power: false,
});

fn monotonic_ms() -> u64 {
    static START: std::sync::OnceLock<crate::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(crate::time::Instant::now).elapsed().as_millis() as u64
}

fn recompute_pressure_locked(state: &mut PolicyState) {
    let status = ThermalStatus::from_u8(STATUS.load(Ordering::Acquire));
    let raw_h = f32::from_bits(HEADROOM_BITS.load(Ordering::Acquire));
    let headroom = raw_h.is_finite().then_some(raw_h);
    let low_power = LOW_POWER_MODE.load(Ordering::Acquire);
    let prev = ThermalPressure::from_u8(PRESSURE.load(Ordering::Acquire));
    let next = apply_low_power_floor(
        classify_pressure(status, headroom, state.thresholds, prev),
        low_power,
    );
    PRESSURE.store(next as u8, Ordering::Release);

    // Entering Severe/Critical triggers a one-shot loose-cache trim (cooldown-gated)
    // to shed memory bandwidth and GC/cache pressure without hitching every frame.
    if next >= ThermalPressure::Severe && prev < ThermalPressure::Severe {
        let now = monotonic_ms();
        let last = LAST_TRIM_MS.load(Ordering::Relaxed);
        if last == 0 || now.saturating_sub(last) >= MEMORY_TRIM_COOLDOWN_MS {
            LAST_TRIM_MS.store(now, Ordering::Relaxed);
            MEMORY_TRIM_PENDING.store(true, Ordering::Release);
        }
    }

    if status != state.last_logged_status
        || next != state.last_logged_pressure
        || low_power != state.last_logged_low_power
    {
        state.last_logged_status = status;
        state.last_logged_pressure = next;
        state.last_logged_low_power = low_power;
        let h_str = headroom.map_or_else(|| "n/a".to_string(), |v| format!("{v:.2}"));
        log::info!(
            target: "rustudio::perf",
            "thermal transition: status={} headroom={} low_power={} pressure={} qcap={} dpr_cap={:?} fps_cap={:?}",
            status.as_str(),
            h_str,
            low_power,
            next.as_str(),
            next.quality_cap(),
            next.render_dpr_cap(),
            next.fps_cap_for(status),
        );
    }
}

/// Updates the current platform thermal status from Android `AThermal` or
/// `PowerManager.OnThermalStatusChangedListener`.
pub fn on_platform_status_changed(raw_status: i32) {
    let Some(status) = ThermalStatus::from_android(raw_status) else {
        return;
    };
    STATUS.store(status as u8, Ordering::Release);
    if let Ok(mut state) = POLICY.lock() {
        recompute_pressure_locked(&mut state);
    }
}

/// Updates the current thermal status and Low Power Mode flag from iOS
/// `ProcessInfo.processInfo.thermalState` / `isLowPowerModeEnabled`.
pub fn on_ios_thermal_changed(raw_thermal_state: i32, low_power_mode: bool) {
    if let Some(status) = ThermalStatus::from_ios(raw_thermal_state) {
        STATUS.store(status as u8, Ordering::Release);
    }
    LOW_POWER_MODE.store(low_power_mode, Ordering::Release);
    if let Ok(mut state) = POLICY.lock() {
        recompute_pressure_locked(&mut state);
    }
}

/// Updates the latest forecasted thermal headroom (e.g. 10-second forecast).
/// Ignores `NaN` or negative values.
pub fn on_platform_headroom(headroom: f32) {
    if !headroom.is_finite() || headroom < 0.0 {
        return;
    }
    HEADROOM_BITS.store(headroom.to_bits(), Ordering::Release);
    if let Ok(mut state) = POLICY.lock() {
        recompute_pressure_locked(&mut state);
    }
}

/// Installs device-specific headroom thresholds (e.g. from API 35
/// `AThermal_getThermalHeadroomThresholds`).
pub fn set_platform_thresholds(thresholds: ThermalHeadroomThresholds) {
    if let Ok(mut state) = POLICY.lock() {
        state.thresholds = thresholds;
        recompute_pressure_locked(&mut state);
    }
}

/// Current thermal pressure tier (lock-free atomic load).
#[inline]
pub fn pressure() -> ThermalPressure {
    ThermalPressure::from_u8(PRESSURE.load(Ordering::Acquire))
}

/// Latest thermal snapshot for telemetry and diagnostics (lock-free atomic loads).
#[inline]
pub fn snapshot() -> ThermalSnapshot {
    let status = ThermalStatus::from_u8(STATUS.load(Ordering::Acquire));
    let raw_h = f32::from_bits(HEADROOM_BITS.load(Ordering::Acquire));
    ThermalSnapshot {
        status,
        headroom: raw_h.is_finite().then_some(raw_h),
        pressure: ThermalPressure::from_u8(PRESSURE.load(Ordering::Acquire)),
        low_power_mode: LOW_POWER_MODE.load(Ordering::Acquire),
    }
}

/// Maximum render quality level permitted by the current thermal state.
#[inline]
pub fn quality_cap() -> u8 {
    pressure().quality_cap()
}

/// Optional 3D viewport DPR cap requested by the current thermal state.
#[inline]
pub fn render_dpr_cap() -> Option<f32> {
    pressure().render_dpr_cap()
}

/// Optional FPS ceiling requested by the current thermal state, unless the
/// user turned it off. The setting is only read while there is a ceiling.
#[inline]
pub fn fps_cap() -> Option<f32> {
    let status = ThermalStatus::from_u8(STATUS.load(Ordering::Acquire));
    let cap = pressure().fps_cap_for(status)?;
    crate::rustudio_settings::fps_lowered_when_hot().then_some(cap)
}

/// Consumes a pending one-shot loose-cache trim triggered by escalating into
/// `Severe` / `Critical` thermal pressure.
#[inline]
pub fn take_memory_trim_request() -> bool {
    MEMORY_TRIM_PENDING.swap(false, Ordering::AcqRel)
}

/// Initializes platform thermal + performance-hint monitoring (Android ADPF / iOS ProcessInfo).
pub fn init() {
    #[cfg(target_os = "android")]
    crate::android_adpf::init();
    #[cfg(target_os = "ios")]
    {
        extern "C" fn on_ios_cb(raw_state: i32, low_power: bool) {
            on_ios_thermal_changed(raw_state, low_power);
        }
        crate::ios_ffi::set_thermal_callback(Some(on_ios_cb));
        let snap = snapshot();
        log::info!(
            target: "rustudio::ios",
            "iOS thermal init: status={} low_power={} pressure={}",
            snap.status.as_str(),
            snap.low_power_mode,
            snap.pressure.as_str(),
        );
    }
}

/// Periodic per-frame tick (rate-limited internally to ~2 s headroom polling on
/// Android; zero-cost no-op on other platforms).
#[inline]
pub fn tick() {
    #[cfg(target_os = "android")]
    crate::android_adpf::tick();
}

/// Notifies the platform thermal/ADPF backend that the app entered foreground.
pub fn on_resumed() {
    #[cfg(target_os = "android")]
    crate::android_adpf::on_resumed();
    #[cfg(target_os = "ios")]
    on_ios_thermal_changed(
        crate::ios_ffi::thermal_state(),
        crate::ios_ffi::low_power_mode(),
    );
}

/// Notifies the platform thermal/ADPF backend that the app was backgrounded.
pub fn on_suspended() {
    #[cfg(target_os = "android")]
    crate::android_adpf::on_suspended();
}

/// Registers the dedicated render thread's OS thread ID (`gettid`) so Android's
/// `APerformanceHintSession` schedules both UI and render threads together.
pub fn register_render_thread(tid: i32) {
    #[cfg(target_os = "android")]
    crate::android_adpf::register_render_thread(tid);
    #[cfg(not(target_os = "android"))]
    let _ = tid;
}

/// Registers the calling thread as the dedicated render thread for platform
/// frame-critical thread scheduling:
/// - Android: joins the ADPF `APerformanceHintSession` via kernel TID.
/// - iOS / macOS: promotes thread QoS to `QOS_CLASS_USER_INTERACTIVE` so
///   Apple Silicon's XNU scheduler runs command encoding on Performance cores.
pub fn register_current_render_thread() {
    #[cfg(target_os = "android")]
    {
        // SAFETY: `SYS_gettid` takes no arguments and returns the calling thread's TID.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) as i32 };
        crate::android_adpf::register_render_thread(tid);
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        // SAFETY: `pthread_set_qos_class_self_np` operates on the calling thread only.
        unsafe {
            libc::pthread_set_qos_class_self_np(
                libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                0,
            );
        }
    }
}

/// Reports a frame's active work duration to Android's ADPF
/// `APerformanceHintSession` (no-op on non-Android platforms or API < 33).
///
/// - `work_start_mono_ns`: `CLOCK_MONOTONIC` timestamp at frame work start.
/// - `cpu_work_ms`: Active main-thread CPU work duration (excluding vsync wait).
/// - `gpu_work_ms`: Optional measured GPU scene duration.
/// - `target_frame_ms`: Active frame period target (e.g. `16.67` for 60 Hz).
#[inline]
pub fn report_frame_work(
    work_start_mono_ns: i64,
    cpu_work_ms: f32,
    gpu_work_ms: Option<f32>,
    target_frame_ms: f32,
) {
    #[cfg(target_os = "android")]
    crate::android_adpf::report_frame_work(
        work_start_mono_ns,
        cpu_work_ms,
        gpu_work_ms,
        target_frame_ms,
        pressure().prefer_power_efficiency(),
    );
    #[cfg(not(target_os = "android"))]
    let _ = (work_start_mono_ns, cpu_work_ms, gpu_work_ms, target_frame_ms);
}

/// Current `CLOCK_MONOTONIC` timestamp in nanoseconds (used for ADPF
/// `AWorkDuration_setWorkPeriodStartTimestampNanos` on Android API 35+).
#[inline]
pub fn monotonic_clock_ns() -> i64 {
    #[cfg(target_os = "android")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid writable `timespec`.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
            return (ts.tv_sec as i64)
                .saturating_mul(1_000_000_000)
                .saturating_add(ts.tv_nsec as i64);
        }
        0
    }
    #[cfg(not(target_os = "android"))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_falls_back_to_status_without_headroom() {
        let t = ThermalHeadroomThresholds::default();
        assert_eq!(
            classify_pressure(ThermalStatus::None, None, t, ThermalPressure::Nominal),
            ThermalPressure::Nominal
        );
        assert_eq!(
            classify_pressure(ThermalStatus::Light, None, t, ThermalPressure::Nominal),
            ThermalPressure::Light
        );
        assert_eq!(
            classify_pressure(ThermalStatus::Moderate, None, t, ThermalPressure::Nominal),
            ThermalPressure::Moderate
        );
        assert_eq!(
            classify_pressure(ThermalStatus::Severe, None, t, ThermalPressure::Nominal),
            ThermalPressure::Severe
        );
        assert_eq!(
            classify_pressure(ThermalStatus::Critical, None, t, ThermalPressure::Nominal),
            ThermalPressure::Critical
        );
        assert_eq!(
            classify_pressure(ThermalStatus::Emergency, None, t, ThermalPressure::Nominal),
            ThermalPressure::Critical
        );
        // NaN headroom behaves identically to None.
        assert_eq!(
            classify_pressure(ThermalStatus::Moderate, Some(f32::NAN), t, ThermalPressure::Nominal),
            ThermalPressure::Moderate
        );
    }

    #[test]
    fn classify_headroom_escalates_proactively_before_status_changes() {
        let t = ThermalHeadroomThresholds::default();
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.60), t, ThermalPressure::Nominal),
            ThermalPressure::Nominal
        );
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.76), t, ThermalPressure::Nominal),
            ThermalPressure::Light
        );
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.86), t, ThermalPressure::Light),
            ThermalPressure::Moderate
        );
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.96), t, ThermalPressure::Moderate),
            ThermalPressure::Severe
        );
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(1.10), t, ThermalPressure::Severe),
            ThermalPressure::Critical
        );
    }

    #[test]
    fn classify_applies_downward_hysteresis() {
        let t = ThermalHeadroomThresholds::default();
        // Moderate entered at 0.85; dropping to 0.82 stays Moderate (within 0.05 band).
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.82), t, ThermalPressure::Moderate),
            ThermalPressure::Moderate
        );
        // Dropping below 0.80 relaxes to Light (still >= 0.75).
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.79), t, ThermalPressure::Moderate),
            ThermalPressure::Light
        );
        // Dropping to 0.72 from Light stays Light (within 0.75 - 0.05 = 0.70).
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.72), t, ThermalPressure::Light),
            ThermalPressure::Light
        );
        // Dropping below 0.70 relaxes fully to Nominal.
        assert_eq!(
            classify_pressure(ThermalStatus::None, Some(0.69), t, ThermalPressure::Light),
            ThermalPressure::Nominal
        );
    }

    #[test]
    fn device_thresholds_override_defaults_monotonically() {
        let t = ThermalHeadroomThresholds::from_device_pairs(&[
            (ThermalStatus::Light, 0.65),
            (ThermalStatus::Moderate, 0.80),
            (ThermalStatus::Severe, 1.0),
            (ThermalStatus::Critical, 1.2),
        ]);
        assert!((t.light - 0.65).abs() < 1e-6);
        assert!((t.moderate - 0.80).abs() < 1e-6);
        assert!((t.severe - 0.95).abs() < 1e-6);
        assert!((t.critical - 1.20).abs() < 1e-6);
        assert!(t.light < t.moderate && t.moderate < t.severe && t.severe < t.critical);
    }

    #[test]
    fn pressure_caps_are_monotonic() {
        let tiers = [
            ThermalPressure::Nominal,
            ThermalPressure::Light,
            ThermalPressure::Moderate,
            ThermalPressure::Severe,
            ThermalPressure::Critical,
        ];
        for pair in tiers.windows(2) {
            assert!(pair[0].quality_cap() >= pair[1].quality_cap());
        }
        assert_eq!(ThermalPressure::Nominal.fps_cap(), None);
        assert_eq!(ThermalPressure::Light.fps_cap(), None);
        assert_eq!(ThermalPressure::Moderate.fps_cap(), None);
        assert_eq!(ThermalPressure::Severe.fps_cap(), Some(30.0));
        assert_eq!(ThermalPressure::Critical.fps_cap(), Some(30.0));
        assert_eq!(ThermalPressure::Severe.fps_cap_for(ThermalStatus::None), None);
        assert_eq!(ThermalPressure::Severe.fps_cap_for(ThermalStatus::Light), None);
        assert_eq!(ThermalPressure::Severe.fps_cap_for(ThermalStatus::Moderate), None);
        assert_eq!(ThermalPressure::Severe.fps_cap_for(ThermalStatus::Severe), Some(30.0));
        assert_eq!(ThermalPressure::Critical.fps_cap_for(ThermalStatus::Light), Some(30.0));
        assert_eq!(ThermalPressure::Nominal.render_dpr_cap(), None);
        assert_eq!(ThermalPressure::Moderate.render_dpr_cap(), Some(1.5));
        assert_eq!(ThermalPressure::Severe.render_dpr_cap(), Some(1.25));
        assert_eq!(ThermalPressure::Critical.render_dpr_cap(), Some(1.0));
    }

    #[test]
    fn the_hot_frame_limit_can_be_turned_off() {
        use crate::rustudio_settings::set_choice;
        on_ios_thermal_changed(2, false);
        assert_eq!(pressure(), ThermalPressure::Severe);
        assert_eq!(fps_cap(), Some(30.0));
        set_choice("fps_when_hot", "usual", "30");
        assert_eq!(fps_cap(), None);
        // Only the frame rate: quality and resolution still go down.
        assert_eq!(render_dpr_cap(), Some(1.25));
        set_choice("fps_when_hot", "30", "30");
        assert_eq!(fps_cap(), Some(30.0));
        on_ios_thermal_changed(0, false);
        assert_eq!(fps_cap(), None);
    }

    #[test]
    fn ios_thermal_state_and_low_power_mode_mapping() {
        assert_eq!(ThermalStatus::from_ios(0), Some(ThermalStatus::None));
        assert_eq!(ThermalStatus::from_ios(1), Some(ThermalStatus::Light));
        assert_eq!(ThermalStatus::from_ios(2), Some(ThermalStatus::Severe));
        assert_eq!(ThermalStatus::from_ios(3), Some(ThermalStatus::Critical));
        assert_eq!(ThermalStatus::from_ios(-1), None);
        assert_eq!(ThermalStatus::from_ios(99), None);

        // Low Power Mode floors Nominal at Light (L14, keeping 60 FPS / 1.75 DPR),
        // without lowering higher thermal tiers.
        assert_eq!(
            apply_low_power_floor(ThermalPressure::Nominal, false),
            ThermalPressure::Nominal
        );
        assert_eq!(
            apply_low_power_floor(ThermalPressure::Nominal, true),
            ThermalPressure::Light
        );
        assert_eq!(
            apply_low_power_floor(ThermalPressure::Severe, true),
            ThermalPressure::Severe
        );
    }
}
