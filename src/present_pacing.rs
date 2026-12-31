//! When the window's frames begin, on Wayland.
//!
//! winit holds each redraw until the compositor's `wl_surface.frame` callback
//! for the frame before it, and niri sends that callback just after the
//! vblank it redraws on. A frame that then takes longer than the rest of
//! that refresh to reach the compositor (CPU work, then the GPU) is shown a
//! refresh late, and the next one starts late too: at 165 Hz a frame of
//! 5 ms ran every other refresh, ~100 fps, where an offscreen run made 200.
//!
//! So each presented frame asks for `wp_presentation` feedback, which says
//! on which vblank it was shown and the display's refresh period. With that
//! clock the window lets a frame begin before the compositor has shown the
//! one before it (two frame callbacks in flight), and native_loop.rs starts
//! one frame each refresh, timed so it is ready mid-refresh: away from the
//! vblank the compositor latches on, so one frame is shown each refresh.
//! Without the protocol the window keeps winit's one-callback pacing.

use rustudio_core::time::{Duration, Instant};

use eframe::egui_wgpu::{self, winit::PresentStage};

/// Watches the root window's paint (and traces it, `RUSTUDIO_PRESENT_TRACE`).
pub fn install() {
    egui_wgpu::winit::set_present_observer(observe);
}

fn observe(stage: PresentStage, window: &winit::window::Window, render_state: &egui_wgpu::RenderState) {
    let frame = crate::present_trace::stage(&stage, render_state);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if matches!(stage, PresentStage::Present) {
        wayland::before_present(window, frame);
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = (window, frame);
}

/// The display's most recent vblank the compositor reported and its refresh
/// period; None without Wayland presentation feedback.
pub fn vblank() -> Option<(Instant, Duration)> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return wayland::vblank();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    None
}

/// The active display's refresh rate in millihertz from Wayland presentation
/// feedback, if known.
pub fn refresh_mhz() -> Option<u32> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return wayland::refresh_mhz();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    None
}

/// Whether Wayland should bypass `wl_surface.frame` vblank throttling (for
/// Unlimited or an explicit FPS cap above the display refresh rate on a
/// Mailbox surface).
pub fn set_bypass_frame_callback(bypass: bool) {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    wayland::set_bypass_frame_callback(bypass);
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = bypass;
}

/// Whether Wayland `wl_surface.frame` vblank throttling is currently bypassed.
pub fn bypass_frame_callback() -> bool {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return wayland::bypass_frame_callback();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    false
}

/// CLOCK_MONOTONIC in µs, the clock of presentation feedback.
#[cfg(unix)]
pub fn now_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid timespec to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
}

#[cfg(not(unix))]
pub fn now_us() -> u64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_micros() as u64
}

/// `wp_presentation` feedback for each presented root frame.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use eframe::egui_wgpu::wgpu::rwh::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::{wl_registry::WlRegistry, wl_surface::WlSurface};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
    use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
    use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{self, WpPresentationFeedback};
    use winit::platform::wayland::WindowExtWayland;

    struct Feedback {
        qh: QueueHandle<State>,
        presentation: WpPresentation,
        surface: WlSurface,
    }

    static FEEDBACK: OnceLock<Option<Mutex<Feedback>>> = OnceLock::new();
    /// The presentation clock is CLOCK_MONOTONIC (Instant's on Linux).
    static MONOTONIC: AtomicBool = AtomicBool::new(false);
    /// The last reported vblank (µs) and refresh period (ns).
    static VBLANK_US: AtomicU64 = AtomicU64::new(0);
    static REFRESH_NS: AtomicU64 = AtomicU64::new(0);
    /// Whether an explicit FPS cap above refresh wants unthrottled Mailbox redraws.
    static BYPASS_FRAME_CALLBACK: AtomicBool = AtomicBool::new(false);
    /// Last `max_frame_callbacks_in_flight` applied to the root window.
    static APPLIED_MAX_IN_FLIGHT: AtomicU8 = AtomicU8::new(1);

    struct State;

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WpPresentation, ()> for State {
        fn event(_: &mut Self, _: &WpPresentation, event: wp_presentation::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wp_presentation::Event::ClockId { clk_id } = event {
                MONOTONIC.store(clk_id == libc::CLOCK_MONOTONIC as u32, Ordering::Relaxed);
                crate::present_trace::line(format_args!("clock {clk_id}"));
            }
        }
    }

    impl Dispatch<WpPresentationFeedback, u64> for State {
        fn event(_: &mut Self, _: &WpPresentationFeedback, event: wp_presentation_feedback::Event, frame: &u64, _: &Connection, _: &QueueHandle<Self>) {
            match event {
                wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, flags } => {
                    let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                    let at = secs * 1_000_000 + u64::from(tv_nsec) / 1_000;
                    VBLANK_US.store(at, Ordering::Relaxed);
                    REFRESH_NS.store(u64::from(refresh), Ordering::Relaxed);
                    let seq = (u64::from(seq_hi) << 32) | u64::from(seq_lo);
                    let flags = match flags {
                        WEnum::Value(kind) => kind.bits(),
                        WEnum::Unknown(bits) => bits,
                    };
                    crate::present_trace::line(format_args!("p {frame} t={at} refresh={refresh} seq={seq} flags={flags:#x}"));
                }
                wp_presentation_feedback::Event::Discarded => crate::present_trace::line(format_args!("d {frame}")),
                _ => {}
            }
        }
    }

    pub(super) fn set_bypass_frame_callback(bypass: bool) {
        BYPASS_FRAME_CALLBACK.store(bypass, Ordering::Relaxed);
    }

    pub(super) fn bypass_frame_callback() -> bool {
        BYPASS_FRAME_CALLBACK.load(Ordering::Relaxed)
    }

    pub(super) fn refresh_mhz() -> Option<u32> {
        let refresh_ns = REFRESH_NS.load(Ordering::Relaxed);
        if refresh_ns == 0 {
            return None;
        }
        let mhz = (1_000_000_000_000u64 + refresh_ns / 2) / refresh_ns;
        u32::try_from(mhz).ok().filter(|&m| m >= 24_000)
    }

    /// Asks for the feedback of the commit `present` is about to make, and
    /// updates Wayland's `wl_surface.frame` throttle mode for the root window.
    pub(super) fn before_present(window: &winit::window::Window, frame: u64) {
        if let Some(feedback) = FEEDBACK.get_or_init(|| init(window)) {
            let feedback = feedback.lock().unwrap();
            feedback.presentation.feedback(&feedback.surface, &feedback.qh, frame);
        }
        let want = if BYPASS_FRAME_CALLBACK.load(Ordering::Relaxed) {
            0
        } else if vblank().is_some() {
            rustudio_core::mech::PRESENT_FRAMES_IN_FLIGHT
        } else {
            1
        };
        if APPLIED_MAX_IN_FLIGHT.swap(want, Ordering::Relaxed) != want {
            window.set_max_frame_callbacks_in_flight(want);
        }
    }

    pub(super) fn vblank() -> Option<(Instant, Duration)> {
        let (at, refresh) = (VBLANK_US.load(Ordering::Relaxed), REFRESH_NS.load(Ordering::Relaxed));
        if !MONOTONIC.load(Ordering::Relaxed) || at == 0 || refresh == 0 {
            return None;
        }
        let now = Instant::now();
        let ago = Duration::from_micros(super::now_us().saturating_sub(at));
        Some((now.checked_sub(ago)?, Duration::from_nanos(refresh)))
    }

    fn init(window: &winit::window::Window) -> Option<Mutex<Feedback>> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: winit's wl_display lives as long as its windows.
        let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) });
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        let Ok(presentation) = globals.bind::<WpPresentation, _, _>(&qh, 1..=2, ()) else {
            log::info!("present_pacing: no wp_presentation; frames keep winit's frame-callback pacing");
            return None;
        };
        // SAFETY: the root window's live wl_surface.
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
        let surface = WlSurface::from_id(&conn, id).ok()?;
        let _ = std::thread::Builder::new()
            .name("rustudio-present-feedback".into())
            .spawn(move || while queue.blocking_dispatch(&mut State).is_ok() {});
        Some(Mutex::new(Feedback { qh, presentation, surface }))
    }
}
