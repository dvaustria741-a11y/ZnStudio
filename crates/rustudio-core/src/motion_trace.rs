//! RUSTUDIO_MOTION_TRACE=FILE: how the player's own character moves from
//! one displayed frame to the next, for finding stutter. One line a record,
//! space-separated, times in seconds since the trace opened:
//!
//! - `D t dt sim x y z cx cy cz`: a displayed frame (the main thread, after
//!   its Play step): its wall time, the frame's dt, the simulation time of
//!   the state it shows, the own HumanoidRootPart's position as drawn
//!   (`own_root`) and the camera's;
//! - `S t sim ticks x y z`: a gameplay step that published a physics batch:
//!   its world steps (240 Hz ticks) and the root's position after them;
//! - `W t ms dt updated`: a gameplay worker step: how long it took, the
//!   elapsed time it simulated and whether it published a new state.

use std::io::Write;
use std::sync::{LazyLock, Mutex};
use crate::time::Instant;

use glam::Vec3;
use rbx_dom_weak::types::Variant;

use crate::doc::Document;

struct Trace {
    file: std::fs::File,
    start: Instant,
}

static TRACE: LazyLock<Option<Mutex<Trace>>> = LazyLock::new(|| {
    let path = std::env::var_os("RUSTUDIO_MOTION_TRACE")?;
    let file = std::fs::File::create(path).ok()?;
    Some(Mutex::new(Trace { file, start: Instant::now() }))
});

fn trace() -> Option<&'static Mutex<Trace>> {
    TRACE.as_ref()
}

pub fn on() -> bool {
    trace().is_some()
}

/// Writes one record: `kind`, the time since the trace opened, `rest`.
pub fn record(kind: char, rest: std::fmt::Arguments) {
    let Some(t) = trace() else { return };
    let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
    let at = t.start.elapsed().as_secs_f64();
    let _ = writeln!(t.file, "{kind} {at:.6} {rest}");
}

/// The HumanoidRootPart of the camera's subject (the player's own
/// character while it plays): its position in `doc`.
pub fn own_root(doc: &Document) -> Option<Vec3> {
    let ws = doc.workspace()?;
    let Some(Variant::Ref(camera)) = doc.prop(ws, "CurrentCamera") else { return None };
    let Some(Variant::Ref(subject)) = doc.prop(camera, "CameraSubject") else { return None };
    let model = doc.dom.get_by_ref(subject)?.parent();
    root_of(doc, model)
}

/// The HumanoidRootPart of character `model`: its position in `doc`.
pub fn root_of(doc: &Document, model: rbx_dom_weak::types::Ref) -> Option<Vec3> {
    let root = doc.dom.get_by_ref(model)?.children().iter().copied().find(|c| doc.dom.get_by_ref(*c).is_some_and(|i| i.name == "HumanoidRootPart"))?;
    match doc.prop(root, "CFrame") {
        Some(Variant::CFrame(cf)) => Some(Vec3::new(cf.position.x, cf.position.y, cf.position.z)),
        _ => None,
    }
}
