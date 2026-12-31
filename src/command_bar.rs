//! Modular [`NativePlugin`] implementing the **Command Bar**.
//!
//! Layout and behaviour (`STUDIO-PANELS.md`):
//! - Full-width slim bottom strip (36 px default, vertically resizable for multi-line
//!  snippets) docked directly above the status bar and below all dock panes.
//! - Left 3-dot grip (`rgb(100, 102, 110)`), dark input well (`rgb(32, 34, 39)`)
//!   with monospace Luau syntax highlighting (`crate::script_editor::highlight`),
//!   and right pill cluster (`rgb(19, 19, 22)`) holding:
//!   1. Saved commands (bookmark) popup
//!   2. Command history (clock-arrow) popup
//!   3. Run button (play triangle + "Run", disabled muted state when blank)
//! - Shortcuts: `Ctrl+9` opens & focuses; `Enter` (when enabled) or `Ctrl+Enter`
//!   (always) runs at `security::COMMAND` identity; `Shift+Enter` inserts newline;
//!   `Ctrl+Up/Down` (or `Up/Down` on single-line) cycles command history.

use std::any::Any;
use std::path::{Path, PathBuf};

use egui::{Align, Color32, CornerRadius, FontId, Key, Layout, Margin, Rect, RichText, Sense, Stroke, Vec2};
use serde::{Deserialize, Serialize};

use crate::plugin_host::native::{
    NativeHostCtx, NativePlugin, NativePluginEntry, NativePluginMeta, NativePluginRequest,
};
use rustudio_engine::theme;
use crate::studio_settings as settings;

use crate::script_editor::{autocomplete, code_assist, edit_ops};
use rustudio_core::time::{Duration, Instant};

/// Stable plugin id under [`crate::plugin_host::PluginHost`].
pub const PLUGIN_ID: &str = "rustudio_CommandBar";
/// Shell capability / ribbon action id owned by this plugin.
pub const CAPABILITY: &str = "command_bar";

// egui's consume_key(NONE, Enter) also matches Shift+Enter. Leave modified
// newlines for TextEdit and never run a command on a held key's repeats.
fn consume_run_key(events: &mut Vec<egui::Event>, enter_exec: bool) -> bool {
    let mut run = false;
    events.retain(|event| {
        if let egui::Event::Key { key: Key::Enter, pressed: true, modifiers, repeat, .. } = event {
            if !modifiers.shift && !modifiers.alt && (modifiers.command || modifiers.ctrl || enter_exec) {
                run |= !repeat;
                return false;
            }
        }
        true
    });
    run
}

const DEFAULT_HEIGHT: f32 = 36.0;
const MIN_HEIGHT: f32 = 36.0;
const MAX_HEIGHT: f32 = 220.0;

// Dynamic theme-aware colors for the Command Bar (preserves Studio Dark values
// while adapting seamlessly to custom dark themes like Catppuccin Mocha and
// light themes like Studio Light / Retro 2013).
#[inline]
fn bar_bg() -> Color32 {
    theme::panel()
}
#[inline]
fn bar_top_border() -> Color32 {
    theme::divider()
}
#[inline]
fn grip_dot() -> Color32 {
    theme::text_dim()
}
#[inline]
fn input_bg() -> Color32 {
    theme::panel_dark()
}
#[inline]
fn placeholder_fg() -> Color32 {
    theme::text_dim()
}
#[inline]
fn cluster_bg() -> Color32 {
    if theme::is_dark() && theme::panel() == theme::defaults::PANEL {
        Color32::from_rgb(19, 19, 22)
    } else {
        theme::panel_dark()
    }
}
#[inline]
fn icon_btn_bg() -> Color32 {
    theme::panel_alt()
}
#[inline]
fn icon_btn_hover() -> Color32 {
    if theme::is_dark() && theme::hover_bg() == theme::panel_alt() {
        theme::active_tab()
    } else {
        theme::hover_bg()
    }
}
#[inline]
fn icon_dim() -> Color32 {
    theme::text_dim()
}
#[inline]
fn icon_bright() -> Color32 {
    theme::text()
}
#[inline]
fn run_disabled_bg() -> Color32 {
    theme::faint_bg()
}
#[inline]
fn run_disabled_fg() -> Color32 {
    theme::text_dim()
}
#[inline]
fn run_enabled_bg() -> Color32 {
    theme::active_tab()
}
#[inline]
fn run_enabled_hover() -> Color32 {
    theme::hover_bg()
}
#[inline]
fn popup_bg() -> Color32 {
    theme::panel()
}
#[inline]
fn popup_border() -> Color32 {
    theme::divider()
}

/// Static manifest for Rustudio's modular Command Bar plugin.
pub const META: NativePluginMeta = NativePluginMeta {
    id: PLUGIN_ID,
    display_name: "Command Bar",
    description: "Run Luau commands directly in Edit or Play mode with history and saved snippets (Ctrl+9)",
    builtin_tool: None,
    capability: Some(CAPABILITY),
    widget: None,
    has_bottom_bar: true,
};

/// Factory entry registering [`CommandBarPlugin`] in the Built-in Suite.
pub fn plugin_entry() -> NativePluginEntry {
    NativePluginEntry {
        meta: META,
        factory: Box::new(|| Box::new(CommandBarPlugin::default())),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedCommandBar {
    #[serde(default = "default_open_true")]
    open: bool,
    #[serde(default)]
    history: Vec<String>,
    #[serde(default)]
    bookmarks: Vec<String>,
}

fn default_open_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePopup {
    None,
    History,
    Bookmarks,
}

/// Modular Roblox Studio 0.748 Command Bar plugin.
pub struct CommandBarPlugin {
    /// Whether the bottom Command Bar strip is currently visible.
    pub open: bool,
    /// Current Luau command text in the editor field.
    pub input: String,
    /// Recent executed commands (oldest first, newest at the end).
    pub history: Vec<String>,
    /// Bookmarked reusable commands.
    pub bookmarks: Vec<String>,
    /// Current cursor inside `history` when browsing with Up/Down (`None` = editing live draft).
    history_idx: Option<usize>,
    /// Saved unsent draft while stepping through history.
    draft: String,
    /// User-dragged bar height (clamped to `MIN_HEIGHT..=MAX_HEIGHT`).
    bar_height: f32,
    /// Request keyboard focus on the next frame (e.g. after Ctrl+9 or opening).
    request_focus: bool,
    /// Which right-cluster popup is open, if any.
    popup: ActivePopup,
    /// Search filter inside the History popup.
    history_filter: String,
    /// Whether persisted state has been loaded from disk for this session.
    initialized: bool,
    /// Path to `command_bar.json` when persistence is active.
    state_path: Option<PathBuf>,
    /// Cached `(font_name, size_bits, font_pack_rev, FontId)` for `CommandBarFont`.
    cached_font: Option<(String, u32, u64, FontId)>,
    /// Autocomplete dropdown state.
    completion: autocomplete::State,
    /// Inline AI suggestion (Code Assist) state.
    assist: code_assist::BufferState,
    assist_worker: code_assist::CodeAssistManager,
    /// Signed-in Roblox account, supplied by the host each frame.
    account_id: Option<u64>,
    account_client: Option<rustudio_core::assets::SharedClient>,
    /// Code Assist errors waiting for the host to log them.
    assist_logs: Vec<String>,
}

impl Default for CommandBarPlugin {
    fn default() -> Self {
        Self {
            open: false,
            input: String::new(),
            history: Vec::new(),
            bookmarks: Vec::new(),
            history_idx: None,
            draft: String::new(),
            bar_height: DEFAULT_HEIGHT,
            request_focus: false,
            popup: ActivePopup::None,
            history_filter: String::new(),
            initialized: false,
            state_path: None,
            cached_font: None,
            completion: Default::default(),
            assist: Default::default(),
            assist_worker: Default::default(),
            account_id: None,
            account_client: None,
            assist_logs: Vec::new(),
        }
    }
}

impl CommandBarPlugin {
    fn command_font(&mut self, ctx: &egui::Context) -> FontId {
        let size = settings::font_px("Studio", "CommandBarFont");
        let Some(settings::Val::Font(name, _)) = settings::get("Studio", "CommandBarFont") else {
            return FontId::monospace(size);
        };
        let size_bits = size.to_bits();
        let font_rev = rustudio_engine::ti::font_pack_rev();
        if let Some((ref cached_name, cached_size, cached_rev, ref cached_id)) = self.cached_font {
            if cached_name == &name && cached_size == size_bits && cached_rev == font_rev {
                return cached_id.clone();
            }
        }
        let family = if name.eq_ignore_ascii_case("fira mono")
            || name.eq_ignore_ascii_case("monospace")
        {
            egui::FontFamily::Monospace
        } else if name.eq_ignore_ascii_case("builder sans")
            || name.eq_ignore_ascii_case("proportional")
        {
            egui::FontFamily::Proportional
        } else {
            ctx.fonts(|fonts| {
                fonts.families().into_iter().find(|family| {
                    matches!(family, egui::FontFamily::Name(n) if n.eq_ignore_ascii_case(&name))
                })
            })
            .unwrap_or(egui::FontFamily::Monospace)
        };
        let font_id = FontId::new(size, family);
        self.cached_font = Some((name, size_bits, font_rev, font_id.clone()));
        font_id
    }

    pub fn set_account(&mut self, id: Option<u64>, client: Option<rustudio_core::assets::SharedClient>) {
        self.account_id = id;
        self.account_client = client;
    }

    pub fn take_assist_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.assist_logs)
    }

    /// Tab / Shift+Tab indent and outdent, Alt+Up / Alt+Down move lines.
    /// Returns true if one of them edited the text.
    fn handle_edit_keys(&mut self, ctx: &egui::Context, id: egui::Id) -> bool {
        use egui::text::{CCursor, CCursorRange};
        use egui::Modifiers;

        let Some(mut state) = egui::TextEdit::load_state(ctx, id) else {
            return false;
        };
        let Some(range) = state.cursor.char_range() else {
            return false;
        };
        // Modified keys first: `consume_key(NONE, ..)` also matches Shift / Alt.
        let (up, down, outdent, tab) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::ALT, Key::ArrowUp),
                i.consume_key(Modifiers::ALT, Key::ArrowDown),
                i.consume_key(Modifiers::SHIFT, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::Tab),
            )
        });
        if !(up || down || outdent || tab) {
            return false;
        }

        let byte_of = |t: &str, ch: usize| t.char_indices().nth(ch).map_or(t.len(), |(b, _)| b);
        let pri = byte_of(&self.input, range.primary.index.0);
        let sec = byte_of(&self.input, range.secondary.index.0);
        let (a, b) = (sec.min(pri), sec.max(pri));
        let snapshot = self.input.clone();

        let (new_sec, new_pri, changed) = if up || down {
            edit_ops::move_lines(&mut self.input, sec, pri, up)
        } else if outdent || self.input[a..b].contains('\n') {
            edit_ops::indent_lines(&mut self.input, sec, pri, "\t", 4, outdent)
        } else {
            self.input.replace_range(a..b, "\t");
            (a + 1, a + 1, true)
        };
        if changed {
            edit_ops::push_undo(&mut state, &snapshot, sec, pri);
            let cursor = |byte: usize| CCursor::new(self.input[..byte].chars().count());
            state
                .cursor
                .set_char_range(Some(CCursorRange::two(cursor(new_sec), cursor(new_pri))));
            state.store(ctx, id);
        }
        changed
    }

    fn dismiss_suggestions(&mut self) {
        self.completion.dismiss();
        self.assist.clear_all();
    }

    fn default_state_path() -> PathBuf {
        rustudio_core::paths::config()
            .join("rustudio")
            .join("command_bar.json")
    }

    fn ensure_initialized(&mut self, interactive: bool) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        if interactive && !rustudio_core::deterministic() {
            let path = Self::default_state_path();
            let loaded = load_state(&path);
            self.open = loaded.open;
            self.history = loaded.history;
            self.limit_history();
            self.bookmarks = loaded.bookmarks;
            self.state_path = Some(path);
        }
    }

    fn limit_history(&mut self) {
        let limit = settings::studio("CommandBarHistoryLen", 50.0).max(0.0) as usize;
        let excess = self.history.len().saturating_sub(limit);
        if excess > 0 {
            self.history.drain(..excess);
            self.history_idx = None;
        }
    }

    fn save(&self) {
        let Some(path) = &self.state_path else {
            return;
        };
        let state = PersistedCommandBar {
            open: self.open,
            history: self.history.clone(),
            bookmarks: self.bookmarks.clone(),
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(&state) {
            let _ = std::fs::write(path, json);
        }
    }

    /// Pushes `code` into history (deduplicating the most recent matching entry),
    /// resets the browsing cursor, and returns a `RunLuau` request.
    pub fn submit(&mut self, code: String) -> Option<NativePluginRequest> {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return None;
        }
        let cmd = code.trim_end_matches(['\r', '\n']).to_string();
        if let Some(pos) = self.history.iter().position(|h| h == &cmd) {
            self.history.remove(pos);
        }
        self.history.push(cmd.clone());
        self.limit_history();
        self.history_idx = None;
        self.draft.clear();
        self.popup = ActivePopup::None;
        self.dismiss_suggestions();
        self.save();
        Some(NativePluginRequest::RunLuau { code: cmd })
    }

    /// Steps backward (older) in command history.
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_idx {
            None => {
                self.draft = self.input.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next);
        self.input = self.history[next].clone();
    }

    /// Steps forward (newer) in command history, restoring the draft past the end.
    pub fn history_next(&mut self) {
        let Some(i) = self.history_idx else {
            return;
        };
        if i + 1 < self.history.len() {
            let next = i + 1;
            self.history_idx = Some(next);
            self.input = self.history[next].clone();
        } else {
            self.history_idx = None;
            self.input = std::mem::take(&mut self.draft);
        }
    }

    /// Toggles bookmark state for `cmd`.
    pub fn toggle_bookmark(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pos) = self.bookmarks.iter().position(|b| b == trimmed) {
            self.bookmarks.remove(pos);
        } else {
            self.bookmarks.insert(0, trimmed.to_string());
        }
        self.save();
    }

    pub fn is_bookmarked(&self, cmd: &str) -> bool {
        let trimmed = cmd.trim();
        !trimmed.is_empty() && self.bookmarks.iter().any(|b| b == trimmed)
    }

    fn desired_bar_height(&self, row_height: f32) -> f32 {
        let lines = self.input.split('\n').count();
        let auto_h = (row_height.max(18.0) * lines as f32 + 17.0).max(DEFAULT_HEIGHT);
        self.bar_height.max(auto_h).clamp(MIN_HEIGHT, MAX_HEIGHT)
    }

    fn paint_grip(painter: &egui::Painter, rect: Rect) {
        let cx = rect.left() + 5.0;
        let cy = rect.center().y;
        for dy in [-4.0, 0.0, 4.0] {
            let dot = Rect::from_center_size(egui::pos2(cx, cy + dy), Vec2::splat(2.0));
            painter.rect_filled(dot, 0.0, grip_dot());
        }
    }

    fn show_history_popup(
        &mut self,
        ctx: &egui::Context,
        anchor: Rect,
        requests: &mut Vec<NativePluginRequest>,
    ) {
        let width = 460.0_f32.min(ctx.content_rect().width() - 24.0);
        let max_h = 300.0_f32;
        let x = (anchor.right() - width).max(8.0);
        let y = (anchor.top() - 6.0).max(40.0);
        let mut close = false;
        let mut pick: Option<(String, bool)> = None;

        let area = egui::Area::new(egui::Id::new("command_bar_history_popup"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(egui::pos2(x, y))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(popup_bg())
                    .stroke(Stroke::new(1.0, popup_border()))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Command History").strong().size(12.5).color(theme::text()));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !self.history.is_empty() && ui.small_button("Clear").clicked() {
                                    self.history.clear();
                                    self.history_idx = None;
                                    self.save();
                                }
                            });
                        });
                        if self.history.len() > 5 {
                            ui.add_space(4.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.history_filter)
                                    .hint_text("Filter history...")
                                    .desired_width(width - 4.0),
                            );
                        }
                        ui.add_space(4.0);
                        ui.separator();
                        if self.history.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("No commands run yet.")
                                    .small()
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                            return;
                        }
                        let q = self.history_filter.to_ascii_lowercase();
                        egui::ScrollArea::vertical()
                            .max_height(max_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for cmd in self.history.iter().rev() {
                                    if !q.is_empty() && !cmd.to_ascii_lowercase().contains(&q) {
                                        continue;
                                    }
                                    let preview = one_line_preview(cmd, 80);
                                    ui.horizontal(|ui| {
                                        let row_w = (ui.available_width() - 28.0).max(120.0);
                                        let (r, resp) = ui.allocate_exact_size(Vec2::new(row_w, 22.0), Sense::click());
                                        if resp.hovered() {
                                            ui.painter().rect_filled(r, 3.0, icon_btn_hover());
                                        }
                                        ui.painter().text(
                                            egui::pos2(r.left() + 6.0, r.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            preview,
                                            FontId::monospace(12.0),
                                            theme::text(),
                                        );
                                        if resp.clicked() {
                                            pick = Some((cmd.clone(), false));
                                        }
                                        if resp.double_clicked() {
                                            pick = Some((cmd.clone(), true));
                                        }
                                        let (pr, presp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
                                        if presp.hovered() {
                                            ui.painter().rect_filled(pr, 3.0, icon_btn_hover());
                                        }
                                        rustudio_engine::ti::paint(
                                            ui.painter(),
                                            pr.shrink(5.0),
                                            "player-play-filled",
                                            if presp.hovered() { icon_bright() } else { icon_dim() },
                                        );
                                        if presp.on_hover_text("Run command").clicked() {
                                            pick = Some((cmd.clone(), true));
                                        }
                                    });
                                }
                            });
                    });
            });

        if let Some((cmd, run_now)) = pick {
            self.input = cmd.clone();
            self.history_idx = None;
            self.request_focus = true;
            close = true;
            if run_now {
                if let Some(req) = self.submit(cmd) {
                    requests.push(req);
                }
            }
        }
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        let clicked_out = ctx.input(|i| i.pointer.any_pressed())
            && ctx.pointer_interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p));
        if close || esc || clicked_out {
            self.popup = ActivePopup::None;
        }
    }

    fn show_bookmarks_popup(
        &mut self,
        ctx: &egui::Context,
        anchor: Rect,
        requests: &mut Vec<NativePluginRequest>,
    ) {
        let width = 460.0_f32.min(ctx.content_rect().width() - 24.0);
        let max_h = 280.0_f32;
        let x = (anchor.right() - width).max(8.0);
        let y = (anchor.top() - 6.0).max(40.0);
        let mut close = false;
        let mut pick: Option<(String, bool)> = None;
        let mut delete_idx: Option<usize> = None;
        let current_non_empty = !self.input.trim().is_empty();
        let current_saved = self.is_bookmarked(&self.input);

        let area = egui::Area::new(egui::Id::new("command_bar_bookmarks_popup"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(egui::pos2(x, y))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(popup_bg())
                    .stroke(Stroke::new(1.0, popup_border()))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Saved Commands").strong().size(12.5).color(theme::text()));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if current_saved { "Remove Current" } else { "+ Save Current" };
                                if ui.add_enabled(current_non_empty, egui::Button::new(label).small()).clicked() {
                                    let cur = self.input.clone();
                                    self.toggle_bookmark(&cur);
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        if self.bookmarks.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("No saved commands yet. Type a command and click + Save Current.")
                                    .small()
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                            return;
                        }
                        egui::ScrollArea::vertical()
                            .max_height(max_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (idx, cmd) in self.bookmarks.iter().enumerate() {
                                    let preview = one_line_preview(cmd, 74);
                                    ui.horizontal(|ui| {
                                        let row_w = (ui.available_width() - 54.0).max(120.0);
                                        let (r, resp) = ui.allocate_exact_size(Vec2::new(row_w, 22.0), Sense::click());
                                        if resp.hovered() {
                                            ui.painter().rect_filled(r, 3.0, icon_btn_hover());
                                        }
                                        ui.painter().text(
                                            egui::pos2(r.left() + 6.0, r.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            preview,
                                            FontId::monospace(12.0),
                                            theme::text(),
                                        );
                                        if resp.clicked() {
                                            pick = Some((cmd.clone(), false));
                                        }
                                        if resp.double_clicked() {
                                            pick = Some((cmd.clone(), true));
                                        }
                                        let (pr, presp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
                                        if presp.hovered() {
                                            ui.painter().rect_filled(pr, 3.0, icon_btn_hover());
                                        }
                                        rustudio_engine::ti::paint(
                                            ui.painter(),
                                            pr.shrink(5.0),
                                            "player-play-filled",
                                            if presp.hovered() { icon_bright() } else { icon_dim() },
                                        );
                                        if presp.on_hover_text("Run command").clicked() {
                                            pick = Some((cmd.clone(), true));
                                        }
                                        let (dr, dresp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
                                        if dresp.hovered() {
                                            ui.painter().rect_filled(dr, 3.0, icon_btn_hover());
                                        }
                                        rustudio_engine::ti::paint(
                                            ui.painter(),
                                            dr.shrink(5.0),
                                            "trash",
                                            if dresp.hovered() { theme::error() } else { icon_dim() },
                                        );
                                        if dresp.on_hover_text("Delete saved command").clicked() {
                                            delete_idx = Some(idx);
                                        }
                                    });
                                }
                            });
                    });
            });

        if let Some(i) = delete_idx {
            if i < self.bookmarks.len() {
                self.bookmarks.remove(i);
                self.save();
            }
        }
        if let Some((cmd, run_now)) = pick {
            self.input = cmd.clone();
            self.history_idx = None;
            self.request_focus = true;
            close = true;
            if run_now {
                if let Some(req) = self.submit(cmd) {
                    requests.push(req);
                }
            }
        }
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        let clicked_out = ctx.input(|i| i.pointer.any_pressed())
            && ctx.pointer_interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p));
        if close || esc || clicked_out {
            self.popup = ActivePopup::None;
        }
    }
}

fn load_state(path: &Path) -> PersistedCommandBar {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn one_line_preview(cmd: &str, max_chars: usize) -> String {
    let flat: String = cmd
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ; ");
    let mut out = String::new();
    for (i, ch) in flat.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

impl NativePlugin for CommandBarPlugin {
    fn meta(&self) -> NativePluginMeta {
        META
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn tick(&mut self, ctx: &mut NativeHostCtx<'_>, _widget_open: bool) {
        self.ensure_initialized(ctx.interactive);
    }

    fn is_capability_active(&self, _widget_open: bool) -> bool {
        self.open
    }

    fn on_capability_trigger(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.ensure_initialized(ctx.interactive);
        self.open = !self.open;
        if self.open {
            self.request_focus = true;
        } else {
            self.popup = ActivePopup::None;
        }
        self.save();
    }

    fn render_bottom_bar(&mut self, ui: &mut egui::Ui, host_ctx: &mut NativeHostCtx<'_>) {
        self.ensure_initialized(host_ctx.interactive);
        let ctx = ui.ctx().clone();

        // Global Ctrl+9 shortcut (Studio 0.748: opens if hidden and focuses Command Bar).
        let focus_shortcut = !host_ctx.is_playing
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Num9));
        if focus_shortcut {
            if !self.open {
                self.open = true;
                self.save();
            }
            self.request_focus = true;
        }

        if !self.open {
            return;
        }

        self.limit_history();
        let font = self.command_font(&ctx);
        let height = self.desired_bar_height(ctx.fonts_mut(|f| f.row_height(&font)));
        let enter_exec = settings::flag("Studio", "CommandBarEnterExec", false);
        let mut run_clicked = false;
        let mut history_anchor: Option<Rect> = None;
        let mut bookmark_anchor: Option<Rect> = None;
        let input_id = egui::Id::new("rustudio_command_bar_input");

        let (side_l, side_r) = if rustudio_core::rustudio_settings::touch_device() {
            let insets = crate::android_bridge::safe_insets_for(&ctx);
            (
                insets[0].round().clamp(0.0, 120.0) as i8,
                insets[2].round().clamp(0.0, 120.0) as i8,
            )
        } else {
            (0, 0)
        };
        let panel_resp = egui::Panel::bottom("command_bar_strip")
            .exact_size(height)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(bar_bg())
                    .inner_margin(Margin {
                        left: side_l,
                        right: (4i16 + side_r as i16).min(120) as i8,
                        top: 1,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let full = ui.max_rect();
                // 1 px top border separating the Command Bar from the dock area above.
                ui.painter().line_segment(
                    [egui::pos2(full.left(), full.top()), egui::pos2(full.right(), full.top())],
                    Stroke::new(1.0, bar_top_border()),
                );
                // Top-edge drag handle for expanding into multi-line mode (double-click resets).
                let resize_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), 4.0));
                let resize_resp = ui
                    .interact(resize_rect, egui::Id::new("command_bar_resize"), Sense::click_and_drag())
                    .on_hover_cursor(egui::CursorIcon::ResizeVertical);
                if resize_resp.dragged() {
                    let dy = ui.input(|i| i.pointer.delta().y);
                    self.bar_height = (self.bar_height - dy).clamp(MIN_HEIGHT, MAX_HEIGHT);
                }
                if resize_resp.double_clicked() {
                    self.bar_height = DEFAULT_HEIGHT;
                }

                Self::paint_grip(ui.painter(), full);

                let play_pill_w = if host_ctx.play_side.is_some() { 54.0 } else { 0.0 };
                let cluster_w = 132.0 + play_pill_w;
                let left_pad = 11.0;
                let gap = 4.0;
                let input_w = (full.width() - left_pad - cluster_w - gap - 4.0).max(120.0);
                let input_h = (full.height() - 9.0).max(24.0);
                let input_rect = Rect::from_min_size(
                    egui::pos2(full.left() + left_pad, full.top() + 5.0),
                    Vec2::new(input_w, input_h),
                );

                // Inspect keys BEFORE TextEdit consumes Enter / Up / Down when focused.
                let is_focused = ctx.memory(|m| m.has_focus(input_id));
                let is_multiline = self.input.contains('\n');
                let mut history_step: i8 = 0;

                let ac_cfg = autocomplete::Cfg::from_settings();
                let ca_cfg = code_assist::Cfg::from_settings();
                self.assist_worker.ensure_worker(
                    self.account_id,
                    self.account_client.clone(),
                    ca_cfg.enabled,
                    &ctx,
                );
                let logs = self.assist_worker.poll_single(&self.input, &mut self.assist);
                self.assist_logs.extend(logs);

                let mut before = self.input.clone();
                let mut ac_action = autocomplete::KeyAction::None;
                let mut ca_action = code_assist::KeyAction::None;
                if is_focused {
                    // Suggestions get Tab / Enter / Up / Down / Esc before the bar does.
                    ac_action = autocomplete::handle_keys(
                        &ctx, input_id, &mut self.input, &mut self.completion, &ac_cfg, "\t", &mut None,
                    );
                    ca_action = code_assist::handle_keys(
                        &ctx, input_id, &mut self.input, &mut self.assist, &ca_cfg, self.completion.open, false,
                    );
                    if self.handle_edit_keys(&ctx, input_id) {
                        self.history_idx = None;
                        self.dismiss_suggestions();
                        before = self.input.clone();
                    }

                    run_clicked |= ctx.input_mut(|i| consume_run_key(&mut i.events, enter_exec));
                    let up = ctx.input_mut(|i| {
                        i.consume_key(egui::Modifiers::CTRL, Key::ArrowUp)
                            || i.consume_key(egui::Modifiers::COMMAND, Key::ArrowUp)
                            || (!is_multiline && i.consume_key(egui::Modifiers::NONE, Key::ArrowUp))
                    });
                    let down = ctx.input_mut(|i| {
                        i.consume_key(egui::Modifiers::CTRL, Key::ArrowDown)
                            || i.consume_key(egui::Modifiers::COMMAND, Key::ArrowDown)
                            || (!is_multiline && i.consume_key(egui::Modifiers::NONE, Key::ArrowDown))
                    });
                    if up {
                        history_step = -1;
                    } else if down {
                        history_step = 1;
                    }
                }
                if history_step < 0 {
                    self.history_prev();
                } else if history_step > 0 {
                    self.history_next();
                }
                if history_step != 0 {
                    self.dismiss_suggestions();
                }

                // Draw input well with subtle divider border on light themes.
                let stroke = if is_focused {
                    Stroke::new(1.0, theme::accent())
                } else if !theme::is_dark() {
                    Stroke::new(1.0, theme::divider())
                } else {
                    Stroke::NONE
                };
                ui.painter().rect(
                    input_rect,
                    CornerRadius::same(3),
                    input_bg(),
                    stroke,
                    egui::StrokeKind::Inside,
                );

                let inner_input = input_rect.shrink2(Vec2::new(6.0, 4.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner_input));
                child.set_clip_rect(inner_input);
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap_width: f32| {
                    let mut job = crate::script_editor::highlight(text.as_str(), None, font.clone());
                    job.wrap.max_width = wrap_width;
                    ui.fonts_mut(|f| f.layout_job(job))
                };
                let edit_out = egui::ScrollArea::vertical()
                    .id_salt("command_bar_scroll")
                    .max_height(inner_input.height())
                    .show(&mut child, |ui| {
                        egui::TextEdit::multiline(&mut self.input)
                                .id(input_id)
                                .frame(egui::Frame::NONE)
                                .desired_width(inner_input.width())
                                .desired_rows(1)
                                .font(font.clone())
                                .hint_text(
                                    RichText::new(
                                        if enter_exec { "Enter to run, Shift+Enter for a new line" }
                                        else { "Ctrl+Enter to run, Ctrl+Up/Down for history" },
                                    )
                                    .font(font.clone())
                                    .color(placeholder_fg()),
                                )
                                .layouter(&mut layouter)
                                .lock_focus(true)
                                .show(ui)
                    })
                    .inner;
                let caret = edit_out.cursor_range.map(|c| {
                    let byte = self
                        .input
                        .char_indices()
                        .nth(c.primary.index.0)
                        .map_or(self.input.len(), |(b, _)| b);
                    let rect = edit_out
                        .galley
                        .pos_from_cursor(c.primary)
                        .translate(edit_out.galley_pos.to_vec2());
                    (byte, rect)
                });
                let galley_pos = edit_out.galley_pos;
                let edit_resp = edit_out.response.response;
                if edit_resp.changed() {
                    self.history_idx = None;
                }
                if self.request_focus {
                    edit_resp.request_focus();
                    self.request_focus = false;
                }
                if is_focused && ctx.input(|i| i.key_pressed(Key::Escape)) && self.popup == ActivePopup::None {
                    edit_resp.surrender_focus();
                }

                // Autocomplete dropdown and inline AI suggestion.
                let changed = history_step == 0 && before != self.input;
                let manual = ac_action == autocomplete::KeyAction::ManualTrigger;
                if ac_action == autocomplete::KeyAction::Accepted {
                    self.completion.dismiss();
                } else if manual || (changed && (ac_cfg.on_type || self.completion.open)) {
                    match caret {
                        Some((at, _)) => self.completion.refresh_local(
                            &self.input, at, Some(host_ctx.doc), None, &[], &ac_cfg, manual,
                        ),
                        None => self.completion.dismiss(),
                    }
                } else if self.completion.open && caret.map(|c| c.0) != self.completion.last_cursor {
                    self.completion.dismiss();
                }

                let colors = autocomplete::ThemeColors::from_settings();
                let caret_rect = caret.map(|c| c.1);
                if let Some(idx) = autocomplete::show_popup(
                    &ctx, input_id, caret_rect, ctx.content_rect(), &mut self.completion,
                    &font, &colors, ac_cfg.show_doc_view,
                ) {
                    autocomplete::accept_index(
                        &ctx, input_id, &mut self.input, &mut self.completion, idx,
                        autocomplete::AcceptKey::Click, &ac_cfg, "\t", &mut None,
                    );
                    ctx.memory_mut(|m| m.request_focus(input_id));
                    ctx.request_repaint();
                } else if self.completion.open && !edit_resp.has_focus() {
                    let over_popup = ctx.input(|i| {
                        i.pointer.interact_pos().is_some_and(|p| {
                            self.completion.popup_rect.is_some_and(|r| r.contains(p))
                                || self.completion.doc_rect.is_some_and(|r| r.contains(p))
                        })
                    });
                    if over_popup {
                        ctx.memory_mut(|m| m.request_focus(input_id));
                    } else {
                        self.completion.dismiss();
                    }
                }

                // Schedule an AI request.
                let at = caret.map(|c| c.0);
                let manual_ai = ca_action == code_assist::KeyAction::ManualInvoke;
                if !ca_cfg.enabled {
                    self.assist.clear_all();
                } else if manual_ai
                    || (ca_cfg.auto_trigger && (changed || ca_action == code_assist::KeyAction::Accepted))
                {
                    // Keep a streamed continuation that Tab has just promoted.
                    let keep = ca_action == code_assist::KeyAction::Accepted && self.assist.has_ghost_text();
                    if !keep {
                        self.assist.clear_all();
                        if let Some(at) = at {
                            if manual_ai || !self.input.trim().is_empty() {
                                let ctx_type = code_assist::classify_lang_context(&self.input, at);
                                let reason = if manual_ai {
                                    code_assist::TriggerReason::Manual
                                } else {
                                    code_assist::TriggerReason::OnType
                                };
                                let delay = if manual_ai { 0 } else { reason.debounce_ms(ctx_type) };
                                self.assist.debounce = Some(code_assist::PendingDebounce {
                                    fire_at: Instant::now() + Duration::from_millis(delay),
                                    reason,
                                    ctx_type,
                                    cursor_byte: at,
                                    text_len: self.input.len(),
                                });
                                ctx.request_repaint_after(Duration::from_millis(delay));
                            }
                        }
                    }
                } else if at != self.assist.last_cursor_byte && edit_resp.has_focus() {
                    self.assist.clear_all();
                }
                self.assist.last_cursor_byte = at;

                // Send it once the debounce has elapsed.
                if self.assist.debounce.as_ref().is_some_and(|p| Instant::now() >= p.fire_at) {
                    if let Some(p) = self.assist.debounce.take() {
                        if p.text_len == self.input.len() && at == Some(p.cursor_byte) {
                            let script = rbx_dom_weak::types::Ref::none();
                            let req = code_assist::build_request(
                                &host_ctx.doc.dom, script, &self.input, p.cursor_byte,
                                p.ctx_type, &[], &Default::default(),
                            );
                            let request_id = req.request_id.clone();
                            if self.assist_worker.send_request(script, req, p.reason.is_manual()) {
                                self.assist.in_flight = Some(code_assist::InFlightRequest {
                                    request_id,
                                    anchor_byte: p.cursor_byte,
                                    started_at: Instant::now(),
                                    manual: p.reason.is_manual(),
                                    got_stream_first: false,
                                    text_snapshot_len: self.input.len(),
                                });
                            } else if p.reason.is_manual() && !self.assist_worker.is_signed_in() {
                                self.assist_logs.push("Sign in to Roblox to use Code Assist".into());
                            }
                        }
                    }
                } else if let Some(p) = &self.assist.debounce {
                    ctx.request_repaint_after(p.fire_at.saturating_duration_since(Instant::now()));
                }

                if let Some((at, rect)) = caret {
                    let row_h = ctx.fonts_mut(|f| f.row_height(&font));
                    let action = code_assist::paint_ghost_and_tooltip(
                        &ctx, child.painter(), inner_input, input_id, &self.input, at, rect,
                        galley_pos, row_h, &font, input_bg(), placeholder_fg(),
                        self.completion.open, &mut self.assist,
                    );
                    match action {
                        code_assist::TooltipAction::Accept => {
                            code_assist::commit_ghost_text(&ctx, input_id, &mut self.input, &mut self.assist);
                            self.completion.dismiss();
                        }
                        code_assist::TooltipAction::Dismiss => {
                            self.assist.clear_all();
                            ctx.memory_mut(|m| m.request_focus(input_id));
                        }
                        code_assist::TooltipAction::None => {}
                    }
                }

                // Stop Escape from dropping focus while there is something to dismiss.
                let escape = self.completion.open
                    || self.assist.has_ghost_text()
                    || self.assist.in_flight.is_some();
                ctx.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        input_id,
                        egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape },
                    )
                });

                if self.popup != ActivePopup::None {
                    self.dismiss_suggestions();
                }

                // Right action pill cluster, vertically centered in the 36px strip.
                let cluster_h = 30.0;
                let cluster_rect = Rect::from_min_size(
                    egui::pos2(input_rect.right() + gap, full.top() + (full.height() - cluster_h) * 0.5 + 0.5),
                    Vec2::new(cluster_w, cluster_h),
                );
                ui.painter().rect_filled(cluster_rect, CornerRadius::same(4), cluster_bg());
                if !theme::is_dark() {
                    ui.painter().rect_stroke(
                        cluster_rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0, theme::divider()),
                        egui::StrokeKind::Inside,
                    );
                }

                let mut x = cluster_rect.left() + 4.0;
                let btn_y = cluster_rect.top() + 2.0;
                let btn_h = 26.0;

                // Optional Play-mode DataModel badge (`Server` / `Client`).
                if let Some(side) = host_ctx.play_side {
                    let badge = Rect::from_min_size(egui::pos2(x, btn_y + 2.0), Vec2::new(48.0, btn_h - 4.0));
                    ui.painter().rect_filled(badge, CornerRadius::same(3), theme::accent().gamma_multiply(0.25));
                    ui.painter().text(
                        badge.center(),
                        egui::Align2::CENTER_CENTER,
                        side,
                        FontId::proportional(11.0),
                        theme::accent(),
                    );
                    x += 52.0;
                }

                // 1. Saved commands (bookmark) icon button.
                let bm_rect = Rect::from_min_size(egui::pos2(x, btn_y), Vec2::splat(btn_h));
                let bm_resp = ui
                    .interact(bm_rect, egui::Id::new("command_bar_bookmarks"), Sense::click())
                    .on_hover_text("Saved Commands");
                let bm_active = self.popup == ActivePopup::Bookmarks || self.is_bookmarked(&self.input);
                if bm_active {
                    ui.painter().rect_filled(bm_rect, CornerRadius::same(4), icon_btn_bg());
                } else if bm_resp.hovered() {
                    ui.painter().rect_filled(bm_rect, CornerRadius::same(4), icon_btn_hover());
                }
                let bm_icon = if self.is_bookmarked(&self.input) {
                    "bookmark-filled"
                } else {
                    "bookmark"
                };
                let bm_color = if bm_active || bm_resp.hovered() || !self.bookmarks.is_empty() {
                    icon_bright()
                } else {
                    icon_dim()
                };
                rustudio_engine::ti::paint(ui.painter(), bm_rect.shrink(5.0), bm_icon, bm_color);
                if bm_resp.clicked() {
                    self.popup = if self.popup == ActivePopup::Bookmarks {
                        ActivePopup::None
                    } else {
                        ActivePopup::Bookmarks
                    };
                }
                bookmark_anchor = Some(bm_rect);
                x += btn_h + 6.0;

                // 2. Command History button.
                let hist_rect = Rect::from_min_size(egui::pos2(x, btn_y), Vec2::splat(btn_h));
                let hist_resp = ui
                    .interact(hist_rect, egui::Id::new("command_bar_history"), Sense::click())
                    .on_hover_text("Command History (Ctrl+Up/Down)");
                let hist_bg = if hist_resp.hovered() || self.popup == ActivePopup::History {
                    icon_btn_hover()
                } else {
                    icon_btn_bg()
                };
                ui.painter().rect_filled(hist_rect, CornerRadius::same(4), hist_bg);
                rustudio_engine::ti::paint(ui.painter(), hist_rect.shrink(5.0), "history", icon_bright());
                if hist_resp.clicked() {
                    self.popup = if self.popup == ActivePopup::History {
                        ActivePopup::None
                    } else {
                        ActivePopup::History
                    };
                }
                history_anchor = Some(hist_rect);
                x += btn_h + 6.0;

                // 3. Run button (play triangle + "Run").
                let can_run = !self.input.trim().is_empty();
                let run_w = (cluster_rect.right() - x - 4.0).max(54.0);
                let run_rect = Rect::from_min_size(egui::pos2(x, btn_y), Vec2::new(run_w, btn_h));
                let run_sense = if can_run { Sense::click() } else { Sense::hover() };
                let run_resp = ui
                    .interact(run_rect, egui::Id::new("command_bar_run"), run_sense)
                    .on_hover_text("Run command (Ctrl+Enter)");
                let (run_bg, run_fg) = if !can_run {
                    (run_disabled_bg(), run_disabled_fg())
                } else if run_resp.hovered() {
                    (run_enabled_hover(), icon_bright())
                } else {
                    (run_enabled_bg(), icon_bright())
                };
                ui.painter().rect_filled(run_rect, CornerRadius::same(4), run_bg);
                let tri_rect = Rect::from_center_size(
                    egui::pos2(run_rect.left() + 14.0, run_rect.center().y),
                    Vec2::splat(13.0),
                );
                rustudio_engine::ti::paint(ui.painter(), tri_rect, "player-play-filled", run_fg);
                ui.painter().text(
                    egui::pos2(run_rect.left() + 26.0, run_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Run",
                    FontId::proportional(13.0),
                    run_fg,
                );
                if can_run && run_resp.clicked() {
                    run_clicked = true;
                }
            });
        let _ = panel_resp;

        if run_clicked {
            let code = self.input.clone();
            if let Some(req) = self.submit(code) {
                host_ctx.requests.push(req);
            }
        }

        match self.popup {
            ActivePopup::History => {
                if let Some(anchor) = history_anchor {
                    self.show_history_popup(&ctx, anchor, host_ctx.requests);
                }
            }
            ActivePopup::Bookmarks => {
                if let Some(anchor) = bookmark_anchor {
                    self.show_bookmarks_popup(&ctx, anchor, host_ctx.requests);
                }
            }
            ActivePopup::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_shortcut_respects_setting_and_preserves_shift_enter() {
        use egui::Modifiers;
        for (modifiers, enabled, run) in [
            (Modifiers::NONE, false, false),
            (Modifiers::NONE, true, true),
            (Modifiers::SHIFT, true, false),
            (Modifiers::CTRL, false, true),
            (Modifiers::COMMAND, false, true),
        ] {
            let mut events = vec![egui::Event::Key {
                key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers,
            }];
            assert_eq!(consume_run_key(&mut events, enabled), run);
            assert_eq!(events.is_empty(), run);
        }
    }

    #[test]
    fn history_cycling_preserves_unsent_draft_and_deduplicates() {
        let mut cb = CommandBarPlugin::default();
        assert!(cb.submit("print(1)".into()).is_some());
        assert!(cb.submit("print(2)".into()).is_some());
        // Re-running print(1) moves it to newest without duplicating.
        assert!(cb.submit("print(1)".into()).is_some());
        assert_eq!(cb.history, vec!["print(2)", "print(1)"]);

        cb.input = "local x = ".into();
        cb.history_prev();
        assert_eq!(cb.input, "print(1)");
        cb.history_prev();
        assert_eq!(cb.input, "print(2)");
        // Clamped at oldest.
        cb.history_prev();
        assert_eq!(cb.input, "print(2)");
        cb.history_next();
        assert_eq!(cb.input, "print(1)");
        // Stepping past newest restores the unsent draft.
        cb.history_next();
        assert_eq!(cb.input, "local x = ");
        assert_eq!(cb.history_idx, None);
    }

    #[test]
    fn bookmarks_toggle_and_whitespace_ignored() {
        let mut cb = CommandBarPlugin::default();
        assert!(cb.submit("   \n\t ".into()).is_none());
        cb.toggle_bookmark("print('hi')");
        assert!(cb.is_bookmarked("print('hi')"));
        cb.toggle_bookmark("print('hi')");
        assert!(!cb.is_bookmarked("print('hi')"));
    }

    /// In Play a command runs in the DataModel in front, the server's or a
    /// client's, switched in one view or by focusing a client's own window.
    #[test]
    fn command_bar_runs_on_the_side_in_front_in_play() {
        use rustudio_engine::runtime::{RunMode, Side};
        for windows in [false, true] {
            let ctx = egui::Context::default();
            let mut app =
                crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
            let ed = &mut app.ed;
            ed.game.fixed_dt = Some(1.0 / 60.0);
            ed.game.default_player_scripts = false;
            ed.start_play(RunMode::Play);
            let joined = (0..600).any(|_| {
                ed.play_tick(&ctx, 1.0 / 60.0);
                ed.game.run_luau_client(0, "assert(game.Players.LocalPlayer.PlayerGui)").is_none()
            });
            assert!(joined, "the client joined");
            if windows {
                // (the main view is the server's then)
                ed.show_play_side(Side::Server);
                ed.game.play.as_mut().unwrap().multi_window = true;
            }
            for side in [Side::Client, Side::Server, Side::Client] {
                if windows {
                    ed.game.play.as_mut().unwrap().focused_client = (side == Side::Client).then_some(0);
                } else {
                    ed.show_play_side(side);
                }
                let name = format!("{}{side:?}", if windows { "Window" } else { "View" });
                ed.run_command_bar_luau(&format!("Instance.new('Sound', workspace).Name = '{name}' print('made {name}')"));
                for _ in 0..10 {
                    ed.play_tick(&ctx, 1.0 / 60.0);
                }
                let has = format!("assert(workspace:FindFirstChild('{name}'))");
                assert_eq!(ed.game.run_luau_client(0, &has), None, "{name}: the client has it");
                let on_server = ed.game.run_luau(Side::Server, &has).is_none();
                assert_eq!(on_server, side == Side::Server, "{name}: on the server");
                let line = format!("[{side:?}] made {name}");
                assert!(
                    ed.game.log.iter().any(|l| l.text.starts_with(&line)),
                    "{line}: {:?}",
                    ed.game.log.iter().map(|l| &l.text).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn command_bar_executes_luau_in_edit_vm_logs_output_and_supports_undo() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        assert!(ed.plugins.native().is_loaded(PLUGIN_ID));
        assert_eq!(ed.capability_state(CAPABILITY), (true, Some(false)));

        // Toggle open via capability.
        assert!(ed.trigger_capability(CAPABILITY));
        assert_eq!(ed.capability_state(CAPABILITY), (true, Some(true)));

        let mut bar = CommandBarPlugin::default();
        let Some(NativePluginRequest::RunLuau { code }) = bar.submit("=111+22".into()) else {
            panic!("expected a Command Bar request");
        };
        ed.run_command_bar_luau(&code);
        assert_eq!(bar.history, ["=111+22"]);
        assert!(ed.game.log.iter().any(|l| l.text == "> =111+22"));
        // The VM appends a source location to printed values in Output.
        assert!(ed.game.log.iter().any(|l| {
            l.level == crate::app::Level::Info && l.text.split("  —  ").next() == Some("133")
        }));
        // Both produce syntax errors in Studio 0.750. The prefix must be
        // first, and a line comment consumes the closing parenthesis.
        for input in ["  =222+33", "=333+44 -- tail"] {
            let before = ed.game.log.len();
            ed.run_command_bar_luau(input);
            assert!(ed.game.log.iter().skip(before).any(|l| l.level == crate::app::Level::Error));
        }

        // Run a Luau command that creates a Part and prints.
        ed.run_command_bar_luau(
            "local p = Instance.new('Part'); p.Name = 'CmdBarPart'; p.Parent = workspace; print('CMD_BAR_RAN')",
        );
        let root = ed.game.doc.dom.root_ref();
        let ws = ed.game.doc.find_child(root, "Workspace").unwrap();
        assert!(
            ed.game.doc.find_named(ws, "CmdBarPart").is_some(),
            "Command Bar should have inserted CmdBarPart into Workspace; log={:?}",
            ed.game.log.iter().map(|l| &l.text).collect::<Vec<_>>()
        );
        assert!(
            ed.game.log.iter().any(|l| l.text.contains("CMD_BAR_RAN")),
            "Output should contain CMD_BAR_RAN: {:?}",
            ed.game.log.iter().map(|l| &l.text).collect::<Vec<_>>()
        );

        // Undo reverts the Command Bar edit.
        ed.undo();
        assert!(
            ed.game.doc.find_named(ws, "CmdBarPart").is_none(),
            "Undo should revert Command Bar edits"
        );
    }
}
