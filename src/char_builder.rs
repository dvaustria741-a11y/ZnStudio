//! The character builder (Home / Avatar → Character): inserts rigs built
//! from Roblox outfits and avatars. Studio's Rig Builder plugin is a list of
//! outfit ids (RigPresets: GetHumanoidDescriptionFromOutfitId →
//! CreateHumanoidModelFromDescription, grey 0.5 body, prebaked animations
//! cleared, model "Rig" dropped where the screen centre hits). rustudio's
//! keeps those presets and adds thumbnails, the person's own saved outfits,
//! friends and player search, options (anchored, clothing, real colours,
//! Animate script) and inserting as StarterPlayer.StarterCharacter.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};

use egui::{Color32, Rect, Sense, Vec2};
use rbx_dom_weak::types::{Content, ContentId, Enum, Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::characters::{self, CatalogItem, CatalogPage, Outfit, Person, Thumb};
#[cfg(target_arch = "wasm32")]
use self::web_characters::{self as characters, CatalogItem, CatalogPage, Outfit, Person, Thumb};
use rustudio_core::time::{Duration, Instant};

use crate::app::Editor;
use rustudio_engine::avatar::{self, AvatarLook};
use rustudio_core::doc;
use rustudio_engine::rig::{self, RigType};
use rustudio_engine::theme;

/// Studio's presets (RigGenerator/Src/RigPresets): label, masculine outfit,
/// feminine outfit.
pub const PRESETS: &[(&str, &str, u64, u64)] = &[
    ("mannequin", "Mannequin", 4990637247331259, 4990637247331259),
    ("skinned", "Skinned", 11999916658, 12006493372),
    ("rthro", "Rthro", 1545219396, 1545101850),
    ("block", "Block (2012)", 131929545, 131929545),
    ("mesh2016", "Mesh (2016)", 131830044, 131830043),
    ("mesh2012", "Mesh (2012)", 131929496, 131929497),
];

/// What a card builds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Pick {
    /// Built-in offline block rig (no Roblox sign-in or network needed).
    Builtin,
    /// One of [`PRESETS`] (its outfit for the chosen body shape).
    Preset { key: &'static str, outfit: u64 },
    /// The signed-in person's avatar.
    Me,
    Outfit { id: u64, name: String },
    User { id: u64, name: String },
}

impl Pick {
    fn label(&self) -> String {
        match self {
            Pick::Builtin => "Block Rig".into(),
            Pick::Preset { key, .. } => PRESETS.iter().find(|p| p.0 == *key).map(|p| p.1).unwrap_or("Preset").into(),
            Pick::Me => "My avatar".into(),
            Pick::Outfit { name, .. } | Pick::User { name, .. } => name.clone(),
        }
    }

    fn thumb(&self, me: Option<u64>) -> Option<(Thumb, u64)> {
        match self {
            Pick::Builtin => None,
            Pick::Preset { outfit, .. } => Some((Thumb::Outfit, *outfit)),
            Pick::Me => me.map(|id| (Thumb::User, id)),
            Pick::Outfit { id, .. } => Some((Thumb::Outfit, *id)),
            Pick::User { id, .. } => Some((Thumb::User, *id)),
        }
    }

    /// The Model's name when none is typed: Studio's "Rig" for presets.
    fn model_name(&self) -> String {
        match self {
            Pick::Builtin | Pick::Preset { .. } => "Rig".into(),
            Pick::Me => "Avatar".into(),
            Pick::Outfit { name, .. } | Pick::User { name, .. } => {
                let n: String = name.chars().filter(|c| c.is_alphanumeric() || *c == '_' || *c == ' ').collect();
                if n.trim().is_empty() { "Rig".into() } else { n.trim().to_string() }
            }
        }
    }
}

/// Builds a local offline `AvatarLook` for built-in / signed-out rig generation
/// without any network requests.
fn offline_look(pick: &Pick, feminine: bool, rig_type: RigType) -> AvatarLook {
    let mut scales = rig::Scales::default();
    if let Pick::Preset { key, .. } = pick {
        if *key == "rthro" {
            scales.body_type = 1.0;
            scales.proportion = if feminine { 0.3 } else { 0.0 };
        }
    }
    if feminine {
        scales.width = 0.92;
        scales.depth = 0.92;
    }
    AvatarLook {
        user_id: 0,
        r15: rig_type == RigType::R15,
        colors: rig::BodyColors::default(),
        scales,
        proportion: scales.proportion,
        body_type: scales.body_type,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Presets,
    Outfits,
    Friends,
    Customize,
}

/// Catalog asset categories shown in the Customize tab dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatalogCategory {
    HairAccessory,
    Hat,
    FaceAccessory,
    NeckAccessory,
    ShoulderAccessory,
    FrontAccessory,
    BackAccessory,
    WaistAccessory,
    Shirt,
    Pants,
    TShirt,
    ShirtAccessory,
    TShirtAccessory,
    JacketAccessory,
    SweaterAccessory,
    PantsAccessory,
    ShortsAccessory,
    DressSkirtAccessory,
}

impl CatalogCategory {
    pub const ALL: &'static [CatalogCategory] = &[
        Self::HairAccessory,
        Self::Hat,
        Self::FaceAccessory,
        Self::NeckAccessory,
        Self::ShoulderAccessory,
        Self::FrontAccessory,
        Self::BackAccessory,
        Self::WaistAccessory,
        Self::Shirt,
        Self::Pants,
        Self::TShirt,
        Self::ShirtAccessory,
        Self::TShirtAccessory,
        Self::JacketAccessory,
        Self::SweaterAccessory,
        Self::PantsAccessory,
        Self::ShortsAccessory,
        Self::DressSkirtAccessory,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::HairAccessory => "HairAccessory",
            Self::Hat => "Hat",
            Self::FaceAccessory => "FaceAccessory",
            Self::NeckAccessory => "NeckAccessory",
            Self::ShoulderAccessory => "ShoulderAccessory",
            Self::FrontAccessory => "FrontAccessory",
            Self::BackAccessory => "BackAccessory",
            Self::WaistAccessory => "WaistAccessory",
            Self::Shirt => "Shirt (Classic)",
            Self::Pants => "Pants (Classic)",
            Self::TShirt => "TShirt (Classic)",
            Self::ShirtAccessory => "ShirtAccessory (3D)",
            Self::TShirtAccessory => "TShirtAccessory (3D)",
            Self::JacketAccessory => "JacketAccessory (3D)",
            Self::SweaterAccessory => "SweaterAccessory (3D)",
            Self::PantsAccessory => "PantsAccessory (3D)",
            Self::ShortsAccessory => "ShortsAccessory (3D)",
            Self::DressSkirtAccessory => "DressSkirtAccessory (3D)",
        }
    }

    pub const fn short_slot(self) -> &'static str {
        match self {
            Self::HairAccessory => "Hair",
            Self::Hat => "Hat",
            Self::FaceAccessory => "Face",
            Self::NeckAccessory => "Neck",
            Self::ShoulderAccessory => "Shoulder",
            Self::FrontAccessory => "Front",
            Self::BackAccessory => "Back",
            Self::WaistAccessory => "Waist",
            Self::Shirt => "Shirt",
            Self::Pants => "Pants",
            Self::TShirt => "T-Shirt",
            Self::ShirtAccessory => "3D Shirt",
            Self::TShirtAccessory => "3D T-Shirt",
            Self::JacketAccessory => "Jacket",
            Self::SweaterAccessory => "Sweater",
            Self::PantsAccessory => "3D Pants",
            Self::ShortsAccessory => "Shorts",
            Self::DressSkirtAccessory => "Dress/Skirt",
        }
    }

    /// `(Category, Subcategory)` IDs for `catalog.roblox.com/v1/search/items/details`.
    pub const fn api_ids(self) -> (u32, u32) {
        match self {
            Self::HairAccessory => (18, 20),
            Self::Hat => (11, 54),
            Self::FaceAccessory => (11, 21),
            Self::NeckAccessory => (11, 22),
            Self::ShoulderAccessory => (11, 23),
            Self::FrontAccessory => (11, 24),
            Self::BackAccessory => (11, 25),
            Self::WaistAccessory => (11, 26),
            Self::Shirt => (3, 56),
            Self::Pants => (3, 57),
            Self::TShirt => (3, 55),
            Self::ShirtAccessory => (3, 59),
            Self::TShirtAccessory => (3, 58),
            Self::JacketAccessory => (3, 61),
            Self::SweaterAccessory => (3, 62),
            Self::PantsAccessory => (3, 60),
            Self::ShortsAccessory => (3, 63),
            Self::DressSkirtAccessory => (3, 65),
        }
    }

    /// Roblox `Enum.AssetType` numeric value.
    pub const fn asset_type_id(self) -> u32 {
        match self {
            Self::HairAccessory => 41,
            Self::Hat => 8,
            Self::FaceAccessory => 42,
            Self::NeckAccessory => 43,
            Self::ShoulderAccessory => 44,
            Self::FrontAccessory => 45,
            Self::BackAccessory => 46,
            Self::WaistAccessory => 47,
            Self::Shirt => 11,
            Self::Pants => 12,
            Self::TShirt => 2,
            Self::ShirtAccessory => 65,
            Self::TShirtAccessory => 64,
            Self::JacketAccessory => 67,
            Self::SweaterAccessory => 68,
            Self::PantsAccessory => 66,
            Self::ShortsAccessory => 69,
            Self::DressSkirtAccessory => 72,
        }
    }

    pub const fn from_asset_type(id: u32) -> Option<Self> {
        Some(match id {
            41 => Self::HairAccessory,
            8 => Self::Hat,
            42 => Self::FaceAccessory,
            43 => Self::NeckAccessory,
            44 => Self::ShoulderAccessory,
            45 => Self::FrontAccessory,
            46 => Self::BackAccessory,
            47 => Self::WaistAccessory,
            11 => Self::Shirt,
            12 => Self::Pants,
            2 => Self::TShirt,
            65 => Self::ShirtAccessory,
            64 => Self::TShirtAccessory,
            67 => Self::JacketAccessory,
            68 => Self::SweaterAccessory,
            66 => Self::PantsAccessory,
            69 => Self::ShortsAccessory,
            72 => Self::DressSkirtAccessory,
            _ => return None,
        })
    }

    pub const fn accessory_type_name(self) -> Option<&'static str> {
        Some(match self {
            Self::Hat => "Hat",
            Self::HairAccessory => "Hair",
            Self::FaceAccessory => "Face",
            Self::NeckAccessory => "Neck",
            Self::ShoulderAccessory => "Shoulder",
            Self::FrontAccessory => "Front",
            Self::BackAccessory => "Back",
            Self::WaistAccessory => "Waist",
            Self::TShirtAccessory => "TShirt",
            Self::ShirtAccessory => "Shirt",
            Self::PantsAccessory => "Pants",
            Self::JacketAccessory => "Jacket",
            Self::SweaterAccessory => "Sweater",
            Self::ShortsAccessory => "Shorts",
            Self::DressSkirtAccessory => "DressSkirt",
            Self::Shirt | Self::Pants | Self::TShirt => return None,
        })
    }

    fn from_accessory_type_name(name: &str) -> Option<Self> {
        Some(match name {
            "Hat" => Self::Hat,
            "Hair" => Self::HairAccessory,
            "Face" => Self::FaceAccessory,
            "Neck" => Self::NeckAccessory,
            "Shoulder" => Self::ShoulderAccessory,
            "Front" => Self::FrontAccessory,
            "Back" => Self::BackAccessory,
            "Waist" => Self::WaistAccessory,
            "TShirt" => Self::TShirtAccessory,
            "Shirt" => Self::ShirtAccessory,
            "Pants" => Self::PantsAccessory,
            "Jacket" => Self::JacketAccessory,
            "Sweater" => Self::SweaterAccessory,
            "Shorts" => Self::ShortsAccessory,
            "DressSkirt" => Self::DressSkirtAccessory,
            _ => return None,
        })
    }

    pub fn from_action_name(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|c| {
                c.label().to_ascii_lowercase() == lower
                    || c.short_slot().to_ascii_lowercase() == lower
                    || format!("{c:?}").to_ascii_lowercase() == lower
            })
    }
}

/// Slot key used by AutoReplace to identify conflicting items on a rig.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RigSlot {
    ClassicShirt,
    ClassicPants,
    ClassicTShirt,
    Accessory(CatalogCategory),
}

enum Msg {
    Thumb(Thumb, u64, Option<egui::ColorImage>),
    Outfits(Result<Vec<Outfit>, String>),
    Friends(Result<Vec<Person>, String>),
    Search(String, Result<Vec<Person>, String>),
    Built(Pick, Result<AvatarLook, String>),
    CatalogPage {
        req_id: u64,
        category: CatalogCategory,
        query: String,
        append: bool,
        res: Result<CatalogPage, String>,
    },
    CatalogAsset {
        rig: Ref,
        item: CatalogItem,
        replace: bool,
        res: Result<Vec<u8>, String>,
    },
    Log(String),
}

/// The options a pick was made with (applied when its download lands).
#[derive(Debug, Clone)]
pub struct Opts {
    rig: RigType,
    anchored: bool,
    clothing: bool,
    real_colors: bool,
    animate: bool,
    target: Target,
    name: String,
}

/// Where the rig goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Workspace,
    StarterCharacter,
}

pub struct CharBuilder {
    pub open: bool,
    pub rig: RigType,
    pub feminine: bool,
    pub tab: Tab,
    pub query: String,
    searched: String,
    search_due: Option<Instant>,
    results: Option<Vec<Person>>,
    outfits: Option<Vec<Outfit>>,
    friends: Option<Vec<Person>>,
    thumbs: HashMap<(Thumb, u64), Option<egui::TextureHandle>>,
    thumb_asked: HashSet<(Thumb, u64)>,
    /// Built looks, so a second insert is instant.
    looks: HashMap<Pick, AvatarLook>,
    /// Picked while still building: inserted when the look arrives.
    pending: Vec<(Pick, Opts)>,
    building: HashSet<Pick>,
    pub recent: Vec<Pick>,
    /// Where rigs were dropped (a new one at the same spot steps aside).
    placed: Vec<glam::Vec3>,
    pub anchored: bool,
    pub clothing: bool,
    pub real_colors: bool,
    pub animate: bool,
    pub target: Target,
    pub name: String,
    pub status: Option<(bool, String)>,
    // --- Rig Customization (Catalog Search) ---
    pub catalog_category: CatalogCategory,
    pub catalog_query: String,
    catalog_searched: Option<(CatalogCategory, String)>,
    catalog_search_due: Option<Instant>,
    catalog_req_id: u64,
    catalog_loading: bool,
    catalog_loading_more: bool,
    catalog_items: Vec<CatalogItem>,
    catalog_next_cursor: Option<String>,
    catalog_error: Option<String>,
    catalog_cache: HashMap<(CatalogCategory, String), CatalogPage>,
    catalog_asset_bytes: HashMap<u64, Vec<u8>>,
    catalog_equipping: HashSet<u64>,
    pub auto_replace: bool,
    worn_expanded: bool,
    #[cfg(target_arch = "wasm32")]
    repaint_ctx: Option<egui::Context>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Default for CharBuilder {
    fn default() -> Self {
        let (tx, rx) = channel();
        CharBuilder {
            open: false,
            rig: RigType::R15,
            feminine: false,
            tab: Tab::Presets,
            query: String::new(),
            searched: String::new(),
            search_due: None,
            results: None,
            outfits: None,
            friends: None,
            thumbs: HashMap::new(),
            thumb_asked: HashSet::new(),
            looks: HashMap::new(),
            pending: Vec::new(),
            building: HashSet::new(),
            recent: Vec::new(),
            placed: Vec::new(),
            anchored: true,
            clothing: true,
            real_colors: false,
            animate: false,
            target: Target::Workspace,
            name: String::new(),
            status: None,
            catalog_category: CatalogCategory::HairAccessory,
            catalog_query: String::new(),
            catalog_searched: None,
            catalog_search_due: None,
            catalog_req_id: 0,
            catalog_loading: false,
            catalog_loading_more: false,
            catalog_items: Vec::new(),
            catalog_next_cursor: None,
            catalog_error: None,
            catalog_cache: HashMap::new(),
            catalog_asset_bytes: HashMap::new(),
            catalog_equipping: HashSet::new(),
            auto_replace: true,
            worn_expanded: false,
            #[cfg(target_arch = "wasm32")]
            repaint_ctx: None,
            tx,
            rx,
        }
    }
}

fn decode_thumb(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.thumbnail(150, 150).to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// A two-or-more way toggle (Studio's radio list, flattened into one row).
fn segmented<T: Copy + PartialEq>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    let font = egui::FontId::proportional(12.0);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, l)| ui.fonts_mut(|f| f.layout_no_wrap(l.to_string(), font.clone(), theme::text()).size().x) + 20.0)
        .collect();
    let (r, _) = ui.allocate_exact_size(Vec2::new(widths.iter().sum::<f32>() + 4.0, 24.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 5.0, theme::panel_dark());
    p.rect_stroke(r, 5.0, egui::Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
    let mut x = r.min.x + 2.0;
    for ((v, label), w) in options.iter().zip(widths) {
        let cell = Rect::from_min_size(egui::pos2(x, r.min.y + 2.0), Vec2::new(w, 20.0));
        let resp = ui.interact(cell, ui.id().with(("seg", label)), Sense::click());
        let on = *value == *v;
        if on {
            ui.painter().rect_filled(cell, 4.0, theme::accent());
        } else if resp.hovered() {
            ui.painter().rect_filled(cell, 4.0, theme::hover_bg());
        }
        ui.painter().text(
            cell.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            font.clone(),
            if on { theme::text_on(theme::accent()) } else { theme::text() },
        );
        if resp.clicked() && !on {
            *value = *v;
            changed = true;
        }
        x += w;
    }
    changed
}

/// A tab header button.
fn tab_button(ui: &mut egui::Ui, icon: &str, label: &str, on: bool) -> bool {
    let font = egui::FontId::proportional(12.0);
    let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), theme::text()).size().x);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(tw + 28.0, 28.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() && !on {
        p.rect_filled(r, 4.0, theme::hover_bg());
    }
    let col = if on { theme::text() } else { theme::text_dim() };
    rustudio_engine::ti::paint(p, Rect::from_center_size(egui::pos2(r.min.x + 12.0, r.center().y), Vec2::splat(14.0)), icon, col);
    p.text(egui::pos2(r.min.x + 22.0, r.center().y), egui::Align2::LEFT_CENTER, label, font, col);
    if on {
        p.rect_filled(Rect::from_min_max(egui::pos2(r.min.x + 4.0, r.max.y - 2.0), egui::pos2(r.max.x - 4.0, r.max.y)), 1.0, theme::accent());
    }
    resp.clicked()
}

/// What a character card was asked to do.
enum CardDo {
    Insert(Pick),
    InsertAs(Pick, Target),
    Rebuild(Pick),
}

/// What the Customize tab asked the Editor to do.
enum CustomizeDo {
    Equip { item: CatalogItem, replace: bool },
    RemoveWorn(Ref),
    ClearAllWorn(Ref),
    InsertStarterRig,
    LoadMore,
    RetrySearch,
}

const CARD: Vec2 = Vec2::new(104.0, 132.0);

impl CharBuilder {
    fn opts(&self) -> Opts {
        Opts {
            rig: self.rig,
            anchored: self.anchored,
            clothing: self.clothing,
            real_colors: self.real_colors,
            animate: self.animate,
            target: self.target,
            name: self.name.clone(),
        }
    }

    fn texture(&self, key: (Thumb, u64)) -> Option<&egui::TextureHandle> {
        self.thumbs.get(&key).and_then(|t| t.as_ref())
    }

    /// One card: thumbnail, label, sub-label; click inserts, right-click
    /// offers the other target and a rebuild.
    fn card(&self, ui: &mut egui::Ui, pick: &Pick, sub: &str, me: Option<u64>, out: &mut Option<CardDo>, vis: &mut Vec<(Thumb, u64)>) {
        let (r, resp) = ui.allocate_exact_size(CARD, Sense::click());
        if ui.is_rect_visible(r.expand(CARD.y)) {
            vis.extend(pick.thumb(me));
        }
        let p = ui.painter();
        let busy = self.building.contains(pick);
        let hovered = resp.hovered();
        p.rect_filled(r, 6.0, if hovered { theme::active_tab() } else { theme::panel_dark() });
        p.rect_stroke(
            r,
            6.0,
            egui::Stroke::new(1.0, if hovered { theme::accent() } else { theme::divider() }),
            egui::StrokeKind::Inside,
        );
        let img = Rect::from_min_size(r.min + Vec2::new(6.0, 6.0), Vec2::splat(CARD.x - 12.0));
        p.rect_filled(img, 4.0, theme::panel_alt());
        match pick.thumb(me).and_then(|k| self.texture(k)) {
            Some(t) => {
                egui::Image::new(t).corner_radius(4.0).paint_at(ui, img);
            }
            None => {
                let icon = match pick {
                    Pick::Builtin | Pick::Preset { .. } => "user-square",
                    Pick::Me => "user-circle",
                    Pick::Outfit { .. } => "shirt",
                    Pick::User { .. } => "user",
                };
                rustudio_engine::ti::paint(ui.painter(), Rect::from_center_size(img.center(), Vec2::splat(34.0)), icon, theme::text_dim());
            }
        }
        if busy {
            ui.painter().rect_filled(img, 4.0, Color32::from_black_alpha(140));
            egui::Spinner::new().size(22.0).color(Color32::WHITE).paint_at(ui, Rect::from_center_size(img.center(), Vec2::splat(22.0)));
        }
        let label = pick.label();
        let font = egui::FontId::proportional(12.0);
        let galley = ui.fonts_mut(|f| {
            let mut s = label.clone();
            while s.chars().count() > 3 && f.layout_no_wrap(s.clone(), font.clone(), theme::text()).size().x > CARD.x - 10.0 {
                s.pop();
                s = s.trim_end_matches('…').to_string();
                s.pop();
                s.push('…');
            }
            f.layout_no_wrap(s, font.clone(), theme::text())
        });
        let ty = img.max.y + 4.0;
        ui.painter().galley(egui::pos2(r.center().x - galley.size().x / 2.0, ty), galley, theme::text());
        if !sub.is_empty() {
            ui.painter().text(
                egui::pos2(r.center().x, ty + 17.0),
                egui::Align2::CENTER_TOP,
                if sub.chars().count() > 17 { format!("{}…", sub.chars().take(16).collect::<String>()) } else { sub.to_string() },
                egui::FontId::proportional(10.5),
                theme::text_dim(),
            );
        }
        let resp = resp.on_hover_text(format!("{label}\nClick to insert · right-click for more"));
        if resp.clicked() {
            *out = Some(CardDo::Insert(pick.clone()));
        }
        resp.context_menu(|ui| {
            if ui.button("Insert into Workspace").clicked() {
                *out = Some(CardDo::InsertAs(pick.clone(), Target::Workspace));
                ui.close();
            }
            if ui.button("Use as StarterCharacter").clicked() {
                *out = Some(CardDo::InsertAs(pick.clone(), Target::StarterCharacter));
                ui.close();
            }
            if !matches!(pick, Pick::Builtin) {
                ui.separator();
                if ui.button("Download again").clicked() {
                    *out = Some(CardDo::Rebuild(pick.clone()));
                    ui.close();
                }
            }
            let id = match pick {
                Pick::Builtin => None,
                Pick::Preset { outfit, .. } => Some(("outfit", *outfit)),
                Pick::Outfit { id, .. } => Some(("outfit", *id)),
                Pick::User { id, .. } => Some(("user", *id)),
                Pick::Me => me.map(|m| ("user", m)),
            };
            if let Some((kind, id)) = id {
                if ui.button(format!("Copy {kind} id")).clicked() {
                    ui.ctx().copy_text(id.to_string());
                    ui.close();
                }
            }
        });
    }

    fn grid(&self, ui: &mut egui::Ui, picks: &[(Pick, String)], me: Option<u64>, out: &mut Option<CardDo>, vis: &mut Vec<(Thumb, u64)>) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            for (p, sub) in picks {
                self.card(ui, p, sub, me, out, vis);
            }
        });
    }

    /// One avatar catalog card: thumbnail, item name, creator; click equips onto
    /// the selected rig (respecting AutoReplace), right-click offers replace / stack / copy id.
    fn catalog_card(
        &self,
        ui: &mut egui::Ui,
        item: &CatalogItem,
        has_rig: bool,
        out: &mut Option<CustomizeDo>,
        vis: &mut Vec<(Thumb, u64)>,
    ) {
        let (r, resp) = ui.allocate_exact_size(CARD, Sense::click());
        if ui.is_rect_visible(r.expand(CARD.y)) {
            vis.push((Thumb::Asset, item.id));
        }
        let p = ui.painter();
        let busy = self.catalog_equipping.contains(&item.id);
        let hovered = resp.hovered();
        p.rect_filled(r, 6.0, if hovered { theme::active_tab() } else { theme::panel_dark() });
        p.rect_stroke(
            r,
            6.0,
            egui::Stroke::new(1.0, if hovered { theme::accent() } else { theme::divider() }),
            egui::StrokeKind::Inside,
        );
        let img = Rect::from_min_size(r.min + Vec2::new(6.0, 6.0), Vec2::splat(CARD.x - 12.0));
        p.rect_filled(img, 4.0, theme::panel_alt());
        match self.texture((Thumb::Asset, item.id)) {
            Some(t) => {
                egui::Image::new(t).corner_radius(4.0).paint_at(ui, img);
            }
            None => {
                rustudio_engine::ti::paint(
                    ui.painter(),
                    Rect::from_center_size(img.center(), Vec2::splat(30.0)),
                    "shirt",
                    theme::text_dim(),
                );
            }
        }
        if busy {
            ui.painter().rect_filled(img, 4.0, Color32::from_black_alpha(140));
            egui::Spinner::new()
                .size(22.0)
                .color(Color32::WHITE)
                .paint_at(ui, Rect::from_center_size(img.center(), Vec2::splat(22.0)));
        }
        let font = egui::FontId::proportional(12.0);
        let galley = ui.fonts_mut(|f| {
            let mut s = item.name.clone();
            while s.chars().count() > 3 && f.layout_no_wrap(s.clone(), font.clone(), theme::text()).size().x > CARD.x - 10.0 {
                s.pop();
                s = s.trim_end_matches('…').to_string();
                s.pop();
                s.push('…');
            }
            f.layout_no_wrap(s, font.clone(), theme::text())
        });
        let ty = img.max.y + 4.0;
        ui.painter().galley(egui::pos2(r.center().x - galley.size().x / 2.0, ty), galley, theme::text());
        let sub = if !item.creator.is_empty() {
            item.creator.as_str()
        } else {
            CatalogCategory::from_asset_type(item.asset_type)
                .map(|c| c.short_slot())
                .unwrap_or("Asset")
        };
        ui.painter().text(
            egui::pos2(r.center().x, ty + 17.0),
            egui::Align2::CENTER_TOP,
            if sub.chars().count() > 17 {
                format!("{}…", sub.chars().take(16).collect::<String>())
            } else {
                sub.to_string()
            },
            egui::FontId::proportional(10.5),
            theme::text_dim(),
        );
        let action_hint = if !has_rig {
            "Select a rig first to equip"
        } else if self.auto_replace {
            "Click to equip (replaces matching slot) · right-click for more"
        } else {
            "Click to equip (stacks on rig) · right-click for more"
        };
        let resp = resp.on_hover_text(format!("{}\nID: {}\n{action_hint}", item.name, item.id));
        if resp.clicked() {
            *out = Some(CustomizeDo::Equip { item: item.clone(), replace: self.auto_replace });
        }
        resp.context_menu(|ui| {
            if ui.button("Equip (replace matching slot)").clicked() {
                *out = Some(CustomizeDo::Equip { item: item.clone(), replace: true });
                ui.close();
            }
            if ui.button("Equip (keep existing / stack)").clicked() {
                *out = Some(CustomizeDo::Equip { item: item.clone(), replace: false });
                ui.close();
            }
            ui.separator();
            if ui.button("Copy asset id").clicked() {
                ui.ctx().copy_text(item.id.to_string());
                ui.close();
            }
        });
    }

    fn catalog_grid(&self, ui: &mut egui::Ui, has_rig: bool, out: &mut Option<CustomizeDo>, vis: &mut Vec<(Thumb, u64)>) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            for item in &self.catalog_items {
                self.catalog_card(ui, item, has_rig, out, vis);
            }
        });
    }

    fn want_thumbs(&mut self, keys: impl IntoIterator<Item = (Thumb, u64)>) {
        let mut by: HashMap<Thumb, Vec<u64>> = HashMap::new();
        for k in keys {
            if self.thumb_asked.insert(k) {
                by.entry(k.0).or_default().push(k.1);
            }
        }
        for (kind, ids) in by {
            let tx = self.tx.clone();
            #[cfg(not(target_arch = "wasm32"))]
            std::thread::spawn(move || {
                let got = characters::thumbnails(kind, &ids).unwrap_or_default();
                let mut done = HashSet::new();
                for (id, bytes) in got {
                    done.insert(id);
                    let _ = tx.send(Msg::Thumb(kind, id, decode_thumb(&bytes)));
                }
                for id in ids.into_iter().filter(|i| !done.contains(i)) {
                    let _ = tx.send(Msg::Thumb(kind, id, None));
                }
            });
            #[cfg(target_arch = "wasm32")]
            {
                let ctx = self.repaint_ctx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let got = characters::thumbnails(kind, &ids).await.unwrap_or_default();
                    let mut done = HashSet::new();
                    for (id, bytes) in got {
                        done.insert(id);
                        let _ = tx.send(Msg::Thumb(kind, id, decode_thumb(&bytes)));
                    }
                    for id in ids.into_iter().filter(|i| !done.contains(i)) {
                        let _ = tx.send(Msg::Thumb(kind, id, None));
                    }
                    if let Some(c) = ctx {
                        c.request_repaint();
                    }
                });
            }
        }
    }
}

impl Editor {
    /// Opens or closes the builder (the Character ribbon button).
    pub fn toggle_character_builder(&mut self) {
        self.chars.open = !self.chars.open;
    }

    /// Harness / menu entry: `character:<preset key>|me|outfit:<id>|user:<id>`
    /// builds and inserts that pick with the current options.
    pub fn character_action(&mut self, what: &str) {
        let pick = match what.split_once(':') {
            Some(("outfit", id)) => id.parse().ok().map(|id| Pick::Outfit { id, name: format!("Outfit {id}") }),
            Some(("user", id)) => id.parse().ok().map(|id| Pick::User { id, name: format!("User {id}") }),
            Some(("tab", t)) => {
                self.chars.open = true;
                self.chars.tab = match t {
                    "outfits" => Tab::Outfits,
                    "friends" => Tab::Friends,
                    "customize" | "catalog" => Tab::Customize,
                    _ => Tab::Presets,
                };
                return;
            }
            Some(("catalog_category", c)) => {
                self.chars.open = true;
                self.chars.tab = Tab::Customize;
                if let Some(cat) = CatalogCategory::from_action_name(c) {
                    self.chars.catalog_category = cat;
                    self.chars.catalog_search_due = Some(Instant::now());
                } else {
                    self.warn(format!("character: unknown catalog category {c:?}"));
                }
                return;
            }
            Some(("catalog_search", q)) => {
                self.chars.open = true;
                self.chars.tab = Tab::Customize;
                self.chars.catalog_query = q.to_string();
                self.chars.catalog_search_due = Some(Instant::now());
                return;
            }
            Some(("autoreplace", v)) => {
                self.chars.auto_replace = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
                return;
            }
            Some(("rig", r)) => {
                self.chars.rig = if r.eq_ignore_ascii_case("r6") { RigType::R6 } else { RigType::R15 };
                return;
            }
            Some(("search", q)) => {
                self.chars.open = true;
                self.chars.query = q.to_string();
                self.chars.search_due = Some(Instant::now());
                return;
            }
            Some(("starter", rest)) => {
                self.chars.target = Target::StarterCharacter;
                return self.character_action(rest);
            }
            _ if what == "me" => Some(Pick::Me),
            _ if what == "builtin" || what == "block_rig" => Some(Pick::Builtin),
            _ => PRESETS.iter().find(|p| p.0 == what).map(|p| Pick::Preset {
                key: p.0,
                outfit: if self.chars.feminine { p.3 } else { p.2 },
            }),
        };
        match pick {
            Some(p) => self.pick_character(p),
            None => self.warn(format!("character: unknown pick {what:?}")),
        }
    }

    fn pick_character(&mut self, pick: Pick) {
        if self.game.play.is_some() {
            self.warn("Stop the playtest to insert a character");
            return;
        }
        let opts = self.chars.opts();
        if self.chars.target == Target::StarterCharacter {
            self.chars.target = Target::Workspace;
        }
        if matches!(pick, Pick::Builtin) {
            let look = offline_look(&pick, self.chars.feminine, opts.rig);
            self.insert_built_character(&pick, &look, &opts);
            return;
        }
        if let Some(look) = self.chars.looks.get(&pick).cloned() {
            self.insert_built_character(&pick, &look, &opts);
            return;
        }
        if matches!(pick, Pick::Preset { .. }) && self.game.account.shared_client().is_none() {
            let look = offline_look(&pick, self.chars.feminine, opts.rig);
            self.insert_built_character(&pick, &look, &opts);
            let rig_label = if opts.rig == RigType::R15 { "R15" } else { "R6" };
            self.chars.status = Some((
                false,
                format!("Inserted {} ({rig_label}, offline rig) · Sign in for Roblox outfits", pick.label()),
            ));
            return;
        }
        self.chars.pending.push((pick.clone(), opts));
        self.build_character(pick);
    }

    fn build_character(&mut self, pick: Pick) {
        if matches!(pick, Pick::Builtin) {
            return;
        }
        if !self.chars.building.insert(pick.clone()) {
            return;
        }
        let Some(client) = self.game.account.shared_client() else {
            self.chars.building.remove(&pick);
            self.chars.pending.retain(|p| p.0 != pick);
            self.chars.status = Some((false, "Sign in to download avatars and outfits".into()));
            return;
        };
        let me = self.game.account.user_id().unwrap_or(0);
        self.chars.status = Some((true, format!("Downloading {}…", pick.label())));
        let tx = self.chars.tx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let txl = tx.clone();
            let mut log = |s: String| {
                let _ = txl.send(Msg::Log(s));
            };
            let res = (|| -> Result<AvatarLook, String> {
                if pick == Pick::Me {
                    return avatar::load(&client, &mut log);
                }
                let (uid, json) = {
                    let guard = client.lock().map_err(|_| "account busy".to_string())?;
                    let c = guard.as_ref().ok_or("signed out")?;
                    match &pick {
                        Pick::Preset { outfit, .. } | Pick::Outfit { id: outfit, .. } => {
                            (me, characters::outfit_details(&c.session, *outfit).map_err(|e| e.to_string())?)
                        }
                        Pick::User { id, .. } => (*id, characters::user_avatar(&c.session, *id).map_err(|e| e.to_string())?),
                        Pick::Me | Pick::Builtin => unreachable!(),
                    }
                };
                let info = avatar::info_from_json(uid, &json);
                avatar::look_from_info(&client, uid, &info, &mut log)
            })();
            let _ = tx.send(Msg::Built(pick, res));
        });
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.chars.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let res = async {
                    if pick == Pick::Me {
                        let (look, logs) = avatar::load_async(client).await?;
                        for s in logs {
                            let _ = tx.send(Msg::Log(s));
                        }
                        return Ok(look);
                    }
                    let session = {
                        let guard = client.lock().map_err(|_| "account busy".to_string())?;
                        let c = guard.as_ref().ok_or("signed out")?;
                        c.session.downloader()
                    };
                    let (uid, json) = match &pick {
                        Pick::Preset { outfit, .. } | Pick::Outfit { id: outfit, .. } => {
                            (me, characters::outfit_details(&session, *outfit).await?)
                        }
                        Pick::User { id, .. } => (*id, characters::user_avatar(&session, *id).await?),
                        Pick::Me | Pick::Builtin => unreachable!(),
                    };
                    let info = avatar::info_from_json(uid, &json);
                    let mut log = |s: String| {
                        let _ = tx.send(Msg::Log(s));
                    };
                    web_characters::look_from_info_async(&session, uid, &info, &json, &mut log).await
                }
                .await;
                let _ = tx.send(Msg::Built(pick, res));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            });
        }
    }

    /// Takes finished downloads; inserts picks that were waiting on them.
    fn poll_character_builder(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.chars.rx.try_recv() {
            match m {
                Msg::Thumb(kind, id, img) => {
                    let t = img.map(|img| ctx.load_texture(format!("char-thumb-{kind:?}-{id}"), img, egui::TextureOptions::LINEAR));
                    self.chars.thumbs.insert((kind, id), t);
                }
                Msg::Outfits(r) => match r {
                    Ok(list) => self.chars.outfits = Some(list),
                    Err(e) => {
                        self.chars.outfits = Some(Vec::new());
                        self.chars.status = Some((false, format!("Outfits: {e}")));
                    }
                },
                Msg::Friends(r) => match r {
                    Ok(list) => self.chars.friends = Some(list),
                    Err(e) => {
                        self.chars.friends = Some(Vec::new());
                        self.chars.status = Some((false, format!("Friends: {e}")));
                    }
                },
                Msg::Search(q, r) => {
                    if q == self.chars.searched {
                        match r {
                            Ok(list) => self.chars.results = Some(list),
                            Err(e) => {
                                self.chars.results = Some(Vec::new());
                                self.chars.status = Some((false, format!("Search: {e}")));
                            }
                        }
                    }
                }
                Msg::Log(s) => self.info(s),
                Msg::Built(pick, r) => {
                    self.chars.building.remove(&pick);
                    let waiting: Vec<Opts> = self.chars.pending.iter().filter(|p| p.0 == pick).map(|p| p.1.clone()).collect();
                    self.chars.pending.retain(|p| p.0 != pick);
                    match r {
                        Ok(look) => {
                            self.chars.looks.insert(pick.clone(), look.clone());
                            self.chars.status = None;
                            for opts in waiting {
                                self.insert_built_character(&pick, &look, &opts);
                            }
                        }
                        Err(e) => {
                            self.chars.status = Some((false, format!("{}: {e}", pick.label())));
                            self.error(format!("Character {}: {e}", pick.label()));
                        }
                    }
                }
                Msg::CatalogPage { req_id, category, query, append, res } => {
                    if req_id != self.chars.catalog_req_id {
                        continue;
                    }
                    self.chars.catalog_loading = false;
                    self.chars.catalog_loading_more = false;
                    match res {
                        Ok(page) => {
                            self.chars.catalog_error = None;
                            if append {
                                let existing: HashSet<u64> = self.chars.catalog_items.iter().map(|i| i.id).collect();
                                for item in page.items {
                                    if !existing.contains(&item.id) {
                                        self.chars.catalog_items.push(item);
                                    }
                                }
                                self.chars.catalog_next_cursor = page.next_cursor;
                                self.chars.catalog_cache.insert(
                                    (category, query),
                                    CatalogPage {
                                        items: self.chars.catalog_items.clone(),
                                        next_cursor: self.chars.catalog_next_cursor.clone(),
                                    },
                                );
                            } else {
                                self.chars.catalog_items = page.items.clone();
                                self.chars.catalog_next_cursor = page.next_cursor.clone();
                                self.chars.catalog_cache.insert((category, query), page);
                            }
                        }
                        Err(e) => {
                            self.chars.catalog_error = Some(e.clone());
                            if !append {
                                self.chars.catalog_items.clear();
                                self.chars.catalog_next_cursor = None;
                            }
                            self.chars.status = Some((false, format!("Catalog: {e}")));
                        }
                    }
                }
                Msg::CatalogAsset { rig, item, replace, res } => {
                    self.chars.catalog_equipping.remove(&item.id);
                    match res {
                        Ok(bytes) => {
                            self.chars.catalog_asset_bytes.insert(item.id, bytes.clone());
                            self.apply_catalog_asset(rig, &item, &bytes, replace);
                        }
                        Err(e) => {
                            self.chars.status = Some((false, format!("{}: {e}", item.name)));
                            self.error(format!("Rig customize {}: {e}", item.name));
                        }
                    }
                }
            }
        }
    }

    /// Finds the rig (`Model` containing a `Humanoid`) corresponding to the
    /// current selection, walking up from any selected descendant part/accessory.
    fn selected_rig(&self) -> Option<(Ref, String, bool)> {
        selected_rig_in_doc(&self.game.doc)
    }

    fn start_catalog_search(&mut self, cursor: Option<String>) {
        let category = self.chars.catalog_category;
        let query = self.chars.catalog_query.trim().to_string();
        let append = cursor.is_some();
        if !append {
            self.chars.catalog_searched = Some((category, query.clone()));
            if let Some(cached) = self.chars.catalog_cache.get(&(category, query.clone())).cloned() {
                self.chars.catalog_items = cached.items;
                self.chars.catalog_next_cursor = cached.next_cursor;
                self.chars.catalog_error = None;
                self.chars.catalog_loading = false;
                self.chars.catalog_loading_more = false;
                return;
            }
        }
        self.chars.catalog_req_id = self.chars.catalog_req_id.wrapping_add(1);
        let req_id = self.chars.catalog_req_id;
        self.chars.catalog_error = None;
        if append {
            self.chars.catalog_loading_more = true;
        } else {
            self.chars.catalog_loading = true;
            self.chars.catalog_items.clear();
            self.chars.catalog_next_cursor = None;
        }
        let (cat_id, sub_id) = category.api_ids();
        let tx = self.chars.tx.clone();
        let client = self.game.account.shared_client();
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = if let Some(client) = client {
                match client.lock() {
                    Ok(g) => {
                        let sess = g.as_ref().map(|c| &c.session);
                        characters::catalog_search(sess, cat_id, sub_id, &query, cursor.as_deref(), 30)
                            .map_err(|e| e.to_string())
                    }
                    Err(_) => characters::catalog_search(None, cat_id, sub_id, &query, cursor.as_deref(), 30)
                        .map_err(|e| e.to_string()),
                }
            } else {
                characters::catalog_search(None, cat_id, sub_id, &query, cursor.as_deref(), 30)
                    .map_err(|e| e.to_string())
            };
            let _ = tx.send(Msg::CatalogPage { req_id, category, query, append, res });
        });
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.chars.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let sess = client.and_then(|cl| {
                    cl.lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|c| c.session.downloader()))
                });
                let res = characters::catalog_search(sess.as_ref(), cat_id, sub_id, &query, cursor.as_deref(), 30).await;
                let _ = tx.send(Msg::CatalogPage { req_id, category, query, append, res });
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            });
        }
    }

    fn request_equip_catalog_item(&mut self, rig: Ref, item: CatalogItem, replace: bool) {
        if self.game.play.is_some() {
            self.warn("Stop the playtest to customize a rig");
            return;
        }
        if !self.game.doc.exists(rig) {
            self.chars.status = Some((false, "Selected rig no longer exists".into()));
            return;
        }
        if let Some(bytes) = self.chars.catalog_asset_bytes.get(&item.id).cloned() {
            self.apply_catalog_asset(rig, &item, &bytes, replace);
            return;
        }
        if !self.chars.catalog_equipping.insert(item.id) {
            return;
        }
        self.chars.status = Some((true, format!("Downloading {}…", item.name)));
        let tx = self.chars.tx.clone();
        let client = self.game.account.shared_client();
        let is_classic_clothing_or_face = matches!(item.asset_type, 2 | 11 | 12 | 18);
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let res = (|| -> Result<Vec<u8>, String> {
                if !is_classic_clothing_or_face {
                    if let Some(mp) = avatar::meshpart_accessory(item.id) {
                        return Ok(mp);
                    }
                }
                if let Some(cl) = client {
                    if let Ok(g) = cl.lock() {
                        if let Some(c) = g.as_ref() {
                            if let Ok(b) = c.session.download_asset(item.id, None) {
                                return Ok(b);
                            }
                        }
                    }
                }
                rustudio_account::api::public_asset(item.id).map_err(|e| e.to_string())
            })();
            let _ = tx.send(Msg::CatalogAsset { rig, item, replace, res });
        });
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.chars.repaint_ctx.clone();
            let _ = is_classic_clothing_or_face;
            wasm_bindgen_futures::spawn_local(async move {
                let sess = client.and_then(|cl| {
                    cl.lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|c| c.session.downloader()))
                });
                let res = match sess {
                    Some(s) => s
                        .download_asset_or_public_async(item.id, None)
                        .await
                        .map_err(|e| e.to_string()),
                    None => rustudio_account::api::public_asset_async(item.id)
                        .await
                        .map_err(|e| e.to_string()),
                };
                let _ = tx.send(Msg::CatalogAsset { rig, item, replace, res });
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            });
        }
    }

    fn apply_catalog_asset(&mut self, rig: Ref, item: &CatalogItem, bytes: &[u8], replace: bool) {
        if self.game.play.is_some() {
            self.warn("Stop the playtest to customize a rig");
            return;
        }
        match equip_catalog_bytes_on_doc(&mut self.game.doc, rig, item, bytes, replace) {
            Ok((created, prefetch_uris)) => {
                #[cfg(target_arch = "wasm32")]
                for uri in prefetch_uris {
                    wasm_bindgen_futures::spawn_local(async move {
                        let _ = rustudio_core::assets::prefetch_content_async(&uri).await;
                    });
                }
                #[cfg(not(target_arch = "wasm32"))]
                let _ = prefetch_uris;
                let n = created.len();
                let mode = if replace { "Equipped" } else { "Added" };
                self.chars.status = Some((false, format!("{mode} \"{}\" · Ctrl+Z undoes", item.name)));
                self.info(format!("{mode} \"{}\" ({n} instance{}) on rig", item.name, if n == 1 { "" } else { "s" }));
            }
            Err(e) => {
                self.chars.status = Some((false, format!("{}: {e}", item.name)));
                self.error(format!("Rig customize {}: {e}", item.name));
            }
        }
    }

    /// Builds the rig from a look with the builder's options and inserts it
    /// (one undo step).
    fn insert_built_character(&mut self, pick: &Pick, look: &AvatarLook, opts: &Opts) {
        let rig_type = opts.rig;
        let starter = opts.target == Target::StarterCharacter;
        let name = if starter {
            "StarterCharacter".to_string()
        } else if opts.name.trim().is_empty() {
            pick.model_name()
        } else {
            opts.name.trim().to_string()
        };
        let mut look = look.clone();
        // Studio's presets: a grey 0.5 body (loadOutfitAsHumanoidDescription).
        if matches!(pick, Pick::Builtin | Pick::Preset { .. }) && !opts.real_colors {
            let g = [128, 128, 128];
            look.colors = rig::BodyColors { head: g, torso: g, left_arm: g, right_arm: g, left_leg: g, right_leg: g };
        }
        if !opts.clothing {
            look.shirt = None;
            look.pants = None;
            look.tshirt = None;
            look.accessories.clear();
        }
        let anchored = opts.anchored && !starter;
        let animate = opts.animate || starter;
        let mut tmp = doc::Document::empty();
        let root = tmp.dom.root_ref();
        let humanoid = InstanceBuilder::new("Humanoid")
            .with_name("Humanoid")
            .with_child(InstanceBuilder::new("Animator").with_name("Animator"));
        let scales = if rig_type == RigType::R15 { look.scales } else { rig::Scales::default() };
        let m = rig::insert_character(&mut tmp.dom, root, &name, rig_type, &look.colors, &scales, humanoid);
        avatar::dress(&mut tmp, m, &look);
        if animate {
            rustudio_core::default_scripts::insert_character_scripts(&mut tmp, m, rig_type);
            if rig_type == RigType::R15 {
                avatar::put_on_animations(&mut tmp, m, &look);
            }
        }
        // Body parts and accessory handles stand where their joints put them
        // (packages and scaling moved the attachments the joints sit on).
        solve_rest_pose(&mut tmp, m);
        // Which body parts collide, as on a spawned player (play.rs).
        let body: Vec<(Ref, bool)> = tmp
            .dom
            .get_by_ref(m)
            .map(|i| i.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| {
                let i = tmp.dom.get_by_ref(c)?;
                doc::is_a(&i.class, "BasePart").then(|| (c, rustudio_engine::rig::studio_collides(&i.name, rig_type)))
            })
            .collect();
        for (c, on) in body {
            if let Some(i) = tmp.dom.get_by_ref_mut(c) {
                i.properties.insert(ustr("CanCollide"), Variant::Bool(on));
            }
        }
        // Nothing in it is Locked (Studio's R6 template and some catalog
        // handles are): the rig is clicked, dragged and moved whole.
        let all: Vec<Ref> = tmp.dom.descendants_of(m).filter(|i| doc::is_a(&i.class, "BasePart")).map(|i| i.referent()).collect();
        for p in all {
            if let Some(i) = tmp.dom.get_by_ref_mut(p) {
                i.properties.insert(ustr("Locked"), Variant::Bool(false));
            }
        }
        let hrp = tmp.find_named(m, "HumanoidRootPart");
        if let Some(h) = hrp {
            if let Some(i) = tmp.dom.get_by_ref_mut(h) {
                i.properties.insert(ustr("Anchored"), Variant::Bool(anchored));
            }
            if let Some(i) = tmp.dom.get_by_ref_mut(m) {
                i.properties.insert(ustr("PrimaryPart"), Variant::Ref(h));
            }
        }
        // Stand it where the screen centre hits, facing the camera.
        let mut target = self.spawn_point(glam::Vec3::ZERO);
        if !starter {
            let fwd = self.game.cam.forward();
            let right = glam::Vec3::new(-fwd.z, 0.0, fwd.x).normalize_or(glam::Vec3::X);
            for _ in 0..40 {
                if !self.chars.placed.iter().any(|p| (*p - target).length() < 3.0) {
                    break;
                }
                target += right * 4.0;
            }
            self.chars.placed.push(target);
        }
        let facing = {
            let f = self.game.cam.pos - target;
            f.z.atan2(f.x)
        };
        place_model(&mut tmp, m, target, facing);
        // The model's pivot is its root part.
        if let Some(Variant::CFrame(cf)) = hrp.and_then(|h| tmp.dom.get_by_ref(h)).and_then(|i| i.properties.get(&ustr("CFrame")).cloned()) {
            if let Some(i) = tmp.dom.get_by_ref_mut(m) {
                i.properties.insert(ustr("WorldPivotData"), Variant::OptionalCFrame(Some(cf)));
            }
        }
        fix_color_types(&mut tmp, m);
        let bytes = match tmp.encode(&[m], false) {
            Ok(b) => b,
            Err(e) => {
                self.error(format!("Character: could not build the model: {e}"));
                return;
            }
        };
        let parent = if starter {
            let rootd = self.game.doc.dom.root_ref();
            let Some(sp) = self.game.doc.find_child(rootd, "StarterPlayer") else {
                self.error("This place has no StarterPlayer");
                return;
            };
            let old: Vec<Ref> = self.game
                .doc
                .dom
                .get_by_ref(sp)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| self.game.doc.dom.get_by_ref(*c).is_some_and(|i| i.name == "StarterCharacter"))
                .collect();
            if !old.is_empty() {
                self.game.doc.remove(&old);
            }
            sp
        } else {
            self.game.doc.workspace().unwrap_or_else(|| self.game.doc.default_parent())
        };
        let refs = self.game.doc.paste(&bytes, parent, "Insert character");
        self.select_created(refs);
        let what = format!("{} ({})", pick.label(), if rig_type == RigType::R15 { "R15" } else { "R6" });
        self.info(if starter {
            format!("StarterCharacter is now {what}: Play spawns it instead of the avatar")
        } else {
            format!("Inserted {what} as \"{name}\"")
        });
        self.chars.status = Some((false, format!("Inserted {what} · Ctrl+Z undoes")));
        self.chars.recent.retain(|p| p != pick);
        self.chars.recent.insert(0, pick.clone());
        self.chars.recent.truncate(6);
    }

    /// The builder window.
    pub fn character_builder_window(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        if self.chars.repaint_ctx.is_none() {
            self.chars.repaint_ctx = Some(ctx.clone());
        }
        self.poll_character_builder(ctx);
        if !self.chars.open {
            return;
        }
        self.character_builder_ui_inner(ctx, None);
    }

    /// Renders the Rig / Character Builder embedded directly inside a panel or
    /// mobile drawer (without a floating `egui::Window` wrapper).
    pub fn character_builder_drawer_ui(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        #[cfg(target_arch = "wasm32")]
        if self.chars.repaint_ctx.is_none() {
            self.chars.repaint_ctx = Some(ctx.clone());
        }
        self.poll_character_builder(ctx);
        self.character_builder_ui_inner(ctx, Some(ui));
    }

    fn character_builder_ui_inner(
        &mut self,
        ctx: &egui::Context,
        embedded_ui: Option<&mut egui::Ui>,
    ) {
        if self.chars.building.len() + self.chars.pending.len() + self.chars.catalog_equipping.len() > 0
            || self.chars.search_due.is_some()
            || self.chars.catalog_search_due.is_some()
            || self.chars.catalog_loading
            || self.chars.catalog_loading_more
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let me = self.game.account.user_id();
        let signed_in = self.game.account.signed_in();
        // Auto-load initial catalog page when entering Customize tab.
        if self.chars.tab == Tab::Customize {
            let wanted = (self.chars.catalog_category, self.chars.catalog_query.trim().to_string());
            if self.chars.catalog_searched.is_none() && !self.chars.catalog_loading {
                self.start_catalog_search(None);
            } else if let Some(due) = self.chars.catalog_search_due {
                if Instant::now() >= due {
                    self.chars.catalog_search_due = None;
                    if self.chars.catalog_searched.as_ref() != Some(&wanted) || self.chars.catalog_error.is_some() {
                        self.start_catalog_search(None);
                    }
                }
            }
        }
        // Lists the tab needs.
        if signed_in {
            if self.chars.tab == Tab::Outfits && self.chars.outfits.is_none() {
                self.chars.outfits = Some(Vec::new());
                if let (Some(client), Some(uid)) = (self.game.account.shared_client(), me) {
                    let tx = self.chars.tx.clone();
                    #[cfg(not(target_arch = "wasm32"))]
                    std::thread::spawn(move || {
                        let r = client
                            .lock()
                            .map_err(|_| "account busy".to_string())
                            .and_then(|g| {
                                let c = g.as_ref().ok_or("signed out".to_string())?;
                                characters::outfits(&c.session, uid).map_err(|e| e.to_string())
                            });
                        let _ = tx.send(Msg::Outfits(r));
                    });
                    #[cfg(target_arch = "wasm32")]
                    {
                        let rctx = ctx.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let sess = client
                                .lock()
                                .map_err(|_| "account busy".to_string())
                                .and_then(|g| g.as_ref().map(|c| c.session.downloader()).ok_or("signed out".to_string()));
                            let r = match sess {
                                Ok(s) => characters::outfits(&s, uid).await,
                                Err(e) => Err(e),
                            };
                            let _ = tx.send(Msg::Outfits(r));
                            rctx.request_repaint();
                        });
                    }
                }
            }
            if self.chars.tab == Tab::Friends && self.chars.friends.is_none() {
                self.chars.friends = Some(Vec::new());
                if let (Some(client), Some(uid)) = (self.game.account.shared_client(), me) {
                    let tx = self.chars.tx.clone();
                    #[cfg(not(target_arch = "wasm32"))]
                    std::thread::spawn(move || {
                        let r = client
                            .lock()
                            .map_err(|_| "account busy".to_string())
                            .and_then(|g| {
                                let c = g.as_ref().ok_or("signed out".to_string())?;
                                characters::friends(&c.session, uid).map_err(|e| e.to_string())
                            });
                        let _ = tx.send(Msg::Friends(r));
                    });
                    #[cfg(target_arch = "wasm32")]
                    {
                        let rctx = ctx.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let sess = client
                                .lock()
                                .map_err(|_| "account busy".to_string())
                                .and_then(|g| g.as_ref().map(|c| c.session.downloader()).ok_or("signed out".to_string()));
                            let r = match sess {
                                Ok(s) => characters::friends(&s, uid).await,
                                Err(e) => Err(e),
                            };
                            let _ = tx.send(Msg::Friends(r));
                            rctx.request_repaint();
                        });
                    }
                }
            }
        }
        // Search after a short pause in typing.
        if let Some(due) = self.chars.search_due {
            if Instant::now() >= due {
                self.chars.search_due = None;
                let q = self.chars.query.trim().to_string();
                self.chars.searched = q.clone();
                if q.is_empty() {
                    self.chars.results = None;
                } else if let Some(client) = self.game.account.shared_client() {
                    self.chars.results = None;
                    let tx = self.chars.tx.clone();
                    #[cfg(not(target_arch = "wasm32"))]
                    std::thread::spawn(move || {
                        let r = client
                            .lock()
                            .map_err(|_| "account busy".to_string())
                            .and_then(|g| {
                                let c = g.as_ref().ok_or("signed out".to_string())?;
                                characters::search(&c.session, &q).map_err(|e| e.to_string())
                            });
                        let _ = tx.send(Msg::Search(q, r));
                    });
                    #[cfg(target_arch = "wasm32")]
                    {
                        let rctx = ctx.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let sess = client
                                .lock()
                                .map_err(|_| "account busy".to_string())
                                .and_then(|g| g.as_ref().map(|c| c.session.downloader()).ok_or("signed out".to_string()));
                            let r = match sess {
                                Ok(s) => characters::search(&s, &q).await,
                                Err(e) => Err(e),
                            };
                            let _ = tx.send(Msg::Search(q, r));
                            rctx.request_repaint();
                        });
                    }
                }
            }
        }

        let fem = self.chars.feminine;
        let presets: Vec<(Pick, String)> = PRESETS
            .iter()
            .map(|p| (Pick::Preset { key: p.0, outfit: if fem { p.3 } else { p.2 } }, "Preset".to_string()))
            .collect();
        let searching = !self.chars.searched.is_empty() || !self.chars.query.trim().is_empty();
        let people = |list: &Option<Vec<Person>>| -> Vec<(Pick, String)> {
            list.iter()
                .flatten()
                .map(|p| {
                    let shown = if p.display.is_empty() { p.name.clone() } else { p.display.clone() };
                    (Pick::User { id: p.id, name: shown }, format!("@{}", p.name))
                })
                .collect()
        };
        let shown: Vec<(Pick, String)> = if searching {
            people(&self.chars.results)
        } else {
            match self.chars.tab {
                Tab::Presets => {
                    let mut v = Vec::new();
                    if signed_in {
                        v.push((Pick::Me, "Signed in".to_string()));
                    }
                    v.push((Pick::Builtin, "Built-in".to_string()));
                    v.extend(presets.clone());
                    v
                }
                Tab::Outfits => self
                    .chars
                    .outfits
                    .iter()
                    .flatten()
                    .map(|o| (Pick::Outfit { id: o.id, name: o.name.clone() }, "Outfit".into()))
                    .collect(),
                Tab::Friends => people(&self.chars.friends),
                Tab::Customize => Vec::new(),
            }
        };
        let recent: Vec<(Pick, String)> = self.chars.recent.iter().map(|p| (p.clone(), "Recent".to_string())).collect();
        let mut vis: Vec<(Thumb, u64)> = Vec::new();

        let selected_rig = self.selected_rig();
        let worn_items: Vec<(Ref, &'static str, String)> = selected_rig
            .as_ref()
            .map(|(r, _, _)| worn_items_on_rig(&self.game.doc.dom, *r))
            .unwrap_or_default();

        let mut open = true;
        let mut act: Option<CardDo> = None;
        let mut cust_act: Option<CustomizeDo> = None;
        let embedded = embedded_ui.is_some();
        let draw_body = |ui: &mut egui::Ui,
                         chars: &mut CharBuilder,
                         act: &mut Option<CardDo>,
                         cust_act: &mut Option<CustomizeDo>,
                         vis: &mut Vec<(Thumb, u64)>| {
            if !embedded {
                ui.set_min_height(560.0);
            }
            let cb = chars;
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            // Top-level tabs (always visible so switching between rig insert & customization is one click).
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (t, icon, label) in [
                    (Tab::Presets, "user-square", "Presets"),
                    (Tab::Outfits, "shirt", "Outfits"),
                    (Tab::Friends, "users", "Friends"),
                    (Tab::Customize, "sparkles", "Customize"),
                ] {
                    if tab_button(ui, icon, label, cb.tab == t) {
                        cb.tab = t;
                    }
                }
            });
            ui.separator();

            if cb.tab == Tab::Customize {
                // Target rig banner + worn items summary.
                let has_rig = selected_rig.is_some();
                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(5.0)
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if let Some((rig_ref, rig_name, is_r15)) = &selected_rig {
                                let badge = if *is_r15 { "R15" } else { "R6" };
                                ui.label(egui::RichText::new("Rig:").color(theme::text_dim()).size(12.0));
                                ui.label(egui::RichText::new(rig_name).strong().size(12.0));
                                ui.label(egui::RichText::new(badge).color(theme::accent()).size(11.0));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if !worn_items.is_empty() {
                                        if ui
                                            .small_button("Clear")
                                            .on_hover_text("Remove all clothing and accessories from this rig (Ctrl+Z undoes)")
                                            .clicked()
                                        {
                                            *cust_act = Some(CustomizeDo::ClearAllWorn(*rig_ref));
                                        }
                                        let arrow = if cb.worn_expanded { "▾" } else { "▸" };
                                        if ui
                                            .small_button(format!("Worn ({}) {arrow}", worn_items.len()))
                                            .on_hover_text("Show or hide items currently worn by this rig")
                                            .clicked()
                                        {
                                            cb.worn_expanded = !cb.worn_expanded;
                                        }
                                    } else {
                                        ui.label(egui::RichText::new("No items worn").color(theme::text_dim()).size(11.0));
                                    }
                                });
                            } else {
                                ui.label(
                                    egui::RichText::new("Select a rig to customize")
                                        .color(theme::text_dim())
                                        .size(12.0),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui
                                        .small_button("+ Block Rig")
                                        .on_hover_text("Insert a block rig and select it so you can customize it right away")
                                        .clicked()
                                    {
                                        *cust_act = Some(CustomizeDo::InsertStarterRig);
                                    }
                                });
                            }
                        });
                        if has_rig && cb.worn_expanded && !worn_items.is_empty() {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                for (item_ref, slot, item_name) in &worn_items {
                                    let short_name = if item_name.chars().count() > 16 {
                                        format!("{}…", item_name.chars().take(15).collect::<String>())
                                    } else {
                                        item_name.clone()
                                    };
                                    let btn = egui::Button::new(
                                        egui::RichText::new(format!("{slot}: {short_name}  ×")).size(11.0),
                                    )
                                    .fill(theme::panel_alt())
                                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                                    .corner_radius(4.0);
                                    if ui
                                        .add(btn)
                                        .on_hover_text(format!("Remove {item_name} ({slot}) · Ctrl+Z undoes"))
                                        .clicked()
                                    {
                                        *cust_act = Some(CustomizeDo::RemoveWorn(*item_ref));
                                    }
                                }
                            });
                        }
                    });

                // Category dropdown + AutoReplace toggle.
                ui.horizontal_wrapped(|ui| {
                    let prev_cat = cb.catalog_category;
                    egui::ComboBox::from_id_salt("char-catalog-category")
                        .selected_text(cb.catalog_category.label())
                        .width((ui.available_width() - 118.0).clamp(140.0, 230.0))
                        .show_ui(ui, |ui| {
                            for &cat in CatalogCategory::ALL {
                                ui.selectable_value(&mut cb.catalog_category, cat, cat.label());
                            }
                        });
                    if cb.catalog_category != prev_cat {
                        cb.catalog_search_due = Some(Instant::now());
                    }
                    ui.checkbox(&mut cb.auto_replace, "AutoReplace").on_hover_text(
                        "Automatically replace existing clothing or accessories of the same type on the selected rig (uncheck to stack)",
                    );
                });

                // Catalog keyword / asset ID search bar.
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::hover());
                    ui.painter().rect_filled(r, 5.0, theme::panel_dark());
                    ui.painter().rect_stroke(r, 5.0, egui::Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
                    rustudio_engine::ti::paint(
                        ui.painter(),
                        Rect::from_center_size(egui::pos2(r.min.x + 15.0, r.center().y), Vec2::splat(15.0)),
                        "search",
                        theme::text_dim(),
                    );
                    let edit = egui::TextEdit::singleline(&mut cb.catalog_query)
                        .hint_text("Keyword search or paste asset ID…")
                        .frame(egui::Frame::NONE)
                        .desired_width(r.width() - 60.0);
                    let resp = ui.put(
                        Rect::from_min_max(egui::pos2(r.min.x + 28.0, r.min.y + 4.0), egui::pos2(r.max.x - 28.0, r.max.y - 4.0)),
                        edit,
                    );
                    if resp.changed() {
                        cb.catalog_search_due = Some(Instant::now() + Duration::from_millis(450));
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        cb.catalog_search_due = Some(Instant::now());
                    }
                    if !cb.catalog_query.is_empty() {
                        let x = Rect::from_center_size(egui::pos2(r.max.x - 14.0, r.center().y), Vec2::splat(18.0));
                        let xr = ui.interact(x, ui.id().with("char-catalog-clear"), Sense::click());
                        rustudio_engine::ti::paint(
                            ui.painter(),
                            x.shrink(2.0),
                            "x",
                            if xr.hovered() { theme::text() } else { theme::text_dim() },
                        );
                        if xr.clicked() {
                            cb.catalog_query.clear();
                            cb.catalog_search_due = Some(Instant::now());
                        }
                    }
                });

                ui.separator();
                let min_list_h = if embedded { 96.0 } else { 320.0 };
                let footer_h = if cb.status.is_some() { 26.0 } else { 4.0 };
                let list_h = (ui.available_height() - footer_h).max(min_list_h);
                egui::ScrollArea::vertical()
                    .id_salt("char-catalog-scroll")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if cb.catalog_loading && cb.catalog_items.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(14.0).color(theme::text_dim()));
                                ui.label(egui::RichText::new("Searching Roblox catalog…").color(theme::text_dim()));
                            });
                        } else if let Some(err) = cb.catalog_error.clone() {
                            ui.label(egui::RichText::new(err).color(theme::text_dim()).size(12.0));
                            if ui.button("Retry").clicked() {
                                *cust_act = Some(CustomizeDo::RetrySearch);
                            }
                        } else if cb.catalog_items.is_empty() {
                            ui.label(
                                egui::RichText::new("No catalog items found for this query.")
                                    .color(theme::text_dim()),
                            );
                        } else {
                            cb.catalog_grid(ui, has_rig, cust_act, vis);
                            if cb.catalog_next_cursor.is_some() {
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if cb.catalog_loading_more {
                                        ui.add(egui::Spinner::new().size(14.0).color(theme::text_dim()));
                                        ui.label(egui::RichText::new("Loading more…").color(theme::text_dim()));
                                    } else if ui.button("Load more").clicked() {
                                        *cust_act = Some(CustomizeDo::LoadMore);
                                    }
                                });
                            }
                        }
                    });

                if let Some((_, s)) = &cb.status {
                    let busy = !cb.catalog_equipping.is_empty();
                    ui.horizontal(|ui| {
                        if busy {
                            ui.add(egui::Spinner::new().size(12.0).color(theme::text_dim()));
                        }
                        ui.label(egui::RichText::new(s).color(theme::text_dim()).size(11.5));
                    });
                }
                return;
            }

            // Rig and body.
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Rig").color(theme::text_dim()));
                segmented(ui, &mut cb.rig, &[(RigType::R15, "R15"), (RigType::R6, "R6")]);
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Body").color(theme::text_dim()));
                segmented(ui, &mut cb.feminine, &[(false, "Masculine"), (true, "Feminine")]);
            });
            // Search.
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::hover());
                ui.painter().rect_filled(r, 5.0, theme::panel_dark());
                ui.painter().rect_stroke(r, 5.0, egui::Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
                rustudio_engine::ti::paint(ui.painter(), Rect::from_center_size(egui::pos2(r.min.x + 15.0, r.center().y), Vec2::splat(15.0)), "search", theme::text_dim());
                let edit = egui::TextEdit::singleline(&mut cb.query)
                    .hint_text("Find a player by name or id")
                    .frame(egui::Frame::NONE)
                    .desired_width(r.width() - 60.0);
                let resp = ui.put(Rect::from_min_max(egui::pos2(r.min.x + 28.0, r.min.y + 4.0), egui::pos2(r.max.x - 28.0, r.max.y - 4.0)), edit);
                if resp.changed() {
                    cb.search_due = Some(Instant::now() + Duration::from_millis(450));
                }
                if !cb.query.is_empty() {
                    let x = Rect::from_center_size(egui::pos2(r.max.x - 14.0, r.center().y), Vec2::splat(18.0));
                    let xr = ui.interact(x, ui.id().with("char-search-clear"), Sense::click());
                    rustudio_engine::ti::paint(ui.painter(), x.shrink(2.0), "x", if xr.hovered() { theme::text() } else { theme::text_dim() });
                    if xr.clicked() {
                        cb.query.clear();
                        cb.searched.clear();
                        cb.results = None;
                        cb.search_due = None;
                    }
                }
            });
            if searching {
                ui.label(egui::RichText::new(format!("Players matching \"{}\"", cb.query.trim())).color(theme::text_dim()));
            }
            ui.separator();
            let min_list_h = if embedded { 96.0 } else { 280.0 };
            let list_h = (ui.available_height() - 165.0).max(min_list_h);
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                if !recent.is_empty() && !searching && cb.tab == Tab::Presets {
                    ui.label(egui::RichText::new("Recent").color(theme::text_dim()).size(11.5));
                    cb.grid(ui, &recent, me, act, vis);
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Presets").color(theme::text_dim()).size(11.5));
                }
                let loading = if searching {
                    cb.results.is_none()
                } else {
                    match cb.tab {
                        Tab::Outfits => cb.outfits.as_ref().is_some_and(|l| l.is_empty()) && signed_in && cb.status.is_none(),
                        Tab::Friends => cb.friends.as_ref().is_some_and(|l| l.is_empty()) && signed_in && cb.status.is_none(),
                        Tab::Presets | Tab::Customize => false,
                    }
                };
                if !signed_in && (searching || cb.tab != Tab::Presets) {
                    ui.label(egui::RichText::new("Sign in (top right) to see outfits, friends and other players.").color(theme::text_dim()));
                } else if shown.is_empty() && loading {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(theme::text_dim()));
                        ui.label(egui::RichText::new("Loading…").color(theme::text_dim()));
                    });
                } else if shown.is_empty() {
                    ui.label(egui::RichText::new(if searching { "No players found" } else { "Nothing here yet" }).color(theme::text_dim()));
                } else {
                    cb.grid(ui, &shown, me, act, vis);
                }
            });
            ui.separator();
            // Options.
            egui::Grid::new("char-opts").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                ui.checkbox(&mut cb.anchored, "Anchored").on_hover_text("Anchor the HumanoidRootPart so the rig stays put (Studio's rigs)");
                ui.checkbox(&mut cb.clothing, "Clothing & accessories");
                ui.end_row();
                ui.checkbox(&mut cb.real_colors, "Outfit skin colours").on_hover_text("Presets keep their own skin tones instead of Studio's grey");
                ui.checkbox(&mut cb.animate, "Animate script").on_hover_text("Add Roblox's Animate and Health scripts, with the outfit's animation packs (R15)");
                ui.end_row();
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Insert as").color(theme::text_dim()));
                segmented(ui, &mut cb.target, &[(Target::Workspace, "Rig in Workspace"), (Target::StarterCharacter, "StarterCharacter")]);
            });
            if cb.target == Target::Workspace {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Name").color(theme::text_dim()));
                    ui.add(egui::TextEdit::singleline(&mut cb.name).hint_text("Automatic").desired_width(ui.available_width()));
                });
            } else {
                ui.label(
                    egui::RichText::new("Replaces StarterPlayer.StarterCharacter; Play spawns it instead of the avatar.")
                        .color(theme::text_dim())
                        .size(11.5),
                );
            }
            if let Some((_, s)) = &cb.status {
                let busy = !cb.building.is_empty();
                ui.horizontal(|ui| {
                    if busy {
                        ui.add(egui::Spinner::new().size(12.0).color(theme::text_dim()));
                    }
                    ui.label(egui::RichText::new(s).color(theme::text_dim()).size(11.5));
                });
            }
        };

        if let Some(ui) = embedded_ui {
            draw_body(ui, &mut self.chars, &mut act, &mut cust_act, &mut vis);
        } else {
            let anchor = self.ui_rects.get("avatar.character").or(self.ui_rects.get("home.character")).copied();
            let mut win = egui::Window::new("Characters")
                .id(egui::Id::new("character_builder"))
                .open(&mut open)
                .default_width(372.0)
                .default_height(560.0)
                .min_width(372.0)
                .resizable(true)
                .collapsible(false);
            if let Some(a) = anchor {
                win = win.default_pos(egui::pos2(a.min.x, a.max.y + 6.0));
            }
            win.show(ctx, |ui| {
                draw_body(ui, &mut self.chars, &mut act, &mut cust_act, &mut vis);
            });
            if !open {
                self.chars.open = false;
            }
        }
        self.chars.want_thumbs(vis);
        match act {
            Some(CardDo::Insert(p)) => self.pick_character(p),
            Some(CardDo::InsertAs(p, t)) => {
                self.chars.target = t;
                self.pick_character(p);
            }
            Some(CardDo::Rebuild(p)) => {
                self.chars.looks.remove(&p);
                self.build_character(p);
            }
            None => {}
        }
        match cust_act {
            Some(CustomizeDo::Equip { item, replace }) => {
                if let Some((rig_ref, _, _)) = selected_rig {
                    self.request_equip_catalog_item(rig_ref, item, replace);
                } else {
                    self.chars.status = Some((
                        false,
                        "Select a rig in the viewport or Explorer first (or click + Block Rig)".into(),
                    ));
                }
            }
            Some(CustomizeDo::RemoveWorn(item_ref)) => {
                if self.game.play.is_some() {
                    self.warn("Stop the playtest to customize a rig");
                } else if self.game.doc.exists(item_ref) {
                    let parent = self.game.doc.dom.get_by_ref(item_ref).map(|i| i.parent());
                    let name = self.game.doc.dom.get_by_ref(item_ref).map(|i| i.name.clone()).unwrap_or_default();
                    self.game.doc.remove(&[item_ref]);
                    if let Some(p) = parent.filter(|&p| self.game.doc.exists(p)) {
                        self.game.doc.mark_tree(p);
                    }
                    self.chars.status = Some((false, format!("Removed \"{name}\" · Ctrl+Z undoes")));
                }
            }
            Some(CustomizeDo::ClearAllWorn(rig_ref)) => {
                if self.game.play.is_some() {
                    self.warn("Stop the playtest to customize a rig");
                } else if self.game.doc.exists(rig_ref) {
                    let refs: Vec<Ref> = worn_items_on_rig(&self.game.doc.dom, rig_ref)
                        .into_iter()
                        .map(|(r, _, _)| r)
                        .collect();
                    if !refs.is_empty() {
                        let n = self.game.doc.remove(&refs);
                        self.game.doc.mark_tree(rig_ref);
                        self.chars.status = Some((false, format!("Cleared {n} worn item{} · Ctrl+Z undoes", if n == 1 { "" } else { "s" })));
                    }
                }
            }
            Some(CustomizeDo::InsertStarterRig) => {
                self.pick_character(Pick::Builtin);
            }
            Some(CustomizeDo::LoadMore) => {
                if !self.chars.catalog_loading_more {
                    if let Some(cursor) = self.chars.catalog_next_cursor.clone() {
                        self.start_catalog_search(Some(cursor));
                    }
                }
            }
            Some(CustomizeDo::RetrySearch) => {
                let key = (self.chars.catalog_category, self.chars.catalog_query.trim().to_string());
                self.chars.catalog_cache.remove(&key);
                self.start_catalog_search(None);
            }
            None => {}
        }
    }
}

/// Finds the rig (`Model` with a direct `Humanoid` child) for the current
/// document selection, walking up from any selected descendant part or accessory.
fn selected_rig_in_doc(d: &doc::Document) -> Option<(Ref, String, bool)> {
    let has_humanoid = |m: Ref| -> bool {
        d.dom
            .get_by_ref(m)
            .is_some_and(|i| i.class == "Model" && i.children().iter().any(|c| d.dom.get_by_ref(*c).is_some_and(|ch| ch.class == "Humanoid")))
    };
    for &sel in &d.selection {
        let mut cur = sel;
        while cur.is_some() {
            if has_humanoid(cur) {
                let name = d.dom.get_by_ref(cur).map(|i| i.name.clone()).unwrap_or_else(|| "Rig".into());
                let is_r15 = d.find_named(cur, "UpperTorso").is_some();
                return Some((cur, name, is_r15));
            }
            cur = d.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
    }
    None
}

/// Classifies a direct child of a rig into its AutoReplace slot and short display label.
fn classify_worn_item(dom: &WeakDom, r: Ref) -> Option<(RigSlot, &'static str)> {
    let inst = dom.get_by_ref(r)?;
    match inst.class.as_str() {
        "Shirt" => return Some((RigSlot::ClassicShirt, "Shirt")),
        "Pants" => return Some((RigSlot::ClassicPants, "Pants")),
        "ShirtGraphic" => return Some((RigSlot::ClassicTShirt, "T-Shirt")),
        _ => {}
    }
    if !doc::is_a(&inst.class, "Accoutrement") {
        return None;
    }
    // 1. Explicit Accessory.AccessoryType enum (when non-Unknown).
    if let Some(Variant::Enum(e)) = inst.properties.get(&ustr("AccessoryType")) {
        let v = e.to_u32();
        if v != 0 {
            if let Some(name) = doc::enum_item_name("AccessoryType", v) {
                if let Some(cat) = CatalogCategory::from_accessory_type_name(&name) {
                    return Some((RigSlot::Accessory(cat), cat.short_slot()));
                }
            }
        }
    }
    // 2. Fallback: Attachment name inside Handle.
    if let Some(handle) = inst
        .children()
        .iter()
        .copied()
        .find(|c| dom.get_by_ref(*c).is_some_and(|i| i.name == "Handle" && doc::is_a(&i.class, "BasePart")))
    {
        if let Some(h) = dom.get_by_ref(handle) {
            for &c in h.children() {
                let Some(att) = dom.get_by_ref(c) else { continue };
                if att.class != "Attachment" {
                    continue;
                }
                let cat = match att.name.as_str() {
                    "HairAttachment" => Some(CatalogCategory::HairAccessory),
                    "HatAttachment" => Some(CatalogCategory::Hat),
                    "FaceFrontAttachment" | "FaceCenterAttachment" => Some(CatalogCategory::FaceAccessory),
                    "NeckAttachment" => Some(CatalogCategory::NeckAccessory),
                    "LeftShoulderAttachment"
                    | "RightShoulderAttachment"
                    | "LeftCollarAttachment"
                    | "RightCollarAttachment" => Some(CatalogCategory::ShoulderAccessory),
                    "BodyFrontAttachment" => Some(CatalogCategory::FrontAccessory),
                    "BodyBackAttachment" => Some(CatalogCategory::BackAccessory),
                    "WaistFrontAttachment" | "WaistBackAttachment" | "WaistCenterAttachment" => {
                        Some(CatalogCategory::WaistAccessory)
                    }
                    _ => None,
                };
                if let Some(cat) = cat {
                    return Some((RigSlot::Accessory(cat), cat.short_slot()));
                }
            }
        }
    }
    // 3. Legacy Hat / untyped Accoutrement defaults to Hat.
    Some((RigSlot::Accessory(CatalogCategory::Hat), CatalogCategory::Hat.short_slot()))
}

/// Lists clothing and accessories currently worn directly under `rig`.
fn worn_items_on_rig(dom: &WeakDom, rig: Ref) -> Vec<(Ref, &'static str, String)> {
    let Some(m) = dom.get_by_ref(rig) else { return Vec::new() };
    let mut out = Vec::new();
    for &c in m.children() {
        if let Some((_, slot)) = classify_worn_item(dom, c) {
            let name = dom.get_by_ref(c).map(|i| i.name.clone()).unwrap_or_default();
            out.push((c, slot, name));
        }
    }
    out
}

fn content_of_dom(dom: &WeakDom, class: &str, prop: &str) -> Option<String> {
    let i = dom.descendants().find(|i| i.class == class)?;
    std::iter::once(prop)
        .chain(doc::content_twin(prop))
        .find_map(|name| match i.properties.get(&ustr(name)) {
            Some(Variant::ContentId(c)) => Some(c.as_str().to_string()),
            Some(Variant::Content(c)) => c.as_uri().map(str::to_string),
            Some(Variant::String(s)) => Some(s.clone()),
            _ => None,
        })
        .filter(|s| !s.is_empty())
}

fn collect_asset_uris(dom: &WeakDom, out: &mut Vec<String>) {
    for inst in dom.descendants() {
        for prop in [
            "MeshId",
            "MeshContent",
            "TextureID",
            "TextureId",
            "Texture",
            "TextureContent",
            "ColorMap",
            "ColorMapContent",
            "NormalMap",
            "NormalMapContent",
            "RoughnessMap",
            "RoughnessMapContent",
            "MetalnessMap",
            "MetalnessMapContent",
            "EmissiveMaskContent",
            "TexturePack",
            "TexturePackContent",
            "ShirtTemplate",
            "PantsTemplate",
            "Graphic",
            "ReferenceMeshContent",
            "CageMeshContent",
        ] {
            if let Some(v) = inst.properties.get(&ustr(prop)) {
                let s = match v {
                    Variant::ContentId(c) => Some(c.as_str()),
                    Variant::Content(c) => c.as_uri(),
                    Variant::String(s) => Some(s.as_str()),
                    _ => None,
                };
                if let Some(uri) = s.filter(|s| !s.is_empty()) {
                    out.push(uri.to_string());
                }
            }
        }
    }
}

/// Decodes a downloaded catalog asset and equips it onto `rig` as a single
/// undoable step (`replace_instances`), optionally AutoReplacing conflicting
/// items of the same slot, and welding accessories onto the rig's current pose.
fn equip_catalog_bytes_on_doc(
    d: &mut doc::Document,
    rig: Ref,
    item: &CatalogItem,
    bytes: &[u8],
    replace: bool,
) -> Result<(Vec<Ref>, Vec<String>), String> {
    if !d.exists(rig) {
        return Err("Selected rig no longer exists".into());
    }
    let mut sub = doc::Document::decode(bytes)?;
    let mut prefetch = Vec::new();
    collect_asset_uris(&sub, &mut prefetch);
    prefetch.sort();
    prefetch.dedup();

    // Infer classic clothing / face either from item.asset_type or decoded DOM class.
    let effective_type = if item.asset_type != 0 {
        item.asset_type
    } else if sub.descendants().any(|i| doc::is_a(&i.class, "Accoutrement")) {
        8
    } else if sub.descendants().any(|i| i.class == "Shirt") {
        11
    } else if sub.descendants().any(|i| i.class == "Pants") {
        12
    } else if sub.descendants().any(|i| i.class == "ShirtGraphic") {
        2
    } else if sub.descendants().any(|i| i.class == "Decal") {
        18
    } else {
        0
    };

    let label = format!("Equip {}", item.name);

    // Classic Shirt / Pants / T-Shirt.
    if let Some((class, prop)) = match effective_type {
        11 => Some(("Shirt", "ShirtTemplate")),
        12 => Some(("Pants", "PantsTemplate")),
        2 => Some(("ShirtGraphic", "Graphic")),
        _ => None,
    } {
        let uri = content_of_dom(&sub, class, prop)
            .ok_or_else(|| format!("Asset does not contain a {class}.{prop}"))?;
        let to_remove: Vec<Ref> = if replace {
            d.dom
                .get_by_ref(rig)
                .map(|m| m.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == class))
                .collect()
        } else {
            Vec::new()
        };
        let builder = InstanceBuilder::new(class)
            .with_name(class)
            .with_property(prop, ContentId::from(uri));
        let created = d.replace_instances(&label, &to_remove, vec![(rig, builder)], Vec::new());
        d.mark_tree(rig);
        return Ok((created, prefetch));
    }

    // Classic Face (when equipped by direct asset ID).
    if effective_type == 18 {
        let uri = content_of_dom(&sub, "Decal", "Texture")
            .ok_or_else(|| "Asset does not contain a face Decal.Texture".to_string())?;
        let head = d
            .find_named(rig, "Head")
            .ok_or_else(|| "Selected rig has no Head part".to_string())?;
        let to_remove: Vec<Ref> = if replace {
            d.dom
                .get_by_ref(head)
                .map(|h| h.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Decal" && i.name == "face"))
                .collect()
        } else {
            Vec::new()
        };
        let builder = InstanceBuilder::new("Decal")
            .with_name("face")
            .with_property("Texture", Content::from(uri))
            .with_property("Face", Enum::from_u32(5));
        let created = d.replace_instances(&label, &to_remove, vec![(head, builder)], Vec::new());
        d.mark_tree(rig);
        return Ok((created, prefetch));
    }

    // Accessories (rigid & 3D layered clothing).
    let mut acc_roots: Vec<Ref> = sub
        .root()
        .children()
        .iter()
        .copied()
        .filter(|r| sub.get_by_ref(*r).is_some_and(|i| doc::is_a(&i.class, "Accoutrement")))
        .collect();
    if acc_roots.is_empty() {
        // Some packaged assets wrap the Accessory inside a top-level Model/Folder.
        let top = sub.root().children().to_vec();
        for t in top {
            if let Some(inst) = sub.get_by_ref(t) {
                for &c in inst.children() {
                    if sub.get_by_ref(c).is_some_and(|i| doc::is_a(&i.class, "Accoutrement")) {
                        acc_roots.push(c);
                    }
                }
            }
        }
    }
    if acc_roots.is_empty() {
        return Err("Asset does not contain an Accessory or classic clothing item".into());
    }

    let known_cat = CatalogCategory::from_asset_type(effective_type)
        .filter(|c| c.accessory_type_name().is_some());
    let first_slot = known_cat
        .map(RigSlot::Accessory)
        .or_else(|| classify_worn_item(&sub, acc_roots[0]).map(|(s, _)| s))
        .unwrap_or(RigSlot::Accessory(CatalogCategory::Hat));
    let known_acc_type_enum = match first_slot {
        RigSlot::Accessory(cat) => cat
            .accessory_type_name()
            .and_then(|n| doc::enum_item_value("AccessoryType", n)),
        _ => None,
    };

    // Build a clean WeakDom containing only the prepared Accoutrement roots.
    let mut clean = WeakDom::new(InstanceBuilder::new("DataModel"));
    let clean_root = clean.root_ref();
    for acc_r in acc_roots {
        // Normalize BaseParts & remove stale welds on Handle before welding to this rig.
        let parts: Vec<Ref> = sub
            .descendants_of(acc_r)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        for p in parts {
            if let Some(i) = sub.get_by_ref_mut(p) {
                i.properties.insert(ustr("Anchored"), Variant::Bool(false));
                i.properties.insert(ustr("CanCollide"), Variant::Bool(false));
                i.properties.insert(ustr("Locked"), Variant::Bool(false));
            }
        }
        let stale_welds: Vec<Ref> = sub
            .descendants_of(acc_r)
            .filter(|i| matches!(i.name.as_str(), "AccessoryWeld" | "AccessoryRigidConstraint"))
            .map(|i| i.referent())
            .collect();
        for w in stale_welds {
            if sub.get_by_ref(w).is_some() {
                sub.destroy(w);
            }
        }
        if let Some(acc_inst) = sub.get_by_ref_mut(acc_r) {
            if let Some(ev) = known_acc_type_enum {
                let is_unknown = match acc_inst.properties.get(&ustr("AccessoryType")) {
                    Some(Variant::Enum(e)) => e.to_u32() == 0,
                    _ => true,
                };
                if is_unknown {
                    acc_inst
                        .properties
                        .insert(ustr("AccessoryType"), Variant::Enum(Enum::from_u32(ev)));
                }
            }
            if acc_inst.name.trim().is_empty() || acc_inst.name == "Accessory" {
                acc_inst.name = item.name.clone();
            }
        }
        sub.transfer(acc_r, &mut clean, clean_root);
    }

    let to_remove: Vec<Ref> = if replace {
        d.dom
            .get_by_ref(rig)
            .map(|m| m.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|c| classify_worn_item(&d.dom, *c).is_some_and(|(s, _)| s == first_slot))
            .collect()
    } else {
        Vec::new()
    };

    let created = d.replace_instances(&label, &to_remove, Vec::new(), vec![(rig, clean)]);
    d.strip_cloned_ids(&created);
    d.renew_script_guids(&created);

    // Weld each added accessory onto this rig's current pose, also shifting any
    // secondary parts inside multi-part accessories by the Handle's delta.
    for &acc_ref in &created {
        let handle = d
            .dom
            .get_by_ref(acc_ref)
            .and_then(|a| {
                a.children()
                    .iter()
                    .copied()
                    .find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.name == "Handle" && doc::is_a(&i.class, "BasePart")))
            });
        let old_handle_cf = handle.and_then(|h| {
            match d.dom.get_by_ref(h).and_then(|i| i.properties.get(&ustr("CFrame"))) {
                Some(Variant::CFrame(cf)) => Some(rustudio_core::math::Xform::from_cframe(cf)),
                _ => None,
            }
        });
        avatar::weld_accessory(&mut d.dom, rig, acc_ref);
        if let (Some(h), Some(old_xf)) = (handle, old_handle_cf) {
            if let Some(Variant::CFrame(new_cf)) = d.dom.get_by_ref(h).and_then(|i| i.properties.get(&ustr("CFrame"))) {
                let new_xf = rustudio_core::math::Xform::from_cframe(new_cf);
                let delta_rot = new_xf.rot * old_xf.rot.transpose();
                let extra_parts: Vec<Ref> = d
                    .dom
                    .descendants_of(acc_ref)
                    .filter(|i| i.referent() != h && doc::is_a(&i.class, "BasePart"))
                    .map(|i| i.referent())
                    .collect();
                for p in extra_parts {
                    if let Some(Variant::CFrame(pcf)) = d.dom.get_by_ref(p).and_then(|i| i.properties.get(&ustr("CFrame"))).cloned() {
                        let pxf = rustudio_core::math::Xform::from_cframe(&pcf);
                        let moved = rustudio_core::math::Xform {
                            pos: new_xf.pos + delta_rot * (pxf.pos - old_xf.pos),
                            rot: delta_rot * pxf.rot,
                        };
                        if let Some(i) = d.dom.get_by_ref_mut(p) {
                            i.properties.insert(ustr("CFrame"), Variant::CFrame(moved.to_cframe()));
                        }
                    }
                }
            }
        }
        fix_color_types(d, acc_ref);
    }
    d.mark_tree(rig);
    Ok((created, prefetch))
}

/// Moves a model so its feet stand on `ground` (its root over it), turned
/// `yaw` radians about Y from the rig's built facing.
fn place_model(d: &mut doc::Document, m: Ref, ground: glam::Vec3, yaw: f32) {
    use rustudio_core::math::Xform;
    let parts: Vec<Ref> = d.dom.descendants_of(m).filter(|i| doc::is_a(&i.class, "BasePart")).map(|i| i.referent()).collect();
    let xf = |d: &doc::Document, r: Ref| match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("CFrame"))) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    };
    let root = d.find_named(m, "HumanoidRootPart").and_then(|h| xf(d, h)).map(|x| x.pos).unwrap_or(glam::Vec3::ZERO);
    // Lowest point of the body (axis-aligned parts at build time).
    let mut min_y = f32::MAX;
    for p in &parts {
        let (Some(x), Some(Variant::Vector3(s))) = (xf(d, *p), d.dom.get_by_ref(*p).and_then(|i| i.properties.get(&ustr("Size")).cloned())) else {
            continue;
        };
        let half = glam::Vec3::new(s.x, s.y, s.z) * 0.5;
        let ext = (x.rot.x_axis * half.x).abs() + (x.rot.y_axis * half.y).abs() + (x.rot.z_axis * half.z).abs();
        min_y = min_y.min(x.pos.y - ext.y);
    }
    if min_y == f32::MAX {
        min_y = root.y;
    }
    // Turn about Y so the root's front (its -Z) looks along (cos yaw, 0,
    // sin yaw); R6 and R15 templates are built facing different ways.
    let front = d
        .find_named(m, "HumanoidRootPart")
        .and_then(|h| xf(d, h))
        .map(|x| -x.rot.z_axis)
        .unwrap_or(glam::Vec3::NEG_Z);
    let now = front.z.atan2(front.x);
    let turn = glam::Mat3::from_rotation_y(now - yaw);
    let to = glam::Vec3::new(ground.x, ground.y + (root.y - min_y), ground.z);
    for p in parts {
        let Some(x) = xf(d, p) else { continue };
        let nx = Xform { pos: to + turn * (x.pos - root), rot: turn * x.rot };
        if let Some(i) = d.dom.get_by_ref_mut(p) {
            i.properties.insert(ustr("CFrame"), Variant::CFrame(nx.to_cframe()));
        }
    }
}

/// Color3 properties the rig builder stored as Color3uint8 (BodyColors'
/// HeadColor3 …) become Color3, so the model encodes.
fn fix_color_types(d: &mut doc::Document, m: Ref) {
    use rbx_reflection::{DataType, PropertyDescriptor};
    let db = doc::db();
    let refs: Vec<Ref> = std::iter::once(m).chain(d.dom.descendants_of(m).map(|i| i.referent())).collect();
    for r in refs {
        let Some(i) = d.dom.get_by_ref_mut(r) else { continue };
        let Some(desc) = db.classes.get(i.class.as_str()) else { continue };
        let wants_color3 = |name: &str| {
            db.superclasses_iter(desc).find_map(|c| c.properties.get(name)).is_some_and(|p: &PropertyDescriptor| {
                matches!(p.data_type, DataType::Value(rbx_dom_weak::types::VariantType::Color3))
            })
        };
        let fix: Vec<(rbx_dom_weak::Ustr, Variant)> = i
            .properties
            .iter()
            .filter_map(|(k, v)| match v {
                Variant::Color3uint8(c) if wants_color3(k.as_str()) => Some((
                    *k,
                    Variant::Color3(rbx_dom_weak::types::Color3::new(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0)),
                )),
                _ => None,
            })
            .collect();
        for (k, v) in fix {
            i.properties.insert(k, v);
        }
    }
}

/// Places every part from the HumanoidRootPart outwards through its joints
/// in the rest pose: Part1 = Part0 · C0 · C1⁻¹ (Motor6D, Weld, ManualWeld,
/// Snap, Glue), either way round, each part once.
fn solve_rest_pose(d: &mut doc::Document, m: Ref) {
    use rustudio_core::math::Xform;
    use std::collections::{HashMap, HashSet, VecDeque};
    let cf = |d: &doc::Document, r: Ref, k: &str| match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr(k))) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    };
    let refp = |d: &doc::Document, r: Ref, k: &str| match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr(k))) {
        Some(Variant::Ref(x)) if x.is_some() => Some(*x),
        _ => None,
    };
    let mul = |a: &Xform, b: &Xform| Xform { pos: a.apply(b.pos), rot: a.rot * b.rot };
    let Some(root) = d.find_named(m, "HumanoidRootPart") else { return };
    let Some(root_xf) = cf(d, root, "CFrame") else { return };
    // part → [(other part, other = this · off)]
    let mut links: HashMap<Ref, Vec<(Ref, Xform)>> = HashMap::new();
    let joints: Vec<Ref> = d
        .dom
        .descendants_of(m)
        .filter(|i| matches!(i.class.as_str(), "Motor6D" | "Weld" | "ManualWeld" | "Snap" | "Glue" | "Motor"))
        .map(|i| i.referent())
        .collect();
    for j in joints {
        let (Some(p0), Some(p1), Some(c0), Some(c1)) = (refp(d, j, "Part0"), refp(d, j, "Part1"), cf(d, j, "C0"), cf(d, j, "C1")) else {
            continue;
        };
        let off = mul(&c0, &c1.inverse());
        links.entry(p0).or_default().push((p1, off));
        links.entry(p1).or_default().push((p0, off.inverse()));
    }
    let mut placed: HashMap<Ref, Xform> = HashMap::new();
    placed.insert(root, root_xf);
    let mut seen = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    while let Some(p) = queue.pop_front() {
        let here = placed[&p];
        for (other, off) in links.get(&p).cloned().unwrap_or_default() {
            if seen.insert(other) {
                placed.insert(other, mul(&here, &off));
                queue.push_back(other);
            }
        }
    }
    for (p, xf) in placed {
        if let Some(i) = d.dom.get_by_ref_mut(p) {
            i.properties.insert(ustr("CFrame"), Variant::CFrame(xf.to_cframe()));
        }
    }
}

/// Async browser (`wasm32`) Roblox character / outfit / thumbnail / avatar-asset
/// loader using `rustudio_account`'s existing same-origin `/__rbx/` fetch bridge.
#[cfg(target_arch = "wasm32")]
mod web_characters {
    use std::collections::HashSet;

    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::{ustr, WeakDom};
    use rustudio_account::avatar::AvatarInfo;
    use rustudio_account::session::Session;
    use rustudio_account::web::web_http;
    use rustudio_core::doc;
    use rustudio_engine::avatar::{self, AvatarLook};
    use rustudio_engine::rig::{BodyColors, Scales};

    #[derive(Debug, Clone)]
    pub struct Person {
        pub id: u64,
        pub name: String,
        pub display: String,
    }

    #[derive(Debug, Clone)]
    pub struct Outfit {
        pub id: u64,
        pub name: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CatalogItem {
        pub id: u64,
        pub name: String,
        pub creator: String,
        pub asset_type: u32,
    }

    #[derive(Debug, Clone, Default)]
    pub struct CatalogPage {
        pub items: Vec<CatalogItem>,
        pub next_cursor: Option<String>,
    }

    fn percent_encode(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    pub fn parse_catalog_asset_id(query: &str) -> Option<u64> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if let Ok(id) = q.parse::<u64>() {
            return (id > 0).then_some(id);
        }
        if let Some(rest) = q.strip_prefix("rbxassetid://") {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            return digits.parse::<u64>().ok().filter(|&id| id > 0);
        }
        for marker in ["/catalog/", "/library/", "/asset/?id=", "id="] {
            if let Some(idx) = q.find(marker) {
                let rest = &q[idx + marker.len()..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(id) = digits.parse::<u64>() {
                    if id > 0 {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    async fn get_json_maybe_auth(s: Option<&Session>, url: &str) -> Result<serde_json::Value, String> {
        let (status, text) = match s {
            Some(sess) => sess.get_text_async(url).await.map_err(|e| e.0)?,
            None => {
                let r = web_http::rbx_fetch("GET", url, None, None, None, None)
                    .await
                    .map_err(|e| e.0)?;
                (r.status, r.text())
            }
        };
        if status == 429 {
            return Err("Roblox catalog rate limited — try again in a moment".into());
        }
        if status != 200 {
            return Err(format!("{url} returned HTTP {status}"));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn catalog_asset_details(s: Option<&Session>, asset_id: u64) -> Result<CatalogItem, String> {
        let v = get_json_maybe_auth(
            s,
            &format!("https://economy.roblox.com/v2/assets/{asset_id}/details"),
        )
        .await?;
        let id = v.get("AssetId").and_then(|x| x.as_u64()).unwrap_or(asset_id);
        let name = v
            .get("Name")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Catalog Item")
            .to_string();
        let creator = v
            .pointer("/Creator/Name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let asset_type = v.get("AssetTypeId").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        Ok(CatalogItem { id, name, creator, asset_type })
    }

    pub async fn catalog_search(
        s: Option<&Session>,
        category: u32,
        subcategory: u32,
        keyword: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<CatalogPage, String> {
        let q = keyword.trim();
        let mut items = Vec::new();
        let direct_id = if cursor.is_none() { parse_catalog_asset_id(q) } else { None };
        if let Some(id) = direct_id {
            if let Ok(item) = catalog_asset_details(s, id).await {
                items.push(item);
            }
            if !items.is_empty() {
                return Ok(CatalogPage { items, next_cursor: None });
            }
        }
        let lim = match limit {
            0..=10 => 10,
            11..=28 => 28,
            _ => 30,
        };
        let mut url = format!(
            "https://catalog.roblox.com/v1/search/items/details?Category={category}&Subcategory={subcategory}&Limit={lim}"
        );
        if !q.is_empty() {
            url.push_str("&Keyword=");
            url.push_str(&percent_encode(q));
        }
        if let Some(cur) = cursor.filter(|c| !c.is_empty()) {
            url.push_str("&Cursor=");
            url.push_str(&percent_encode(cur));
        }
        let v = get_json_maybe_auth(s, &url).await?;
        let next_cursor = v
            .get("nextPageCursor")
            .and_then(|c| c.as_str())
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
            for row in arr {
                let Some(id) = row.get("id").and_then(|x| x.as_u64()) else { continue };
                let item_type = row.get("itemType").and_then(|x| x.as_str()).unwrap_or("Asset");
                if item_type != "Asset" {
                    continue;
                }
                let name = row
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("Catalog Item")
                    .to_string();
                let creator = row
                    .get("creatorName")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let asset_type = row.get("assetType").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                items.push(CatalogItem { id, name, creator, asset_type });
            }
        }
        Ok(CatalogPage { items, next_cursor })
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Thumb {
        User,
        Outfit,
        #[allow(dead_code)]
        Asset,
    }

    async fn get_json(s: &Session, url: &str) -> Result<serde_json::Value, String> {
        let (status, text) = s.get_text_async(url).await.map_err(|e| e.0)?;
        if status != 200 {
            return Err(format!("{url} returned HTTP {status}"));
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    pub async fn outfit_details(s: &Session, id: u64) -> Result<serde_json::Value, String> {
        let mut v = get_json(s, &format!("https://avatar.roblox.com/v1/outfits/{id}/details")).await?;
        if let Some(scale) = v.get("scale").cloned() {
            v["scales"] = scale;
        }
        Ok(v)
    }

    pub async fn user_avatar(s: &Session, user_id: u64) -> Result<serde_json::Value, String> {
        get_json(s, &format!("https://avatar.roblox.com/v1/users/{user_id}/avatar")).await
    }

    pub async fn outfits(s: &Session, user_id: u64) -> Result<Vec<Outfit>, String> {
        let v = get_json(
            s,
            &format!("https://avatar.roblox.com/v2/avatar/users/{user_id}/outfits?page=1&itemsPerPage=50&isEditable=true"),
        )
        .await?;
        Ok(v.get("data")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter(|o| o.get("outfitType").and_then(|t| t.as_str()).is_none_or(|t| t == "Avatar"))
            .filter_map(|o| {
                Some(Outfit {
                    id: o.get("id")?.as_u64()?,
                    name: o.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                })
            })
            .collect())
    }

    fn people(v: &serde_json::Value) -> Vec<Person> {
        v.get("data")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some(Person {
                    id: p.get("id")?.as_u64()?,
                    name: p.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                    display: p.get("displayName").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub async fn names(ids: &[u64]) -> Result<Vec<Person>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for chunk in ids.chunks(100) {
            let body = serde_json::json!({ "userIds": chunk, "excludeBannedUsers": true });
            let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
            let resp = web_http::rbx_fetch(
                "POST",
                "https://users.roblox.com/v1/users",
                None,
                None,
                Some("application/json"),
                Some(&bytes),
            )
            .await
            .map_err(|e| e.0)?;
            if resp.status == 200 {
                if let Ok(v) = resp.json() {
                    out.extend(people(&v));
                }
            }
        }
        out.sort_by_key(|p| ids.iter().position(|i| *i == p.id).unwrap_or(usize::MAX));
        Ok(out)
    }

    async fn user_id_for(username: &str) -> Option<u64> {
        let body = serde_json::json!({ "usernames": [username], "excludeBannedUsers": true });
        let bytes = serde_json::to_vec(&body).ok()?;
        let resp = web_http::rbx_fetch(
            "POST",
            "https://users.roblox.com/v1/usernames/users",
            None,
            None,
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .ok()?;
        if resp.status != 200 {
            return None;
        }
        let v = resp.json().ok()?;
        v.get("data")?.as_array()?.first()?.get("id")?.as_u64()
    }

    pub async fn search(s: &Session, query: &str) -> Result<Vec<Person>, String> {
        let q = query.trim();
        let mut out: Vec<Person> = Vec::new();
        if let Ok(id) = q.parse::<u64>() {
            out.extend(names(&[id]).await.unwrap_or_default());
        }
        if let Some(id) = user_id_for(q).await {
            out.extend(names(&[id]).await.unwrap_or_default());
        }
        let enc: String = q
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        if q.len() >= 3 {
            if let Ok(v) = get_json(s, &format!("https://users.roblox.com/v1/users/search?keyword={enc}&limit=25")).await {
                out.extend(people(&v));
            }
        }
        let mut seen = HashSet::new();
        out.retain(|p| seen.insert(p.id));
        Ok(out)
    }

    pub async fn friends(s: &Session, user_id: u64) -> Result<Vec<Person>, String> {
        let v = get_json(s, &format!("https://friends.roblox.com/v1/users/{user_id}/friends")).await?;
        let ids: Vec<u64> = people(&v).into_iter().map(|p| p.id).collect();
        let mut list = names(&ids).await?;
        list.sort_by_key(|p| p.display.to_lowercase());
        Ok(list)
    }

    pub async fn thumbnails(kind: Thumb, ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for chunk in ids.chunks(100) {
            let list: Vec<String> = chunk.iter().map(|i| i.to_string()).collect();
            let url = match kind {
                Thumb::User => format!(
                    "https://thumbnails.roblox.com/v1/users/avatar?userIds={}&size=150x150&format=Png&isCircular=false",
                    list.join(",")
                ),
                Thumb::Outfit => format!(
                    "https://thumbnails.roblox.com/v1/users/outfits?userOutfitIds={}&size=150x150&format=Png&isCircular=false",
                    list.join(",")
                ),
                Thumb::Asset => format!(
                    "https://thumbnails.roblox.com/v1/assets?assetIds={}&size=150x150&format=Png&isCircular=false",
                    list.join(",")
                ),
            };
            let resp = web_http::rbx_fetch("GET", &url, None, None, None, None)
                .await
                .map_err(|e| e.0)?;
            if resp.status != 200 {
                continue;
            }
            let v = resp.json().map_err(|e| e.0)?;
            let urls: Vec<(u64, String)> = v
                .get("data")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
                .filter_map(|t| {
                    Some((
                        t.get("targetId")?.as_u64()?,
                        t.get("imageUrl")?.as_str().filter(|u| !u.is_empty())?.to_string(),
                    ))
                })
                .collect();
            let (tx, rx) = std::sync::mpsc::channel::<Option<(u64, Vec<u8>)>>();
            let expected = urls.len();
            for (id, img) in urls {
                let tx = tx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let got = match web_http::rbx_fetch("GET", &img, None, None, None, None).await {
                        Ok(r) if r.status == 200 && !r.bytes.is_empty() => Some((id, r.bytes)),
                        _ => None,
                    };
                    let _ = tx.send(got);
                });
            }
            drop(tx);
            let mut got_n = 0;
            while got_n < expected {
                while let Ok(item) = rx.try_recv() {
                    got_n += 1;
                    if let Some(pair) = item {
                        out.push(pair);
                    }
                }
                if got_n < expected {
                    web_http::sleep_ms(10).await;
                }
            }
        }
        Ok(out)
    }

    fn asset_type_name(info_name: &str, id: u32) -> String {
        if id == 97 || info_name == "AvatarSpawnEffect" || info_name == "SpawnEffect" {
            return "SpawnEffect".to_string();
        }
        if !info_name.is_empty() {
            return info_name.to_string();
        }
        doc::enum_item_name("AssetType", id).unwrap_or_default()
    }

    fn is_body_part(kind: &str) -> bool {
        matches!(kind, "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg")
    }

    fn content_of(dom: &WeakDom, class: &str, prop: &str) -> Option<String> {
        let i = dom.descendants().find(|i| i.class == class)?;
        std::iter::once(prop)
            .chain(doc::content_twin(prop))
            .find_map(|name| match i.properties.get(&ustr(name)) {
                Some(Variant::ContentId(c)) => Some(c.as_str().to_string()),
                Some(Variant::Content(c)) => c.as_uri().map(str::to_string),
                Some(Variant::String(s)) => Some(s.clone()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
    }

    async fn meshpart_head_async(session: &Session, id: u64) -> Option<Vec<u8>> {
        let body = serde_json::json!([{
            "assetId": id,
            "requestId": "0",
            "assetFormat": "avatar_meshpart_head"
        }]);
        let (200, text) = session
            .post_json_async("https://assetdelivery.roblox.com/v1/assets/batch", &body)
            .await
            .ok()?
        else {
            return None;
        };
        let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        let loc = v.pointer("/0/location")?.as_str()?;
        let r = web_http::rbx_fetch("GET", loc, None, None, None, None).await.ok()?;
        if r.status != 200 || r.bytes.is_empty() {
            return None;
        }
        let bytes = web_http::maybe_gunzip(r.bytes).ok()?;
        doc::Document::decode(&bytes).ok().map(|_| bytes)
    }

    pub async fn look_from_info_async(
        session: &Session,
        user_id: u64,
        info: &AvatarInfo,
        json: &serde_json::Value,
        log: &mut dyn FnMut(String),
    ) -> Result<AvatarLook, String> {
        let c = info.colors;
        let mut look = AvatarLook {
            user_id,
            r15: info.r15,
            colors: BodyColors {
                head: c[0],
                torso: c[1],
                left_arm: c[2],
                right_arm: c[3],
                left_leg: c[4],
                right_leg: c[5],
            },
            scales: Scales {
                height: info.height,
                width: info.width,
                depth: info.depth,
                head: info.head,
                body_type: info.body_type,
                proportion: info.proportion,
            },
            proportion: info.proportion,
            body_type: info.body_type,
            emotes: avatar::emotes_of(json),
            ..Default::default()
        };

        let mut wanted_items: Vec<(usize, u64, String, String)> = Vec::new();
        for (idx, a) in info.assets.iter().enumerate() {
            let kind = asset_type_name(&a.type_name, a.type_id);
            let wanted = matches!(
                kind.as_str(),
                "Shirt" | "Pants" | "TShirt" | "Face" | "Hat" | "Head" | "DynamicHead" | "SpawnEffect"
            ) || is_body_part(&kind)
                || kind.ends_with("Accessory")
                || avatar::is_animation_pack(&kind);
            if !wanted {
                look.skipped.push(format!("{} ({kind})", a.name));
                continue;
            }
            wanted_items.push((idx, a.id, a.name.clone(), kind));
        }

        let (tx, rx) = std::sync::mpsc::channel::<(usize, u64, String, String, Result<Vec<u8>, String>, Option<Vec<u8>>)>();
        let expected = wanted_items.len();
        for (idx, id, name, kind) in wanted_items {
            let sess = session.downloader();
            let tx = tx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let bytes = match sess.download_asset_async(id, None).await {
                    Ok(b) => Ok(b),
                    Err(_) => rustudio_account::api::public_asset_async(id)
                        .await
                        .map_err(|e| e.to_string()),
                };
                let head_mp = if bytes.is_ok() && matches!(kind.as_str(), "Head" | "DynamicHead") {
                    meshpart_head_async(&sess, id).await
                } else {
                    None
                };
                let _ = tx.send((idx, id, name, kind, bytes, head_mp));
            });
        }
        drop(tx);

        let mut fetched = Vec::with_capacity(expected);
        while fetched.len() < expected {
            while let Ok(item) = rx.try_recv() {
                fetched.push(item);
            }
            if fetched.len() < expected {
                web_http::sleep_ms(10).await;
            }
        }
        fetched.sort_by_key(|(idx, ..)| *idx);

        let mut prefetch_ids: Vec<String> = Vec::new();
        let collect_dom_assets = |dom: &WeakDom, out: &mut Vec<String>| {
            for inst in dom.descendants() {
                for prop in ["MeshId", "TextureID", "TextureId", "Texture", "TextureContent", "ColorMap"] {
                    if let Some(v) = inst.properties.get(&ustr(prop)) {
                        let s = match v {
                            Variant::ContentId(c) => Some(c.as_str()),
                            Variant::Content(c) => c.as_uri(),
                            Variant::String(s) => Some(s.as_str()),
                            _ => None,
                        };
                        if let Some(uri) = s.filter(|s| !s.is_empty()) {
                            out.push(uri.to_string());
                        }
                    }
                }
            }
        };

        for (idx, id, name, kind, bytes_res, head_mp) in fetched {
            let bytes = match bytes_res {
                Ok(b) => b,
                Err(e) => {
                    log(format!("Character item {name} ({kind}) not downloaded: {e}"));
                    continue;
                }
            };
            let dom = match doc::Document::decode(&bytes) {
                Ok(d) => d,
                Err(e) => {
                    log(format!("Character item {name} ({kind}) could not be read: {e}"));
                    continue;
                }
            };
            match kind.as_str() {
                "Shirt" => {
                    look.shirt = content_of(&dom, "Shirt", "ShirtTemplate");
                    if let Some(u) = &look.shirt {
                        prefetch_ids.push(u.clone());
                    }
                    look.shirt_id = Some(id);
                }
                "Pants" => {
                    look.pants = content_of(&dom, "Pants", "PantsTemplate");
                    if let Some(u) = &look.pants {
                        prefetch_ids.push(u.clone());
                    }
                    look.pants_id = Some(id);
                }
                "TShirt" => {
                    look.tshirt = content_of(&dom, "ShirtGraphic", "Graphic");
                    if let Some(u) = &look.tshirt {
                        prefetch_ids.push(u.clone());
                    }
                    look.tshirt_id = Some(id);
                }
                "Face" => {
                    look.face = content_of(&dom, "Decal", "Texture");
                    if let Some(u) = &look.face {
                        prefetch_ids.push(u.clone());
                    }
                    look.face_id = Some(id);
                }
                "Head" | "DynamicHead" => {
                    if let Some(mp) = head_mp {
                        if let Ok(mp_dom) = doc::Document::decode(&mp) {
                            collect_dom_assets(&mp_dom, &mut prefetch_ids);
                        }
                        look.head.push(mp);
                    }
                    collect_dom_assets(&dom, &mut prefetch_ids);
                    look.head.push(bytes);
                    look.head_id = Some(id);
                }
                k if is_body_part(k) => {
                    collect_dom_assets(&dom, &mut prefetch_ids);
                    look.body_parts.push(bytes);
                    look.body_part_ids.push((kind, id));
                }
                k if avatar::is_animation_pack(k) => look.animations.push((kind, id, bytes)),
                "SpawnEffect" => {
                    if look.spawn_effect.is_none() {
                        collect_dom_assets(&dom, &mut prefetch_ids);
                        look.spawn_effect = Some((id, bytes));
                    }
                }
                _ => {
                    collect_dom_assets(&dom, &mut prefetch_ids);
                    look.accessories.push(bytes);
                    look.accessory_ids.push((kind, id));
                    look.accessory_meta
                        .push(info.assets.get(idx).map(|a| a.meta.clone()).unwrap_or_default());
                }
            }
        }

        prefetch_ids.sort();
        prefetch_ids.dedup();
        for uri in prefetch_ids {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = rustudio_core::assets::prefetch_content_async(&uri).await;
            });
        }
        Ok(look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_r6_and_r15_rigs_build_and_encode() {
        for rig_type in [RigType::R6, RigType::R15] {
            let look = offline_look(&Pick::Builtin, false, rig_type);
            let mut tmp = doc::Document::empty();
            let root = tmp.dom.root_ref();
            let humanoid = InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_child(InstanceBuilder::new("Animator").with_name("Animator"));
            let m = rig::insert_character(&mut tmp.dom, root, "Rig", rig_type, &look.colors, &look.scales, humanoid);
            avatar::dress(&mut tmp, m, &look);
            solve_rest_pose(&mut tmp, m);
            place_model(&mut tmp, m, glam::Vec3::ZERO, 0.0);
            fix_color_types(&mut tmp, m);
            assert!(tmp.find_named(m, "HumanoidRootPart").is_some());
            assert!(tmp.find_named(m, "Humanoid").is_some());
            let bytes = tmp.encode(&[m], false).expect("offline rig should encode cleanly");
            assert!(!bytes.is_empty());
        }
    }

    #[test]
    fn offline_look_respects_preset_and_body_shape() {
        let rthro_f = offline_look(&Pick::Preset { key: "rthro", outfit: 1 }, true, RigType::R15);
        assert!(rthro_f.r15);
        assert_eq!(rthro_f.scales.body_type, 1.0);
        assert!(rthro_f.scales.width < 1.0);
        let block_m = offline_look(&Pick::Builtin, false, RigType::R6);
        assert!(!block_m.r15);
        assert_eq!(block_m.scales.width, 1.0);
    }

    fn make_test_rig_doc(rig_type: RigType) -> (doc::Document, Ref) {
        let look = offline_look(&Pick::Builtin, false, rig_type);
        let mut d = doc::Document::empty();
        let root = d.dom.root_ref();
        let ws = d.dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let humanoid = InstanceBuilder::new("Humanoid")
            .with_name("Humanoid")
            .with_child(InstanceBuilder::new("Animator").with_name("Animator"));
        let m = rig::insert_character(&mut d.dom, ws, "TestRig", rig_type, &look.colors, &look.scales, humanoid);
        solve_rest_pose(&mut d, m);
        place_model(&mut d, m, glam::Vec3::new(10.0, 0.0, -5.0), 0.7);
        (d, m)
    }

    fn encode_accessory_bytes(name: &str, attachment: &str, accessory_type: Option<u32>) -> Vec<u8> {
        let mut tmp = doc::Document::empty();
        let root = tmp.dom.root_ref();
        let mut handle = InstanceBuilder::new("Part")
            .with_name("Handle")
            .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0)))
            .with_property("Anchored", Variant::Bool(true))
            .with_property("CanCollide", Variant::Bool(true))
            .with_property("Locked", Variant::Bool(true));
        if !attachment.is_empty() {
            handle = handle.with_child(InstanceBuilder::new("Attachment").with_name(attachment));
        }
        let mut acc = InstanceBuilder::new("Accessory").with_name(name).with_child(handle);
        if let Some(ev) = accessory_type {
            acc = acc.with_property("AccessoryType", Variant::Enum(Enum::from_u32(ev)));
        }
        let r = tmp.dom.insert(root, acc);
        tmp.encode(&[r], false).expect("encode accessory")
    }

    fn encode_clothing_bytes(class: &str, prop: &str, uri: &str) -> Vec<u8> {
        let mut tmp = doc::Document::empty();
        let root = tmp.dom.root_ref();
        let r = tmp.dom.insert(
            root,
            InstanceBuilder::new(class)
                .with_name(class)
                .with_property(prop, ContentId::from(uri.to_string())),
        );
        tmp.encode(&[r], false).expect("encode clothing")
    }

    #[test]
    fn selected_rig_resolves_from_model_or_descendant_part() {
        let (mut d, rig_ref) = make_test_rig_doc(RigType::R6);
        let head = d.find_named(rig_ref, "Head").expect("Head");
        d.selection = vec![rig_ref];
        let (found, name, is_r15) = selected_rig_in_doc(&d).expect("rig selected directly");
        assert_eq!(found, rig_ref);
        assert_eq!(name, "TestRig");
        assert!(!is_r15);

        d.selection = vec![head];
        let (found2, _, _) = selected_rig_in_doc(&d).expect("rig selected via Head");
        assert_eq!(found2, rig_ref);

        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let prop_model = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Table"));
        d.selection = vec![prop_model];
        assert!(selected_rig_in_doc(&d).is_none());
    }

    #[test]
    fn equip_accessory_autoreplace_stack_weld_and_undo() {
        let (mut d, rig_ref) = make_test_rig_doc(RigType::R15);
        let hair1 = CatalogItem { id: 101, name: "Black Hair".into(), creator: "A".into(), asset_type: 41 };
        let hair2 = CatalogItem { id: 102, name: "Messy Hair".into(), creator: "B".into(), asset_type: 41 };
        let hat1 = CatalogItem { id: 201, name: "Cool Cap".into(), creator: "C".into(), asset_type: 8 };

        // Equip first hair (even without explicit AccessoryType, attachment fallback classifies it).
        let b1 = encode_accessory_bytes("Black Hair", "HairAttachment", None);
        let (created1, _) = equip_catalog_bytes_on_doc(&mut d, rig_ref, &hair1, &b1, true).unwrap();
        assert_eq!(created1.len(), 1);
        let h1_handle = d.find_named(created1[0], "Handle").expect("Handle");
        assert!(d.find_named(h1_handle, "AccessoryWeld").is_some(), "Hair should be welded to rig");
        assert_eq!(d.dom.get_by_ref(h1_handle).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)));
        assert_eq!(d.dom.get_by_ref(h1_handle).unwrap().properties.get(&ustr("CanCollide")), Some(&Variant::Bool(false)));
        assert_eq!(d.dom.get_by_ref(h1_handle).unwrap().properties.get(&ustr("Locked")), Some(&Variant::Bool(false)));

        // Equip a Hat with AutoReplace=true: Hat is a different slot, so Hair stays!
        let b_hat = encode_accessory_bytes("Cool Cap", "HatAttachment", None);
        equip_catalog_bytes_on_doc(&mut d, rig_ref, &hat1, &b_hat, true).unwrap();
        assert_eq!(worn_items_on_rig(&d.dom, rig_ref).len(), 2);

        // Equip second hair with AutoReplace=true: replaces Black Hair, keeps Cool Cap!
        let b2 = encode_accessory_bytes("Messy Hair", "HairAttachment", None);
        equip_catalog_bytes_on_doc(&mut d, rig_ref, &hair2, &b2, true).unwrap();
        let worn = worn_items_on_rig(&d.dom, rig_ref);
        assert_eq!(worn.len(), 2);
        assert!(worn.iter().any(|(_, slot, name)| *slot == "Hair" && name == "Messy Hair"));
        assert!(worn.iter().any(|(_, slot, name)| *slot == "Hat" && name == "Cool Cap"));
        assert!(!worn.iter().any(|(_, _, name)| name == "Black Hair"));

        // Single Undo restores Black Hair and removes Messy Hair!
        assert!(d.undo().is_some());
        let worn_after_undo = worn_items_on_rig(&d.dom, rig_ref);
        assert_eq!(worn_after_undo.len(), 2);
        assert!(worn_after_undo.iter().any(|(_, _, name)| name == "Black Hair"));
        assert!(!worn_after_undo.iter().any(|(_, _, name)| name == "Messy Hair"));

        // Equip second hair with AutoReplace=false: stacks both hairs alongside the hat!
        equip_catalog_bytes_on_doc(&mut d, rig_ref, &hair2, &b2, false).unwrap();
        let worn_stacked = worn_items_on_rig(&d.dom, rig_ref);
        assert_eq!(worn_stacked.len(), 3);
    }

    #[test]
    fn equip_classic_clothing_replaces_and_undoes() {
        let (mut d, rig_ref) = make_test_rig_doc(RigType::R6);
        let shirt1 = CatalogItem { id: 301, name: "Red Jacket".into(), creator: "A".into(), asset_type: 11 };
        let shirt2 = CatalogItem { id: 302, name: "Blue Hoodie".into(), creator: "B".into(), asset_type: 11 };
        let pants1 = CatalogItem { id: 401, name: "Black Jeans".into(), creator: "C".into(), asset_type: 12 };

        let bs1 = encode_clothing_bytes("Shirt", "ShirtTemplate", "rbxassetid://1111");
        let bs2 = encode_clothing_bytes("Shirt", "ShirtTemplate", "rbxassetid://2222");
        let bp1 = encode_clothing_bytes("Pants", "PantsTemplate", "rbxassetid://3333");

        equip_catalog_bytes_on_doc(&mut d, rig_ref, &shirt1, &bs1, true).unwrap();
        equip_catalog_bytes_on_doc(&mut d, rig_ref, &pants1, &bp1, true).unwrap();
        assert_eq!(worn_items_on_rig(&d.dom, rig_ref).len(), 2);

        // AutoReplace swaps Shirt without touching Pants.
        equip_catalog_bytes_on_doc(&mut d, rig_ref, &shirt2, &bs2, true).unwrap();
        let shirts: Vec<Ref> = d
            .dom
            .get_by_ref(rig_ref)
            .unwrap()
            .children()
            .iter()
            .copied()
            .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Shirt"))
            .collect();
        assert_eq!(shirts.len(), 1);
        assert_eq!(
            d.dom.get_by_ref(shirts[0]).unwrap().properties.get(&ustr("ShirtTemplate")),
            Some(&Variant::ContentId(ContentId::from("rbxassetid://2222".to_string())))
        );
        assert_eq!(worn_items_on_rig(&d.dom, rig_ref).len(), 2);

        // Undo brings back rbxassetid://1111.
        assert!(d.undo().is_some());
        let shirts_after: Vec<Ref> = d
            .dom
            .get_by_ref(rig_ref)
            .unwrap()
            .children()
            .iter()
            .copied()
            .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Shirt"))
            .collect();
        assert_eq!(shirts_after.len(), 1);
        assert_eq!(
            d.dom.get_by_ref(shirts_after[0]).unwrap().properties.get(&ustr("ShirtTemplate")),
            Some(&Variant::ContentId(ContentId::from("rbxassetid://1111".to_string())))
        );
    }
}
