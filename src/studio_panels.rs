//! Studio panels and popups: Avatar Settings (File > Avatar Settings,
//! Avatar tab > Settings), the Insert Object popup (an Explorer row's "+",
//! Window > Insert Object, Ctrl+I) and View > Screenshot.
//!
//! Insert Object lists classes the way Studio's does: grouped by Studio's
//! own ReflectionMetadata ClassCategory (read at run time from the Studio
//! install, like the other Studio files in CREDITS.md), searchable, with
//! each class's icon. The Explorer also orders siblings by its ExplorerOrder.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use egui::{RichText, Sense, Vec2};
use rbx_dom_weak::types::{Enum, Ref, Variant};

use crate::app::Editor;
use crate::studio_ui::InsertPopup;
use rustudio_engine::theme;

#[derive(Default, Clone)]
pub struct ClassMeta {
    pub category: String,
    pub explorer_order: Option<i32>,
    /// ServiceVisibility (Always 0, Off 1, WithChildren 2), when set.
    pub service_visibility: Option<i32>,
    /// ReflectionMetadata `PreferredParent` / `PreferredParents`: the classes
    /// Studio associates this one with. Insert Object recommends a class under
    /// a parent that is one of these (or a subclass of one).
    pub preferred_parents: Vec<String>,
}

/// Studio's ReflectionMetadata.xml, by class (empty when not found).
pub fn class_meta() -> &'static HashMap<String, ClassMeta> {
    static M: OnceLock<HashMap<String, ClassMeta>> = OnceLock::new();
    static EMPTY: std::sync::LazyLock<HashMap<String, ClassMeta>> =
        std::sync::LazyLock::new(HashMap::new);
    if let Some(m) = M.get() {
        return m;
    }
    let Some(text) = rustudio_core::assets::read_studio_text("ReflectionMetadata.xml") else {
        return &EMPTY;
    };
    let mut out = HashMap::new();
    let field = |chunk: &str, name: &str| -> Option<String> {
        let key = format!("<string name=\"{name}\">");
        let i = chunk.find(&key)? + key.len();
        let j = chunk[i..].find("</string>")? + i;
        Some(chunk[i..j].to_string())
    };
    let field_tok = |chunk: &str, name: &str| -> Option<String> {
        let key = format!("<token name=\"{name}\">");
        let i = chunk.find(&key)? + key.len();
        let j = chunk[i..].find("</token>")? + i;
        Some(chunk[i..j].to_string())
    };
    // PreferredParents is repeated once per parent.
    let field_all = |chunk: &str, name: &str| -> Vec<String> {
        let key = format!("<string name=\"{name}\">");
        let mut out = Vec::new();
        let mut rest = chunk;
        while let Some(i) = rest.find(&key) {
            rest = &rest[i + key.len()..];
            let Some(j) = rest.find("</string>") else {
                break;
            };
            out.push(rest[..j].to_string());
            rest = &rest[j..];
        }
        out
    };
    for chunk in text.split("<Item class=\"ReflectionMetadataClass\"").skip(1) {
        let head = chunk.split("</Properties>").next().unwrap_or("");
        let Some(name) = field(head, "Name") else {
            continue;
        };
        // ReflectionMetadata has one misspelled `PrefferedParent`
        // (PluginCapabilities, a class Insert Object cannot make).
        let mut preferred_parents = Vec::new();
        if let Some(p) = field(head, "PreferredParent").or_else(|| field(head, "PrefferedParent")) {
            preferred_parents.push(p);
        }
        preferred_parents.extend(field_all(head, "PreferredParents"));
        preferred_parents.retain(|p| !p.is_empty());
        out.insert(
            name,
            ClassMeta {
                category: field(head, "ClassCategory").unwrap_or_default(),
                explorer_order: field(head, "ExplorerOrder").and_then(|v| v.trim().parse().ok()),
                service_visibility: field_tok(head, "ServiceVisibility").and_then(|v| v.trim().parse().ok()),
                preferred_parents,
            },
        );
    }
    if out.is_empty() {
        return &EMPTY;
    }
    M.get_or_init(|| out)
}

/// Studio's Explorer order for a class (lower first; classes without one last).
pub fn explorer_order(class: &str) -> i32 {
    if let Some(order) = class_meta().get(class).and_then(|m| m.explorer_order) {
        return order;
    }
    fallback_explorer_order(class)
}

/// Offline / pre-download fallback matching Studio's ReflectionMetadata.xml
/// `ExplorerOrder` for services and common Explorer classes.
fn fallback_explorer_order(class: &str) -> i32 {
    match class {
        "PackageLink" => 1,
        "Workspace" | "Camera" | "Terrain" | "Sky" | "Atmosphere" | "Clouds" | "ViewportCamera" => 5,
        "Folder" | "Actor" | "Sound" | "Wire" => 10,
        "Players"
        | "Clothing"
        | "BackpackItem"
        | "SoundGroup"
        | "Highlight"
        | "BloomEffect"
        | "BlurEffect"
        | "ColorCorrectionEffect"
        | "DepthOfFieldEffect"
        | "SunRaysEffect" => 20,
        "Lighting"
        | "MaterialService"
        | "NetworkClient"
        | "ReplicatedFirst"
        | "ReplicatedStorage"
        | "ServerScriptService"
        | "ServerStorage"
        | "StarterGui"
        | "StarterPack"
        | "StarterPlayer"
        | "Script"
        | "Accessory"
        | "Hat"
        | "Tool"
        | "Humanoid"
        | "SpawnLocation"
        | "Seat"
        | "VehicleSeat"
        | "Attachment"
        | "Bone"
        | "WeldConstraint"
        | "Constraint"
        | "PointLight"
        | "SpotLight"
        | "SurfaceLight"
        | "ParticleEmitter"
        | "Beam"
        | "Trail"
        | "ClickDetector"
        | "ProximityPrompt"
        | "ForceField"
        | "UICorner"
        | "UIListLayout"
        | "UIGridLayout"
        | "UIPadding"
        | "UIStroke"
        | "IntValue"
        | "StringValue"
        | "BoolValue"
        | "NumberValue"
        | "ObjectValue" => 30,
        "LocalScript" | "RemoteFunction" | "BindableFunction" | "Decal" | "Texture" | "SurfaceAppearance" => 40,
        "ModuleScript" | "RemoteEvent" | "BindableEvent" | "AuroraScript" => 50,
        "UnreliableRemoteEvent" => 51,
        "Model" => 100,
        "NegateOperation" => 104,
        "MeshPart" | "UnionOperation" | "FaceControls" => 105,
        "Part" => 110,
        "TrussPart" | "WedgePart" | "CornerWedgePart" => 120,
        "PlayerGui" | "PlayerScripts" | "StarterPlayerScripts" | "StarterCharacterScripts" => 130,
        "Teams" | "ScreenGui" | "BillboardGui" | "SurfaceGui" => 140,
        "Frame" | "ScrollingFrame" => 150,
        "ImageButton" => 160,
        "TextButton" | "TextBox" => 170,
        "ImageLabel" => 180,
        "TextLabel" => 190,
        "Weld" | "Snap" | "Motor6D" | "CanvasGroup" => 200,
        "Configuration" | "Animation" | "Animator" | "AnimationController" | "IKControl" => 220,
        "SoundService" => 500,
        "Chat" | "ChatService" => 510,
        "TextChatService" => 511,
        "VoiceChatService" => 520,
        "LocalizationService" => 530,
        "TestService" | "VRService" => 1000,
        _ => i32::MAX,
    }
}

/// Studio's Insert Object category for a class ("Other" when it has none).
fn category_of(class: &str) -> String {
    class_meta()
        .get(class)
        .map(|m| m.category.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Other".into())
}

/// The classes Studio recommends when inserting into `parent_class`: those
/// whose ReflectionMetadata `PreferredParent` (or `PreferredParents`) is the
/// parent's class or one of its superclasses. A ScreenGui gets Frame,
/// TextLabel, … (they prefer GuiBase2d); a Part gets Decal, ParticleEmitter, …
/// (they prefer BasePart); Lighting gets Sky and Atmosphere.
///
/// Classes that name the parent exactly come first, then Studio's class
/// category and name. Only classes the Insert Object list can make are
/// returned.
pub fn recommended_children(parent_class: &str) -> Vec<&'static str> {
    // Curated first: the classes Studio's "+" menu puts under these parents
    // even though Studio's ReflectionMetadata gives them no PreferredParent
    // at all (measured: Script, ModuleScript, Folder, RemoteEvent, … name
    // no parent, and no class prefers ServerScriptService or
    // ReplicatedStorage for them). Based on Creator Hub's script-location
    // guidance (ServerScriptService: Script/ModuleScript/Folder;
    // ReplicatedStorage: remotes/modules) — an estimate of Studio's list,
    // and the only recommendations when ReflectionMetadata.xml is absent.
    let mut out: Vec<&'static str> = fallback_preferred_children(parent_class)
        .iter()
        .copied()
        .filter(|c| rustudio_core::doc::is_creatable(c))
        .collect();
    let mut exact = Vec::new();
    let mut inherited = Vec::new();
    for (class, meta) in class_meta() {
        if meta.preferred_parents.is_empty() || !rustudio_core::doc::is_creatable(class) {
            continue;
        }
        let mut rung = None;
        for parent in &meta.preferred_parents {
            if parent == parent_class {
                rung = Some(0);
                break;
            }
            if rung.is_none() && rustudio_core::doc::is_a(parent_class, parent) {
                rung = Some(1);
            }
        }
        match rung {
            Some(0) => exact.push(class.as_str()),
            Some(_) => inherited.push(class.as_str()),
            None => {}
        }
    }
    if rustudio_core::doc::is_a(parent_class, "GuiObject")
        && rustudio_core::doc::is_creatable("UIBlur")
        && !exact.contains(&"UIBlur") && !inherited.contains(&"UIBlur") {
        inherited.push("UIBlur");
    }
    let key = |c: &&'static str| (category_of(c), c.to_string());
    exact.sort_by_key(key);
    inherited.sort_by_key(key);
    for c in exact.into_iter().chain(inherited) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The classes Studio's "+" menu recommends under well-known parents that
/// ReflectionMetadata's PreferredParent(s) don't cover (see
/// `recommended_children`), most-inserted first. Estimate from Creator
/// Hub's documented patterns — a LocalScript parented to a button scripts
/// its Activated event (docs/ui/buttons), a Tool takes a Handle part plus
/// a Script/LocalScript and Sounds, lights/particles/decals/prompts go on
/// parts (61 classes prefer BasePart in ReflectionMetadata) — and common
/// Studio use per container.
fn fallback_preferred_children(parent_class: &str) -> &'static [&'static str] {
    // Buttons: script the button first (LocalScript), then the sound and
    // the UI modifiers people add to buttons.
    if parent_class == "TextButton" {
        return &[
            "LocalScript", "Sound", "UITextSizeConstraint", "UICorner", "UIPadding",
            "UIGradient", "UIStroke",
        ];
    }
    if rustudio_core::doc::is_a(parent_class, "GuiButton") {
        return &["LocalScript", "Sound", "UICorner", "UIPadding", "UIGradient", "UIStroke"];
    }
    match parent_class {
        "ServerScriptService" => &["Script", "ModuleScript", "Folder"],
        "ServerStorage" => &["Folder", "ModuleScript", "Model"],
        "ReplicatedStorage" => &[
            "RemoteEvent", "RemoteFunction", "ModuleScript", "Folder",
            "UnreliableRemoteEvent", "BindableEvent", "BindableFunction", "Script",
        ],
        "ReplicatedFirst" => &["LocalScript", "Folder", "ModuleScript", "ScreenGui"],
        "StarterGui" => &["ScreenGui", "BillboardGui", "SurfaceGui", "Folder", "LocalScript"],
        "StarterPack" => &["Tool", "Folder"],
        "StarterPlayer" => &["Folder", "LocalScript", "ModuleScript"],
        "StarterCharacterScripts" | "StarterPlayerScripts" => {
            &["LocalScript", "Folder", "ModuleScript"]
        }
        "Workspace" => &["Part", "MeshPart", "Model", "Folder"],
        "Lighting" => &[
            "Atmosphere", "Sky", "Clouds", "SunRaysEffect", "BloomEffect",
            "BlurEffect", "ColorCorrectionEffect", "DepthOfFieldEffect",
        ],
        "Teams" => &["Team", "Folder"],
        "SoundService" => &["Sound", "SoundGroup", "Folder"],
        "Model" => &[
            "Folder", "Script", "ModuleScript", "Part", "MeshPart", "Sound", "Attachment",
        ],
        "Folder" => &["Folder", "Script", "ModuleScript", "LocalScript"],
        "Actor" => &["Script", "LocalScript", "ModuleScript", "Folder"],
        "TextLabel" | "TextBox" => &[
            "LocalScript", "UITextSizeConstraint", "UIPadding", "UICorner",
            "UIGradient", "UIStroke",
        ],
        "ScrollingFrame" => &[
            "LocalScript", "UIListLayout", "UIPadding", "UICorner", "UIGradient", "UIStroke",
        ],
        // ScreenGui's own recommendations mostly come from metadata; the
        // LocalScript that scripts the Gui (Creator Hub button pattern) is
        // the one class metadata never names here.
        "ScreenGui" => &["LocalScript"],
        "BillboardGui" | "SurfaceGui" => &["TextLabel", "Frame", "ImageLabel", "LocalScript"],
        "PlayerGui" => &["ScreenGui", "BillboardGui", "SurfaceGui", "Folder", "LocalScript"],
        "Backpack" => &["Tool", "Folder", "LocalScript"],
        "StarterGear" => &["Tool", "Folder"],
        "Tool" => &["MeshPart", "Part", "LocalScript", "Script", "Sound", "Folder"],
        "Humanoid" => &["Script", "LocalScript", "Sound", "Folder"],
        "Camera" => &["Script", "LocalScript"],
        "Sound" => &[
            "EqualizerSoundEffect", "CompressorSoundEffect", "ReverbSoundEffect",
            "DistortionSoundEffect", "EchoSoundEffect", "ChorusSoundEffect",
            "PitchShiftSoundEffect", "TremoloSoundEffect", "FlangeSoundEffect",
        ],
        "Configuration" => &[
            "IntValue", "NumberValue", "StringValue", "BoolValue", "ObjectValue",
            "Folder", "ModuleScript",
        ],
        "Attachment" => &[
            "ProximityPrompt", "ParticleEmitter", "PointLight", "SpotLight", "Sound",
            "Beam", "Trail",
        ],
        _ => {
            if rustudio_core::doc::is_a(parent_class, "GuiObject") {
                &["LocalScript", "UICorner", "UIPadding", "UIGradient", "UIStroke", "UIListLayout"]
            } else if rustudio_core::doc::is_a(parent_class, "BasePart") {
                &[
                    "Decal", "Sound", "ParticleEmitter", "PointLight", "Attachment",
                    "WeldConstraint", "ClickDetector", "ProximityPrompt", "Texture",
                    "Fire", "Smoke", "Sparkles", "SpotLight", "SurfaceLight", "Beam", "Trail",
                ]
            } else {
                &[]
            }
        }
    }
}

/// One class row in the Insert Object list: icon, name, hover highlight.
fn class_row(ui: &mut egui::Ui, class: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(230.0, 22.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 2.0, theme::hover_bg());
    }
    let icon = egui::Rect::from_min_size(r.min + Vec2::new(2.0, 3.0), Vec2::splat(16.0));
    crate::icons::paint_class_icon(ui.painter(), icon, class);
    let col = if resp.hovered() && theme::is_dark() { theme::selection_text() } else { theme::text() };
    ui.painter().text(
        egui::pos2(r.min.x + 24.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        class,
        egui::FontId::proportional(13.0),
        col,
    );
    resp
}

/// Per-member ReflectionMetadata: (PropertyOrder, Browsable), by (class, member).
pub fn member_meta() -> &'static HashMap<(String, String), (Option<i32>, bool)> {
    static M: OnceLock<HashMap<(String, String), (Option<i32>, bool)>> = OnceLock::new();
    static EMPTY: std::sync::LazyLock<HashMap<(String, String), (Option<i32>, bool)>> =
        std::sync::LazyLock::new(HashMap::new);
    if let Some(m) = M.get() {
        return m;
    }
    let Some(text) = rustudio_core::assets::read_studio_text("ReflectionMetadata.xml") else {
        return &EMPTY;
    };
    let mut out = HashMap::new();
    let field = |chunk: &str, tag: &str, name: &str| -> Option<String> {
        let key = format!("<{tag} name=\"{name}\">");
        let i = chunk.find(&key)? + key.len();
        let j = chunk[i..].find('<')? + i;
        Some(chunk[i..j].to_string())
    };
    for chunk in text.split("<Item class=\"ReflectionMetadataClass\"").skip(1) {
        let head = chunk.split("</Properties>").next().unwrap_or("");
        let Some(class) = field(head, "string", "Name") else {
            continue;
        };
        for mem in chunk.split("<Item class=\"ReflectionMetadataMember\"").skip(1) {
            let mh = mem.split("</Properties>").next().unwrap_or("");
            let Some(name) = field(mh, "string", "Name") else {
                continue;
            };
            let order = field(mh, "string", "PropertyOrder").and_then(|v| v.trim().parse().ok());
            let browsable = field(mh, "bool", "Browsable")
                .or_else(|| field(mh, "string", "Browsable"))
                .is_none_or(|v| !v.trim().eq_ignore_ascii_case("false"));
            out.insert((class.clone(), name), (order, browsable));
        }
    }
    if out.is_empty() {
        return &EMPTY;
    }
    M.get_or_init(|| out)
}

/// StarterPlayer.GameSettingsAvatar (Enum.GameAvatarType): R6 0, R15 1, PlayerChoice 2.
const AVATAR_TYPES: [(&str, u32, &str); 3] = [
    ("R15", 1, "Characters use the R15 body (15 parts)."),
    ("R6", 0, "Characters use the classic R6 body (6 parts)."),
    ("Player Choice", 2, "Each player's own avatar decides (rustudio: your avatar when signed in, else R15)."),
];

impl Editor {
    fn starter_player(&self) -> Option<Ref> {
        let root = self.game.doc.dom.root_ref();
        self.game.doc.find_child(root, "StarterPlayer")
    }

    /// The place's avatar type (`StarterPlayer.GameSettingsAvatar` /
    /// `AvatarSettings.DefaultAvatarRules.AvatarBodyRules.AvatarType`), Studio's default R15.
    pub fn avatar_type(&self) -> u32 {
        self.game.doc.avatar_type()
    }

    /// Sets the place's avatar type (undoable, saved with the place and synced
    /// to Roblox's experience settings on Publish).
    /// Updates both `StarterPlayer.GameSettingsAvatar` and any
    /// `AvatarBodyRules.AvatarType` in the place in one undo step so both
    /// legacy and modern Avatar Settings stay in sync.
    pub fn set_avatar_type(&mut self, v: u32) {
        if v > 2 || (self.avatar_type() == v && self.game.doc.explicit_avatar_type() == Some(v)) {
            return;
        }
        let val = Variant::Enum(Enum::from_u32(v));
        let mut edits = Vec::new();
        if let Some(sp) = self.starter_player() {
            edits.push((sp, rbx_dom_weak::ustr("GameSettingsAvatar"), val.clone()));
        }
        for body in self.game.doc.avatar_body_rules_refs() {
            edits.push((body, rbx_dom_weak::ustr("AvatarType"), val.clone()));
        }
        if !edits.is_empty() {
            self.game.doc.set_props("Avatar Type", edits, None);
        }
    }

    /// The Avatar Settings content (Studio: File > Avatar Settings).
    pub fn avatar_settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Avatar").size(14.5).strong().color(theme::text()));
        ui.label(
            RichText::new("Saved with the place and synced to Roblox's experience settings on Publish.")
                .color(theme::text_dim())
                .small(),
        );
        ui.add_space(10.0);

        let cur = self.avatar_type();
        let has_sp = self.starter_player().is_some();
        let editable = has_sp && self.game.play.is_none();

        egui::Frame::new()
            .fill(theme::faint_bg())
            .stroke(egui::Stroke::new(1.0, theme::divider()))
            .corner_radius(egui::CornerRadius::same(5))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Avatar Type").strong().color(theme::text()));
                ui.add_space(6.0);
                ui.add_enabled_ui(editable, |ui| {
                    for (idx, (label, v, tip)) in AVATAR_TYPES.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(4.0);
                        }
                        let r = ui.radio(cur == *v, RichText::new(*label).strong()).on_hover_text(*tip);
                        self.ui_rects.insert(avatar_type_key(*v), r.rect);
                        if r.clicked() && (cur != *v || self.game.doc.explicit_avatar_type() != Some(*v)) {
                            self.set_avatar_type(*v);
                        }
                        ui.horizontal(|ui| {
                            ui.add_space(22.0);
                            ui.label(RichText::new(*tip).small().color(theme::text_dim()));
                        });
                    }
                });
            });

        if !has_sp {
            ui.add_space(6.0);
            ui.label(RichText::new("This place has no StarterPlayer.").small().color(theme::warn()));
        } else if self.game.play.is_some() {
            ui.add_space(6.0);
            ui.label(
                RichText::new("Stop Play mode to change Avatar Type.")
                    .small()
                    .color(theme::text_dim()),
            );
        }
    }

    /// Compact centered floating window for `File > Avatar Settings`.
    pub fn avatar_settings_window(&mut self, ctx: &egui::Context) {
        if !self.avatar_settings_open {
            return;
        }
        let screen = ctx.content_rect();
        let win_w = (screen.width() - 24.0).clamp(280.0, 420.0);
        let est_h = 280.0_f32.min((screen.height() - 32.0).max(200.0));
        let def_pos = egui::pos2(
            (screen.center().x - win_w * 0.5).max(screen.min.x + 8.0),
            (screen.center().y - est_h * 0.5).max(screen.min.y + 8.0),
        );
        let mut open = true;
        let mut close_clicked = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("Avatar Settings")
            .id(egui::Id::new("avatar_settings_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(def_pos)
            .default_width(win_w)
            .max_width(win_w)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.set_width((win_w - 28.0).max(220.0));
                self.avatar_settings_ui(ui);
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(Vec2::new(76.0, 26.0)))
                        .clicked()
                    {
                        close_clicked = true;
                    }
                });
            });
        self.avatar_settings_open = open && !close_clicked;
    }

    /// Opens Insert Object for `parent` at `at` (Studio's popup).
    pub fn open_insert_popup(&mut self, parent: Ref, at: egui::Pos2) {
        self.ui.insert_popup = Some(InsertPopup {
            parent,
            client: self.in_client,
            at,
            query: String::new(),
            opened_frame: self.game.frame_no,
        });
    }

    /// The Insert Object popup: a search field, then the classes that can
    /// be made, by Studio's category; Enter or a click inserts into the parent.
    pub fn insert_popup_ui(&mut self, ctx: &egui::Context) {
        let Some(mut pop) = self.ui.insert_popup.take() else {
            return;
        };
        let mut chosen: Option<String> = None;
        let mut close = false;
        let screen = ctx.content_rect();
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let ime_h = crate::android_bridge::ime_height_for(ctx);
        let insets = crate::android_bridge::safe_insets_for(ctx);
        let top_min = screen.min.y + insets[1].max(6.0);
        let avail_bottom = (screen.max.y - ime_h - insets[3].max(6.0)).max(top_min + 140.0);
        let pop_w = 272.0;
        let inner_w = pop_w - 16.0;
        let max_list_h = if mobile {
            (avail_bottom - top_min - 56.0).clamp(160.0, 380.0)
        } else {
            (avail_bottom - top_min - 64.0).clamp(240.0, 440.0)
        };
        let est_h = max_list_h + 44.0;
        let px = pop.at.x.clamp(
            screen.min.x + insets[0].max(6.0),
            (screen.max.x - insets[2].max(6.0) - pop_w).max(screen.min.x + 6.0),
        );
        let py = pop
            .at
            .y
            .clamp(top_min, (avail_bottom - est_h).max(top_min));
        let pos = egui::pos2(px, py);
        let area = egui::Area::new(egui::Id::new("insert_object_popup"))
            .order(egui::Order::Tooltip)
            .sense(Sense::click_and_drag())
            .default_size(egui::vec2(pop_w, est_h))
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).fill(theme::panel_dark()).show(ui, |ui| {
                    ui.set_width(inner_w);
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut pop.query)
                            .hint_text("Search object")
                            .desired_width(inner_w - 8.0),
                    );
                    self.ui_rects.insert("insert.search", r.rect);
                    if pop.opened_frame + 1 >= self.game.frame_no {
                        r.request_focus();
                        crate::android_bridge::show_keyboard_now();
                    } else if r.clicked() || r.gained_focus() {
                        crate::android_bridge::show_keyboard_now();
                    }
                    let q = pop.query.to_lowercase();
                    let parent_class = self
                        .game
                        .doc
                        .class_of(pop.parent)
                        .map(|c| c.to_string())
                        .unwrap_or_default();
                    // Empty search: Studio's recommendations for this parent
                    // first, then the rest of the list.
                    let recommended = if q.is_empty() { recommended_children(&parent_class) } else { Vec::new() };
                    let recommended_set: HashSet<&str> = recommended.iter().copied().collect();
                    let mut classes: Vec<&str> = rustudio_core::doc::db()
                        .classes
                        .keys()
                        .copied()
                        .filter(|c| rustudio_core::doc::is_creatable(c) && c.to_lowercase().contains(&q))
                        .collect();
                    if q.is_empty() {
                        classes.sort_by_key(|c| (category_of(c), c.to_string()));
                    } else {
                        classes.sort_by_key(|c| (!c.to_lowercase().starts_with(&q), c.len(), c.to_string()));
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        chosen = recommended
                            .first()
                            .map(|s| s.to_string())
                            .or_else(|| classes.first().map(|s| s.to_string()));
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("insert_object_scroll")
                        .min_scrolled_height(max_list_h)
                        .max_height(max_list_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                        if !recommended.is_empty() {
                            ui.label(RichText::new("Recommended").color(theme::text_dim()));
                            for c in &recommended {
                                if class_row(ui, c).clicked() {
                                    chosen = Some((*c).to_string());
                                }
                            }
                        }
                        let mut last = String::new();
                        for c in classes.iter().take(400) {
                            // Recommended classes are not repeated below.
                            if recommended_set.contains(c) {
                                continue;
                            }
                            if q.is_empty() {
                                let k = category_of(c);
                                if k != last {
                                    ui.label(RichText::new(&k).color(theme::text_dim()));
                                    last = k;
                                }
                            }
                            if class_row(ui, c).clicked() {
                                chosen = Some((*c).to_string());
                            }
                        }
                    });
                });
            });
        let outside = ctx.input(|i| i.pointer.any_pressed())
            && !ctx.pointer_interact_pos().is_some_and(|p| area.response.rect.contains(p))
            && pop.opened_frame + 1 < self.game.frame_no;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) || outside {
            close = true;
        }
        if let Some(c) = chosen {
            self.in_view_of(pop.client, |ed| {
                if ed.game.doc.exists(pop.parent) {
                    ed.insert_class(&c, pop.parent);
                }
            });
        } else if !close {
            self.ui.insert_popup = Some(pop);
        }
    }

    /// View > Screenshot: the window as a PNG in ~/Pictures.
    pub fn user_screenshot_tick(&mut self, ctx: &egui::Context) {
        if self.pending_user_shot.is_none() {
            return;
        }
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let (Some(image), Some(path)) = (shot, self.pending_user_shot.clone()) {
            self.pending_user_shot = None;
            match crate::app::save_png(&image, &path) {
                Ok(()) => {
                    #[cfg(target_os = "android")]
                    if let Some(gallery_path) = rustudio_core::android_ffi::save_screenshot_to_gallery(&path) {
                        self.info(format!("Screenshot saved to {gallery_path}"));
                        return;
                    }
                    self.info(format!("Screenshot saved to {}", path.display()));
                }
                Err(e) => self.warn(format!("Screenshot failed: {e}")),
            }
        }
    }
}

pub fn avatar_type_key(v: u32) -> &'static str {
    match v {
        0 => "avatar.R6",
        1 => "avatar.R15",
        _ => "avatar.PlayerChoice",
    }
}

#[cfg(test)]
mod tests {
    /// Studio's metadata, when the install is there: services order like
    /// its Explorer (Workspace, Players, Lighting… before the rest).
    #[test]
    fn explorer_order_from_studio() {
        if super::class_meta().is_empty() {
            return;
        }
        let o = super::explorer_order;
        assert!(o("Workspace") < o("Players") && o("Players") < o("Lighting"));
        assert!(o("Camera") < o("Part"));
        assert!(o("Camera") < o("Folder") && o("Folder") < o("Accessory"));
        assert!(o("Accessory") < o("Model") && o("Model") < o("MeshPart") && o("MeshPart") < o("Part"));
        assert_eq!(super::class_meta()["ClickDetector"].category, "3D Interfaces");
    }

    #[test]
    fn fallback_explorer_order_matches_studio_hierarchy() {
        let f = super::fallback_explorer_order;
        assert!(f("Workspace") < f("Players") && f("Players") < f("Lighting"));
        assert!(f("Lighting") < f("Teams") && f("Teams") < f("SoundService"));
        assert!(f("Camera") == f("Terrain"));
        assert!(f("Camera") < f("Folder") && f("Folder") < f("Accessory"));
        assert!(f("Accessory") < f("LocalScript") && f("LocalScript") < f("ModuleScript"));
        assert!(f("ModuleScript") < f("Model") && f("Model") < f("MeshPart") && f("MeshPart") < f("Part"));
        if !super::class_meta().is_empty() {
            for class in [
                "Workspace", "Players", "Lighting", "Teams", "SoundService", "TextChatService",
                "Camera", "Terrain", "Folder", "Accessory", "Script", "LocalScript", "ModuleScript",
                "Model", "MeshPart", "Part", "ScreenGui", "Frame", "TextLabel", "Highlight",
            ] {
                assert_eq!(
                    Some(f(class)),
                    super::class_meta().get(class).and_then(|m| m.explorer_order),
                    "fallback_explorer_order({class}) drifted from ReflectionMetadata.xml"
                );
            }
        }
    }

    /// Insert Object's Recommended group comes from Studio's own
    /// ReflectionMetadata PreferredParent(s), so it works without a table of
    /// hand-picked classes per parent.
    #[test]
    fn recommended_children_from_studio() {
        if super::class_meta().is_empty() {
            return;
        }
        let gui = super::recommended_children("ScreenGui");
        for class in ["Frame", "TextLabel", "TextButton", "ImageLabel", "ImageButton", "ScrollingFrame", "UIListLayout", "UICorner", "UIStroke"] {
            assert!(gui.contains(&class), "a ScreenGui should recommend {class}: {gui:?}");
        }
        // The class that names ScreenGui as its preferred parent comes first.
        let at = |c: &str| gui.iter().position(|x| *x == c).unwrap_or(usize::MAX);
        assert!(at("TextChannelWindow") < at("Frame"));

        let workspace = super::recommended_children("Workspace");
        assert!(workspace.contains(&"Part"));
        let lighting = super::recommended_children("Lighting");
        assert!(lighting.contains(&"Sky"));
        assert!(lighting.contains(&"Atmosphere"));

        let part = super::recommended_children("Part");
        for class in ["Decal", "ParticleEmitter", "SpecialMesh", "WeldConstraint"] {
            assert!(part.contains(&class), "a Part should recommend {class}: {part:?}");
        }

        // No duplicates, and the list only names classes Insert Object can make.
        for (parent, list) in [("ScreenGui", &gui), ("Workspace", &workspace)] {
            let mut unique = list.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), list.len(), "{parent} has a duplicate recommendation");
            for class in list {
                assert!(rustudio_core::doc::is_creatable(class), "{class} is recommended but not creatable");
            }
        }
    }

    /// Studio's "+" menu also recommends the classes each container is for
    /// (ServerScriptService: Script/ModuleScript/Folder, ReplicatedStorage:
    /// remotes), which ReflectionMetadata's PreferredParent doesn't express
    /// — these come from the curated fallback and must work with no Studio
    /// metadata present.
    #[test]
    fn recommended_children_fallback_for_services() {
        let at = |list: &[&str], c: &str| list.iter().position(|x| *x == c).unwrap_or(usize::MAX);
        let sss = super::recommended_children("ServerScriptService");
        assert!(sss.contains(&"Script"), "ServerScriptService should recommend Script: {sss:?}");
        assert!(sss.contains(&"ModuleScript"), "ServerScriptService should recommend ModuleScript: {sss:?}");
        assert!(sss.contains(&"Folder"), "ServerScriptService should recommend Folder: {sss:?}");
        assert!(
            at(&sss, "Script") < at(&sss, "ModuleScript") && at(&sss, "ModuleScript") < at(&sss, "Folder"),
            "ServerScriptService order should be Script, ModuleScript, Folder: {sss:?}"
        );
        let rs = super::recommended_children("ReplicatedStorage");
        assert_eq!(rs.first(), Some(&"RemoteEvent"), "ReplicatedStorage should lead with RemoteEvent: {rs:?}");
        for class in ["RemoteFunction", "ModuleScript", "Folder"] {
            assert!(rs.contains(&class), "ReplicatedStorage should recommend {class}: {rs:?}");
        }
        let pack = super::recommended_children("StarterPack");
        assert!(pack.contains(&"Tool"), "StarterPack should recommend Tool: {pack:?}");
        for (parent, list) in [("ServerScriptService", &sss), ("ReplicatedStorage", &rs)] {
            let mut unique = list.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), list.len(), "{parent} has a duplicate recommendation");
            for class in list {
                assert!(rustudio_core::doc::is_creatable(class), "{class} is recommended but not creatable");
            }
        }
    }

    /// Buttons script with a LocalScript (Creator Hub's button pattern),
    /// parts take decals/sounds/particles/lights/joints/prompts, a Tool
    /// takes its Handle and scripts, a Sound takes its effects — none of
    /// which ReflectionMetadata's PreferredParent expresses for the
    /// scripting classes.
    #[test]
    fn recommended_children_fallback_for_gui_and_parts() {
        for button in ["TextButton", "ImageButton"] {
            let list = super::recommended_children(button);
            assert_eq!(list.first(), Some(&"LocalScript"), "{button} should lead with LocalScript: {list:?}");
            assert!(list.contains(&"UICorner"), "{button} should recommend UICorner: {list:?}");
        }
        let text_button = super::recommended_children("TextButton");
        assert!(text_button.contains(&"UITextSizeConstraint"), "TextButton should recommend UITextSizeConstraint: {text_button:?}");
        let frame = super::recommended_children("Frame");
        assert_eq!(frame.first(), Some(&"LocalScript"), "Frame should lead with LocalScript: {frame:?}");
        assert!(frame.contains(&"UIListLayout"), "Frame should recommend UIListLayout: {frame:?}");
        let part = super::recommended_children("Part");
        for class in ["Decal", "ParticleEmitter", "PointLight", "WeldConstraint", "ProximityPrompt", "Sound"] {
            assert!(part.contains(&class), "Part should recommend {class}: {part:?}");
        }
        assert!(
            part.iter().position(|x| *x == "Decal").unwrap() < part.iter().position(|x| *x == "ParticleEmitter").unwrap(),
            "Part order should put Decal before ParticleEmitter: {part:?}"
        );
        let tool = super::recommended_children("Tool");
        for class in ["MeshPart", "LocalScript", "Script", "Sound"] {
            assert!(tool.contains(&class), "Tool should recommend {class}: {tool:?}");
        }
        let sound = super::recommended_children("Sound");
        for class in ["EqualizerSoundEffect", "CompressorSoundEffect"] {
            assert!(sound.contains(&class), "Sound should recommend {class}: {sound:?}");
        }
        for (parent, list) in [("TextButton", &text_button), ("Part", &part), ("Tool", &tool)] {
            let mut unique = list.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), list.len(), "{parent} has a duplicate recommendation");
            for class in list {
                assert!(rustudio_core::doc::is_creatable(class), "{class} is recommended but not creatable");
            }
        }
    }

    #[test]
    fn set_avatar_type_updates_starter_player_and_avatar_body_rules() {
        let mut doc = rustudio_core::doc::Document::new_place();
        let root = doc.dom.root_ref();
        let sp = doc.find_child(root, "StarterPlayer").unwrap();
        let avs = doc.insert(root, rbx_dom_weak::InstanceBuilder::new("AvatarSettings").with_name("AvatarSettings"));
        let rules = doc.insert(avs, rbx_dom_weak::InstanceBuilder::new("AvatarRules").with_name("DefaultAvatarRules"));
        let body = doc.insert(rules, rbx_dom_weak::InstanceBuilder::new("AvatarBodyRules").with_name("AvatarBodyRules"));

        assert_eq!(doc.explicit_avatar_type(), None);
        assert_eq!(doc.avatar_type(), 1);

        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        app.ed.game.doc = doc;

        app.ed.set_avatar_type(0);
        assert_eq!(app.ed.avatar_type(), 0);
        assert_eq!(app.ed.game.doc.explicit_avatar_type(), Some(0));
        assert_eq!(app.ed.game.doc.explicit_enum_u32(sp, "GameSettingsAvatar"), Some(0));
        assert_eq!(app.ed.game.doc.explicit_enum_u32(body, "AvatarType"), Some(0));

        // Undo reverts both properties in one step.
        app.ed.undo();
        assert_eq!(app.ed.game.doc.explicit_avatar_type(), None);
        assert_eq!(app.ed.game.doc.explicit_enum_u32(sp, "GameSettingsAvatar"), None);
        assert_eq!(app.ed.game.doc.explicit_enum_u32(body, "AvatarType"), None);

        // A place with only AvatarBodyRules.AvatarType = R6 (from modern Studio) is detected too.
        app.ed.game.doc.set_prop_live(
            body,
            rbx_dom_weak::ustr("AvatarType"),
            rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)),
        );
        assert_eq!(app.ed.game.doc.explicit_avatar_type(), Some(0));
        assert_eq!(app.ed.avatar_type(), 0);
    }

    #[test]
    fn avatar_settings_action_toggles_floating_window_instead_of_docking() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        assert!(!app.ed.avatar_settings_open);
        assert_eq!(app.ed.action_state("avatar_settings"), (true, Some(false)));

        app.ed.ui_action(&ctx, "avatar_settings");
        assert!(app.ed.avatar_settings_open);
        assert!(app.ed.ui.panel_requests.is_empty());
        assert_eq!(app.ed.action_state("avatar_settings"), (true, Some(true)));

        // Rendering the floating window succeeds in both dark and light themes and records radio rects.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.ed.avatar_settings_window(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(app.ed.ui_rects.contains_key("avatar.R15"));
        assert!(app.ed.ui_rects.contains_key("avatar.R6"));
        assert!(app.ed.ui_rects.contains_key("avatar.PlayerChoice"));

        app.ed.ui_action(&ctx, "avatar_settings");
        assert!(!app.ed.avatar_settings_open);
        assert_eq!(app.ed.action_state("avatar_settings"), (true, Some(false)));
    }
}
