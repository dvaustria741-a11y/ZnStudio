//! What became of the files a phone copies out of the app.
//!
//! On Android and iOS a "Save to File" writes to a staging folder first. The
//! system copies that file to the place the person chose later, outside Rust.
//! The native side reports here how it ended, under the export's id (the name
//! of its staging folder), and the editor collects it on its next frame.

use std::sync::{Mutex, RwLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    /// The system confirmed the file is at the place the person chose.
    Written,
    /// The person closed the picker without choosing a place.
    Cancelled,
    /// The copy failed, and why.
    Failed(String),
    /// No complete file ever appeared in the staging folder.
    NothingStaged,
}

impl ExportOutcome {
    /// The codes `RustudioActivity.java` and `IosBridge.swift` send. One this
    /// build doesn't know is no proof that a file was written.
    pub fn from_native(code: i32, detail: Option<String>) -> Self {
        match code {
            0 => Self::Written,
            1 => Self::Cancelled,
            3 => Self::NothingStaged,
            _ => Self::Failed(
                detail
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or_else(|| "the system did not say why".into()),
            ),
        }
    }
}

static REPORTED: Mutex<Vec<(String, ExportOutcome)>> = Mutex::new(Vec::new());
static WAKE: RwLock<Option<Box<dyn Fn() + Send + Sync>>> = RwLock::new(None);

/// Records how export `id` ended and wakes the editor. Any thread.
pub fn report(id: String, outcome: ExportOutcome) {
    if let Ok(mut reported) = REPORTED.lock() {
        reported.push((id, outcome));
    }
    if let Ok(wake) = WAKE.read() {
        if let Some(wake) = wake.as_ref() {
            wake();
        }
    }
}

/// The outcomes reported since the last call, oldest first.
pub fn take() -> Vec<(String, ExportOutcome)> {
    REPORTED.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default()
}

/// Called on every report, so an idle editor draws a frame and collects it.
pub fn set_wake_callback(wake: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut slot) = WAKE.write() {
        *slot = Some(Box::new(wake));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_written_code_means_written() {
        assert_eq!(ExportOutcome::from_native(0, None), ExportOutcome::Written);
        assert_eq!(ExportOutcome::from_native(1, None), ExportOutcome::Cancelled);
        assert_eq!(ExportOutcome::from_native(2, Some("disk full".into())), ExportOutcome::Failed("disk full".into()));
        assert_eq!(ExportOutcome::from_native(3, None), ExportOutcome::NothingStaged);
        for code in [2, 4, -1] {
            assert!(matches!(ExportOutcome::from_native(code, Some(" ".into())), ExportOutcome::Failed(why) if why.len() > 1));
        }
    }

    #[test]
    fn a_report_wakes_the_editor_and_is_taken_once() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static WOKEN: AtomicU32 = AtomicU32::new(0);
        set_wake_callback(|| {
            WOKEN.fetch_add(1, Ordering::Relaxed);
        });
        report("saf_1".into(), ExportOutcome::Cancelled);
        report("saf_2".into(), ExportOutcome::Written);
        assert_eq!(WOKEN.load(Ordering::Relaxed), 2);
        assert_eq!(take(), [("saf_1".into(), ExportOutcome::Cancelled), ("saf_2".into(), ExportOutcome::Written)]);
        assert!(take().is_empty());
    }
}
