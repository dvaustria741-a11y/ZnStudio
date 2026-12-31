//! Saves on a phone, from the staged file to the system's answer.
//!
//! On Android and iOS the editor can't write to the place the person chose.
//! It writes to a staging folder, and the system copies the file from there:
//! at once on Android, after the Files picker on iOS. That copy can be
//! cancelled or fail, so the document counts as saved, and its Auto-Recovery
//! copy goes, only when the native side reports the file written
//! (`rustudio_core::export_outcome`).
//!
//! Nothing here depends on the platform, so the tests run everywhere.

use std::path::Path;

use rustudio_core::doc::{DocKind, Document};
use rustudio_core::export_outcome::ExportOutcome;

use crate::app::Editor;

/// Staging folders: `saf_<ms>` (RustudioActivity.java) and
/// `rustudio_export_<ms>_<n>` (IosBridge.swift).
const STAGING_PREFIXES: [&str; 2] = ["saf_", "rustudio_export_"];

/// How many replaced exports to remember, so that their late answers are
/// recognised. Only a few can still be copying.
const REMEMBERED: usize = 16;

/// The id of the export `path` is staged for: the name of its staging folder,
/// which the native side made and reports back. None when `path` is the real
/// destination. Always None on a computer, where a folder of the person's own
/// may have such a name.
pub(crate) fn staged_id(path: &Path) -> Option<String> {
    if !cfg!(any(target_os = "android", target_os = "ios", test)) {
        return None;
    }
    let folder = path.parent()?.file_name()?.to_str()?;
    let stamp = STAGING_PREFIXES.iter().find_map(|p| folder.strip_prefix(p))?;
    (stamp.starts_with(|c: char| c.is_ascii_digit()) && stamp.chars().all(|c| c.is_ascii_digit() || c == '_'))
        .then(|| folder.to_owned())
}

/// A save of the open document that the system hasn't answered for yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StagedSave {
    pub id: String,
    pub name: String,
    pub kind: DocKind,
    pub doc_id: u64,
    /// `Document::place_revision` in the staged file.
    pub place_revision: u64,
    /// `Document::revision` then: what Auto-Recovery counts in.
    pub revision: u64,
}

/// Whose answer an id is.
#[derive(Debug, PartialEq)]
pub(crate) enum Answered {
    /// The document's latest save.
    Save(StagedSave),
    /// A save that a later one, or another document, replaced.
    Replaced,
    /// Not a save of the document: a model, script, asset or plugin export.
    Other,
}

/// The save waiting for the system, and the ids of those it replaced.
#[derive(Default)]
pub(crate) struct StagedSaves {
    waiting: Option<StagedSave>,
    replaced: std::collections::VecDeque<String>,
}

impl StagedSaves {
    /// `save` is now the one to wait for.
    pub fn begin(&mut self, save: StagedSave) {
        self.replace();
        self.waiting = Some(save);
    }

    /// Stops waiting; a late answer about that save is ignored.
    pub fn replace(&mut self) {
        if let Some(old) = self.waiting.take() {
            self.ignore(old.id);
        }
    }

    /// An answer about `id` means nothing to the person any more.
    pub fn ignore(&mut self, id: String) {
        self.replaced.push_back(id);
        if self.replaced.len() > REMEMBERED {
            self.replaced.pop_front();
        }
    }

    /// The save of document `doc_id` that has no answer yet.
    pub fn waiting_for(&self, doc_id: u64) -> Option<&StagedSave> {
        self.waiting.as_ref().filter(|s| s.doc_id == doc_id)
    }

    /// The system answered for `id`. Each answer counts once.
    pub fn answer(&mut self, id: &str) -> Answered {
        if let Some(save) = self.waiting.take_if(|s| s.id == id) {
            self.ignore(save.id.clone());
            return Answered::Save(save);
        }
        if self.replaced.iter().any(|r| r == id) {
            Answered::Replaced
        } else {
            Answered::Other
        }
    }
}

/// What the "not saved" dialog says (`Editor::save_problem`).
#[derive(Clone, Debug, PartialEq)]
pub struct SaveProblem {
    pub title: String,
    pub text: String,
}

impl Editor {
    /// Writes the document to the staging file `path` of export `id`. It stays
    /// unsaved until [`Editor::export_answered`] says the copy was made.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn stage_save(&mut self, path: &Path, id: String) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let Some((kind, xml)) = Document::kind_for(path) else {
            self.staged_saves.ignore(id);
            return self.save_not_written(&name, "save as .rbxl, .rbxlx, .rbxm or .rbxmx");
        };
        self.game.sync_camera_to_doc();
        let (bytes, doc_id, place_revision, revision) = self.with_restored_anim_pose(|ed| {
            let doc = &ed.game.doc;
            (doc.encode_all(xml), doc.id, doc.place_revision, doc.revision)
        });
        // Known before the file is there: the system may answer right after.
        self.staged_saves.begin(StagedSave { id, name: name.clone(), kind, doc_id, place_revision, revision });
        // Through a `.tmp`, which both native watchers wait for: they never
        // copy a half-written place.
        if let Err(e) = bytes.and_then(|b| crate::mesh_export::write_atomic(path, &b)) {
            self.staged_saves.replace();
            return self.save_not_written(&name, &e);
        }
        // The app can be killed while the picker is open.
        self.autosave_before_export();
        self.flush_clip_scene();
        self.save_camera_state_now();
        let toast = if cfg!(target_os = "ios") {
            self.system(format!("Prepared '{name}' — choose destination in Files"));
            format!("Choose folder for {name}")
        } else {
            self.system(format!("Saving '{name}'…"));
            format!("Saving {name}…")
        };
        self.show_mobile_toast("device-floppy", toast, crate::mobile_ui::ActionToastTone::Neutral);
    }

    /// Acts on what the system reported about staged files.
    pub(crate) fn poll_export_outcomes(&mut self) {
        for (id, outcome) in rustudio_core::export_outcome::take() {
            self.export_answered(&id, outcome);
        }
    }

    pub(crate) fn export_answered(&mut self, id: &str, outcome: ExportOutcome) {
        match self.staged_saves.answer(id) {
            Answered::Replaced => log::info!("late answer about the replaced export {id}: {outcome:?}"),
            Answered::Save(save) => match outcome {
                ExportOutcome::Written => self.save_written(save),
                ExportOutcome::Cancelled => self.save_cancelled(&save.name),
                ExportOutcome::Failed(why) => self.save_not_written(&save.name, &why),
                ExportOutcome::NothingStaged => {
                    self.save_not_written(&save.name, "the prepared file was never ready to copy")
                }
            },
            Answered::Other => match outcome {
                ExportOutcome::Written => {}
                ExportOutcome::Cancelled => {
                    self.warn("Export cancelled: no file was written.");
                    self.show_mobile_toast(
                        "alert-triangle",
                        "Export cancelled",
                        crate::mobile_ui::ActionToastTone::Warning,
                    );
                }
                ExportOutcome::Failed(why) => {
                    self.error(format!("Export failed, the file was not written: {why}"));
                    self.save_problem = Some(SaveProblem {
                        title: "The file was not exported".into(),
                        text: format!("It could not be written to the place you chose: {why}"),
                    });
                }
                // The export itself failed or was stopped, and said so then.
                ExportOutcome::NothingStaged => self.warn("An export ended without a file to copy."),
            },
        }
    }

    /// The system has the file: the document is saved as it was exported.
    fn save_written(&mut self, save: StagedSave) {
        let doc = if self.game.play_saved_doc().is_some() {
            self.game.play_saved_doc_mut()
        } else {
            Some(&mut self.game.doc)
        };
        let Some(doc) = doc.filter(|d| d.id == save.doc_id) else { return };
        // Another save may have gone further meanwhile; don't undo it.
        if doc.dirty() {
            doc.mark_saved_at(save.place_revision);
        }
        doc.kind = save.kind;
        doc.title = save.name.clone();
        let edited_since = doc.dirty();
        self.autosave.on_export_written(save.doc_id, save.revision, edited_since);
        self.system(format!("Saved '{}'", save.name));
        self.show_mobile_toast(
            "device-floppy",
            format!("Saved {}", save.name),
            crate::mobile_ui::ActionToastTone::Success,
        );
    }

    /// The person closed the picker of a save.
    pub(crate) fn save_cancelled(&mut self, name: &str) {
        self.stop_waiting_for_file();
        self.warn(format!("Save cancelled: '{name}' was not written."));
        self.show_mobile_toast(
            "alert-triangle",
            format!("Not saved: {name}"),
            crate::mobile_ui::ActionToastTone::Warning,
        );
    }

    fn save_not_written(&mut self, name: &str, why: &str) {
        self.stop_waiting_for_file();
        self.error(format!("Save failed: '{name}' was not written: {why}"));
        self.save_problem = Some(SaveProblem {
            title: format!("{name} was not saved"),
            text: format!("{why}\n\nYour work is still open here. Save it again, or to another place."),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(id: &str) -> StagedSave {
        StagedSave { id: id.into(), name: "a.rbxl".into(), kind: DocKind::Place, doc_id: 7, place_revision: 1, revision: 1 }
    }

    #[test]
    fn the_staging_folder_is_the_id() {
        let id = |p: &str| staged_id(Path::new(p));
        assert_eq!(id("/sdcard/Android/data/x/files/Exports/saf_1712/a.rbxl").as_deref(), Some("saf_1712"));
        // Without external storage the base folder is `exports`.
        assert_eq!(id("/data/x/files/exports/saf_1712/a.rbxl").as_deref(), Some("saf_1712"));
        assert_eq!(id("/tmp/rustudio_export_1712_3/a.rbxl").as_deref(), Some("rustudio_export_1712_3"));
        // Real destinations: Rustudio's own folder, and lookalikes.
        for real in ["/x/Documents/a.rbxl", "/x/Exports/a.rbxl", "/x/saf_music/a.rbxl", "/x/saf_/a.rbxl", "/x/saf_1/sub/a.rbxl", "a.rbxl"] {
            assert_eq!(id(real), None, "{real}");
        }
    }

    #[test]
    fn each_answer_counts_once_and_only_for_the_latest_save() {
        let mut s = StagedSaves::default();
        s.begin(save("saf_1"));
        s.begin(save("saf_2"));
        assert_eq!(s.answer("saf_1"), Answered::Replaced);
        assert_eq!(s.waiting_for(7).map(|w| w.id.as_str()), Some("saf_2"), "still waiting for the second");
        assert_eq!(s.waiting_for(8), None);
        assert_eq!(s.answer("saf_9"), Answered::Other);
        assert_eq!(s.answer("saf_2"), Answered::Save(save("saf_2")));
        assert_eq!(s.answer("saf_2"), Answered::Replaced);
        assert_eq!(s.waiting_for(7), None);
    }

    /// An editor with an unsaved part and its own staging and recovery folders.
    struct Phone {
        ctx: egui::Context,
        app: crate::app::RustudioApp,
        root: std::path::PathBuf,
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Phone {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("rustudio_phone_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("auto")).unwrap();
            let ctx = egui::Context::default();
            let harness = crate::app::Harness::test_empty();
            let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
            app.ed.autosave = crate::autosave::AutoSaveState::with_dir(root.join("auto"), true);
            app.ed.start.visible = false;
            app.ed.game.doc = Document::new_place();
            let mut phone = Self { ctx, app, root };
            phone.edit("Tower");
            phone
        }

        fn edit(&mut self, part: &str) {
            let doc = &mut self.app.ed.game.doc;
            let ws = doc.workspace().unwrap();
            doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name(part));
        }

        /// Saves to a new staging folder, as the phone's save dialog answers.
        fn save(&mut self, id: &str) -> std::path::PathBuf {
            let dir = self.root.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("Castle.rbxl");
            self.app.ed.save_to(file.clone());
            file
        }

        /// The parts in the recovery copy on disk, once it is written.
        fn recovery_has(&mut self, part: &str) -> bool {
            self.app.ed.autosave_on_suspend();
            self.recovery_file().is_some_and(|f| {
                let doc = Document::open(&f).unwrap();
                doc.find_named(doc.workspace().unwrap(), part).is_some()
            })
        }

        fn recovery_file(&self) -> Option<std::path::PathBuf> {
            let files = std::fs::read_dir(self.root.join("auto")).unwrap();
            files.map(|f| f.unwrap().path()).find(|f| f.extension().is_some_and(|e| e == "rbxl"))
        }

        /// Closing (here: for a new place) asks before the edits go.
        fn closing_warns(&mut self) -> bool {
            let ed = &mut self.app.ed;
            let before = ed.game.doc.id;
            ed.request(crate::app::PendingAction::New);
            ed.confirm_discard.take().is_some() && ed.game.doc.id == before
        }

        fn toast(&self) -> &str {
            self.app.ed.mobile_ui.action_toast.as_ref().map_or("", |t| t.text.as_str())
        }
    }

    #[test]
    fn a_cancelled_save_leaves_the_place_unsaved_and_says_so() {
        let mut phone = Phone::new("cancelled");
        let path = phone.app.ed.game.doc.path.clone();
        let file = phone.save("rustudio_export_1712_1");
        assert!(file.is_file(), "staged for the system to copy");
        assert!(phone.closing_warns(), "no answer yet: not saved");
        assert!(!phone.toast().starts_with("Saved"), "{}", phone.toast());

        phone.app.ed.export_answered("rustudio_export_1712_1", ExportOutcome::Cancelled);
        assert!(phone.closing_warns());
        assert_eq!(phone.toast(), "Not saved: Castle.rbxl");
        assert_eq!(phone.app.ed.game.doc.path, path, "never the staging folder");
        assert!(phone.recovery_has("Tower"));
    }

    #[test]
    fn a_failed_save_keeps_the_recovery_copy_and_tells_why() {
        for outcome in [ExportOutcome::Failed("disk full".into()), ExportOutcome::NothingStaged] {
            let mut phone = Phone::new("failed");
            phone.save("saf_1");
            phone.app.ed.export_answered("saf_1", outcome.clone());
            assert!(phone.closing_warns());
            assert!(phone.recovery_has("Tower"));
            let problem = phone.app.ed.save_problem.clone().expect("a dialog says it");
            assert_eq!(problem.title, "Castle.rbxl was not saved");
            assert!(outcome == ExportOutcome::NothingStaged || problem.text.contains("disk full"), "{}", problem.text);
        }
    }

    #[test]
    fn a_save_that_never_gets_an_answer_is_offered_for_recovery() {
        let mut phone = Phone::new("killed");
        phone.save("saf_1");
        // No timer and no suspend: the save itself asked for the copy.
        assert!(phone.app.ed.autosave.is_saving());
        assert!(phone.recovery_has("Tower"));
    }

    #[test]
    fn a_confirmed_save_marks_the_place_saved_and_removes_the_copy() {
        let mut phone = Phone::new("written");
        assert!(phone.recovery_has("Tower"));
        phone.save("saf_1");
        assert!(phone.recovery_file().is_some(), "kept until the answer");
        phone.app.ed.export_answered("saf_1", ExportOutcome::Written);
        assert!(!phone.app.ed.game.doc.dirty());
        assert_eq!(phone.app.ed.game.doc.title, "Castle.rbxl");
        assert_eq!(phone.toast(), "Saved Castle.rbxl");
        assert!(phone.recovery_file().is_none());
        assert!(!phone.closing_warns());
    }

    #[test]
    fn edits_made_during_the_export_stay_unsaved_and_recoverable() {
        let mut phone = Phone::new("edited");
        phone.save("saf_1");
        phone.edit("Bridge");
        assert!(phone.recovery_has("Bridge"));
        phone.app.ed.export_answered("saf_1", ExportOutcome::Written);
        assert!(phone.closing_warns());
        assert!(phone.recovery_file().is_some(), "the only copy of the newer edit");

        // A copy as old as the saved file is of no use.
        let mut phone = Phone::new("edited_old_copy");
        phone.save("saf_1");
        assert!(phone.recovery_has("Tower"));
        phone.edit("Bridge");
        phone.app.ed.export_answered("saf_1", ExportOutcome::Written);
        assert!(phone.app.ed.game.doc.dirty());
        assert!(phone.recovery_file().is_none());
    }

    #[test]
    fn a_late_answer_about_an_older_save_is_ignored() {
        let mut phone = Phone::new("late");
        phone.save("saf_1");
        phone.edit("Bridge");
        phone.save("saf_2");
        phone.app.ed.export_answered("saf_1", ExportOutcome::Written);
        assert!(phone.app.ed.game.doc.dirty());
        phone.app.ed.export_answered("saf_1", ExportOutcome::Failed("late".into()));
        assert!(phone.app.ed.save_problem.is_none());
        phone.app.ed.export_answered("saf_2", ExportOutcome::Written);
        assert!(!phone.app.ed.game.doc.dirty());

        // Nor does it touch another place opened meanwhile.
        phone.edit("Gate");
        phone.save("saf_3");
        phone.app.ed.set_document(Document::new_place());
        phone.edit("Other");
        phone.app.ed.export_answered("saf_3", ExportOutcome::Written);
        assert!(phone.app.ed.game.doc.dirty());
    }

    #[test]
    fn save_first_goes_on_only_once_the_file_is_written() {
        for (outcome, leaves) in [
            (ExportOutcome::Written, true),
            (ExportOutcome::Cancelled, false),
            (ExportOutcome::Failed("disk full".into()), false),
        ] {
            let mut phone = Phone::new("save_first");
            let ctx = phone.ctx.clone();
            let draw = |phone: &mut Phone| {
                ctx.run_ui(Default::default(), |ui| phone.app.ed.confirm_ui(ui.ctx())).textures_delta.clear();
            };
            let id = phone.app.ed.game.doc.id;
            phone.app.ed.confirm_saving = Some(crate::app::PendingAfterSave::for_test_save_as(id));
            phone.save("saf_1");
            draw(&mut phone);
            assert!(phone.app.ed.confirm_saving.is_some(), "waits for the system");
            assert_eq!(phone.app.ed.game.doc.id, id);
            phone.app.ed.export_answered("saf_1", outcome);
            draw(&mut phone);
            assert!(phone.app.ed.confirm_saving.is_none());
            assert_eq!(phone.app.ed.game.doc.id != id, leaves);
        }
    }

    #[test]
    fn a_save_that_cannot_be_staged_is_a_failed_save() {
        let mut phone = Phone::new("no_folder");
        phone.app.ed.save_to(phone.root.join("saf_1/Castle.rbxl"));
        assert!(phone.app.ed.save_problem.take().is_some());
        assert!(phone.closing_warns());
        phone.app.ed.export_answered("saf_1", ExportOutcome::NothingStaged);
        assert!(phone.app.ed.save_problem.is_none(), "already told");
    }

    #[test]
    fn a_model_export_that_fails_says_so_without_touching_the_place() {
        let mut phone = Phone::new("model");
        phone.save("saf_1");
        phone.app.ed.export_answered("saf_2", ExportOutcome::Failed("disk full".into()));
        assert_eq!(phone.app.ed.save_problem.take().unwrap().title, "The file was not exported");
        phone.app.ed.export_answered("saf_2", ExportOutcome::Written);
        assert!(phone.app.ed.game.doc.dirty());
        phone.app.ed.export_answered("saf_1", ExportOutcome::Written);
        assert!(!phone.app.ed.game.doc.dirty(), "the place's own answer still counts");
    }
}
