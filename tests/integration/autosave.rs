//! Integration tests for local Auto-Recovery (`src/autosave.rs`) and its
//! Studio Settings wiring.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::InstanceBuilder;
use rustudio::autosave::{
    delete_recovery_entry, mark_entry_dismissed, meta_path, scan_and_clean_dir,
    write_autosave_snapshot, AutoSaveState, RecoveryMeta,
};
use rustudio::studio_settings;
use rustudio_core::doc::Document;

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rustudio_autosave_it_{tag}_{}_{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sample_doc(title: &str, path: Option<&str>, part_name: &str) -> Document {
    let mut doc = Document::new_place();
    doc.title = title.into();
    doc.path = path.map(PathBuf::from);
    let ws = doc.workspace().expect("workspace");
    let builder = InstanceBuilder::new("Part")
        .with_name(part_name)
        .with_property("Anchored", Variant::Bool(true));
    doc.insert(ws, builder);
    doc
}

fn sample_meta(id: &str, pid: u32, file_name: &str, doc: &Document) -> RecoveryMeta {
    RecoveryMeta {
        version: 1,
        id: id.into(),
        pid,
        file_name: file_name.into(),
        title: doc.title.clone(),
        kind: "place".into(),
        original_path: doc.path.clone(),
        cloud: doc.cloud.clone(),
        project_file: None,
        saved_at_unix: now_unix(),
        revision: doc.revision,
        instance_count: doc.dom.descendants().count(),
        byte_size: 0,
        dismissed: false,
    }
}

#[test]
fn dead_session_snapshot_is_detected_and_recovers_cleanly() {
    let dir = temp_dir("dead_recover");
    let doc = sample_doc("Castle.rbxl", Some("/tmp/Castle.rbxl"), "AutosavedTower");
    let (dom, roots) = doc.save_snapshot();
    let meta = sample_meta("dead-1", 999_999_991, "Castle_AutoRecovery_1.rbxl", &doc);
    let dp = dir.join(&meta.file_name);
    let mp = meta_path(&dir, &meta.id);

    let written = write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).expect("write snapshot");
    assert!(written.byte_size > 0);
    assert!(dp.is_file());
    assert!(mp.is_file());

    // Startup scan finds the crashed session and opens the recovery prompt.
    let mut st = AutoSaveState::with_dir(dir.clone(), true);
    assert!(st.recovery_prompt_open);
    assert_eq!(st.pending_recoveries.len(), 1);
    let entry = st.pending_recoveries[0].clone();
    assert_eq!(entry.title, "Castle.rbxl");
    assert_eq!(entry.original_path(), Some(Path::new("/tmp/Castle.rbxl")));
    assert!(!entry.owner_alive);

    // Recovered file decodes with the unsaved Part intact and can be marked dirty.
    let mut recovered = Document::open(&entry.data_path).expect("open recovered .rbxl");
    assert!(!recovered.dirty());
    recovered.mark_dirty();
    assert!(recovered.dirty());
    let ws = recovered.workspace().expect("workspace");
    assert!(recovered.find_named(ws, "AutosavedTower").is_some());

    // Adopting updates PID to current process and closes prompt; manual save cleans files.
    st.adopt_recovered(recovered.id, recovered.revision, &entry);
    assert!(!st.recovery_prompt_open);
    let updated: RecoveryMeta =
        serde_json::from_slice(&std::fs::read(&mp).unwrap()).expect("read updated meta");
    assert_eq!(updated.pid, std::process::id());

    st.on_manual_save(recovered.id);
    assert!(!dp.exists());
    assert!(!mp.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_sibling_session_is_not_prompted_for_recovery() {
    let dir = temp_dir("live_sibling");
    let doc = sample_doc("Live.rbxl", None, "LivePart");
    let (dom, roots) = doc.save_snapshot();
    let meta = sample_meta(
        "live-1",
        std::process::id(),
        "Live_AutoRecovery_1.rbxl",
        &doc,
    );
    let dp = dir.join(&meta.file_name);
    let mp = meta_path(&dir, &meta.id);
    write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

    let st = AutoSaveState::with_dir(dir.clone(), true);
    assert!(!st.recovery_prompt_open);
    assert!(st.pending_recoveries.is_empty());

    let all = scan_and_clean_dir(&dir, None);
    assert_eq!(all.len(), 1);
    assert!(all[0].owner_alive);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keep_for_later_dismisses_startup_prompt_but_preserves_browser_entry() {
    let dir = temp_dir("dismiss");
    let doc = sample_doc("Kept.rbxl", None, "KeptPart");
    let (dom, roots) = doc.save_snapshot();
    let meta = sample_meta("dead-2", 999_999_992, "Kept_AutoRecovery_1.rbxl", &doc);
    let dp = dir.join(&meta.file_name);
    let mp = meta_path(&dir, &meta.id);
    write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

    let st = AutoSaveState::with_dir(dir.clone(), true);
    assert_eq!(st.pending_recoveries.len(), 1);
    mark_entry_dismissed(&dir, &st.pending_recoveries[0]);

    let st2 = AutoSaveState::with_dir(dir.clone(), true);
    assert!(!st2.recovery_prompt_open);
    assert!(st2.pending_recoveries.is_empty());

    let all = scan_and_clean_dir(&dir, None);
    assert_eq!(all.len(), 1);
    assert!(all[0].dismissed);

    delete_recovery_entry(&all[0]);
    assert!(scan_and_clean_dir(&dir, None).is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cleans_stale_temp_and_orphan_metadata_and_surfaces_raw_rbxl() {
    let dir = temp_dir("cleanup");
    let mdir = dir.join(".meta");
    std::fs::create_dir_all(&mdir).unwrap();

    // Orphan metadata referencing missing file.
    let doc = sample_doc("Missing.rbxl", None, "Ghost");
    let orphan = sample_meta("orphan-1", 999_999_993, "Missing.rbxl", &doc);
    let orphan_mp = meta_path(&dir, &orphan.id);
    std::fs::write(&orphan_mp, serde_json::to_vec(&orphan).unwrap()).unwrap();

    // Stale temp file from a dead PID.
    let stale_tmp = dir.join(".tmp-999999994-7");
    std::fs::write(&stale_tmp, b"partial").unwrap();

    // Raw .rbxl placed directly in AutoSaves without metadata.
    let raw_rbxl = dir.join("ManualBackup.rbxl");
    let raw_bytes = doc.encode_all(false).expect("encode rbxl");
    std::fs::write(&raw_rbxl, raw_bytes).unwrap();

    let st = AutoSaveState::with_dir(dir.clone(), true);
    assert!(!st.recovery_prompt_open);
    assert!(!orphan_mp.exists());
    assert!(!stale_tmp.exists());

    let all = scan_and_clean_dir(&dir, None);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].title, "ManualBackup.rbxl");
    assert!(all[0].meta.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn studio_settings_auto_recovery_rows_are_wired_and_clamped() {
    let idx_en = studio_settings::index("Studio", "Auto-Recovery Enabled")
        .expect("Auto-Recovery Enabled in schema");
    let idx_int = studio_settings::index("Studio", "Auto-Recovery Interval (Minutes)")
        .expect("Auto-Recovery Interval (Minutes) in schema");
    assert!(studio_settings::has_effect(&studio_settings::DEFS[idx_en]));
    assert!(studio_settings::has_effect(&studio_settings::DEFS[idx_int]));
    assert!(studio_settings::auto_recovery_enabled());
    assert_eq!(studio_settings::auto_recovery_interval_minutes(), 5);
}

#[test]
fn clean_exit_and_document_close_remove_adopted_recovery_files() {
    let dir = temp_dir("clean_exit");
    let doc = sample_doc("ExitTest.rbxl", Some("/tmp/ExitTest.rbxl"), "ExitPart");
    let (dom, roots) = doc.save_snapshot();
    let meta = sample_meta("dead-exit-1", 999_999_996, "ExitTest_AutoRecovery.rbxl", &doc);
    let dp = dir.join(&meta.file_name);
    let mp = meta_path(&dir, &meta.id);
    write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

    let mut st = AutoSaveState::with_dir(dir.clone(), true);
    let entry = st.pending_recoveries[0].clone();
    st.adopt_recovered(77, 1, &entry);
    assert!(dp.exists());
    assert!(mp.exists());

    st.on_clean_exit();
    assert!(!dp.exists());
    assert!(!mp.exists());

    // Process liveness sanity checks.
    assert!(rustudio_core::platform::process_alive(std::process::id()));
    assert!(!rustudio_core::platform::process_alive(0));

    let _ = std::fs::remove_dir_all(&dir);
}
