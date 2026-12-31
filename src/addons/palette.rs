//! Fuzzy-searchable Command Palette (`View > Command Palette…`, `F1` / `Ctrl+Shift+K`).
//!
//! Unifies curated built-in Studio commands, active programmable addon commands
//! (`rustudio.commands.register`), and dockable addon panels in a single
//! keyboard-driven floating modal.

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Margin, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, Vec2,
};
use rustudio_engine::{theme, ti};

use super::host::{RegisteredCommand, RegisteredPanel};
use crate::shortcuts::ShortcutBindings;
use crate::studio_ui::shortcut_label;

/// Action executed when the user picks an item in the Command Palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    /// Dispatch via `Editor::ui_action(ctx, id)`.
    BuiltinUi(&'static str),
    /// Dispatch via `Editor::run_action(id)`.
    BuiltinEditor(&'static str),
    /// Dispatch via `AddonHost::invoke_command(full_id)`.
    AddonCommand(String),
    /// Toggle dockable `Tab::Addon(full_panel_id)`.
    AddonPanel(String),
}

/// One searchable command entry displayed in the Command Palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteItem {
    pub title: String,
    pub category: String,
    pub is_addon: bool,
    pub shortcut: String,
    pub description: String,
    pub action: PaletteAction,
}

/// Curated built-in Studio commands surfaced in the Command Palette.
struct BuiltinPaletteSpec {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    editor_action: bool,
}

const BUILTIN_PALETTE_SPECS: &[BuiltinPaletteSpec] = &[
    // Addons & settings
    BuiltinPaletteSpec {
        id: "customize_theme",
        title: "Customize Theme…",
        description: "Customize UI theme colors and layout live, or create a new theme",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "manage_addons",
        title: "Manage Addons…",
        description: "Browse, install, configure themes, packs, and programmable addons",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "studio_settings",
        title: "Studio Settings",
        description: "Open RusTudio and Studio preferences",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "customize_shortcuts",
        title: "Customize Shortcuts",
        description: "Inspect and rebind keyboard shortcuts",
        editor_action: false,
    },
    // Transform tools & viewport
    BuiltinPaletteSpec {
        id: "tool_select",
        title: "Tool: Select",
        description: "Switch to the Select tool",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "tool_move",
        title: "Tool: Move",
        description: "Switch to the Move tool",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "tool_scale",
        title: "Tool: Scale",
        description: "Switch to the Scale tool",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "tool_rotate",
        title: "Tool: Rotate",
        description: "Switch to the Rotate tool",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "toggle_space",
        title: "Toggle Local / World Space",
        description: "Switch transform handles between World and Local axes",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "focus",
        title: "Focus Selection",
        description: "Frame the viewport camera on the current selection",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "insert_object",
        title: "Insert Object…",
        description: "Open the Insert Object popup",
        editor_action: true,
    },
    // Panels
    BuiltinPaletteSpec {
        id: "panel_explorer",
        title: "Panel: Explorer",
        description: "Toggle the Explorer hierarchy panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "panel_properties",
        title: "Panel: Properties",
        description: "Toggle the Properties inspector panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "panel_output",
        title: "Panel: Output",
        description: "Toggle the Output log panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "toolbox",
        title: "Panel: Toolbox",
        description: "Toggle the Toolbox panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "asset_manager",
        title: "Panel: Asset Manager",
        description: "Toggle the Asset Manager panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "terrain_editor",
        title: "Panel: Terrain Editor",
        description: "Toggle the Terrain Editor panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "panel_assistant",
        title: "Panel: AI Assistant",
        description: "Toggle the AI Assistant panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "material_generator",
        title: "3D: Material Generator",
        description: "Open the Material Generator panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "generate_mesh",
        title: "3D: Generate Mesh",
        description: "Open the Generate mesh floating popover (Cube 3D)",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "generate_texture",
        title: "3D: Generate Texture",
        description: "Open the Generate Texture floating popover",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "drafts",
        title: "Panel: Drafts",
        description: "Toggle the Script Drafts panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "panel_bytecode",
        title: "Panel: Bytecode",
        description: "Toggle the Luau Bytecode inspector panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "panel_reshade",
        title: "Panel: ReShade Effects",
        description: "Toggle the panel for ReShade effects over the 3D view",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "file_sync",
        title: "Panel: File Sync",
        description: "Open the File Sync panel",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "microprofiler",
        title: "Panel: MicroProfiler",
        description: "Toggle the MicroProfiler performance window",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "avatar_settings",
        title: "Panel: Avatar Settings",
        description: "Toggle the Avatar Settings panel",
        editor_action: false,
    },
    // File & Play
    BuiltinPaletteSpec {
        id: "save",
        title: "Save Place",
        description: "Save the current place",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "save_as",
        title: "Save Place As…",
        description: "Save the current place to a new file",
        editor_action: true,
    },
    BuiltinPaletteSpec {
        id: "open",
        title: "Open Place from File…",
        description: "Open a local .rbxl / .rbxlx place file",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "new",
        title: "New Place",
        description: "Create a fresh baseplate place",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "test",
        title: "Play (Test)",
        description: "Start a local Play Solo test session",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "run",
        title: "Run Simulation",
        description: "Run physics and server scripts without spawning a player",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "stop",
        title: "Stop Play / Run",
        description: "Stop the active playtest session",
        editor_action: false,
    },
    // Editing
    BuiltinPaletteSpec {
        id: "undo",
        title: "Undo",
        description: "Undo the last document edit",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "redo",
        title: "Redo",
        description: "Redo the last undone edit",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "duplicate",
        title: "Duplicate Selection",
        description: "Duplicate selected instances",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "group",
        title: "Group as Model",
        description: "Group selected instances into a Model",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "ungroup",
        title: "Ungroup Selection",
        description: "Ungroup selected Models or Folders",
        editor_action: false,
    },
    // View & Layout
    BuiltinPaletteSpec {
        id: "show_grid",
        title: "Toggle Viewport Grid",
        description: "Show or hide the 3D ground grid",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "constraint_details",
        title: "Toggle Constraint & Attachment Details",
        description: "Show or hide 3D attachment axes, bones, and constraint details",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "show_welds",
        title: "Toggle Show Welds",
        description: "Show or hide 3D weld and joint connectors",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "draw_constraints_on_top",
        title: "Toggle Draw Constraints On Top",
        description: "Render attachment, weld, and constraint gizmos over scene geometry",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "show_light_guides",
        title: "Toggle Light Guides",
        description: "Show or hide 3D PointLight, SpotLight, and SurfaceLight range guides",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "show_ui",
        title: "Toggle Show UI (StarterGui)",
        description: "Show or hide edit-mode ScreenGui overlays and GUI gizmos",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "wireframe",
        title: "Toggle Wireframe Rendering",
        description: "Toggle 3D wireframe overlay",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "full_screen",
        title: "Toggle Viewport Fullscreen",
        description: "Expand the 3D viewport to fill the window",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "dock_all",
        title: "Dock All Windows",
        description: "Dock all popped-out panel windows back into the main window",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "reset_layout",
        title: "Reset Layout",
        description: "Restore default Studio panel docking layout",
        editor_action: false,
    },
    BuiltinPaletteSpec {
        id: "manage_plugins",
        title: "Manage Plugins",
        description: "Open the Roblox Plugin Manager",
        editor_action: false,
    },
];

/// Builds the full list of Command Palette entries combining active addon commands,
/// active addon panels, and curated built-in Studio commands.
pub fn build_palette_items(
    shortcuts: &mut ShortcutBindings,
    addon_commands: &[RegisteredCommand],
    addon_panels: &[RegisteredPanel],
) -> Vec<PaletteItem> {
    let mut items = Vec::with_capacity(
        addon_commands.len() + addon_panels.len() + BUILTIN_PALETTE_SPECS.len(),
    );

    // 1. Active addon-registered commands first so users immediately see installed extensions.
    for cmd in addon_commands {
        let sc = shortcuts.effective_addon_command_shortcut(&cmd.full_id, &cmd.shortcut);
        items.push(PaletteItem {
            title: cmd.title.clone(),
            category: cmd.category.clone(),
            is_addon: true,
            shortcut: sc,
            description: cmd.description.clone(),
            action: PaletteAction::AddonCommand(cmd.full_id.clone()),
        });
    }

    // 2. Active addon panels (toggle open/close).
    for panel in addon_panels {
        items.push(PaletteItem {
            title: format!("Toggle Panel: {}", panel.title),
            category: panel.addon_name.clone(),
            is_addon: true,
            shortcut: String::new(),
            description: format!("Open or close addon panel {}", panel.full_id),
            action: PaletteAction::AddonPanel(panel.full_id.clone()),
        });
    }

    // 3. Curated built-in Studio commands.
    for spec in BUILTIN_PALETTE_SPECS {
        if crate::studio_ui::is_ai_action(spec.id) && rustudio_core::rustudio_settings::hide_ai_features() {
            continue;
        }
        let sc = shortcuts.effective_shortcut(spec.id);
        items.push(PaletteItem {
            title: spec.title.to_string(),
            category: "Built-in".to_string(),
            is_addon: false,
            shortcut: sc,
            description: spec.description.to_string(),
            action: if spec.editor_action {
                PaletteAction::BuiltinEditor(spec.id)
            } else {
                PaletteAction::BuiltinUi(spec.id)
            },
        });
    }

    items
}

/// Computes a fuzzy/substring match score for `query` against `item`.
/// Higher scores rank earlier; `None` means no match.
pub fn score_item(query: &str, item: &PaletteItem) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(if item.is_addon { 10 } else { 0 });
    }

    let title_l = item.title.to_ascii_lowercase();
    let cat_l = item.category.to_ascii_lowercase();
    let desc_l = item.description.to_ascii_lowercase();

    // 1. Exact title match.
    if title_l == q {
        return Some(10_000);
    }
    // 2. Prefix match on title.
    if title_l.starts_with(&q) {
        return Some(5_000 - (title_l.len() as i32));
    }
    // 3. Contiguous substring match on title (word-boundary bonus).
    if let Some(pos) = title_l.find(&q) {
        let boundary_bonus = if pos == 0
            || !title_l.as_bytes()[pos - 1].is_ascii_alphanumeric()
        {
            600
        } else {
            0
        };
        return Some(3_000 + boundary_bonus - (pos as i32 * 8) - (title_l.len() as i32));
    }
    // 4. Multi-word token match across title + category + description.
    let combined = format!("{cat_l} {title_l} {desc_l}");
    let tokens: Vec<&str> = q.split_whitespace().collect();
    if tokens.len() > 1 && tokens.iter().all(|tok| combined.contains(tok)) {
        let title_hits = tokens.iter().filter(|tok| title_l.contains(**tok)).count() as i32;
        return Some(2_000 + title_hits * 200 - (title_l.len() as i32));
    }
    // 5. Substring match on category or description.
    if cat_l.contains(&q) {
        return Some(1_600 - (title_l.len() as i32));
    }
    if desc_l.contains(&q) {
        return Some(1_200 - (title_l.len() as i32));
    }
    // 6. Fuzzy ordered subsequence match on title, then combined.
    if let Some(sub) = fuzzy_subsequence_score(&q, &title_l) {
        return Some(800 + sub);
    }
    if let Some(sub) = fuzzy_subsequence_score(&q, &combined) {
        return Some(300 + sub);
    }
    None
}

fn fuzzy_subsequence_score(needle: &str, haystack: &str) -> Option<i32> {
    let mut score = 0i32;
    let mut h_iter = haystack.char_indices().peekable();
    let mut prev_pos: Option<usize> = None;
    let mut first_pos: Option<usize> = None;

    for nc in needle.chars().filter(|c| !c.is_whitespace()) {
        let mut found = None;
        for (idx, hc) in h_iter.by_ref() {
            if hc == nc {
                found = Some(idx);
                break;
            }
        }
        let pos = found?;
        if first_pos.is_none() {
            first_pos = Some(pos);
        }
        if let Some(prev) = prev_pos {
            if pos == prev + 1 {
                score += 24;
            } else {
                score -= ((pos - prev).min(40)) as i32;
            }
        }
        if pos == 0 || !haystack.as_bytes()[pos - 1].is_ascii_alphanumeric() {
            score += 18;
        }
        prev_pos = Some(pos);
    }

    if let (Some(first), Some(last)) = (first_pos, prev_pos) {
        let span = (last - first) as i32;
        score -= span.min(120);
    }
    Some(score)
}

/// Filters and ranks `items` by `query`, returning sorted indices into `items`.
pub fn filter_and_rank(items: &[PaletteItem], query: &str) -> Vec<usize> {
    let mut scored: Vec<(i32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| score_item(query, item).map(|s| (s, idx)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

/// Transient UI state for the Command Palette floating modal.
#[derive(Default)]
pub struct CommandPalette {
    pub open: bool,
    pub query: String,
    selected: usize,
    just_opened: bool,
}

impl CommandPalette {
    pub fn open_palette(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.just_opened = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.just_opened = false;
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open_palette();
        }
    }

    /// Renders the floating Command Palette modal when open and returns the
    /// selected [`PaletteAction`] if the user invoked one.
    pub fn show(&mut self, ctx: &egui::Context, items: &[PaletteItem]) -> Option<PaletteAction> {
        if !self.open {
            return None;
        }

        let ranked = filter_and_rank(items, &self.query);
        if ranked.is_empty() {
            self.selected = 0;
        } else if self.selected >= ranked.len() {
            self.selected = ranked.len() - 1;
        }

        // Handle modal navigation keys before the TextEdit consumes them.
        let mut invoke_selected = false;
        let mut close_requested = false;
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
                close_requested = true;
            }
            if !ranked.is_empty() {
                if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                    self.selected = (self.selected + 1) % ranked.len();
                }
                if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                    self.selected = if self.selected == 0 {
                        ranked.len() - 1
                    } else {
                        self.selected - 1
                    };
                }
                if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
                    invoke_selected = true;
                }
            }
        });

        if close_requested {
            self.close();
            return None;
        }
        if invoke_selected {
            let chosen = ranked.get(self.selected).map(|&idx| items[idx].action.clone());
            self.close();
            return chosen;
        }

        let screen = ctx.content_rect();
        let palette_w = (screen.width() - 32.0).clamp(320.0, 560.0);
        let top_y = (screen.min.y + 56.0).min(screen.center().y - 120.0).max(screen.min.y + 16.0);
        let anchor_pos = Pos2::new(screen.center().x - palette_w * 0.5, top_y);

        // Subtle backdrop click-to-dismiss layer behind the palette.
        egui::Area::new(egui::Id::new("command_palette_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(screen, 0.0, Color32::from_black_alpha(72));
                if resp.clicked() {
                    close_requested = true;
                }
            });

        let mut chosen_action: Option<PaletteAction> = None;
        let search_id = egui::Id::new("command_palette_search_input");

        egui::Area::new(egui::Id::new("command_palette_modal"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor_pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(6))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 20,
                        spread: 0,
                        color: Color32::from_black_alpha(110),
                    })
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(palette_w - 16.0);

                        // Search bar row.
                        ui.horizontal(|ui| {
                            let (icon_r, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            ti::paint(ui.painter(), icon_r, "search", theme::text_dim());

                            let prev_q = self.query.clone();
                            let edit_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.query)
                                    .id(search_id)
                                    .hint_text("Type a command or search addons…")
                                    .frame(egui::Frame::NONE)
                                    .desired_width(ui.available_width() - 56.0),
                            );
                            if self.just_opened {
                                edit_resp.request_focus();
                                self.just_opened = false;
                            }
                            if self.query != prev_q {
                                self.selected = 0;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{}", ranked.len()))
                                        .small()
                                        .color(theme::text_dim()),
                                );
                            });
                        });

                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);

                        if ranked.is_empty() {
                            ui.add_space(12.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No matching commands")
                                        .italics()
                                        .color(theme::text_dim()),
                                );
                            });
                            ui.add_space(12.0);
                        } else {
                            let max_h = (screen.height() - 180.0).clamp(160.0, 340.0);
                            egui::ScrollArea::vertical()
                                .id_salt("command_palette_results")
                                .max_height(max_h)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    for (row_idx, &item_idx) in ranked.iter().enumerate() {
                                        let item = &items[item_idx];
                                        let is_sel = row_idx == self.selected;
                                        let row_h = if item.description.is_empty() {
                                            30.0
                                        } else {
                                            42.0
                                        };
                                        let (rect, resp) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), row_h),
                                            Sense::click(),
                                        );

                                        if resp.hovered() {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        let bg = if is_sel {
                                            theme::select_bg()
                                        } else if resp.hovered() {
                                            theme::hover_bg()
                                        } else {
                                            Color32::TRANSPARENT
                                        };
                                        ui.painter().rect_filled(rect, 4.0, bg);
                                        if is_sel {
                                            let bar = Rect::from_min_size(
                                                Pos2::new(rect.min.x, rect.min.y + 4.0),
                                                Vec2::new(2.5, rect.height() - 8.0),
                                            );
                                            ui.painter().rect_filled(bar, 1.5, theme::select());
                                        }

                                        // Right-aligned shortcut badge (if bound).
                                        let mut right_x = rect.max.x - 8.0;
                                        if !item.shortcut.is_empty() {
                                            let sc_text = shortcut_label(&item.shortcut).into_owned();
                                            let sc_font = FontId::monospace(10.5);
                                            let tw = ui.fonts_mut(|f| {
                                                f.layout_no_wrap(
                                                    sc_text.clone(),
                                                    sc_font.clone(),
                                                    theme::text_dim(),
                                                )
                                                .size()
                                                .x
                                            });
                                            let badge_w = tw + 10.0;
                                            let badge_r = Rect::from_min_size(
                                                Pos2::new(
                                                    right_x - badge_w,
                                                    rect.min.y + 6.0,
                                                ),
                                                Vec2::new(badge_w, 18.0),
                                            );
                                            ui.painter().rect_filled(
                                                badge_r,
                                                3.0,
                                                theme::panel_dark(),
                                            );
                                            ui.painter().rect_stroke(
                                                badge_r,
                                                3.0,
                                                Stroke::new(0.75, theme::divider()),
                                                StrokeKind::Inside,
                                            );
                                            ui.painter().text(
                                                badge_r.center(),
                                                Align2::CENTER_CENTER,
                                                sc_text,
                                                sc_font,
                                                theme::text_dim(),
                                            );
                                            right_x = badge_r.min.x - 8.0;
                                        }

                                        // Category pill (`Built-in` vs Addon name).
                                        let pill_col = if item.is_addon {
                                            theme::accent()
                                        } else {
                                            theme::text_dim()
                                        };
                                        let pill_font = FontId::proportional(10.0);
                                        let pill_tw = ui.fonts_mut(|f| {
                                            f.layout_no_wrap(
                                                item.category.clone(),
                                                pill_font.clone(),
                                                pill_col,
                                            )
                                            .size()
                                            .x
                                        });
                                        let pill_w = (pill_tw + 10.0).min(120.0);
                                        let pill_r = Rect::from_min_size(
                                            Pos2::new(rect.min.x + 8.0, rect.min.y + 6.0),
                                            Vec2::new(pill_w, 17.0),
                                        );
                                        ui.painter().rect_filled(
                                            pill_r,
                                            3.0,
                                            pill_col.gamma_multiply(0.16),
                                        );
                                        ui.painter().rect_stroke(
                                            pill_r,
                                            3.0,
                                            Stroke::new(0.75, pill_col.gamma_multiply(0.45)),
                                            StrokeKind::Inside,
                                        );
                                        ui.painter_at(pill_r).text(
                                            pill_r.center(),
                                            Align2::CENTER_CENTER,
                                            &item.category,
                                            pill_font,
                                            pill_col,
                                        );

                                        // Title & optional description.
                                        let text_left = pill_r.max.x + 8.0;
                                        let text_clip = Rect::from_min_max(
                                            Pos2::new(text_left, rect.min.y),
                                            Pos2::new(right_x.max(text_left + 16.0), rect.max.y),
                                        );
                                        let title_col = if is_sel
                                            && theme::appearance()
                                                == rustudio_engine::theme::Appearance::Dark
                                        {
                                            theme::selection_text()
                                        } else {
                                            theme::text()
                                        };
                                        ui.painter_at(text_clip).text(
                                            Pos2::new(text_left, rect.min.y + 14.5),
                                            Align2::LEFT_CENTER,
                                            &item.title,
                                            FontId::proportional(12.5),
                                            title_col,
                                        );
                                        if !item.description.is_empty() {
                                            ui.painter_at(text_clip).text(
                                                Pos2::new(text_left, rect.min.y + 31.0),
                                                Align2::LEFT_CENTER,
                                                &item.description,
                                                FontId::proportional(10.5),
                                                theme::text_dim(),
                                            );
                                        }

                                        if is_sel {
                                            resp.scroll_to_me(None);
                                        }
                                        if resp.clicked() {
                                            chosen_action = Some(item.action.clone());
                                        }
                                    }
                                });
                        }

                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Up/Down navigate · Enter run · Esc close")
                                    .small()
                                    .color(theme::text_dim()),
                            );
                        });
                    });
            });

        if close_requested {
            self.close();
            return None;
        }
        if chosen_action.is_some() {
            self.close();
        }
        chosen_action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_items() -> Vec<PaletteItem> {
        vec![
            PaletteItem {
                title: "Manage Addons…".into(),
                category: "Built-in".into(),
                is_addon: false,
                shortcut: String::new(),
                description: "Browse and install addons".into(),
                action: PaletteAction::BuiltinUi("manage_addons"),
            },
            PaletteItem {
                title: "Generate Terrain Noise".into(),
                category: "Terrain Kit".into(),
                is_addon: true,
                shortcut: "Alt+Shift+T".into(),
                description: "Procedural heightmap tool".into(),
                action: PaletteAction::AddonCommand("acme.terrain:noise".into()),
            },
            PaletteItem {
                title: "Panel: Explorer".into(),
                category: "Built-in".into(),
                is_addon: false,
                shortcut: "Alt+X".into(),
                description: "Toggle the Explorer hierarchy panel".into(),
                action: PaletteAction::BuiltinUi("panel_explorer"),
            },
            PaletteItem {
                title: "Format Document".into(),
                category: "StyLua".into(),
                is_addon: true,
                shortcut: String::new(),
                description: "Format active Luau buffer".into(),
                action: PaletteAction::AddonCommand("acme.stylua:format".into()),
            },
        ]
    }

    #[test]
    fn fuzzy_and_substring_ranking_matches_titles_categories_and_subsequences() {
        let items = sample_items();

        // Empty query keeps all items with addon entries prioritized.
        let all = filter_and_rank(&items, "");
        assert_eq!(all.len(), 4);
        assert!(items[all[0]].is_addon);

        // Prefix match beats everything.
        let m = filter_and_rank(&items, "manage");
        assert_eq!(m, vec![0]);

        // Fuzzy subsequence ("gtn" -> Generate Terrain Noise).
        let fuzzy = filter_and_rank(&items, "gtn");
        assert_eq!(fuzzy.first().copied(), Some(1));

        // Category match ("stylua" -> Format Document).
        let by_cat = filter_and_rank(&items, "stylua");
        assert_eq!(by_cat, vec![3]);

        // Unmatched query returns empty.
        assert!(filter_and_rank(&items, "zzzznotacommand").is_empty());
    }
}
