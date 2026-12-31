//! `RUSTUDIO_PRESENT_TRACE=<file>`: the window's frame timeline, one line
//! per event, times in µs of CLOCK_MONOTONIC (the clock Wayland
//! presentation feedback reports in):
//!
//! - `f <n> redraw=… ui0=… sim0=… sim1=… ui1=… acq0=… acq1=… sub=… pre=… pres=… end=…`:
//!   root redraw `n`: when it was dispatched, the UI pass and Play's tick in
//!   it, the swapchain acquire, the submit, `present`, and the redraw's return.
//! - `g <n> t=…`: when the GPU finished redraw `n`'s submit.
//! - `p <n> t=… refresh=… seq=… flags=…` (Wayland, `wp_presentation`): the
//!   compositor showed redraw `n` at `t` (refresh in ns, `seq` the vblank
//!   counter); `d <n>`: it never showed it.
//! - `clock <id>`: the presentation clock (1 is CLOCK_MONOTONIC).

use std::io::Write;
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex};

use eframe::egui_wgpu::{self, wgpu, winit::PresentStage};

type GpuWait = (u64, wgpu::SubmissionIndex, wgpu::Device);

struct Trace {
    out: Mutex<std::io::LineWriter<std::fs::File>>,
    /// The root redraw being traced and its marks so far.
    frame: Mutex<(u64, Vec<(&'static str, u64)>)>,
    gpu: Mutex<Sender<GpuWait>>,
}

static TRACE: LazyLock<Option<Trace>> = LazyLock::new(|| {
    let path = std::env::var_os("RUSTUDIO_PRESENT_TRACE")?;
    let file = std::fs::File::create(&path)
        .map_err(|e| eprintln!("RUSTUDIO_PRESENT_TRACE: {}: {e}", path.to_string_lossy()))
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel::<GpuWait>();
    let _ = std::thread::Builder::new().name("rustudio-present-trace".into()).spawn(move || {
        for (frame, index, device) in rx {
            let wait = wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: Some(std::time::Duration::from_secs(2)),
            };
            if device.poll(wait).is_ok() {
                line(format_args!("g {frame} t={}", crate::present_pacing::now_us()));
            }
        }
    });
    Some(Trace {
        out: Mutex::new(std::io::LineWriter::new(file)),
        frame: Mutex::new((0, Vec::new())),
        gpu: Mutex::new(tx),
    })
});

/// A root redraw begins.
pub fn redraw_begin() {
    if let Some(t) = TRACE.as_ref() {
        let mut frame = t.frame.lock().unwrap();
        frame.0 += 1;
        frame.1.clear();
        frame.1.push(("redraw", crate::present_pacing::now_us()));
    }
}

/// A point within the root redraw.
pub fn mark(name: &'static str) {
    if let Some(t) = TRACE.as_ref() {
        t.frame.lock().unwrap().1.push((name, crate::present_pacing::now_us()));
    }
}

/// The root redraw returned: writes its line.
pub fn redraw_end() {
    if let Some(t) = TRACE.as_ref() {
        let end = crate::present_pacing::now_us();
        let mut text = String::new();
        {
            use std::fmt::Write as _;
            let frame = t.frame.lock().unwrap();
            let _ = write!(text, "f {}", frame.0);
            for (name, at) in &frame.1 {
                let _ = write!(text, " {name}={at}");
            }
            let _ = write!(text, " end={end}");
        }
        line(format_args!("{text}"));
    }
}

/// A stage of painting the root window; the traced redraw's number (0 when
/// not tracing).
pub fn stage(stage: &PresentStage, render_state: &egui_wgpu::RenderState) -> u64 {
    let Some(t) = TRACE.as_ref() else { return 0 };
    let name = match stage {
        PresentStage::Acquire => "acq0",
        PresentStage::Acquired => "acq1",
        PresentStage::Submitted(_) => "sub",
        PresentStage::Present => "pre",
        PresentStage::Presented => "pres",
    };
    let frame = {
        let mut frame = t.frame.lock().unwrap();
        frame.1.push((name, crate::present_pacing::now_us()));
        frame.0
    };
    if let PresentStage::Submitted(index) = stage {
        let _ = t.gpu.lock().unwrap().send((frame, index.clone(), render_state.device.clone()));
    }
    frame
}

/// Writes a trace line (Wayland presentation feedback).
pub fn line(args: std::fmt::Arguments<'_>) {
    if let Some(t) = TRACE.as_ref() {
        let _ = writeln!(t.out.lock().unwrap(), "{args}");
    }
}
