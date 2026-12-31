//! Static library entry point for the iOS `.ipa` bundle (`tools/ios/`).
//!
//! `tools/ios/Sources/main.m` calls `rustudio_ios_main()` directly before
//! `UIApplicationMain`; `winit 0.30` then invokes `UIApplicationMain` inside
//! `EventLoop::run_app`.

#![cfg(target_os = "ios")]

use std::ffi::c_int;

#[global_allocator]
static ALLOC: rustudio_core::profiler::alloc::CountingAlloc =
    rustudio_core::profiler::alloc::CountingAlloc;

#[no_mangle]
pub extern "C" fn rustudio_ios_main() -> c_int {
    rustudio_core::profiler::alloc::CountingAlloc::mark_installed();
    rustudio_core::profiler::set_build(option_env!("RUSTUDIO_GIT_SHA").unwrap_or(""));
    rustudio_core::diagnostics::init();
    rustudio_core::android_telemetry::init(
        env!("CARGO_PKG_VERSION"),
        option_env!("RUSTUDIO_GIT_SHA").or(option_env!("RUSTUDIO_GIT")),
    );
    rustudio_core::thermal::init();
    log::info!(
        target: "rustudio::ios",
        "Starting Rustudio iOS (sid={})",
        rustudio_core::android_telemetry::session_id(),
    );
    match rustudio::run() {
        Ok(()) => {
            log::info!(target: "rustudio::ios", "Rustudio iOS exited cleanly");
            rustudio_core::android_telemetry::flush_now();
            0
        }
        Err(error) => {
            log::error!(target: "rustudio::ios", "Rustudio iOS startup or event loop failed: {error}");
            rustudio_core::android_telemetry::flush_now();
            let mut body = format!("Rustudio could not start:\n\n{error}");
            if let Some(log_path) = rustudio_core::diagnostics::path() {
                body.push_str(&format!("\n\nDiagnostic log:\n{}", log_path.display()));
            }
            rustudio_core::ios_ffi::alert("Rustudio failed to start", &body);
            1
        }
    }
}
