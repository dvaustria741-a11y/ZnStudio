//! Native dockable Team Create Drafts panel and colored line-diff viewer.
//!
//! Styled after Rustudio's Character Creator chrome: flat `PANEL`/`PANEL_DARK`
//! surfaces, `1px DIVIDER` hairlines, Tabler vector icons, and compact rows.

use std::collections::HashSet;

use egui::{Color32, FontId, RichText, Sense, Stroke, Vec2};
use rbx_dom_weak::types::Ref;
use rustudio_engine::theme;

use crate::icons;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftEntryStatus {
    Modified,
    Submitted,
    Conflict,
    DeletedOnServer,
}

#[derive(Clone, Debug)]
pub struct DraftEntry {
    pub script_ref: Option<Ref>,
    pub server_id: u64,
    pub script_guid: String,
    pub name: String,
    pub full_path: String,
    pub class_name: String,
    pub status: DraftEntryStatus,
    pub base_source: String,
    pub draft_source: String,
    pub server_source: String,
    pub peer_editors: Vec<String>,
}

#[derive(Default)]
pub struct DraftsPanelState {
    pub selected: HashSet<u64>,
    pub diff_target: Option<u64>,
    pub filter: String,
}

#[derive(Clone, Debug)]
pub enum DraftsAction {
    OpenScript(Ref),
    Commit(Vec<u64>),
    CommitReplacing(u64),
    Discard(Vec<u64>),
    Restore(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

/// Computes a fast line-by-line unified diff between `left` (server/base) and
/// `right` (draft). Falls back to a clean replace hunk for huge files (>800 lines).
pub fn compute_unified_diff(left: &str, right: &str) -> Vec<DiffRow> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    let (n, m) = (a.len(), b.len());

    if n * m > 250_000 {
        let mut out = Vec::with_capacity(n + m);
        for (i, line) in a.iter().enumerate() {
            out.push(DiffRow {
                kind: DiffLineKind::Removed,
                old_line: Some(i + 1),
                new_line: None,
                text: (*line).to_string(),
            });
        }
        for (j, line) in b.iter().enumerate() {
            out.push(DiffRow {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j + 1),
                text: (*line).to_string(),
            });
        }
        return out;
    }

    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut rows = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            rows.push(DiffRow {
                kind: DiffLineKind::Context,
                old_line: Some(i + 1),
                new_line: Some(j + 1),
                text: a[i].to_string(),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            rows.push(DiffRow {
                kind: DiffLineKind::Removed,
                old_line: Some(i + 1),
                new_line: None,
                text: a[i].to_string(),
            });
            i += 1;
        } else {
            rows.push(DiffRow {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j + 1),
                text: b[j].to_string(),
            });
            j += 1;
        }
    }
    while i < n {
        rows.push(DiffRow {
            kind: DiffLineKind::Removed,
            old_line: Some(i + 1),
            new_line: None,
            text: a[i].to_string(),
        });
        i += 1;
    }
    while j < m {
        rows.push(DiffRow {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(j + 1),
            text: b[j].to_string(),
        });
        j += 1;
    }
    rows
}

/// Renders a crisp colored unified line diff between `left` and `right`.
pub fn draw_source_diff(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    left_label: &str,
    left: &str,
    right_label: &str,
    right: &str,
    max_height: f32,
) {
    let rows = compute_unified_diff(left, right);
    let added = rows.iter().filter(|r| r.kind == DiffLineKind::Added).count();
    let removed = rows.iter().filter(|r| r.kind == DiffLineKind::Removed).count();

    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{left_label} → {right_label}"))
                        .size(11.5)
                        .strong()
                        .color(theme::text()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("-{removed}"))
                            .size(11.0)
                            .color(Color32::from_rgb(240, 110, 110)),
                    );
                    ui.label(
                        RichText::new(format!("+{added}"))
                            .size(11.0)
                            .color(Color32::from_rgb(100, 210, 130)),
                    );
                });
            });
            ui.add_space(4.0);
            egui::ScrollArea::both()
                .id_salt(id_salt)
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let font = FontId::monospace(11.5);
                    let row_h = 16.5;
                    for row in &rows {
                        let (bg, prefix, fg) = match row.kind {
                            DiffLineKind::Added => (
                                Some(Color32::from_rgba_unmultiplied(46, 160, 67, 45)),
                                "+",
                                Color32::from_rgb(165, 240, 185),
                            ),
                            DiffLineKind::Removed => (
                                Some(Color32::from_rgba_unmultiplied(248, 81, 73, 45)),
                                "-",
                                Color32::from_rgb(255, 165, 165),
                            ),
                            DiffLineKind::Context => (None, " ", theme::text_dim()),
                        };
                        let w = ui.available_width().max(420.0);
                        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
                        if let Some(fill) = bg {
                            ui.painter().rect_filled(rect, 0.0, fill);
                        }
                        let old_s = row
                            .old_line
                            .map(|n| format!("{n:>4}"))
                            .unwrap_or_else(|| "    ".into());
                        let new_s = row
                            .new_line
                            .map(|n| format!("{n:>4}"))
                            .unwrap_or_else(|| "    ".into());
                        ui.painter().text(
                            egui::pos2(rect.min.x + 4.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            format!("{old_s} {new_s} {prefix} "),
                            font.clone(),
                            theme::text_dim(),
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 92.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &row.text,
                            font.clone(),
                            fg,
                        );
                    }
                });
        });
}

fn small_icon_btn(ui: &mut egui::Ui, icon: &str, tip: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 4.0, theme::hover_bg());
    }
    rustudio_engine::ti::paint(
        ui.painter(),
        r.shrink(3.0),
        icon,
        if resp.hovered() { Color32::WHITE } else { theme::text_dim() },
    );
    resp.on_hover_text(tip).clicked()
}

/// Renders the dockable Drafts panel UI and returns user actions to execute.
pub fn drafts_panel_ui(
    ui: &mut egui::Ui,
    state: &mut DraftsPanelState,
    entries: &[DraftEntry],
    live_mode_active: bool,
    collab_editing_enabled: bool,
) -> Vec<DraftsAction> {
    let mut actions = Vec::new();
    let existing_ids: HashSet<u64> = entries.iter().map(|e| e.server_id).collect();
    state.selected.retain(|id| existing_ids.contains(id));
    if state.diff_target.is_some_and(|id| !existing_ids.contains(&id)) {
        state.diff_target = None;
    }

    // Top compact toolbar
    egui::Frame::NONE
        .fill(theme::panel_dark())
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                egui::Frame::NONE
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut state.filter)
                                .frame(egui::Frame::NONE)
                                .hint_text("Filter drafts…")
                                .desired_width(150.0),
                        );
                    });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let committable: Vec<u64> = entries
                        .iter()
                        .filter(|e| e.status == DraftEntryStatus::Modified)
                        .map(|e| e.server_id)
                        .collect();
                    let can_commit_all = !committable.is_empty();
                    let commit_btn = egui::Button::new(
                        RichText::new(format!("Commit All ({})", committable.len()))
                            .size(11.5)
                            .color(if can_commit_all { theme::text_on(theme::accent()) } else { theme::text_dim() }),
                    )
                    .fill(if can_commit_all { theme::accent() } else { theme::panel() })
                    .corner_radius(4.0);
                    if ui.add_enabled(can_commit_all, commit_btn).clicked() {
                        actions.push(DraftsAction::Commit(committable));
                    }

                    let sel_ids: Vec<u64> = state.selected.iter().copied().collect();
                    if ui
                        .add_enabled(
                            !sel_ids.is_empty(),
                            egui::Button::new(RichText::new("Discard").size(11.5)).corner_radius(4.0),
                        )
                        .on_hover_text("Discard selected drafts")
                        .clicked()
                    {
                        actions.push(DraftsAction::Discard(sel_ids));
                    }
                });
            });
        });

    let sep = ui.available_rect_before_wrap();
    ui.painter()
        .line_segment([sep.left_top(), sep.right_top()], Stroke::new(1.0, theme::divider()));

    let q = state.filter.trim().to_lowercase();
    let visible: Vec<&DraftEntry> = entries
        .iter()
        .filter(|e| {
            q.is_empty()
                || e.name.to_lowercase().contains(&q)
                || e.full_path.to_lowercase().contains(&q)
        })
        .collect();

    if visible.is_empty() {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            if !live_mode_active {
                ui.label(
                    RichText::new("Join a Team Create place to manage script drafts.")
                        .size(12.0)
                        .color(theme::text_dim()),
                );
            } else if !collab_editing_enabled && entries.is_empty() {
                ui.label(
                    RichText::new("Live Scripting is active")
                        .size(12.5)
                        .strong()
                        .color(theme::text()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Script edits sync automatically in real time without drafts.")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
                ui.label(
                    RichText::new("Enable Collaborative Editing in Game Settings → Permissions to use private Drafts.")
                        .size(11.0)
                        .color(theme::text_dim()),
                );
            } else {
                ui.label(
                    RichText::new("No uncommitted script drafts.")
                        .size(12.0)
                        .color(theme::text_dim()),
                );
            }
        });
        return actions;
    }

    egui::ScrollArea::vertical()
        .id_salt("drafts_panel_list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(4.0);
            for entry in visible {
                let mut checked = state.selected.contains(&entry.server_id);
                let row_resp = egui::Frame::NONE
                    .fill(if state.diff_target == Some(entry.server_id) {
                        theme::active_tab()
                    } else {
                        Color32::TRANSPARENT
                    })
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    state.selected.insert(entry.server_id);
                                } else {
                                    state.selected.remove(&entry.server_id);
                                }
                            }
                            icons::class_icon(ui, &entry.class_name, 15.0);
                            let name_resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(&entry.name).size(12.0).color(theme::text()),
                                    )
                                    .sense(Sense::click()),
                                )
                                .on_hover_text(&entry.full_path);
                            if name_resp.double_clicked() || name_resp.clicked() {
                                if let Some(r) = entry.script_ref {
                                    actions.push(DraftsAction::OpenScript(r));
                                }
                            }

                            let (status_txt, status_col) = match entry.status {
                                DraftEntryStatus::Modified => ("Modified", theme::accent()),
                                DraftEntryStatus::Submitted => ("Committing…", theme::text_dim()),
                                DraftEntryStatus::Conflict => ("Conflict", theme::error()),
                                DraftEntryStatus::DeletedOnServer => ("Deleted", theme::warn()),
                            };
                            ui.label(RichText::new(status_txt).size(11.0).color(status_col));

                            if !entry.peer_editors.is_empty() {
                                ui.label(
                                    RichText::new(format!("· {}", entry.peer_editors.join(", ")))
                                        .size(11.0)
                                        .color(theme::text_dim()),
                                );
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if small_icon_btn(ui, "trash", "Discard draft") {
                                    actions.push(DraftsAction::Discard(vec![entry.server_id]));
                                }
                                match entry.status {
                                    DraftEntryStatus::Modified => {
                                        if small_icon_btn(ui, "check", "Commit draft") {
                                            actions.push(DraftsAction::Commit(vec![entry.server_id]));
                                        }
                                    }
                                    DraftEntryStatus::Conflict => {
                                        if small_icon_btn(ui, "check", "Replace server with my draft") {
                                            actions.push(DraftsAction::CommitReplacing(entry.server_id));
                                        }
                                    }
                                    DraftEntryStatus::DeletedOnServer => {
                                        if small_icon_btn(ui, "rotate", "Restore deleted script") {
                                            actions.push(DraftsAction::Restore(entry.server_id));
                                        }
                                    }
                                    DraftEntryStatus::Submitted => {}
                                }
                                if small_icon_btn(ui, "git-compare", "Toggle line diff") {
                                    if state.diff_target == Some(entry.server_id) {
                                        state.diff_target = None;
                                    } else {
                                        state.diff_target = Some(entry.server_id);
                                    }
                                }
                            });
                        });
                    })
                    .response;
                let _ = row_resp;

                if state.diff_target == Some(entry.server_id) {
                    ui.indent(("draft_diff_indent", entry.server_id), |ui| {
                        draw_source_diff(
                            ui,
                            ("draft_panel_diff", entry.server_id),
                            "Server",
                            &entry.server_source,
                            "My Draft",
                            &entry.draft_source,
                            180.0,
                        );
                    });
                    ui.add_space(4.0);
                }
            }
        });

    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_identifies_added_removed_and_context_lines() {
        let rows = compute_unified_diff("a\nb\nc\n", "a\nx\nc\nd\n");
        assert!(rows.iter().any(|r| r.kind == DiffLineKind::Context && r.text == "a"));
        assert!(rows.iter().any(|r| r.kind == DiffLineKind::Removed && r.text == "b"));
        assert!(rows.iter().any(|r| r.kind == DiffLineKind::Added && r.text == "x"));
        assert!(rows.iter().any(|r| r.kind == DiffLineKind::Added && r.text == "d"));
    }
}
