//! Experience Settings (Game Settings) dialog:
//! - Layout: left category sidebar (`190px` wide, `40px` entries, `3px` blue
//!   selection indicator, dirty/error dots), right scrollable form body with
//!   Studio two-column rows & inline validation, sticky `52px` footer with
//!   Creator Hub manage link, Cancel (with Discard Changes confirmation), and
//!   primary Save button.
//! - Pages:
//!   1. **Basic Info** (Name /50, Description /1000, Icon upload & preview,
//!      Screenshots & Media upload/reorder/alt-text/delete, Genre & Content
//!      Maturity Guidelines, Playable Devices w/ Console agreement modal,
//!      Team Create & Place Info).
//!   2. **Permissions** (Public / Friends / Private playability + collaborators
//!      summary & Creator Hub link).
//!   3. **Communication** (Microphone / Spatial Voice, Camera / Avatar Video,
//!      Chat Group API via `voice.roblox.com`).
//!   4. **Security** (Local `HttpService.HttpEnabled` & `AssetService.AllowInsertFreeAssets`,
//!      Cloud API Services / 3rd-party Sales & Teleports / Mesh & Image APIs
//!      w/ AMP ID-verification status, and Local Secrets table + Edit Secret
//!      sub-view in Studio's exact `StudioService.Secrets` JSON format).
//!   5. **Monetization** (Paid Access + marketplace tax calculator, Private
//!      Servers + active server/subscription counts & disable confirmation,
//!      Rewarded Ads, Game Passes CRUD, Developer Products CRUD, Experience
//!      Subscriptions overview, and Badges Create/Edit).
//!   6. **World** (Offline-capable local `Workspace.Gravity` w/ Studio presets,
//!      `StarterPlayer` WalkSpeed / JumpHeight / JumpPower / MaxSlopeAngle /
//!      AutoJump, and Avatar Type R15 / R6 / Player Choice).
//!   7. **Additional Settings** (Studio 0.748's `CreatorHubPage` deep links).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rbx_dom_weak::types::{Ref, Variant};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::game_settings::ExperienceBadge;
use rustudio_account::game_settings::{
    creator_hub, format_genre_slug, ConfigurationPatch, CreateDevProductRequest,
    CreateGamePassRequest, DeveloperProduct, ExperienceThumbnail, GamePass, GameSettingsSnapshot,
    MeshTextureAmpStatus, MonetizationImageUpload, Playability, UpdateDevProductRequest,
    UpdateGamePassRequest, LEGACY_GENRES, PLAYABLE_DEVICES,
};
use rustudio_account::questionnaire::{is_unrated_label, AutoFillQuestionnaireResult};
use rustudio_account::VersionType;
use rustudio_engine::theme;

use crate::app::Editor;
use crate::file_dialog::{Kind, Purpose};

const SIDEBAR_WIDTH: f32 = 192.0;
const ENTRY_HEIGHT: f32 = 38.0;
const FOOTER_HEIGHT: f32 = 52.0;
const LABEL_COL_WIDTH: f32 = 178.0;
const NAME_LIMIT: usize = 50;
const DESC_LIMIT: usize = 1000;
const MAX_THUMBNAILS: usize = 10;
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const STUDIO_BLUE: Color32 = Color32::from_rgb(0, 162, 255);
const STUDIO_BLUE_HOVER: Color32 = Color32::from_rgb(38, 178, 255);
const STUDIO_GREEN: Color32 = Color32::from_rgb(52, 199, 89);

/// Sidebar pages in Studio order (with Permissions, Monetization & World
/// integrated natively so users don't have to leave rusTudio).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    BasicInfo,
    Permissions,
    Communication,
    Security,
    Monetization,
    World,
    AdditionalSettings,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 7] = [
        SettingsPage::BasicInfo,
        SettingsPage::Permissions,
        SettingsPage::Communication,
        SettingsPage::Security,
        SettingsPage::Monetization,
        SettingsPage::World,
        SettingsPage::AdditionalSettings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsPage::BasicInfo => "Basic Info",
            SettingsPage::Permissions => "Permissions",
            SettingsPage::Communication => "Communication",
            SettingsPage::Security => "Security",
            SettingsPage::Monetization => "Monetization",
            SettingsPage::World => "World",
            SettingsPage::AdditionalSettings => "Additional Settings",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            SettingsPage::BasicInfo => "info-circle",
            SettingsPage::Permissions => "lock",
            SettingsPage::Communication => "microphone",
            SettingsPage::Security => "shield",
            SettingsPage::Monetization => "coin",
            SettingsPage::World => "world",
            SettingsPage::AdditionalSettings => "external-link",
        }
    }

    pub fn parse(s: &str) -> Option<SettingsPage> {
        match s.trim().to_ascii_lowercase().as_str() {
            "basic" | "basicinfo" | "basic_info" => Some(SettingsPage::BasicInfo),
            "permissions" | "perms" => Some(SettingsPage::Permissions),
            "communication" | "comm" | "voice" => Some(SettingsPage::Communication),
            "security" | "secrets" => Some(SettingsPage::Security),
            "monetization" | "money" => Some(SettingsPage::Monetization),
            "world" | "physics" => Some(SettingsPage::World),
            "additional" | "creatorhub" | "creator_hub" => Some(SettingsPage::AdditionalSettings),
            _ => None,
        }
    }
}

/// One row in Studio's `StudioService.Secrets` local secrets table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRow {
    pub name: String,
    /// Base64-encoded secret value (or `""` if blank), matching `SecretUtils.lua`.
    pub encoded_value: String,
    /// Allowed domain pattern (`"*"` by default).
    pub domain: String,
    /// Marks whether the value was changed in the current unsaved draft.
    pub updated: bool,
}

/// Inline draft while editing/creating a local secret (`EditSecret` sub-view).
#[derive(Debug, Clone)]
struct SecretDraft {
    /// `None` = creating a new secret; `Some(idx)` = editing row `idx`.
    index: Option<usize>,
    name: String,
    new_value: String,
    domain: String,
    error: Option<String>,
}

/// Optional picked icon image for Game Passes, Developer Products, or Badges.
#[derive(Debug, Clone)]
struct PickedIcon {
    filename: String,
    mime: &'static str,
    bytes: Vec<u8>,
}

/// Routes a file picker started with `Purpose::GameSettingsIcon` to the active target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum IconPickTarget {
    #[default]
    ExperienceIcon,
    GamePass,
    DevProduct,
    #[cfg(not(target_arch = "wasm32"))]
    Badge,
}

/// Inline form for creating or editing a Game Pass on the Monetization tab.
#[derive(Debug, Clone)]
struct GamePassDraft {
    /// `None` = creating new; `Some(game_pass_id)` = updating existing.
    game_pass_id: Option<u64>,
    old_icon_asset_id: Option<u64>,
    name: String,
    description: String,
    is_for_sale: bool,
    price_text: String,
    is_regional_pricing_enabled: bool,
    icon: Option<PickedIcon>,
    error: Option<String>,
    busy: bool,
}

/// Inline form for creating or editing a Developer Product on the Monetization tab.
#[derive(Debug, Clone)]
struct DevProductDraft {
    /// `None` = creating new; `Some(product_id)` = updating existing.
    product_id: Option<u64>,
    old_icon_asset_id: Option<u64>,
    name: String,
    price_text: String,
    description: String,
    is_for_sale: bool,
    is_regional_pricing_enabled: bool,
    store_page_enabled: bool,
    icon: Option<PickedIcon>,
    error: Option<String>,
    busy: bool,
}

/// Inline form for creating or editing an Experience Badge on the Monetization tab (native).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct BadgeDraft {
    /// `None` = creating new; `Some(badge_id)` = updating existing.
    badge_id: Option<u64>,
    old_icon_asset_id: Option<u64>,
    name: String,
    description: String,
    enabled: bool,
    icon: Option<PickedIcon>,
    error: Option<String>,
    busy: bool,
}

/// Actions emitted by the Monetization page and dispatched after UI layout.
#[derive(Default)]
struct MonetizationActions {
    save_game_pass: Option<GamePassDraft>,
    save_dev_product: Option<DevProductDraft>,
    #[cfg(not(target_arch = "wasm32"))]
    save_badge: Option<BadgeDraft>,
    pick_icon: Option<IconPickTarget>,
}

/// Pending local image upload (icon or screenshot) before Save.
#[derive(Debug, Clone)]
struct PendingImage {
    filename: String,
    bytes: Vec<u8>,
    preview: Option<egui::ColorImage>,
}

/// Local DataModel settings captured when opening Experience Settings.
#[derive(Debug, Clone, PartialEq)]
struct LocalDraft {
    http_enabled: bool,
    allow_insert_free_assets: bool,
    gravity: f32,
    walk_speed: f32,
    use_jump_power: bool,
    jump_power: f32,
    jump_height: f32,
    max_slope_angle: f32,
    auto_jump: bool,
    avatar_type: u32,
}

impl Default for LocalDraft {
    fn default() -> Self {
        Self {
            http_enabled: false,
            allow_insert_free_assets: false,
            gravity: 196.2,
            walk_speed: 16.0,
            use_jump_power: false,
            jump_power: 50.0,
            jump_height: 7.2,
            max_slope_angle: 89.0,
            auto_jump: true,
            avatar_type: 1,
        }
    }
}

/// Editable cloud draft copied from `GameSettingsSnapshot`.
#[derive(Debug, Clone, PartialEq)]
struct CloudDraft {
    name: String,
    description: String,
    genre: String,
    playable_devices: Vec<String>,
    playability: Playability,
    audio_enabled: bool,
    video_enabled: bool,
    chat_group_api_enabled: bool,
    studio_access_to_apis_allowed: bool,
    allow_third_party_sales: bool,
    allow_third_party_teleports: bool,
    allow_mesh_texture_apis: bool,
    is_for_sale: bool,
    price_text: String,
    allow_private_servers: bool,
    private_server_price_text: String,
    allow_rewarded_ads: bool,
    thumbnails: Vec<ExperienceThumbnail>,
    deleted_thumbnails: Vec<u64>,
}

impl CloudDraft {
    fn from_snapshot(s: &GameSettingsSnapshot) -> Self {
        Self {
            name: s.config.name.clone(),
            description: s.config.description.clone(),
            genre: if s.config.genre.is_empty() { "All".into() } else { s.config.genre.clone() },
            playable_devices: s.config.playable_devices.clone(),
            playability: s.config.playability(),
            audio_enabled: s.communication.audio_enabled,
            video_enabled: s.communication.video_enabled,
            chat_group_api_enabled: s.communication.chat_group_api_enabled,
            studio_access_to_apis_allowed: s.config.studio_access_to_apis_allowed,
            allow_third_party_sales: s.config.allow_third_party_sales,
            allow_third_party_teleports: s.config.allow_third_party_teleports,
            allow_mesh_texture_apis: s.config.allow_mesh_texture_apis,
            is_for_sale: s.config.is_for_sale,
            price_text: s.config.price.map(|p| p.to_string()).unwrap_or_else(|| "25".into()),
            allow_private_servers: s.config.allow_private_servers,
            private_server_price_text: s.config.private_server_price.map(|p| p.to_string()).unwrap_or_else(|| "0".into()),
            allow_rewarded_ads: s.config.allow_rewarded_ads,
            thumbnails: s.thumbnails.clone(),
            deleted_thumbnails: Vec::new(),
        }
    }

    fn parsed_price(&self) -> Option<u64> {
        self.price_text.trim().parse::<u64>().ok()
    }

    fn parsed_private_server_price(&self) -> Option<u64> {
        self.private_server_price_text.trim().parse::<u64>().ok()
    }
}

/// Async results from worker threads back to the UI thread.
enum WorkerMsg {
    Loaded {
        universe_id: u64,
        result: Result<GameSettingsSnapshot, String>,
    },
    ImageLoaded {
        asset_id: u64,
        image: egui::ColorImage,
    },
    Saved {
        universe_id: u64,
        result: Result<Option<GameSettingsSnapshot>, SaveFailure>,
    },
    DevProductSaved {
        universe_id: u64,
        result: Result<Vec<DeveloperProduct>, String>,
    },
    GamePassSaved {
        universe_id: u64,
        result: Result<Vec<GamePass>, String>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    BadgeSaved {
        universe_id: u64,
        result: Result<Vec<ExperienceBadge>, String>,
    },
    QuestionnaireCompleted {
        universe_id: u64,
        result: Result<AutoFillQuestionnaireResult, String>,
    },
}

#[derive(Debug, Clone)]
struct SaveFailure {
    message: String,
    name_moderated: bool,
    description_moderated: bool,
    vip_price_cooldown: Option<String>,
}

pub struct GameSettingsState {
    pub page: SettingsPage,
    loaded_universe: Option<u64>,
    loading: bool,
    load_error: Option<String>,
    snapshot: Option<GameSettingsSnapshot>,
    cloud_base: Option<CloudDraft>,
    cloud_draft: Option<CloudDraft>,

    local_base: LocalDraft,
    local_draft: LocalDraft,

    secrets_base: Vec<SecretRow>,
    secrets_draft: Vec<SecretRow>,
    secret_edit: Option<SecretDraft>,

    pending_icon: Option<PendingImage>,
    pending_icon_tex: Option<egui::TextureHandle>,
    pending_thumbs: Vec<PendingImage>,
    pending_thumb_tex: Vec<Option<egui::TextureHandle>>,

    /// Downloaded Roblox asset thumbnails (`image_id` -> texture).
    remote_textures: HashMap<u64, egui::TextureHandle>,
    remote_requested: HashMap<u64, bool>,

    saving: bool,
    save_status: Option<Result<String, String>>,
    name_moderated_err: bool,
    desc_moderated_err: bool,
    vip_cooldown_err: Option<String>,

    /// Confirmation dialogs matching Studio's modals.
    confirm_discard: bool,
    confirm_console: bool,
    confirm_disable_private_servers: bool,
    game_pass_draft: Option<GamePassDraft>,
    dev_product_draft: Option<DevProductDraft>,
    #[cfg(not(target_arch = "wasm32"))]
    badge_draft: Option<BadgeDraft>,
    icon_pick_target: IconPickTarget,
    copied_id: Option<(String, f64)>,

    /// Auto-fill state for Roblox's Maturity & Compliance questionnaires.
    questionnaire_busy: bool,
    questionnaire_status: Option<Result<String, String>>,
    confirm_refill_questionnaire: bool,

    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
    #[cfg(target_arch = "wasm32")]
    repaint_ctx: Option<egui::Context>,
}

impl Default for GameSettingsState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            page: SettingsPage::BasicInfo,
            loaded_universe: None,
            loading: false,
            load_error: None,
            snapshot: None,
            cloud_base: None,
            cloud_draft: None,
            local_base: LocalDraft::default(),
            local_draft: LocalDraft::default(),
            secrets_base: Vec::new(),
            secrets_draft: Vec::new(),
            secret_edit: None,
            pending_icon: None,
            pending_icon_tex: None,
            pending_thumbs: Vec::new(),
            pending_thumb_tex: Vec::new(),
            remote_textures: HashMap::new(),
            remote_requested: HashMap::new(),
            saving: false,
            save_status: None,
            name_moderated_err: false,
            desc_moderated_err: false,
            vip_cooldown_err: None,
            confirm_discard: false,
            confirm_console: false,
            confirm_disable_private_servers: false,
            game_pass_draft: None,
            dev_product_draft: None,
            #[cfg(not(target_arch = "wasm32"))]
            badge_draft: None,
            icon_pick_target: IconPickTarget::ExperienceIcon,
            copied_id: None,
            questionnaire_busy: false,
            questionnaire_status: None,
            confirm_refill_questionnaire: false,
            tx,
            rx,
            #[cfg(target_arch = "wasm32")]
            repaint_ctx: None,
        }
    }
}

// ------------------------------------------------------------------ Local Secrets store

/// Loads Studio-compatible `StudioService.Secrets` JSON (`{ "name": ["base64", "domain"] }`).
pub fn load_local_secrets() -> Vec<SecretRow> {
    let text = rustudio_core::experience_security::load_local_secrets_json();
    parse_secrets_json(&text)
}

/// Saves Studio-compatible `StudioService.Secrets` JSON (`{ "name": ["base64", "domain"] }`).
pub fn save_local_secrets(rows: &[SecretRow]) -> Result<(), String> {
    let text = encode_secrets_json(rows);
    rustudio_core::experience_security::save_local_secrets_json(&text)
}

pub fn parse_secrets_json(text: &str) -> Vec<SecretRow> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let mut rows: Vec<SecretRow> = map
        .into_iter()
        .filter_map(|(name, val)| {
            let arr = val.as_array()?;
            let encoded = arr.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
            let domain = arr
                .get(1)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("*")
                .to_string();
            Some(SecretRow { name, encoded_value: encoded, domain, updated: false })
        })
        .collect();
    rows.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    rows
}

pub fn encode_secrets_json(rows: &[SecretRow]) -> String {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        let dom = if r.domain.trim().is_empty() { "*" } else { r.domain.trim() };
        map.insert(r.name.clone(), vec![r.encoded_value.clone(), dom.to_string()]);
    }
    serde_json::to_string_pretty(&map).unwrap_or_else(|_| "{}".into())
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Implements Studio's exact `SecretUtils.transformToStorableFormat(newValue, oldEncoded)`:
/// - `""` keeps the previous encoded value
/// - `"<blank>"` stores `""`
/// - anything else is base64-encoded
fn transform_secret_value(input: &str, old_encoded: &str) -> (String, bool) {
    if input.is_empty() {
        (old_encoded.to_string(), false)
    } else if input == "<blank>" {
        (String::new(), true)
    } else {
        (base64_encode(input.as_bytes()), true)
    }
}

fn decode_color_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

fn mime_for_image_filename(filename: &str) -> &'static str {
    let ext = filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        _ => "image/png",
    }
}

/// Computes Roblox's marketplace fee and creator earnings for a given Robux price.
fn marketplace_fee_and_earnings(price: u64, tax_rate: f64, min_fee: u64) -> (u64, u64) {
    if price == 0 {
        return (0, 0);
    }
    let fee = ((price as f64 * tax_rate).round() as u64)
        .max(min_fee)
        .min(price);
    let earn = price.saturating_sub(fee);
    (fee, earn)
}

fn validate_paid_access_price(text: &str) -> Result<u64, &'static str> {
    match text.trim().parse::<u64>() {
        Ok(p) if (25..=1000).contains(&p) => Ok(p),
        _ => Err("Paid Access price must be between 25 and 1,000 Robux."),
    }
}

fn validate_private_server_price(text: &str) -> Result<u64, &'static str> {
    match text.trim().parse::<u64>() {
        Ok(0) => Ok(0),
        Ok(p) if p >= 10 => Ok(p),
        _ => Err("Private server price must be 0 (Free) or at least 10 Robux."),
    }
}

fn validate_game_pass_draft(
    name: &str,
    is_for_sale: bool,
    price_text: &str,
) -> Result<Option<u64>, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Game pass name cannot be empty.");
    }
    if trimmed.chars().count() > NAME_LIMIT {
        return Err("Game pass name cannot exceed 50 characters.");
    }
    if is_for_sale {
        match price_text.trim().parse::<u64>() {
            Ok(p) if p >= 1 => Ok(Some(p)),
            _ => Err("Price must be at least 1 Robux when For Sale."),
        }
    } else {
        Ok(None)
    }
}

fn validate_dev_product_draft(
    name: &str,
    is_for_sale: bool,
    price_text: &str,
) -> Result<u64, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Developer product name cannot be empty.");
    }
    if trimmed.chars().count() > NAME_LIMIT {
        return Err("Developer product name cannot exceed 50 characters.");
    }
    if is_for_sale {
        match price_text.trim().parse::<u64>() {
            Ok(p) if p >= 1 => Ok(p),
            _ => Err("Price must be at least 1 Robux when For Sale."),
        }
    } else {
        let pt = price_text.trim();
        if pt.is_empty() {
            Ok(0)
        } else {
            pt.parse::<u64>()
                .map_err(|_| "Enter a valid Robux price.")
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_badge_draft(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Badge name cannot be empty.");
    }
    if trimmed.chars().count() > NAME_LIMIT {
        return Err("Badge name cannot exceed 50 characters.");
    }
    Ok(())
}

// ------------------------------------------------------------------ Dirty & validation logic

impl GameSettingsState {
    /// Returns the cached baseline `CloudDraft` without allocating on steady-state frames.
    fn cloud_base(&self) -> Option<Cow<'_, CloudDraft>> {
        if let Some(base) = &self.cloud_base {
            Some(Cow::Borrowed(base))
        } else {
            self.snapshot
                .as_ref()
                .map(|s| Cow::Owned(CloudDraft::from_snapshot(s)))
        }
    }

    fn cloud_dirty(&self) -> bool {
        let (Some(snap), Some(draft), Some(base)) =
            (&self.snapshot, &self.cloud_draft, self.cloud_base())
        else {
            return false;
        };
        if !snap.can_manage_config {
            return false;
        }
        if self.pending_icon.is_some() || !self.pending_thumbs.is_empty() {
            return true;
        }
        *draft != *base
    }

    fn local_dirty(&self) -> bool {
        self.local_draft != self.local_base
    }

    fn secrets_dirty(&self) -> bool {
        self.secrets_draft != self.secrets_base
    }

    pub fn is_dirty(&self) -> bool {
        self.cloud_dirty() || self.local_dirty() || self.secrets_dirty()
    }

    fn page_dirty(&self, page: SettingsPage) -> bool {
        match page {
            SettingsPage::BasicInfo => {
                if self.pending_icon.is_some() || !self.pending_thumbs.is_empty() {
                    return true;
                }
                if let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) {
                    d.name != b.name
                        || d.description != b.description
                        || d.genre != b.genre
                        || d.playable_devices != b.playable_devices
                        || d.thumbnails != b.thumbnails
                        || !d.deleted_thumbnails.is_empty()
                } else {
                    false
                }
            }
            SettingsPage::Permissions => {
                if let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) {
                    d.playability != b.playability
                } else {
                    false
                }
            }
            SettingsPage::Communication => {
                if let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) {
                    d.audio_enabled != b.audio_enabled
                        || d.video_enabled != b.video_enabled
                        || d.chat_group_api_enabled != b.chat_group_api_enabled
                } else {
                    false
                }
            }
            SettingsPage::Security => {
                let local = self.local_draft.http_enabled != self.local_base.http_enabled
                    || self.local_draft.allow_insert_free_assets != self.local_base.allow_insert_free_assets
                    || self.secrets_dirty();
                let cloud = if let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) {
                    d.studio_access_to_apis_allowed != b.studio_access_to_apis_allowed
                        || d.allow_third_party_sales != b.allow_third_party_sales
                        || d.allow_third_party_teleports != b.allow_third_party_teleports
                        || d.allow_mesh_texture_apis != b.allow_mesh_texture_apis
                } else {
                    false
                };
                local || cloud
            }
            SettingsPage::Monetization => {
                if let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) {
                    d.is_for_sale != b.is_for_sale
                        || d.price_text != b.price_text
                        || d.allow_private_servers != b.allow_private_servers
                        || d.private_server_price_text != b.private_server_price_text
                        || d.allow_rewarded_ads != b.allow_rewarded_ads
                } else {
                    false
                }
            }
            SettingsPage::World => {
                let a = &self.local_draft;
                let b = &self.local_base;
                (a.gravity - b.gravity).abs() > 1e-3
                    || (a.walk_speed - b.walk_speed).abs() > 1e-3
                    || a.use_jump_power != b.use_jump_power
                    || (a.jump_power - b.jump_power).abs() > 1e-3
                    || (a.jump_height - b.jump_height).abs() > 1e-3
                    || (a.max_slope_angle - b.max_slope_angle).abs() > 1e-3
                    || a.auto_jump != b.auto_jump
                    || a.avatar_type != b.avatar_type
            }
            SettingsPage::AdditionalSettings => false,
        }
    }

    fn page_error(&self, page: SettingsPage) -> Option<String> {
        let d = self.cloud_draft.as_ref()?;
        match page {
            SettingsPage::BasicInfo => {
                if d.name.trim().is_empty() {
                    return Some("Experience name cannot be empty.".into());
                }
                if d.name.chars().count() > NAME_LIMIT {
                    return Some(format!("Name cannot exceed {NAME_LIMIT} characters."));
                }
                if self.name_moderated_err {
                    return Some("Name was moderated by Roblox.".into());
                }
                if d.description.chars().count() > DESC_LIMIT {
                    return Some(format!("Description cannot exceed {DESC_LIMIT} characters."));
                }
                if self.desc_moderated_err {
                    return Some("Description was moderated by Roblox.".into());
                }
                if d.playable_devices.is_empty() {
                    return Some("Select at least one playable device.".into());
                }
                None
            }
            SettingsPage::Monetization => {
                if d.is_for_sale {
                    if let Err(err) = validate_paid_access_price(&d.price_text) {
                        return Some(err.into());
                    }
                }
                if d.allow_private_servers {
                    if let Err(err) = validate_private_server_price(&d.private_server_price_text) {
                        return Some(err.into());
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn has_any_error(&self) -> bool {
        SettingsPage::ALL.iter().any(|&p| self.page_error(p).is_some())
    }

    fn build_config_patch(&self) -> ConfigurationPatch {
        let (Some(b), Some(d)) = (self.cloud_base(), &self.cloud_draft) else {
            return ConfigurationPatch::default();
        };
        let mut patch = ConfigurationPatch::default();
        if d.name != b.name {
            patch.name = Some(d.name.clone());
        }
        if d.description != b.description {
            patch.description = Some(d.description.clone());
        }
        if d.genre != b.genre {
            patch.genre = Some(d.genre.clone());
        }
        if d.playable_devices != b.playable_devices {
            patch.playable_devices = Some(d.playable_devices.clone());
        }
        if d.playability.is_friends_only() != b.playability.is_friends_only() && d.playability.is_active() {
            patch.is_friends_only = Some(d.playability.is_friends_only());
        }
        if d.is_for_sale != b.is_for_sale {
            patch.is_for_sale = Some(d.is_for_sale);
        }
        if d.is_for_sale && d.price_text != b.price_text {
            patch.price = d.parsed_price();
        }
        if d.allow_private_servers != b.allow_private_servers {
            patch.allow_private_servers = Some(d.allow_private_servers);
        }
        if d.allow_private_servers && d.private_server_price_text != b.private_server_price_text {
            patch.private_server_price = d.parsed_private_server_price();
        }
        if d.studio_access_to_apis_allowed != b.studio_access_to_apis_allowed {
            patch.studio_access_to_apis_allowed = Some(d.studio_access_to_apis_allowed);
        }
        if d.allow_third_party_sales != b.allow_third_party_sales {
            patch.allow_third_party_sales = Some(d.allow_third_party_sales);
        }
        if d.allow_third_party_teleports != b.allow_third_party_teleports {
            patch.allow_third_party_teleports = Some(d.allow_third_party_teleports);
        }
        if d.allow_mesh_texture_apis != b.allow_mesh_texture_apis {
            patch.allow_mesh_texture_apis = Some(d.allow_mesh_texture_apis);
        }
        if d.allow_rewarded_ads != b.allow_rewarded_ads {
            patch.allow_rewarded_ads = Some(d.allow_rewarded_ads);
        }
        patch
    }

    pub fn reset_for_new_place(&mut self) {
        rustudio_core::experience_security::clear_security();
        self.loaded_universe = None;
        self.loading = false;
        self.load_error = None;
        self.snapshot = None;
        self.cloud_base = None;
        self.cloud_draft = None;
        self.pending_icon = None;
        self.pending_icon_tex = None;
        self.pending_thumbs.clear();
        self.pending_thumb_tex.clear();
        self.save_status = None;
        self.secret_edit = None;
        self.game_pass_draft = None;
        self.dev_product_draft = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.badge_draft = None;
        }
        self.icon_pick_target = IconPickTarget::ExperienceIcon;
        self.copied_id = None;
        self.confirm_discard = false;
        self.confirm_console = false;
        self.confirm_disable_private_servers = false;
        self.questionnaire_busy = false;
        self.questionnaire_status = None;
        self.confirm_refill_questionnaire = false;
    }
}

// ------------------------------------------------------------------ Editor integration

impl Editor {
    fn sync_runtime_experience_security(snap: &GameSettingsSnapshot) {
        rustudio_core::experience_security::set_security(
            rustudio_core::experience_security::ExperienceSecurity {
                universe_id: snap.config.universe_id,
                studio_access_to_apis_allowed: snap.config.studio_access_to_apis_allowed,
                allow_third_party_sales: snap.config.allow_third_party_sales,
                allow_third_party_teleports: snap.config.allow_third_party_teleports,
                allow_mesh_texture_apis: snap.config.allow_mesh_texture_apis,
            },
        );
    }

    fn sync_runtime_experience_security_from_draft(universe_id: u64, draft: &CloudDraft) {
        rustudio_core::experience_security::set_security(
            rustudio_core::experience_security::ExperienceSecurity {
                universe_id,
                studio_access_to_apis_allowed: draft.studio_access_to_apis_allowed,
                allow_third_party_sales: draft.allow_third_party_sales,
                allow_third_party_teleports: draft.allow_third_party_teleports,
                allow_mesh_texture_apis: draft.allow_mesh_texture_apis,
            },
        );
    }
    fn find_service_ref(&self, class_name: &str) -> Option<Ref> {
        let root = self.game.doc.dom.root_ref();
        let root_inst = self.game.doc.dom.get_by_ref(root)?;
        root_inst.children().iter().copied().find(|&c| {
            self.game
                .doc
                .dom
                .get_by_ref(c)
                .is_some_and(|inst| inst.class == class_name)
        })
    }

    fn read_local_draft(&self) -> LocalDraft {
        let mut d = LocalDraft::default();
        if let Some(hs) = self.find_service_ref("HttpService") {
            if let Some(Variant::Bool(b)) = self.game.doc.prop(hs, "HttpEnabled") {
                d.http_enabled = b;
            }
        }
        if let Some(asvc) = self.find_service_ref("AssetService") {
            if let Some(Variant::Bool(b)) = self.game.doc.prop(asvc, "AllowInsertFreeAssets") {
                d.allow_insert_free_assets = b;
            }
        }
        if let Some(ws) = self.find_service_ref("Workspace") {
            if let Some(Variant::Float32(g)) = self.game.doc.prop(ws, "Gravity") {
                d.gravity = g;
            }
        }
        if let Some(sp) = self.find_service_ref("StarterPlayer") {
            if let Some(Variant::Float32(v)) = self.game.doc.prop(sp, "CharacterWalkSpeed") {
                d.walk_speed = v;
            }
            if let Some(Variant::Bool(v)) = self.game.doc.prop(sp, "CharacterUseJumpPower") {
                d.use_jump_power = v;
            }
            if let Some(Variant::Float32(v)) = self.game.doc.prop(sp, "CharacterJumpPower") {
                d.jump_power = v;
            }
            if let Some(Variant::Float32(v)) = self.game.doc.prop(sp, "CharacterJumpHeight") {
                d.jump_height = v;
            }
            if let Some(Variant::Float32(v)) = self.game.doc.prop(sp, "CharacterMaxSlopeAngle") {
                d.max_slope_angle = v;
            }
            if let Some(Variant::Bool(v)) = self.game.doc.prop(sp, "AutoJumpEnabled") {
                d.auto_jump = v;
            }
        }
        d.avatar_type = self.avatar_type();
        d
    }

    fn apply_local_draft(&mut self) {
        let d = self.game_settings.local_draft.clone();
        let b = self.game_settings.local_base.clone();
        let mut edits: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
        let root = self.game.doc.dom.root_ref();

        if d.http_enabled != b.http_enabled {
            let hs = self.find_service_ref("HttpService").unwrap_or_else(|| {
                let ib = rbx_dom_weak::InstanceBuilder::new("HttpService").with_name("HttpService");
                self.game.doc.dom.insert(root, ib)
            });
            edits.push((hs, rbx_dom_weak::ustr("HttpEnabled"), Variant::Bool(d.http_enabled)));
        }
        if d.allow_insert_free_assets != b.allow_insert_free_assets {
            let asvc = self.find_service_ref("AssetService").unwrap_or_else(|| {
                let ib = rbx_dom_weak::InstanceBuilder::new("AssetService").with_name("AssetService");
                self.game.doc.dom.insert(root, ib)
            });
            edits.push((
                asvc,
                rbx_dom_weak::ustr("AllowInsertFreeAssets"),
                Variant::Bool(d.allow_insert_free_assets),
            ));
        }
        if (d.gravity - b.gravity).abs() > 1e-3 {
            if let Some(ws) = self.find_service_ref("Workspace") {
                edits.push((ws, rbx_dom_weak::ustr("Gravity"), Variant::Float32(d.gravity)));
            }
        }
        if let Some(sp) = self.find_service_ref("StarterPlayer") {
            if (d.walk_speed - b.walk_speed).abs() > 1e-3 {
                edits.push((sp, rbx_dom_weak::ustr("CharacterWalkSpeed"), Variant::Float32(d.walk_speed)));
            }
            if d.use_jump_power != b.use_jump_power {
                edits.push((sp, rbx_dom_weak::ustr("CharacterUseJumpPower"), Variant::Bool(d.use_jump_power)));
            }
            if (d.jump_power - b.jump_power).abs() > 1e-3 {
                edits.push((sp, rbx_dom_weak::ustr("CharacterJumpPower"), Variant::Float32(d.jump_power)));
            }
            if (d.jump_height - b.jump_height).abs() > 1e-3 {
                edits.push((sp, rbx_dom_weak::ustr("CharacterJumpHeight"), Variant::Float32(d.jump_height)));
            }
            if (d.max_slope_angle - b.max_slope_angle).abs() > 1e-3 {
                edits.push((
                    sp,
                    rbx_dom_weak::ustr("CharacterMaxSlopeAngle"),
                    Variant::Float32(d.max_slope_angle),
                ));
            }
            if d.auto_jump != b.auto_jump {
                edits.push((sp, rbx_dom_weak::ustr("AutoJumpEnabled"), Variant::Bool(d.auto_jump)));
            }
        }
        if !edits.is_empty() {
            self.game.doc.set_props("Experience Settings", edits, None);
        }
        if d.avatar_type != b.avatar_type {
            self.set_avatar_type(d.avatar_type);
        }
        self.game_settings.local_base = d;
    }

    /// Opens Experience Settings (File > Experience Settings or Home > Settings).
    pub fn open_game_settings(&mut self) {
        self.cloud.settings_open = true;
        let local = self.read_local_draft();
        self.game_settings.local_base = local.clone();
        self.game_settings.local_draft = local;
        let secrets = load_local_secrets();
        self.game_settings.secrets_base = secrets.clone();
        self.game_settings.secrets_draft = secrets;
        self.game_settings.save_status = None;
        self.game_settings.secret_edit = None;
        self.game_settings.confirm_discard = false;

        if let Some(o) = self.game.doc.cloud.clone() {
            if self.game_settings.loaded_universe != Some(o.universe_id) || self.game_settings.snapshot.is_none() {
                self.fetch_game_settings_async(o.universe_id, o.root_place_id);
            }
        }
    }

    fn fetch_game_settings_async(&mut self, universe_id: u64, root_place_id: u64) {
        self.game_settings.loaded_universe = Some(universe_id);
        self.game_settings.loading = true;
        self.game_settings.load_error = None;
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result = match api() {
                    Some(a) => a
                        .fetch_game_settings_async(universe_id, root_place_id)
                        .await
                        .map_err(|e| e.0),
                    None => Err(
                        "Sign in to your Roblox account to load and edit cloud experience settings."
                            .into(),
                    ),
                };
                let _ = tx.send(WorkerMsg::Loaded { universe_id, result });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let result = match api() {
                Some(a) => a.fetch_game_settings(universe_id, root_place_id).map_err(|e| e.0),
                None => Err("Sign in to your Roblox account to load and edit cloud experience settings.".into()),
            };
            let _ = tx.send(WorkerMsg::Loaded { universe_id, result });
        });
    }

    fn request_remote_asset_image(&mut self, asset_id: u64, size: &'static str) {
        if asset_id == 0
            || self.game_settings.remote_textures.contains_key(&asset_id)
            || self.game_settings.remote_requested.contains_key(&asset_id)
        {
            return;
        }
        self.game_settings.remote_requested.insert(asset_id, true);
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(a) = api() else { return };
                if let Ok(bytes) = a.fetch_asset_thumbnail_bytes_async(asset_id, size).await {
                    if let Some(image) = decode_color_image(&bytes) {
                        let _ = tx.send(WorkerMsg::ImageLoaded { asset_id, image });
                        if let Some(c) = &ctx {
                            c.request_repaint();
                        }
                    }
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let Some(a) = api() else { return };
            if let Ok(bytes) = a.fetch_asset_thumbnail_bytes(asset_id, size) {
                if let Some(image) = decode_color_image(&bytes) {
                    let _ = tx.send(WorkerMsg::ImageLoaded { asset_id, image });
                }
            }
        });
    }

    /// Handles a picked local image file for Experience Icon, Screenshot, or Monetization item icon.
    pub fn game_settings_picked_image(&mut self, is_icon: bool, path: PathBuf) {
        let Ok(bytes) = std::fs::read(&path) else {
            if is_icon {
                self.game_settings.icon_pick_target = IconPickTarget::ExperienceIcon;
            }
            self.game_settings.save_status = Some(Err(format!("Could not read {}", path.display())));
            return;
        };
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("image.png")
            .to_string();
        self.game_settings_picked_image_bytes(is_icon, filename, bytes);
    }

    /// Handles picked image bytes (used directly by the browser file picker on `wasm32`).
    pub fn game_settings_picked_image_bytes(&mut self, is_icon: bool, filename: String, bytes: Vec<u8>) {
        let target = if is_icon {
            std::mem::take(&mut self.game_settings.icon_pick_target)
        } else {
            IconPickTarget::ExperienceIcon
        };
        if bytes.len() > MAX_IMAGE_BYTES {
            let msg = "Image exceeds Roblox's 20 MB upload limit.".to_string();
            match target {
                IconPickTarget::ExperienceIcon => {
                    self.game_settings.save_status = Some(Err(msg));
                }
                IconPickTarget::GamePass => {
                    if let Some(gp) = self.game_settings.game_pass_draft.as_mut() {
                        gp.error = Some(msg);
                    } else {
                        self.game_settings.save_status = Some(Err(msg));
                    }
                }
                IconPickTarget::DevProduct => {
                    if let Some(dp) = self.game_settings.dev_product_draft.as_mut() {
                        dp.error = Some(msg);
                    } else {
                        self.game_settings.save_status = Some(Err(msg));
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                IconPickTarget::Badge => {
                    if let Some(bd) = self.game_settings.badge_draft.as_mut() {
                        bd.error = Some(msg);
                    } else {
                        self.game_settings.save_status = Some(Err(msg));
                    }
                }
            }
            return;
        }
        let filename = if filename.is_empty() { "image.png".into() } else { filename };
        if is_icon {
            match target {
                IconPickTarget::ExperienceIcon => {
                    let preview = decode_color_image(&bytes);
                    let pending = PendingImage { filename, bytes, preview };
                    self.game_settings.pending_icon = Some(pending);
                    self.game_settings.pending_icon_tex = None;
                }
                IconPickTarget::GamePass => {
                    if let Some(gp) = self.game_settings.game_pass_draft.as_mut() {
                        let mime = mime_for_image_filename(&filename);
                        gp.icon = Some(PickedIcon { filename, mime, bytes });
                        gp.error = None;
                    }
                }
                IconPickTarget::DevProduct => {
                    if let Some(dp) = self.game_settings.dev_product_draft.as_mut() {
                        let mime = mime_for_image_filename(&filename);
                        dp.icon = Some(PickedIcon { filename, mime, bytes });
                        dp.error = None;
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                IconPickTarget::Badge => {
                    if let Some(bd) = self.game_settings.badge_draft.as_mut() {
                        let mime = mime_for_image_filename(&filename);
                        bd.icon = Some(PickedIcon { filename, mime, bytes });
                        bd.error = None;
                    }
                }
            }
        } else {
            let preview = decode_color_image(&bytes);
            let pending = PendingImage { filename, bytes, preview };
            self.game_settings.pending_thumbs.push(pending);
            self.game_settings.pending_thumb_tex.push(None);
        }
    }

    fn poll_game_settings(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.game_settings.rx.try_recv() {
            match msg {
                WorkerMsg::Loaded { universe_id, result } => {
                    if self.game_settings.loaded_universe != Some(universe_id) {
                        continue;
                    }
                    self.game_settings.loading = false;
                    match result {
                        Ok(snap) => {
                            Self::sync_runtime_experience_security(&snap);
                            self.cloud.status = Some((universe_id, snap.team_create.clone()));
                            let draft = CloudDraft::from_snapshot(&snap);
                            let icon_id = snap.icon.image_id;
                            let thumb_ids: Vec<u64> =
                                snap.thumbnails.iter().filter_map(|t| t.image_id).collect();
                            self.game_settings.snapshot = Some(snap);
                            self.game_settings.cloud_base = Some(draft.clone());
                            self.game_settings.cloud_draft = Some(draft);
                            self.game_settings.load_error = None;
                            if let Some(id) = icon_id {
                                self.request_remote_asset_image(id, "150x150");
                            }
                            for id in thumb_ids {
                                self.request_remote_asset_image(id, "420x420");
                            }
                        }
                        Err(e) => {
                            self.game_settings.load_error = Some(e);
                        }
                    }
                }
                WorkerMsg::ImageLoaded { asset_id, image } => {
                    let tex = ctx.load_texture(
                        format!("gs_img_{asset_id}"),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.game_settings.remote_textures.insert(asset_id, tex);
                }
                WorkerMsg::Saved { universe_id, result } => {
                    self.game_settings.saving = false;
                    match result {
                        Ok(new_snap) => {
                            self.game_settings.name_moderated_err = false;
                            self.game_settings.desc_moderated_err = false;
                            self.game_settings.vip_cooldown_err = None;
                            self.game_settings.pending_icon = None;
                            self.game_settings.pending_icon_tex = None;
                            self.game_settings.pending_thumbs.clear();
                            self.game_settings.pending_thumb_tex.clear();
                            if let Some(snap) = new_snap {
                                Self::sync_runtime_experience_security(&snap);
                                if let Some(origin) = self.game.doc.cloud.as_mut() {
                                    if origin.universe_id == universe_id && !snap.config.name.is_empty() {
                                        origin.experience = snap.config.name.clone();
                                    }
                                }
                                let icon_id = snap.icon.image_id;
                                let thumb_ids: Vec<u64> =
                                    snap.thumbnails.iter().filter_map(|t| t.image_id).collect();
                                let draft = CloudDraft::from_snapshot(&snap);
                                self.game_settings.cloud_base = Some(draft.clone());
                                self.game_settings.cloud_draft = Some(draft);
                                self.game_settings.snapshot = Some(snap);
                                if let Some(id) = icon_id {
                                    self.game_settings.remote_textures.remove(&id);
                                    self.game_settings.remote_requested.remove(&id);
                                    self.request_remote_asset_image(id, "150x150");
                                }
                                for id in thumb_ids {
                                    self.request_remote_asset_image(id, "420x420");
                                }
                            } else if let Some(draft) = self.game_settings.cloud_draft.as_ref() {
                                Self::sync_runtime_experience_security_from_draft(universe_id, draft);
                                self.game_settings.cloud_base = Some(draft.clone());
                            }
                            self.game_settings.save_status = Some(Ok("Experience settings saved.".into()));
                            self.info("Saved Experience Settings.");
                        }
                        Err(fail) => {
                            self.game_settings.name_moderated_err = fail.name_moderated;
                            self.game_settings.desc_moderated_err = fail.description_moderated;
                            self.game_settings.vip_cooldown_err = fail.vip_price_cooldown;
                            self.game_settings.save_status = Some(Err(fail.message.clone()));
                            self.warn(format!("Experience Settings save failed: {}", fail.message));
                        }
                    }
                }
                WorkerMsg::DevProductSaved { universe_id, result } => {
                    if let Some(dp) = self.game_settings.dev_product_draft.as_mut() {
                        dp.busy = false;
                    }
                    match result {
                        Ok(products) => {
                            if let Some(old_id) = self
                                .game_settings
                                .dev_product_draft
                                .as_ref()
                                .filter(|d| d.icon.is_some())
                                .and_then(|d| d.old_icon_asset_id)
                            {
                                self.game_settings.remote_textures.remove(&old_id);
                                self.game_settings.remote_requested.remove(&old_id);
                            }
                            if let Some(snap) = self.game_settings.snapshot.as_mut() {
                                if snap.config.universe_id == universe_id {
                                    snap.monetization.dev_products = products;
                                }
                            }
                            self.game_settings.dev_product_draft = None;
                            self.game_settings.save_status = Some(Ok("Developer product saved.".into()));
                        }
                        Err(e) => {
                            if let Some(dp) = self.game_settings.dev_product_draft.as_mut() {
                                dp.error = Some(e);
                            }
                        }
                    }
                }
                WorkerMsg::GamePassSaved { universe_id, result } => {
                    if let Some(gp) = self.game_settings.game_pass_draft.as_mut() {
                        gp.busy = false;
                    }
                    match result {
                        Ok(passes) => {
                            if let Some(old_id) = self
                                .game_settings
                                .game_pass_draft
                                .as_ref()
                                .filter(|d| d.icon.is_some())
                                .and_then(|d| d.old_icon_asset_id)
                            {
                                self.game_settings.remote_textures.remove(&old_id);
                                self.game_settings.remote_requested.remove(&old_id);
                            }
                            if let Some(snap) = self.game_settings.snapshot.as_mut() {
                                if snap.config.universe_id == universe_id {
                                    snap.monetization.game_passes = passes;
                                }
                            }
                            self.game_settings.game_pass_draft = None;
                            self.game_settings.save_status = Some(Ok("Game pass saved.".into()));
                        }
                        Err(e) => {
                            if let Some(gp) = self.game_settings.game_pass_draft.as_mut() {
                                gp.error = Some(e);
                            }
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                WorkerMsg::BadgeSaved { universe_id, result } => {
                    if let Some(bd) = self.game_settings.badge_draft.as_mut() {
                        bd.busy = false;
                    }
                    match result {
                        Ok(badges) => {
                            if let Some(old_id) = self
                                .game_settings
                                .badge_draft
                                .as_ref()
                                .filter(|d| d.icon.is_some())
                                .and_then(|d| d.old_icon_asset_id)
                            {
                                self.game_settings.remote_textures.remove(&old_id);
                                self.game_settings.remote_requested.remove(&old_id);
                            }
                            if let Some(snap) = self.game_settings.snapshot.as_mut() {
                                if snap.config.universe_id == universe_id {
                                    snap.monetization.badges = badges;
                                }
                            }
                            self.game_settings.badge_draft = None;
                            self.game_settings.save_status = Some(Ok("Badge saved.".into()));
                        }
                        Err(e) => {
                            if let Some(bd) = self.game_settings.badge_draft.as_mut() {
                                bd.error = Some(e);
                            }
                        }
                    }
                }
                WorkerMsg::QuestionnaireCompleted { universe_id, result } => {
                    if self.game_settings.loaded_universe != Some(universe_id) {
                        continue;
                    }
                    self.game_settings.questionnaire_busy = false;
                    self.game_settings.confirm_refill_questionnaire = false;
                    match result {
                        Ok(res) => {
                            if let Some(g) = res.guidelines.clone() {
                                if let Some(snap) = self.game_settings.snapshot.as_mut() {
                                    if snap.config.universe_id == universe_id {
                                        snap.guidelines = Some(g);
                                    }
                                }
                            }
                            let msg = res.summary_text();
                            self.game_settings.questionnaire_status = Some(Ok(msg.clone()));
                            if matches!(
                                &self.game_settings.save_status,
                                Some(Err(e)) if e.to_ascii_lowercase().contains("questionnaire")
                                    || e.to_ascii_lowercase().contains("content rating")
                            ) {
                                self.game_settings.save_status = Some(Ok(msg.clone()));
                            }
                            self.info(msg);
                        }
                        Err(e) => {
                            self.game_settings.questionnaire_status = Some(Err(e.clone()));
                            self.warn(format!("Auto-fill maturity questionnaires failed: {e}"));
                        }
                    }
                }
            }
            ctx.request_repaint();
        }
    }

    fn save_game_settings(&mut self) {
        self.game_settings.save_status = None;
        self.game_settings.name_moderated_err = false;
        self.game_settings.desc_moderated_err = false;
        self.game_settings.vip_cooldown_err = None;

        // 1. Apply local DataModel settings (undoable)
        if self.game_settings.local_dirty() {
            self.apply_local_draft();
        }

        // 2. Persist Local Secrets (StudioService.Secrets format)
        if self.game_settings.secrets_dirty() {
            for r in &mut self.game_settings.secrets_draft {
                r.updated = false;
            }
            if let Err(e) = save_local_secrets(&self.game_settings.secrets_draft) {
                self.game_settings.save_status = Some(Err(format!("Failed to save local secrets: {e}")));
                return;
            }
            self.game_settings.secrets_base = self.game_settings.secrets_draft.clone();
        }

        // 3. Dispatch cloud mutations if any cloud field changed
        if !self.game_settings.cloud_dirty() {
            self.game_settings.save_status = Some(Ok("Local settings saved.".into()));
            return;
        }
        let Some(origin) = self.game.doc.cloud.clone() else {
            self.game_settings.save_status = Some(Ok("Local settings saved.".into()));
            return;
        };
        let (Some(snap), Some(draft)) = (self.game_settings.snapshot.clone(), self.game_settings.cloud_draft.clone())
        else {
            return;
        };

        let patch = self.game_settings.build_config_patch();
        let active_change = if draft.playability.is_active() != snap.config.is_active {
            Some(draft.playability.is_active())
        } else {
            None
        };
        let comm_audio = (draft.audio_enabled != snap.communication.audio_enabled).then_some(draft.audio_enabled);
        let comm_video = (draft.video_enabled != snap.communication.video_enabled).then_some(draft.video_enabled);
        let comm_chat = (draft.chat_group_api_enabled != snap.communication.chat_group_api_enabled)
            .then_some(draft.chat_group_api_enabled);
        let pending_icon = self
            .game_settings
            .pending_icon
            .as_ref()
            .map(|p| (p.filename.clone(), p.bytes.clone()));
        let pending_thumbs: Vec<(String, Vec<u8>)> = self
            .game_settings
            .pending_thumbs
            .iter()
            .map(|p| (p.filename.clone(), p.bytes.clone()))
            .collect();
        let deleted_thumbs = draft.deleted_thumbnails.clone();
        let orig_order: Vec<u64> = snap.thumbnails.iter().map(|t| t.id).collect();
        let new_order: Vec<u64> = draft.thumbnails.iter().map(|t| t.id).collect();
        let alt_changes: Vec<(u64, String)> = draft
            .thumbnails
            .iter()
            .filter_map(|t| {
                let old = snap.thumbnails.iter().find(|o| o.id == t.id)?;
                (old.alt_text != t.alt_text).then(|| (t.id, t.alt_text.clone()))
            })
            .collect();

        let universe_id = origin.universe_id;
        let root_place_id = origin.root_place_id;
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        self.game_settings.saving = true;

        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let notify = |ctx: &Option<egui::Context>| {
                    if let Some(c) = ctx {
                        c.request_repaint();
                    }
                };
                let Some(a) = api() else {
                    let _ = tx.send(WorkerMsg::Saved {
                        universe_id,
                        result: Err(SaveFailure {
                            message: "Sign in to Roblox to save cloud experience settings.".into(),
                            name_moderated: false,
                            description_moderated: false,
                            vip_price_cooldown: None,
                        }),
                    });
                    notify(&ctx);
                    return;
                };
                let fail = |message: String| SaveFailure {
                    message,
                    name_moderated: false,
                    description_moderated: false,
                    vip_price_cooldown: None,
                };

                if let Some(active) = active_change {
                    if let Err(e) = a.set_universe_active_async(universe_id, active).await {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                let mut patched_cfg: Option<serde_json::Value> = None;
                if !patch.is_empty() {
                    match a.patch_universe_configuration_async(universe_id, &patch).await {
                        Ok(resp) => patched_cfg = resp,
                        Err(e) => {
                            let _ = tx.send(WorkerMsg::Saved {
                                universe_id,
                                result: Err(SaveFailure {
                                    message: e.message,
                                    name_moderated: e.name_moderated,
                                    description_moderated: e.description_moderated,
                                    vip_price_cooldown: e.vip_price_cooldown,
                                }),
                            });
                            notify(&ctx);
                            return;
                        }
                    }
                }
                if comm_audio.is_some() || comm_video.is_some() || comm_chat.is_some() {
                    if let Err(e) = a
                        .set_communication_settings_async(
                            universe_id,
                            comm_audio,
                            comm_video,
                            comm_chat,
                        )
                        .await
                    {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                if let Some((fname, bytes)) = pending_icon {
                    if let Err(e) = a.upload_universe_icon_async(universe_id, &fname, &bytes).await {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                for tid in deleted_thumbs {
                    if let Err(e) = a.delete_universe_thumbnail_async(universe_id, tid).await {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                let mut final_order = new_order.clone();
                for (fname, bytes) in pending_thumbs {
                    match a.upload_universe_thumbnail_async(universe_id, &fname, &bytes).await {
                        Ok(new_id) if new_id != 0 => final_order.push(new_id),
                        Ok(_) => {}
                        Err(e) => {
                            let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                            notify(&ctx);
                            return;
                        }
                    }
                }
                if final_order != orig_order && !final_order.is_empty() {
                    if let Err(e) = a.set_thumbnail_order_async(universe_id, &final_order).await {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                for (tid, alt) in alt_changes {
                    if let Err(e) = a.set_thumbnail_alt_text_async(universe_id, tid, &alt).await {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        notify(&ctx);
                        return;
                    }
                }
                let mut refreshed = a.fetch_game_settings_async(universe_id, root_place_id).await.ok();
                if let (Some(snap), Some(resp)) = (refreshed.as_mut(), patched_cfg.as_ref()) {
                    snap.config.apply_patch_response(resp);
                }
                let _ = tx.send(WorkerMsg::Saved { universe_id, result: Ok(refreshed) });
                notify(&ctx);
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let Some(a) = api() else {
                let _ = tx.send(WorkerMsg::Saved {
                    universe_id,
                    result: Err(SaveFailure {
                        message: "Sign in to Roblox to save cloud experience settings.".into(),
                        name_moderated: false,
                        description_moderated: false,
                        vip_price_cooldown: None,
                    }),
                });
                return;
            };
            let fail = |message: String| SaveFailure {
                message,
                name_moderated: false,
                description_moderated: false,
                vip_price_cooldown: None,
            };

            if let Some(active) = active_change {
                if let Err(e) = a.set_universe_active(universe_id, active) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            let mut patched_cfg: Option<serde_json::Value> = None;
            if !patch.is_empty() {
                match a.patch_universe_configuration(universe_id, &patch) {
                    Ok(resp) => patched_cfg = resp,
                    Err(e) => {
                        let _ = tx.send(WorkerMsg::Saved {
                            universe_id,
                            result: Err(SaveFailure {
                                message: e.message,
                                name_moderated: e.name_moderated,
                                description_moderated: e.description_moderated,
                                vip_price_cooldown: e.vip_price_cooldown,
                            }),
                        });
                        return;
                    }
                }
            }
            if comm_audio.is_some() || comm_video.is_some() || comm_chat.is_some() {
                if let Err(e) = a.set_communication_settings(universe_id, comm_audio, comm_video, comm_chat) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            if let Some((fname, bytes)) = pending_icon {
                if let Err(e) = a.upload_universe_icon(universe_id, &fname, &bytes) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            for tid in deleted_thumbs {
                if let Err(e) = a.delete_universe_thumbnail(universe_id, tid) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            let mut final_order = new_order.clone();
            for (fname, bytes) in pending_thumbs {
                match a.upload_universe_thumbnail(universe_id, &fname, &bytes) {
                    Ok(new_id) if new_id != 0 => final_order.push(new_id),
                    Ok(_) => {}
                    Err(e) => {
                        let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                        return;
                    }
                }
            }
            if final_order != orig_order && !final_order.is_empty() {
                if let Err(e) = a.set_thumbnail_order(universe_id, &final_order) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            for (tid, alt) in alt_changes {
                if let Err(e) = a.set_thumbnail_alt_text(universe_id, tid, &alt) {
                    let _ = tx.send(WorkerMsg::Saved { universe_id, result: Err(fail(e.0)) });
                    return;
                }
            }
            let mut refreshed = a.fetch_game_settings(universe_id, root_place_id).ok();
            if let (Some(snap), Some(resp)) = (refreshed.as_mut(), patched_cfg.as_ref()) {
                snap.config.apply_patch_response(resp);
            }
            let _ = tx.send(WorkerMsg::Saved { universe_id, result: Ok(refreshed) });
        });
    }

    // ------------------------------------------------------------------ Window UI

    /// Studio's Experience Settings dialog (replaces the old read-only `place_info_window`).
    pub fn game_settings_window(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        {
            self.game_settings.repaint_ctx = Some(ctx.clone());
        }
        self.poll_game_settings(ctx);
        if !self.cloud.settings_open {
            return;
        }

        // First-frame lazy init if opened via CLI flag (`--roblox-picker settings`).
        if self.game_settings.local_base == LocalDraft::default()
            && self.game_settings.local_draft == LocalDraft::default()
        {
            let local = self.read_local_draft();
            self.game_settings.local_base = local.clone();
            self.game_settings.local_draft = local;
        }
        if let Some(o) = self.game.doc.cloud.clone() {
            if self.game_settings.loaded_universe != Some(o.universe_id) && !self.game_settings.loading {
                self.fetch_game_settings_async(o.universe_id, o.root_place_id);
            }
        }

        // Upload any freshly picked local image previews as textures.
        if let Some(p) = &self.game_settings.pending_icon {
            if self.game_settings.pending_icon_tex.is_none() {
                if let Some(img) = p.preview.clone() {
                    self.game_settings.pending_icon_tex =
                        Some(ctx.load_texture("gs_pending_icon", img, egui::TextureOptions::LINEAR));
                }
            }
        }
        for i in 0..self.game_settings.pending_thumbs.len() {
            if self.game_settings.pending_thumb_tex.get(i).is_some_and(Option::is_none) {
                if let Some(img) = self.game_settings.pending_thumbs[i].preview.clone() {
                    self.game_settings.pending_thumb_tex[i] = Some(ctx.load_texture(
                        format!("gs_pending_thumb_{i}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }

        let mut want_close = false;
        let mut trigger_save = false;
        let mut trigger_retry = false;
        let mut trigger_publish_save = false;
        let mut pick_icon = false;
        let mut pick_thumb = false;
        let mut mon_actions = MonetizationActions::default();
        let mut trigger_auto_fill_questionnaire = false;

        let screen = ctx.content_rect();
        let [ins_l, ins_t, ins_r, ins_b] = crate::android_bridge::safe_insets_for(ctx);
        let safe = Rect::from_min_max(
            Pos2::new(screen.min.x + ins_l, screen.min.y + ins_t),
            Pos2::new(
                (screen.max.x - ins_r).max(screen.min.x + ins_l + 260.0),
                (screen.max.y - ins_b).max(screen.min.y + ins_t + 260.0),
            ),
        );
        let narrow_screen = safe.width() < 720.0;
        let pad = if narrow_screen { Vec2::splat(12.0) } else { Vec2::splat(40.0) };
        let max_size = (safe.size() - pad).max(Vec2::new(260.0, 260.0));
        let def_size = Vec2::new(940.0, 630.0).min(max_size);
        let min_size = Vec2::new(720.0, 460.0).min(max_size);
        let def_pos = safe.center() - def_size * 0.5;

        let mut window_open = true;
        egui::Window::new("Experience Settings")
            .id(egui::Id::new("experience_settings_dialog"))
            .open(&mut window_open)
            .constrain_to(safe)
            .default_size(def_size)
            .default_pos(def_pos)
            .min_size(min_size)
            .max_size(max_size)
            .resizable(!narrow_screen)
            .collapsible(false)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .inner_margin(egui::Margin::ZERO)
                    .stroke(Stroke::new(1.0, theme::divider())),
            )
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let compact = avail.width() < 720.0;
                let full = Rect::from_min_size(
                    avail.min,
                    Vec2::new(avail.width().max(260.0), avail.height().max(240.0)),
                );
                ui.allocate_rect(full, Sense::hover());

                let body_h = (full.height() - FOOTER_HEIGHT - 1.0).max(120.0);
                let hsep_rect = Rect::from_min_size(
                    Pos2::new(full.min.x, full.min.y + body_h),
                    Vec2::new(full.width(), 1.0),
                );
                let footer_rect = Rect::from_min_max(
                    Pos2::new(full.min.x, hsep_rect.max.y),
                    full.max,
                );

                let content_outer = if compact {
                    let tab_h = 74.0_f32.min((body_h * 0.35).max(58.0));
                    let tab_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), tab_h));
                    let top_sep = Rect::from_min_size(
                        Pos2::new(full.min.x, tab_rect.max.y),
                        Vec2::new(full.width(), 1.0),
                    );
                    let content = Rect::from_min_max(
                        Pos2::new(full.min.x, top_sep.max.y),
                        Pos2::new(full.max.x, full.min.y + body_h),
                    );
                    let p = ui.painter();
                    p.rect_filled(tab_rect, 0.0, theme::panel_dark());
                    p.rect_filled(content, 0.0, theme::panel());
                    p.rect_filled(footer_rect, 0.0, theme::panel_dark());
                    p.rect_filled(top_sep, 0.0, theme::divider());
                    p.rect_filled(hsep_rect, 0.0, theme::divider());

                    let tab_inner = tab_rect.shrink2(Vec2::new(10.0, 6.0));
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(tab_inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        |ui| {
                            ui.set_clip_rect(tab_rect);
                            self.draw_compact_tabs(ui);
                        },
                    );
                    content
                } else {
                    let sidebar_rect = Rect::from_min_size(full.min, Vec2::new(SIDEBAR_WIDTH, body_h));
                    let vsep_rect = Rect::from_min_size(
                        Pos2::new(sidebar_rect.max.x, full.min.y),
                        Vec2::new(1.0, body_h),
                    );
                    let content = Rect::from_min_max(
                        Pos2::new(vsep_rect.max.x, full.min.y),
                        Pos2::new(full.max.x, full.min.y + body_h),
                    );
                    let p = ui.painter();
                    p.rect_filled(sidebar_rect, 0.0, theme::panel_dark());
                    p.rect_filled(content, 0.0, theme::panel());
                    p.rect_filled(footer_rect, 0.0, theme::panel_dark());
                    p.rect_filled(vsep_rect, 0.0, theme::divider());
                    p.rect_filled(hsep_rect, 0.0, theme::divider());

                    let sidebar_inner = Rect::from_min_max(
                        Pos2::new(sidebar_rect.min.x, sidebar_rect.min.y + 8.0),
                        Pos2::new(sidebar_rect.max.x, sidebar_rect.max.y - 8.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(sidebar_inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        |ui| {
                            ui.set_clip_rect(sidebar_rect);
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            self.draw_sidebar(ui);
                        },
                    );
                    content
                };

                // ---- Content Pane ----
                let (pad_l, pad_r, pad_t, pad_b) = if compact {
                    (12.0, 12.0, 12.0, 10.0)
                } else {
                    (26.0, 18.0, 18.0, 14.0)
                };
                let content_inner = Rect::from_min_max(
                    Pos2::new(content_outer.min.x + pad_l, content_outer.min.y + pad_t),
                    Pos2::new(
                        (content_outer.max.x - pad_r).max(content_outer.min.x + pad_l + 180.0),
                        (content_outer.max.y - pad_b).max(content_outer.min.y + pad_t + 80.0),
                    ),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(content_inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(content_outer);
                        // The single-line footer can cut off the reason and recovery steps.
                        if let Some(Err(err)) = &self.game_settings.save_status {
                            let mut dismiss = false;
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(180, 48, 48, 36))
                                .stroke(Stroke::new(1.0, theme::error().gamma_multiply(0.7)))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                        dismiss = ui
                                            .add(egui::Button::new(RichText::new("×").size(14.0).color(theme::error())).frame(false))
                                            .on_hover_text("Dismiss")
                                            .clicked();
                                        ui.vertical(|ui| {
                                            ui.add(egui::Label::new(RichText::new(err).size(12.0).color(theme::error())).wrap());
                                        });
                                    });
                                });
                            ui.add_space(8.0);
                            if dismiss {
                                self.game_settings.save_status = None;
                            }
                        }
                        egui::ScrollArea::vertical()
                            .id_salt(("gs_scroll", self.game_settings.page))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width((content_inner.width() - 12.0).max(200.0));
                                self.draw_page_content(
                                    ui,
                                    &mut trigger_retry,
                                    &mut trigger_publish_save,
                                    &mut pick_icon,
                                    &mut pick_thumb,
                                    &mut mon_actions,
                                    &mut trigger_auto_fill_questionnaire,
                                );
                            });
                    },
                );

                // ---- Sticky Footer (52px) ----
                let footer_inner = footer_rect.shrink2(Vec2::new(if compact { 10.0 } else { 18.0 }, 10.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(footer_inner)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(footer_rect);
                        self.draw_footer(ui, &mut want_close, &mut trigger_save);
                    },
                );
            });

        if !window_open {
            want_close = true;
        }
        if want_close {
            if self.game_settings.is_dirty() && !self.game_settings.saving {
                self.game_settings.confirm_discard = true;
            } else {
                self.cloud.settings_open = false;
            }
        }
        if trigger_save && !self.game_settings.saving && !self.game_settings.has_any_error() {
            self.save_game_settings();
        }
        if trigger_retry {
            if let Some(o) = self.game.doc.cloud.clone() {
                self.fetch_game_settings_async(o.universe_id, o.root_place_id);
            }
        }
        if trigger_publish_save {
            self.open_roblox_destination(VersionType::Saved);
        }
        if pick_icon {
            self.game_settings.icon_pick_target = IconPickTarget::ExperienceIcon;
            let d = rfd::AsyncFileDialog::new().add_filter("Image (PNG/JPG)", &["png", "jpg", "jpeg"]);
            self.dialogs.start(Purpose::GameSettingsIcon, d, Kind::PickFile);
        }
        if pick_thumb {
            let d = rfd::AsyncFileDialog::new().add_filter("Image (PNG/JPG)", &["png", "jpg", "jpeg"]);
            self.dialogs.start(Purpose::GameSettingsThumbnail, d, Kind::PickFile);
        }
        if let Some(target) = mon_actions.pick_icon {
            self.game_settings.icon_pick_target = target;
            let d = rfd::AsyncFileDialog::new()
                .add_filter("Image (PNG/JPG/BMP/TGA)", &["png", "jpg", "jpeg", "bmp", "tga"]);
            self.dialogs.start(Purpose::GameSettingsIcon, d, Kind::PickFile);
        }
        if let Some(gp) = mon_actions.save_game_pass {
            self.submit_game_pass(gp);
        }
        if let Some(dp) = mon_actions.save_dev_product {
            self.submit_dev_product(dp);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(bd) = mon_actions.save_badge {
            self.submit_badge(bd);
        }
        if trigger_auto_fill_questionnaire && !self.game_settings.questionnaire_busy {
            self.auto_fill_questionnaires();
        }

        // Studio confirmation modals (Discard Changes, Console Content Guidelines & Disable Private Servers)
        self.draw_confirm_modals(ctx);
    }

    fn submit_game_pass(&mut self, gp: GamePassDraft) {
        let Some(o) = self.game.doc.cloud.clone() else { return };
        let price = match validate_game_pass_draft(&gp.name, gp.is_for_sale, &gp.price_text) {
            Ok(p) => p,
            Err(err) => {
                if let Some(cur) = self.game_settings.game_pass_draft.as_mut() {
                    cur.error = Some(err.into());
                }
                return;
            }
        };
        if let Some(cur) = self.game_settings.game_pass_draft.as_mut() {
            cur.busy = true;
            cur.error = None;
        }
        let universe_id = o.universe_id;
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(a) = api() else {
                    let _ = tx.send(WorkerMsg::GamePassSaved {
                        universe_id,
                        result: Err("Sign in to manage game passes.".into()),
                    });
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                    return;
                };
                let icon = gp.icon.as_ref().map(|i| MonetizationImageUpload {
                    filename: i.filename.as_str(),
                    mime: i.mime,
                    bytes: i.bytes.as_slice(),
                });
                let res = match gp.game_pass_id {
                    Some(game_pass_id) => a
                        .update_game_pass_async(&UpdateGamePassRequest {
                            universe_id,
                            game_pass_id,
                            name: Some(gp.name.trim()),
                            description: Some(gp.description.trim()),
                            price_in_robux: price,
                            is_for_sale: Some(gp.is_for_sale),
                            is_regional_pricing_enabled: Some(gp.is_regional_pricing_enabled),
                            icon,
                        })
                        .await,
                    None => a
                        .create_game_pass_async(&CreateGamePassRequest {
                            universe_id,
                            name: gp.name.trim(),
                            description: gp.description.trim(),
                            price_in_robux: price,
                            is_for_sale: gp.is_for_sale,
                            is_regional_pricing_enabled: gp.is_regional_pricing_enabled,
                            icon,
                        })
                        .await
                        .map(|_| ()),
                };
                let out = match res {
                    Ok(()) => Ok(a.fetch_game_passes_async(universe_id).await),
                    Err(e) => Err(e.0),
                };
                let _ = tx.send(WorkerMsg::GamePassSaved { universe_id, result: out });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let Some(a) = api() else {
                let _ = tx.send(WorkerMsg::GamePassSaved {
                    universe_id,
                    result: Err("Sign in to manage game passes.".into()),
                });
                return;
            };
            let icon = gp.icon.as_ref().map(|i| MonetizationImageUpload {
                filename: i.filename.as_str(),
                mime: i.mime,
                bytes: i.bytes.as_slice(),
            });
            let res = match gp.game_pass_id {
                Some(game_pass_id) => a.update_game_pass(&UpdateGamePassRequest {
                    universe_id,
                    game_pass_id,
                    name: Some(gp.name.trim()),
                    description: Some(gp.description.trim()),
                    price_in_robux: price,
                    is_for_sale: Some(gp.is_for_sale),
                    is_regional_pricing_enabled: Some(gp.is_regional_pricing_enabled),
                    icon,
                }),
                None => a
                    .create_game_pass(&CreateGamePassRequest {
                        universe_id,
                        name: gp.name.trim(),
                        description: gp.description.trim(),
                        price_in_robux: price,
                        is_for_sale: gp.is_for_sale,
                        is_regional_pricing_enabled: gp.is_regional_pricing_enabled,
                        icon,
                    })
                    .map(|_| ()),
            };
            let out = match res {
                Ok(()) => Ok(a.fetch_game_passes(universe_id)),
                Err(e) => Err(e.0),
            };
            let _ = tx.send(WorkerMsg::GamePassSaved { universe_id, result: out });
        });
    }

    fn submit_dev_product(&mut self, dp: DevProductDraft) {
        let Some(o) = self.game.doc.cloud.clone() else { return };
        let price = match validate_dev_product_draft(&dp.name, dp.is_for_sale, &dp.price_text) {
            Ok(p) => p,
            Err(err) => {
                if let Some(cur) = self.game_settings.dev_product_draft.as_mut() {
                    cur.error = Some(err.into());
                }
                return;
            }
        };
        if let Some(cur) = self.game_settings.dev_product_draft.as_mut() {
            cur.busy = true;
            cur.error = None;
        }
        let universe_id = o.universe_id;
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(a) = api() else {
                    let _ = tx.send(WorkerMsg::DevProductSaved {
                        universe_id,
                        result: Err("Sign in to manage developer products.".into()),
                    });
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                    return;
                };
                let icon = dp.icon.as_ref().map(|i| MonetizationImageUpload {
                    filename: i.filename.as_str(),
                    mime: i.mime,
                    bytes: i.bytes.as_slice(),
                });
                let res = match dp.product_id {
                    Some(product_id) => a
                        .update_developer_product_full_async(&UpdateDevProductRequest {
                            universe_id,
                            product_id,
                            name: Some(dp.name.trim()),
                            description: Some(dp.description.trim()),
                            price_in_robux: if dp.is_for_sale || price >= 1 { Some(price) } else { None },
                            is_for_sale: Some(dp.is_for_sale),
                            is_regional_pricing_enabled: Some(dp.is_regional_pricing_enabled),
                            store_page_enabled: Some(dp.store_page_enabled),
                            icon,
                        })
                        .await,
                    None => a
                        .create_developer_product_full_async(&CreateDevProductRequest {
                            universe_id,
                            name: dp.name.trim(),
                            description: dp.description.trim(),
                            price_in_robux: price,
                            is_for_sale: dp.is_for_sale,
                            is_regional_pricing_enabled: dp.is_regional_pricing_enabled,
                            store_page_enabled: dp.store_page_enabled,
                            icon,
                        })
                        .await
                        .map(|_| ()),
                };
                let out = match res {
                    Ok(()) => Ok(a.fetch_developer_products_async(universe_id).await),
                    Err(e) => Err(e.0),
                };
                let _ = tx.send(WorkerMsg::DevProductSaved { universe_id, result: out });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let Some(a) = api() else {
                let _ = tx.send(WorkerMsg::DevProductSaved {
                    universe_id,
                    result: Err("Sign in to manage developer products.".into()),
                });
                return;
            };
            let icon = dp.icon.as_ref().map(|i| MonetizationImageUpload {
                filename: i.filename.as_str(),
                mime: i.mime,
                bytes: i.bytes.as_slice(),
            });
            let res = match dp.product_id {
                Some(product_id) => a.update_developer_product_full(&UpdateDevProductRequest {
                    universe_id,
                    product_id,
                    name: Some(dp.name.trim()),
                    description: Some(dp.description.trim()),
                    price_in_robux: if dp.is_for_sale || price >= 1 { Some(price) } else { None },
                    is_for_sale: Some(dp.is_for_sale),
                    is_regional_pricing_enabled: Some(dp.is_regional_pricing_enabled),
                    store_page_enabled: Some(dp.store_page_enabled),
                    icon,
                }),
                None => a
                    .create_developer_product_full(&CreateDevProductRequest {
                        universe_id,
                        name: dp.name.trim(),
                        description: dp.description.trim(),
                        price_in_robux: price,
                        is_for_sale: dp.is_for_sale,
                        is_regional_pricing_enabled: dp.is_regional_pricing_enabled,
                        store_page_enabled: dp.store_page_enabled,
                        icon,
                    })
                    .map(|_| ()),
            };
            let out = match res {
                Ok(()) => Ok(a.fetch_developer_products(universe_id)),
                Err(e) => Err(e.0),
            };
            let _ = tx.send(WorkerMsg::DevProductSaved { universe_id, result: out });
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn submit_badge(&mut self, bd: BadgeDraft) {
        let Some(o) = self.game.doc.cloud.clone() else { return };
        if let Err(err) = validate_badge_draft(&bd.name) {
            if let Some(cur) = self.game_settings.badge_draft.as_mut() {
                cur.error = Some(err.into());
            }
            return;
        }
        let creator_type = self
            .game_settings
            .snapshot
            .as_ref()
            .map(|s| s.config.creator_type)
            .unwrap_or_default();
        let payment_source = match creator_type {
            rustudio_account::CreatorKind::Group => rustudio_account::badges::PaymentSourceType::Group,
            rustudio_account::CreatorKind::User => rustudio_account::badges::PaymentSourceType::User,
        };
        if let Some(cur) = self.game_settings.badge_draft.as_mut() {
            cur.busy = true;
            cur.error = None;
        }
        let universe_id = o.universe_id;
        let session = self
            .game
            .account
            .shared_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.session.downloader())));
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        std::thread::spawn(move || {
            let Some(session) = session else {
                let _ = tx.send(WorkerMsg::BadgeSaved {
                    universe_id,
                    result: Err("Sign in to manage badges.".into()),
                });
                return;
            };
            let badges_api = rustudio_account::badges::BadgesApi::new(session);
            let name = bd.name.trim();
            let desc = bd.description.trim();
            let res = match bd.badge_id {
                Some(badge_id) => badges_api
                    .update_badge(badge_id, Some(name), Some(desc), Some(bd.enabled))
                    .and_then(|_| {
                        if let Some(icon) = &bd.icon {
                            badges_api
                                .upload_badge_icon(
                                    badge_id,
                                    &rustudio_account::badges::BadgeIconUpload {
                                        filename: icon.filename.as_str(),
                                        mime: icon.mime,
                                        bytes: icon.bytes.as_slice(),
                                    },
                                )
                                .map(|_| ())
                        } else {
                            Ok(())
                        }
                    }),
                None => {
                    let icon = bd.icon.as_ref().map(|i| rustudio_account::badges::BadgeIconUpload {
                        filename: i.filename.as_str(),
                        mime: i.mime,
                        bytes: i.bytes.as_slice(),
                    });
                    badges_api
                        .create_badge(&rustudio_account::badges::CreateBadgeRequest {
                            universe_id,
                            name,
                            description: desc,
                            payment_source,
                            expected_cost: 0,
                            is_active: bd.enabled,
                            idempotency_key: None,
                            icon,
                        })
                        .map(|_| ())
                }
            };
            let out = match res {
                Ok(()) => match api() {
                    Some(a) => Ok(a.fetch_badges(universe_id)),
                    None => Err("Badge saved, but failed to refresh badge list.".into()),
                },
                Err(e) => Err(e.0),
            };
            let _ = tx.send(WorkerMsg::BadgeSaved { universe_id, result: out });
        });
    }

    fn auto_fill_questionnaires(&mut self) {
        let Some(o) = self.game.doc.cloud.clone() else { return };
        if self.game_settings.questionnaire_busy {
            return;
        }
        let universe_id = o.universe_id;
        self.game_settings.questionnaire_busy = true;
        self.game_settings.questionnaire_status = None;
        self.game_settings.confirm_refill_questionnaire = false;
        let api = self.cloud.factory(self.game.account.shared_client());
        let tx = self.game_settings.tx.clone();
        #[cfg(target_arch = "wasm32")]
        {
            let ctx = self.game_settings.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result = match api() {
                    Some(a) => a
                        .auto_fill_experience_questionnaires_async(universe_id)
                        .await
                        .map_err(|e| e.0),
                    None => Err("Sign in to Roblox to submit experience questionnaires.".into()),
                };
                let _ = tx.send(WorkerMsg::QuestionnaireCompleted { universe_id, result });
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(move || {
            let result = match api() {
                Some(a) => a
                    .auto_fill_experience_questionnaires(universe_id)
                    .map_err(|e| e.0),
                None => Err("Sign in to Roblox to submit experience questionnaires.".into()),
            };
            let _ = tx.send(WorkerMsg::QuestionnaireCompleted { universe_id, result });
        });
    }

    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        // Compact header badge showing the experience / local place name
        let (title, badge, is_cloud) = match &self.game.doc.cloud {
            Some(o) => {
                let name = if !o.experience.is_empty() {
                    o.experience.clone()
                } else if !o.name.is_empty() {
                    o.name.clone()
                } else {
                    format!("Universe {}", o.universe_id)
                };
                (name, format!("ID {}", o.universe_id), true)
            }
            None => {
                let name = self
                    .game
                    .doc
                    .path
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .unwrap_or("Untitled Place")
                    .to_string();
                (name, "Local Place".to_string(), false)
            }
        };

        ui.add_space(4.0);
        egui::Frame::NONE
            .inner_margin(egui::Margin { left: 14, right: 12, top: 4, bottom: 10 })
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(RichText::new(title).strong().size(13.0).color(theme::text())).truncate(),
                );
                ui.add_space(3.0);
                let pill_bg = if is_cloud {
                    Color32::from_rgba_unmultiplied(0, 162, 255, 32)
                } else {
                    Color32::from_rgba_unmultiplied(240, 200, 90, 28)
                };
                let pill_fg = if is_cloud { STUDIO_BLUE } else { theme::warn() };
                egui::Frame::NONE
                    .fill(pill_bg)
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(egui::Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new(badge).size(10.5).color(pill_fg));
                    });
            });

        let (div_r, _) = ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, 1.0), Sense::hover());
        ui.painter().rect_filled(div_r, 0.0, theme::divider());
        ui.add_space(6.0);

        // Studio MenuEntry list
        for page in SettingsPage::ALL {
            let selected = self.game_settings.page == page;
            let has_err = self.game_settings.page_error(page).is_some();
            let dirty = self.game_settings.page_dirty(page);

            let (r, resp) = ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, ENTRY_HEIGHT), Sense::click());
            let p = ui.painter();

            if selected {
                p.rect_filled(r, 0.0, theme::active_tab());
                let bar = Rect::from_min_size(r.min, Vec2::new(3.0, r.height()));
                p.rect_filled(bar, 0.0, STUDIO_BLUE);
            } else if resp.hovered() {
                p.rect_filled(r, 0.0, theme::hover_bg());
            }

            let icon_col = if selected {
                STUDIO_BLUE
            } else if resp.hovered() {
                theme::text()
            } else {
                theme::text_dim()
            };
            let icon_r = Rect::from_center_size(Pos2::new(r.min.x + 22.0, r.center().y), Vec2::splat(16.0));
            rustudio_engine::ti::paint(p, icon_r, page.icon(), icon_col);

            let text_col = if selected { Color32::WHITE } else { theme::text() };
            p.text(
                Pos2::new(r.min.x + 38.0, r.center().y),
                egui::Align2::LEFT_CENTER,
                page.label(),
                FontId::proportional(13.0),
                text_col,
            );

            if has_err {
                p.circle_filled(Pos2::new(r.max.x - 14.0, r.center().y), 4.0, theme::error());
            } else if dirty {
                p.circle_filled(Pos2::new(r.max.x - 14.0, r.center().y), 3.5, STUDIO_BLUE);
            }

            if resp.clicked() {
                self.game_settings.page = page;
                self.game_settings.secret_edit = None;
            }
        }
    }

    fn draw_compact_tabs(&mut self, ui: &mut egui::Ui) {
        let (title, badge, is_cloud) = match &self.game.doc.cloud {
            Some(o) => {
                let name = if !o.experience.is_empty() {
                    o.experience.clone()
                } else if !o.name.is_empty() {
                    o.name.clone()
                } else {
                    format!("Universe {}", o.universe_id)
                };
                (name, format!("ID {}", o.universe_id), true)
            }
            None => {
                let name = self
                    .game
                    .doc
                    .path
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .unwrap_or("Untitled Place")
                    .to_string();
                (name, "Local Place".to_string(), false)
            }
        };
        ui.horizontal(|ui| {
            let pill_bg = if is_cloud {
                Color32::from_rgba_unmultiplied(0, 162, 255, 32)
            } else {
                Color32::from_rgba_unmultiplied(240, 200, 90, 28)
            };
            let pill_fg = if is_cloud { STUDIO_BLUE } else { theme::warn() };
            egui::Frame::NONE
                .fill(pill_bg)
                .corner_radius(CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    ui.label(RichText::new(badge).size(10.5).color(pill_fg));
                });
            ui.add(egui::Label::new(RichText::new(title).strong().size(12.5).color(theme::text())).truncate());
        });
        ui.add_space(4.0);

        egui::ScrollArea::horizontal()
            .id_salt("gs_compact_tabs")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for page in SettingsPage::ALL {
                        let selected = self.game_settings.page == page;
                        let has_err = self.game_settings.page_error(page).is_some();
                        let dirty = self.game_settings.page_dirty(page);

                        let fill = if selected { theme::active_tab() } else { theme::panel_alt() };
                        let stroke = if selected {
                            Stroke::new(1.0, STUDIO_BLUE)
                        } else {
                            Stroke::new(1.0, theme::divider())
                        };
                        let label_txt = match page {
                            SettingsPage::AdditionalSettings => "More",
                            _ => page.label(),
                        };
                        let resp = egui::Frame::NONE
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                    rustudio_engine::ti::paint(
                                        ui.painter(),
                                        ir,
                                        page.icon(),
                                        if selected { STUDIO_BLUE } else { theme::text_dim() },
                                    );
                                    ui.label(
                                        RichText::new(label_txt)
                                            .size(12.0)
                                            .strong()
                                            .color(if selected { Color32::WHITE } else { theme::text() }),
                                    );
                                    if has_err || dirty {
                                        let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                                        let col = if has_err { theme::error() } else { STUDIO_BLUE };
                                        ui.painter().circle_filled(dr.center(), 3.2, col);
                                    }
                                });
                            })
                            .response
                            .interact(Sense::click());
                        if resp.clicked() {
                            self.game_settings.page = page;
                            self.game_settings.secret_edit = None;
                        }
                    }
                });
            });
    }

    fn draw_footer(&mut self, ui: &mut egui::Ui, want_close: &mut bool, trigger_save: &mut bool) {
        let narrow = ui.available_width() < 460.0;
        let btn_w = if narrow { 68.0 } else { 84.0 };

        let can_save = self.game_settings.is_dirty()
            && !self.game_settings.saving
            && !self.game_settings.has_any_error();
        let save_fill = if can_save {
            STUDIO_BLUE
        } else {
            Color32::from_rgb(48, 66, 86)
        };
        let save_text = if can_save { Color32::WHITE } else { theme::text_dim() };
        let save_btn = egui::Button::new(RichText::new("Save").strong().size(13.0).color(save_text))
            .fill(save_fill)
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(btn_w, 30.0));
        if ui.add_enabled(can_save, save_btn).clicked() {
            *trigger_save = true;
        }

        ui.add_space(6.0);
        let cancel_btn = egui::Button::new(RichText::new("Cancel").size(13.0).color(theme::text()))
            .fill(theme::panel_alt())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(btn_w, 30.0));
        if ui.add_enabled(!self.game_settings.saving, cancel_btn).clicked() {
            *want_close = true;
        }

        ui.add_space(8.0);
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            if let Some(o) = &self.game.doc.cloud {
                let txt = if narrow { "Creator Hub ↗" } else { "Manage on Creator Hub ↗" };
                let link = ui
                    .add(egui::Button::new(RichText::new(txt).size(12.0).color(STUDIO_BLUE)).frame(false))
                    .on_hover_text(creator_hub::configure(o.universe_id));
                if link.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(creator_hub::configure(o.universe_id)));
                }
                ui.add_space(6.0);
            }

            if self.game_settings.saving {
                ui.spinner();
                ui.add(egui::Label::new(RichText::new("Saving…").size(12.0).color(theme::text_dim())).truncate());
            } else if let Some(status) = &self.game_settings.save_status {
                match status {
                    Ok(msg) => {
                        ui.add(egui::Label::new(RichText::new(msg).size(12.0).color(STUDIO_GREEN)).truncate());
                    }
                    Err(err) => {
                        ui.add(egui::Label::new(RichText::new("Save failed").size(12.0).color(theme::error())).truncate())
                            .on_hover_text(err);
                    }
                }
            } else if self.game_settings.is_dirty() {
                let txt = if narrow { "● Unsaved" } else { "● Unsaved changes" };
                ui.add(egui::Label::new(RichText::new(txt).size(12.0).color(theme::warn())).truncate());
            }
        });
    }

    fn draw_page_content(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
        pick_icon: &mut bool,
        pick_thumb: &mut bool,
        mon_actions: &mut MonetizationActions,
        trigger_auto_fill_questionnaire: &mut bool,
    ) {
        let page = self.game_settings.page;

        // If inside the Edit Secret sub-view on Security, draw that full sub-view
        if page == SettingsPage::Security && self.game_settings.secret_edit.is_some() {
            self.draw_edit_secret_subview(ui);
            return;
        }

        // Page header
        ui.horizontal(|ui| {
            ui.label(RichText::new(page.label()).size(20.0).strong().color(Color32::WHITE));
            if self.game.doc.cloud.is_some()
                && !matches!(page, SettingsPage::World | SettingsPage::AdditionalSettings)
            {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui
                        .add_enabled(
                            !self.game_settings.loading && !self.game_settings.saving,
                            egui::Button::new(RichText::new("Refresh").size(11.5))
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(3)),
                        )
                        .on_hover_text("Reload settings from Roblox");
                    if r.clicked() {
                        *trigger_retry = true;
                    }
                });
            }
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(12.0);

        match page {
            SettingsPage::BasicInfo => {
                self.draw_basic_info_page(
                    ui,
                    trigger_retry,
                    trigger_publish_save,
                    pick_icon,
                    pick_thumb,
                    trigger_auto_fill_questionnaire,
                );
            }
            SettingsPage::Permissions => {
                self.draw_permissions_page(
                    ui,
                    trigger_retry,
                    trigger_publish_save,
                    trigger_auto_fill_questionnaire,
                );
            }
            SettingsPage::Communication => {
                self.draw_communication_page(ui, trigger_retry, trigger_publish_save);
            }
            SettingsPage::Security => {
                self.draw_security_page(ui, trigger_retry, trigger_publish_save);
            }
            SettingsPage::Monetization => {
                self.draw_monetization_page(ui, trigger_retry, trigger_publish_save, mon_actions);
            }
            SettingsPage::World => {
                self.draw_world_page(ui);
            }
            SettingsPage::AdditionalSettings => {
                self.draw_creator_hub_page(ui, trigger_publish_save);
            }
        }
    }

    // ------------------------------------------------------------------ Shared UI helpers

    fn draw_unpublished_banner(&self, ui: &mut egui::Ui, trigger_publish_save: &mut bool, local_note: Option<&str>) {
        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, Color32::from_rgb(56, 86, 128)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("This place must be saved to Roblox to configure cloud experience settings.")
                        .strong()
                        .size(13.5)
                        .color(Color32::WHITE),
                );
                if let Some(note) = local_note {
                    ui.add_space(4.0);
                    ui.label(RichText::new(note).size(12.0).color(theme::text_dim()));
                }
                ui.add_space(10.0);
                let btn = egui::Button::new(RichText::new("  Save to Roblox  ").strong().size(12.5).color(Color32::WHITE))
                    .fill(STUDIO_BLUE)
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(0.0, 28.0));
                if ui.add(btn).clicked() {
                    *trigger_publish_save = true;
                }
            });
    }

    fn draw_cloud_gate(&self, ui: &mut egui::Ui, trigger_retry: &mut bool, trigger_publish_save: &mut bool) -> bool {
        if self.game.doc.cloud.is_none() {
            self.draw_unpublished_banner(
                ui,
                trigger_publish_save,
                Some("Local place settings (Security local toggles, Local Secrets, and World physics) are still editable offline."),
            );
            return false;
        }
        if self.game_settings.loading && self.game_settings.cloud_draft.is_none() {
            ui.add_space(28.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(6.0);
                ui.label(RichText::new("Loading experience settings from Roblox…").color(theme::text_dim()));
            });
            return false;
        }
        if let Some(err) = &self.game_settings.load_error {
            if self.game_settings.cloud_draft.is_none() {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(240, 96, 86, 24))
                    .stroke(Stroke::new(1.0, theme::error()))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Failed to load experience settings").strong().color(theme::error()));
                        ui.add_space(4.0);
                        ui.label(RichText::new(err).size(12.0).color(theme::text()));
                        ui.add_space(8.0);
                        if ui.button("Retry").clicked() {
                            *trigger_retry = true;
                        }
                    });
                return false;
            }
        }
        if let Some(snap) = &self.game_settings.snapshot {
            if !snap.can_manage_config {
                Self::draw_warning_banner(
                    ui,
                    "View-only: this account does not have permission to manage cloud settings for this experience (only the owner or group managers can save cloud changes).",
                );
                ui.add_space(10.0);
            }
        }
        self.game_settings.cloud_draft.is_some()
    }

    fn draw_warning_banner(ui: &mut egui::Ui, text: &str) {
        egui::Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(240, 200, 90, 22))
            .stroke(Stroke::new(1.0, Color32::from_rgb(176, 138, 42)))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    rustudio_engine::ti::paint(ui.painter(), ir, "alert-triangle", theme::warn());
                    ui.add_space(4.0);
                    ui.label(RichText::new(text).size(12.0).color(theme::warn()));
                });
            });
    }

    // ------------------------------------------------------------------ Page 1: Basic Info

    fn draw_basic_info_page(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
        pick_icon: &mut bool,
        pick_thumb: &mut bool,
        trigger_auto_fill_questionnaire: &mut bool,
    ) {
        if !self.draw_cloud_gate(ui, trigger_retry, trigger_publish_save) {
            return;
        }
        let origin = self.game.doc.cloud.clone().unwrap();
        let snap = self.game_settings.snapshot.clone().unwrap();
        let mut ask_console_confirm = false;
        let mut clear_pending_icon = false;
        let mut remove_pending_thumb: Option<usize> = None;
        let mut open_url: Option<String> = None;
        let q_busy = self.game_settings.questionnaire_busy;
        let q_status = self.game_settings.questionnaire_status.clone();
        let mut q_confirm = self.game_settings.confirm_refill_questionnaire;

        let name_mod = self.game_settings.name_moderated_err;
        let desc_mod = self.game_settings.desc_moderated_err;
        let has_pending_icon = self.game_settings.pending_icon.is_some();
        let pending_icon_name = self
            .game_settings
            .pending_icon
            .as_ref()
            .map(|p| p.filename.clone());
        let pending_icon_tex = self.game_settings.pending_icon_tex.clone();
        let remote_icon_tex = snap
            .icon
            .image_id
            .and_then(|id| self.game_settings.remote_textures.get(&id).cloned());
        let remote_textures = self.game_settings.remote_textures.clone();
        let pending_thumb_names: Vec<String> = self
            .game_settings
            .pending_thumbs
            .iter()
            .map(|p| p.filename.clone())
            .collect();
        let pending_thumb_tex = self.game_settings.pending_thumb_tex.clone();

        if let Some(d) = self.game_settings.cloud_draft.as_mut() {
            // Name
            setting_row(ui, "Name", |ui| {
                let len = d.name.chars().count();
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut d.name)
                        .desired_width(420.0)
                        .hint_text("Experience name"),
                );
                if resp.changed() {
                    self.game_settings.name_moderated_err = false;
                }
                ui.horizontal(|ui| {
                    let count_col = if len == 0 || len > NAME_LIMIT { theme::error() } else { theme::text_dim() };
                    ui.label(RichText::new(format!("{len}/{NAME_LIMIT}")).size(11.0).color(count_col));
                    if len == 0 {
                        ui.label(RichText::new("Name cannot be empty.").size(11.0).color(theme::error()));
                    } else if len > NAME_LIMIT {
                        ui.label(RichText::new("Name is too long.").size(11.0).color(theme::error()));
                    } else if name_mod {
                        ui.label(RichText::new("Name was moderated by Roblox.").size(11.0).color(theme::error()));
                    }
                });
            });

            ui.add_space(12.0);

            // Description
            setting_row(ui, "Description", |ui| {
                let len = d.description.chars().count();
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut d.description)
                        .desired_width(420.0)
                        .desired_rows(4)
                        .hint_text("Describe your experience…"),
                );
                if resp.changed() {
                    self.game_settings.desc_moderated_err = false;
                }
                ui.horizontal(|ui| {
                    let count_col = if len > DESC_LIMIT { theme::error() } else { theme::text_dim() };
                    ui.label(RichText::new(format!("{len}/{DESC_LIMIT}")).size(11.0).color(count_col));
                    if len > DESC_LIMIT {
                        ui.label(RichText::new("Description is too long.").size(11.0).color(theme::error()));
                    } else if desc_mod {
                        ui.label(
                            RichText::new("Description was moderated by Roblox.")
                                .size(11.0)
                                .color(theme::error()),
                        );
                    }
                });
            });

            ui.add_space(14.0);

            // Experience Icon
            setting_row(ui, "Game Icon", |ui| {
                ui.horizontal(|ui| {
                    let tex = pending_icon_tex.as_ref().or(remote_icon_tex.as_ref());
                    egui::Frame::NONE
                        .fill(theme::panel_dark())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(6))
                        .show(ui, |ui| {
                            if let Some(t) = tex {
                                ui.image(egui::load::SizedTexture::new(t.id(), Vec2::splat(96.0)));
                            } else {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(96.0), Sense::hover());
                                rustudio_engine::ti::paint(ui.painter(), r.shrink(30.0), "photo", theme::text_dim());
                            }
                        });
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Square 512×512 PNG or JPEG recommended.")
                                .size(11.5)
                                .color(theme::text_dim()),
                        );
                        if let Some(fname) = &pending_icon_name {
                            ui.label(
                                RichText::new(format!("Pending upload: {fname}"))
                                    .size(11.5)
                                    .color(STUDIO_BLUE),
                            );
                        } else if let Some(img_id) = snap.icon.image_id {
                            let st = if snap.icon.is_approved {
                                ("Approved", STUDIO_GREEN)
                            } else {
                                ("Pending review", theme::warn())
                            };
                            ui.label(RichText::new(format!("Asset {img_id} · {}", st.0)).size(11.5).color(st.1));
                        } else {
                            ui.label(RichText::new("Using default placeholder icon.").size(11.5).color(theme::text_dim()));
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new("Upload Image…")
                                        .fill(theme::panel_alt())
                                        .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                *pick_icon = true;
                            }
                            if has_pending_icon && ui.button("Revert").clicked() {
                                clear_pending_icon = true;
                            }
                        });
                    });
                });
            });

            ui.add_space(14.0);

            // Screenshots & Videos
            let total_thumbs = d.thumbnails.len() + pending_thumb_names.len();
            setting_row(ui, &format!("Screenshots ({total_thumbs}/{MAX_THUMBNAILS})"), |ui| {
                ui.label(
                    RichText::new("1920×1080 PNG or JPEG (16:9). Reorder, edit alt text, or remove existing thumbnails.")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
                ui.add_space(6.0);

                let mut move_swap: Option<(usize, usize)> = None;
                let mut delete_idx: Option<usize> = None;
                let n = d.thumbnails.len();
                for (i, t) in d.thumbnails.iter_mut().enumerate() {
                    egui::Frame::NONE
                        .fill(theme::panel_dark())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(420.0);
                            ui.horizontal(|ui| {
                                let preview_size = Vec2::new(112.0, 63.0);
                                if let Some(tex) = t.image_id.and_then(|id| remote_textures.get(&id)) {
                                    ui.image(egui::load::SizedTexture::new(tex.id(), preview_size));
                                } else {
                                    let (r, _) = ui.allocate_exact_size(preview_size, Sense::hover());
                                    ui.painter().rect_filled(r, 3.0, theme::panel());
                                    rustudio_engine::ti::paint(ui.painter(), r.shrink(18.0), "photo", theme::text_dim());
                                }
                                ui.add_space(6.0);
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        let kind = if t.asset_type.is_empty() { "Image" } else { &t.asset_type };
                                        ui.label(RichText::new(format!("#{} · {kind} ({})", i + 1, t.id)).size(11.5).strong());
                                        let badge = if t.approved { ("Approved", STUDIO_GREEN) } else { ("Pending", theme::warn()) };
                                        ui.label(RichText::new(badge.0).size(10.5).color(badge.1));
                                    });
                                    ui.add(
                                        egui::TextEdit::singleline(&mut t.alt_text)
                                            .desired_width(275.0)
                                            .hint_text("Alt text (accessibility description)"),
                                    );
                                    ui.horizontal(|ui| {
                                        if ui.add_enabled(i > 0, egui::Button::new("↑ Up").small()).clicked() {
                                            move_swap = Some((i, i - 1));
                                        }
                                        if ui.add_enabled(i + 1 < n, egui::Button::new("↓ Down").small()).clicked() {
                                            move_swap = Some((i, i + 1));
                                        }
                                        if ui
                                            .add(egui::Button::new(RichText::new("Remove").color(theme::error())).small())
                                            .clicked()
                                        {
                                            delete_idx = Some(i);
                                        }
                                    });
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
                if let Some((a, b)) = move_swap {
                    d.thumbnails.swap(a, b);
                }
                if let Some(i) = delete_idx {
                    let removed = d.thumbnails.remove(i);
                    d.deleted_thumbnails.push(removed.id);
                }

                for (pi, fname) in pending_thumb_names.iter().enumerate() {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(0, 162, 255, 18))
                        .stroke(Stroke::new(1.0, STUDIO_BLUE))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(420.0);
                            ui.horizontal(|ui| {
                                if let Some(Some(tex)) = pending_thumb_tex.get(pi) {
                                    ui.image(egui::load::SizedTexture::new(tex.id(), Vec2::new(80.0, 45.0)));
                                }
                                ui.label(RichText::new(format!("New upload: {fname}")).size(12.0).color(STUDIO_BLUE));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("Cancel").clicked() {
                                        remove_pending_thumb = Some(pi);
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }

                if ui
                    .add_enabled(
                        total_thumbs < MAX_THUMBNAILS,
                        egui::Button::new("+ Add Screenshot…")
                            .fill(theme::panel_alt())
                            .corner_radius(CornerRadius::same(4)),
                    )
                    .clicked()
                {
                    *pick_thumb = true;
                }
            });

            ui.add_space(14.0);

            // Genre & Content Maturity Guidelines (Studio 0.748 `BasicInfo.lua`)
            setting_row(ui, "Genre & Maturity", |ui| {
                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(420.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Experience Genre:").size(12.0).color(theme::text_dim()));
                            let raw_genre = snap
                                .experience_genre
                                .as_deref()
                                .filter(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "" | "na" | "n/a" | "none" | "unknown"))
                                .map(format_genre_slug);
                            match raw_genre.filter(|s| !s.is_empty()) {
                                Some(label) => ui.label(RichText::new(label).size(12.0).strong()),
                                None => ui.label(RichText::new("Not set").size(12.0).color(theme::text_dim())),
                            };
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Legacy Genre:").size(12.0).color(theme::text_dim()));
                            egui::ComboBox::from_id_salt("gs_legacy_genre")
                                .selected_text(&d.genre)
                                .width(160.0)
                                .show_ui(ui, |ui| {
                                    for &g in LEGACY_GENRES.iter() {
                                        ui.selectable_value(&mut d.genre, g.to_string(), g);
                                    }
                                });
                        });
                        ui.add_space(6.0);
                        let maturity = snap
                            .guidelines
                            .as_ref()
                            .map(|g| {
                                if !g.display_name.is_empty() {
                                    g.display_name.clone()
                                } else {
                                    g.content_maturity.clone()
                                }
                            })
                            .filter(|s| !is_unrated_label(s))
                            .unwrap_or_else(|| "Unrated".into());
                        let is_unrated = is_unrated_label(&maturity);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Content Maturity:").size(12.0).color(theme::text_dim()));
                            let col = if is_unrated {
                                theme::warn()
                            } else {
                                STUDIO_GREEN
                            };
                            ui.label(RichText::new(&maturity).size(12.0).strong().color(col));
                        });
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Manage Genre ↗").clicked() {
                                open_url = Some(creator_hub::configure(origin.universe_id));
                            }
                            if ui.button("Maturity Questionnaire ↗").clicked() {
                                open_url = Some(creator_hub::questionnaire(origin.universe_id));
                            }
                            if q_busy {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Auto-filling…")
                                        .size(12.0)
                                        .color(theme::text_dim()),
                                );
                            } else {
                                let fill_btn = egui::Button::new(
                                    RichText::new("Auto-Fill Questionnaires")
                                        .size(12.0)
                                        .color(if snap.can_manage_config {
                                            Color32::WHITE
                                        } else {
                                            theme::text_dim()
                                        }),
                                )
                                .fill(if snap.can_manage_config {
                                    STUDIO_BLUE
                                } else {
                                    theme::panel_alt()
                                })
                                .corner_radius(CornerRadius::same(4));
                                let resp = ui
                                    .add_enabled(snap.can_manage_config, fill_btn)
                                    .on_hover_text(
                                        "Automatically answers, submits, and publishes all Maturity & Compliance questionnaires (including IARC and Roblox questions) with Minimal / All-Ages answers.",
                                    );
                                if resp.clicked() {
                                    if is_unrated {
                                        *trigger_auto_fill_questionnaire = true;
                                    } else {
                                        q_confirm = !q_confirm;
                                    }
                                }
                            }
                        });
                        if q_confirm && !q_busy {
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Overwrite current '{maturity}' rating with Minimal?"
                                    ))
                                    .size(11.5)
                                    .color(theme::warn()),
                                );
                                if ui.button("Confirm Auto-Fill").clicked() {
                                    q_confirm = false;
                                    *trigger_auto_fill_questionnaire = true;
                                }
                                if ui.button("Cancel").clicked() {
                                    q_confirm = false;
                                }
                            });
                        }
                        if let Some(status) = &q_status {
                            ui.add_space(6.0);
                            match status {
                                Ok(msg) => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(msg).size(11.5).color(STUDIO_GREEN),
                                        )
                                        .wrap(),
                                    );
                                }
                                Err(err) => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(err).size(11.5).color(theme::error()),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                        }
                    });
            });

            ui.add_space(14.0);

            // Playable Devices
            setting_row(ui, "Playable Devices", |ui| {
                ui.label(
                    RichText::new("Select the devices that players can use to join this experience.")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
                for &dev in PLAYABLE_DEVICES.iter() {
                    let mut checked = d.playable_devices.iter().any(|x| x == dev);
                    let was = checked;
                    let icon = match dev {
                        "Computer" => "device-desktop",
                        "Phone" => "device-mobile",
                        "Tablet" => "device-tablet",
                        "Console" => "device-gamepad",
                        _ => "headset",
                    };
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut checked, "");
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                        rustudio_engine::ti::paint(ui.painter(), ir, icon, theme::text_dim());
                        ui.label(dev);
                    });
                    if checked != was {
                        if checked {
                            if dev == "Console" {
                                // Studio's Console Content Guidelines confirmation dialog
                                ask_console_confirm = true;
                            } else if !d.playable_devices.iter().any(|x| x == dev) {
                                d.playable_devices.push(dev.to_string());
                            }
                        } else {
                            d.playable_devices.retain(|x| x != dev);
                        }
                    }
                }
                if d.playable_devices.is_empty() {
                    ui.label(
                        RichText::new("At least one playable device must be selected.")
                            .size(11.5)
                            .color(theme::error()),
                    );
                }
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(12.0);

            // Place & Team Create Details
            setting_row(ui, "Place & Collaboration", |ui| {
                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(420.0);
                        egui::Grid::new("gs_place_details").num_columns(2).spacing([16.0, 5.0]).show(ui, |ui| {
                            let mut kv = |k: &str, v: String| {
                                ui.label(RichText::new(k).size(12.0).color(theme::text_dim()));
                                ui.label(RichText::new(v).size(12.0));
                                ui.end_row();
                            };
                            kv("Place", format!("{} ({})", origin.name, origin.place_id));
                            kv("Universe ID", origin.universe_id.to_string());
                            kv(
                                "Creator",
                                format!("{} ({} {})", origin.creator_label(), origin.creator_type.as_str(), origin.creator_id),
                            );
                            kv(
                                "Start Place",
                                if origin.root_place_id == origin.place_id {
                                    "This place".into()
                                } else {
                                    origin.root_place_id.to_string()
                                },
                            );
                            kv(
                                "Version",
                                format!(
                                    "{}{}",
                                    origin.version,
                                    if self.game.doc.dirty() { " (unsaved local edits)" } else { "" }
                                ),
                            );
                            kv("Published", if snap.has_published_version { "Yes".into() } else { "Not yet".into() });
                            kv(
                                "Team Create",
                                match snap.team_create.enabled {
                                    Some(true) => "Enabled".into(),
                                    Some(false) => "Disabled".into(),
                                    None => "Unknown".into(),
                                },
                            );
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(snap.team_create.describe())
                                .size(11.5)
                                .color(theme::text_dim()),
                        );
                    });
            });
        }

        self.game_settings.confirm_refill_questionnaire = q_confirm;
        if clear_pending_icon {
            self.game_settings.pending_icon = None;
            self.game_settings.pending_icon_tex = None;
        }
        if let Some(i) = remove_pending_thumb {
            self.game_settings.pending_thumbs.remove(i);
            self.game_settings.pending_thumb_tex.remove(i);
        }
        if ask_console_confirm {
            self.game_settings.confirm_console = true;
        }
        if let Some(url) = open_url {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    // ------------------------------------------------------------------ Page 2: Permissions

    fn draw_permissions_page(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
        trigger_auto_fill_questionnaire: &mut bool,
    ) {
        if !self.draw_cloud_gate(ui, trigger_retry, trigger_publish_save) {
            return;
        }
        let origin = self.game.doc.cloud.clone().unwrap();
        let snap = self.game_settings.snapshot.clone().unwrap();
        let mut open_url: Option<String> = None;
        let q_busy = self.game_settings.questionnaire_busy;
        let q_status = self.game_settings.questionnaire_status.clone();

        if let Some(d) = self.game_settings.cloud_draft.as_mut() {
            setting_row(ui, "Playability", |ui| {
                let choices = [
                    (Playability::Public, "Public", "Anyone on Roblox can discover and play this experience."),
                    (Playability::Friends, "Friends", "Only your connections can join and play this experience."),
                    (Playability::Private, "Private", "Only you and team members with edit access can play."),
                ];
                for (val, title, desc) in choices {
                    let active = d.playability == val;
                    let stroke = if active { STUDIO_BLUE } else { theme::divider() };
                    let fill = if active {
                        Color32::from_rgba_unmultiplied(0, 162, 255, 20)
                    } else {
                        theme::panel_dark()
                    };
                    let mut radio_clicked = false;
                    let resp = egui::Frame::NONE
                        .fill(fill)
                        .stroke(Stroke::new(1.0, stroke))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(egui::Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(420.0);
                            ui.horizontal(|ui| {
                                if ui.radio(active, "").clicked() {
                                    radio_clicked = true;
                                }
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(title).strong().size(13.0));
                                    ui.label(RichText::new(desc).size(11.5).color(theme::text_dim()));
                                });
                            });
                        })
                        .response
                        .interact(Sense::click());
                    if resp.clicked() || radio_clicked {
                        d.playability = val;
                    }
                    ui.add_space(6.0);
                }

                if !snap.config.is_active && d.playability.is_active() {
                    ui.horizontal_wrapped(|ui| {
                        if link_button(ui, "Content rating questionnaire ↗") {
                            open_url = Some(creator_hub::questionnaire(origin.universe_id));
                        }
                        if q_busy {
                            ui.spinner();
                            ui.label(
                                RichText::new("Auto-filling…")
                                    .size(12.0)
                                    .color(theme::text_dim()),
                            );
                        } else if snap.can_manage_config {
                            let fill_btn = egui::Button::new(
                                RichText::new("Auto-Fill Questionnaires")
                                    .size(11.5)
                                    .color(Color32::WHITE),
                            )
                            .fill(STUDIO_BLUE)
                            .corner_radius(CornerRadius::same(4));
                            if ui
                                .add(fill_btn)
                                .on_hover_text(
                                    "Automatically answers, submits, and publishes all Maturity & Compliance questionnaires with Minimal / All-Ages answers.",
                                )
                                .clicked()
                            {
                                *trigger_auto_fill_questionnaire = true;
                            }
                        }
                    });
                    if let Some(status) = &q_status {
                        ui.add_space(4.0);
                        match status {
                            Ok(msg) => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(msg).size(11.5).color(STUDIO_GREEN),
                                    )
                                    .wrap(),
                                );
                            }
                            Err(err) => {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(err).size(11.5).color(theme::error()),
                                    )
                                    .wrap(),
                                );
                            }
                        }
                    }
                } else if snap.config.is_active && !d.playability.is_active() {
                    ui.add_space(4.0);
                    Self::draw_warning_banner(
                        ui,
                        "Switching to Private will deactivate this experience and shut down any active servers.",
                    );
                }
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(12.0);

            setting_row(ui, "Collaborators", |ui| {
                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(420.0);
                        ui.label(
                            RichText::new(format!("Owner: {}", origin.creator_label()))
                                .size(12.5)
                                .strong(),
                        );
                        ui.add_space(4.0);
                        let yn = |b: Option<bool>| match b {
                            Some(true) => "Yes",
                            Some(false) => "No",
                            None => "Unknown",
                        };
                        ui.label(
                            RichText::new(format!(
                                "Can manage: {}  ·  Can edit in cloud: {}  ·  Can collaborate: {}",
                                yn(snap.team_create.can_manage),
                                yn(snap.team_create.can_cloud_edit),
                                yn(snap.team_create.can_collaborate),
                            ))
                            .size(11.5)
                            .color(theme::text_dim()),
                        );
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);
                        let mut collab_editing = self.studio_data_collab_editing_enabled();
                        if ui
                            .checkbox(
                                &mut collab_editing,
                                RichText::new("Enable Collaborative Editing (Script Drafts)")
                                    .size(12.5)
                                    .color(theme::text()),
                            )
                            .changed()
                        {
                            self.set_studio_data_collab_editing_enabled(collab_editing);
                        }
                        ui.label(
                            RichText::new("When enabled, script edits stay as private drafts until committed. Turn off for real-time Live Scripting (Roblox Studio default).")
                                .size(11.0)
                                .color(theme::text_dim()),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Open Collaborate…").color(theme::text_on(theme::accent())),
                                    )
                                    .fill(theme::accent()),
                                )
                                .clicked()
                            {
                                self.cloud.live_collaborators_open = true;
                            }
                            if ui.button("Manage Collaborators on Creator Hub ↗").clicked() {
                                open_url = Some(creator_hub::collaborators(origin.universe_id));
                            }
                        });
                    });
            });
        }

        if let Some(url) = open_url {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    // ------------------------------------------------------------------ Page 3: Communication

    fn draw_communication_page(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
    ) {
        if !self.draw_cloud_gate(ui, trigger_retry, trigger_publish_save) {
            return;
        }
        let snap = self.game_settings.snapshot.clone().unwrap();
        let mut open_url: Option<&'static str> = None;

        if snap.communication.user_settings_loaded && !snap.communication.user_avatar_chat_enabled {
            Self::draw_warning_banner(
                ui,
                "Your Roblox account does not currently have Avatar Chat / Voice enabled (`voice/v1/settings`).",
            );
            ui.add_space(12.0);
        }

        if let Some(d) = self.game_settings.cloud_draft.as_mut() {
            setting_row(ui, "Enable Microphone", |ui| {
                toggle_row(
                    ui,
                    &mut d.audio_enabled,
                    "Allow eligible players to communicate with spatial voice inside this experience.",
                );
                if link_button(ui, "Learn more about Voice Chat ↗") {
                    open_url = Some("https://developer.roblox.com/articles/chat-with-avatars-audio");
                }
            });

            ui.add_space(14.0);

            setting_row(ui, "Enable Camera", |ui| {
                toggle_row(
                    ui,
                    &mut d.video_enabled,
                    "Allow eligible players to animate their avatar's face using their device camera.",
                );
                if link_button(ui, "Learn more about Avatar Video ↗") {
                    open_url = Some("https://developer.roblox.com/articles/chat-with-avatars-video");
                }
            });

            ui.add_space(14.0);

            setting_row(ui, "Enable Chat Group API", |ui| {
                toggle_row(
                    ui,
                    &mut d.chat_group_api_enabled,
                    "Allow scripts to manage Voice & Text chat groups through Roblox's Chat Group API.",
                );
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Communication features must comply with:").size(11.5).color(theme::text_dim()));
                if link_button(ui, "Terms of Use ↗") {
                    open_url = Some("https://help.roblox.com/hc/articles/115004647846-Roblox-Terms-of-Use");
                }
                ui.label(RichText::new("·").color(theme::text_dim()));
                if link_button(ui, "Community Standards ↗") {
                    open_url = Some("https://help.roblox.com/hc/articles/203313410-Roblox-Community-Standards");
                }
            });
        }

        if let Some(url) = open_url {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    // ------------------------------------------------------------------ Page 4: Security

    fn draw_security_page(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
    ) {
        let mut open_url: Option<String> = None;

        // Studio's exact amber InsecureWarning banner when any risky bypass is enabled
        let risky_local = self.game_settings.local_draft.http_enabled
            || self.game_settings.local_draft.allow_insert_free_assets;
        let risky_cloud = self.game_settings.cloud_draft.as_ref().is_some_and(|d| {
            d.allow_third_party_sales || d.allow_third_party_teleports || d.allow_mesh_texture_apis
        });
        if risky_local || risky_cloud {
            Self::draw_warning_banner(
                ui,
                "Enabling security bypasses may make your experience vulnerable to third party attacks.",
            );
            ui.add_space(12.0);
        }

        // ---- Local DataModel Security Settings (always available, even offline) ----
        section_heading(ui, "Place Settings", "Saved directly in this place file (.rbxl / .rbxlx)");
        ui.add_space(8.0);

        setting_row(ui, "Allow HTTP Requests", |ui| {
            toggle_row(
                ui,
                &mut self.game_settings.local_draft.http_enabled,
                "Allows scripts to send outbound HTTP requests via HttpService (`HttpService.HttpEnabled`).",
            );
        });

        ui.add_space(12.0);

        setting_row(ui, "Allow Loading Third Party Assets", |ui| {
            toggle_row(
                ui,
                &mut self.game_settings.local_draft.allow_insert_free_assets,
                "Enables AssetService APIs to load assets not in your inventory (`AssetService.AllowInsertFreeAssets`).",
            );
            if self.game_settings.local_draft.allow_insert_free_assets {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("You are responsible for assets inserted in your experience complying with Roblox Terms of Use.")
                        .size(11.0)
                        .color(theme::warn()),
                );
            }
        });

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(12.0);

        // ---- Cloud Experience Security Settings ----
        section_heading(ui, "Cloud Experience Permissions", "Synced to develop.roblox.com/v2/universes/{id}/configuration");
        ui.add_space(8.0);

        if self.draw_cloud_gate(ui, trigger_retry, trigger_publish_save) {
            let amp = self
                .game_settings
                .snapshot
                .as_ref()
                .map(|s| s.mesh_texture_amp)
                .unwrap_or(MeshTextureAmpStatus::Unknown);

            if let Some(d) = self.game_settings.cloud_draft.as_mut() {
                setting_row(ui, "Enable Studio Access to API Services", |ui| {
                    toggle_row(
                        ui,
                        &mut d.studio_access_to_apis_allowed,
                        "Allows DataStoreService and other Roblox API services to be accessed from Studio playtests.",
                    );
                });

                ui.add_space(12.0);

                setting_row(ui, "Allow Third Party Sales", |ui| {
                    toggle_row(
                        ui,
                        &mut d.allow_third_party_sales,
                        "By enabling, players can purchase items provided by third parties.",
                    );
                });

                ui.add_space(12.0);

                setting_row(ui, "Allow Third Party Teleports", |ui| {
                    toggle_row(
                        ui,
                        &mut d.allow_third_party_teleports,
                        "By enabling, players can be teleported to other experiences outside your own.",
                    );
                });

                ui.add_space(12.0);

                setting_row(ui, "Allow Mesh / Image APIs", |ui| {
                    let can_edit = matches!(amp, MeshTextureAmpStatus::Granted | MeshTextureAmpStatus::Unknown);
                    ui.add_enabled_ui(can_edit, |ui| {
                        toggle_row(
                            ui,
                            &mut d.allow_mesh_texture_apis,
                            "This experience can access EditableMesh and EditableImage APIs.",
                        );
                    });
                    match amp {
                        MeshTextureAmpStatus::Actionable => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Requires 13+ ID verification.")
                                        .size(11.5)
                                        .color(theme::warn()),
                                );
                                if link_button(ui, "Verify your age ↗") {
                                    open_url = Some("https://www.roblox.com/my/account#!/info".into());
                                }
                            });
                        }
                        MeshTextureAmpStatus::Denied => {
                            ui.label(
                                RichText::new("You must be 13+ ID verified to access this API.")
                                    .size(11.5)
                                    .color(theme::error()),
                            );
                        }
                        _ => {}
                    }
                    if link_button(ui, "Creator Terms of Use ↗") {
                        open_url = Some(
                            "https://help.roblox.com/hc/articles/115004647846-Roblox-Terms-of-Use#creator-terms".into(),
                        );
                    }
                });
            }
        }

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(12.0);

        // ---- Local Secrets Table (`StudioService.Secrets`) ----
        section_heading(
            ui,
            "Secrets",
            "Stored locally on this device for local Playtest mode (`StudioService.Secrets`).",
        );
        ui.add_space(6.0);
        if let Some(o) = &self.game.doc.cloud {
            if link_button(ui, "Manage live production secrets on Creator Hub ↗") {
                open_url = Some(creator_hub::secrets(o.universe_id));
            }
            ui.add_space(6.0);
        }

        let mut edit_row: Option<usize> = None;
        let mut delete_row: Option<usize> = None;
        let mut add_new = false;

        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.game_settings.secrets_draft.is_empty() {
                    ui.label(
                        RichText::new("No local secrets configured. Click \"+ Add Secret\" to create one.")
                            .size(12.0)
                            .color(theme::text_dim()),
                    );
                } else {
                    egui::Grid::new("gs_secrets_table")
                        .num_columns(4)
                        .striped(true)
                        .spacing([14.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Name").strong().size(12.0));
                            ui.label(RichText::new("Value").strong().size(12.0));
                            ui.label(RichText::new("Domain").strong().size(12.0));
                            ui.label(RichText::new("Actions").strong().size(12.0));
                            ui.end_row();

                            for (i, row) in self.game_settings.secrets_draft.iter().enumerate() {
                                ui.label(RichText::new(&row.name).monospace().size(12.0));
                                let masked = if row.updated { "<updated>" } else { "<hidden>" };
                                let mask_col = if row.updated { STUDIO_BLUE } else { theme::text_dim() };
                                ui.label(RichText::new(masked).size(12.0).color(mask_col));
                                ui.label(RichText::new(&row.domain).monospace().size(12.0));
                                ui.horizontal(|ui| {
                                    if ui.small_button("Edit").clicked() {
                                        edit_row = Some(i);
                                    }
                                    if ui
                                        .add(egui::Button::new(RichText::new("Delete").color(theme::error())).small())
                                        .clicked()
                                    {
                                        delete_row = Some(i);
                                    }
                                });
                                ui.end_row();
                            }
                        });
                }
                ui.add_space(8.0);
                if ui
                    .add(
                        egui::Button::new("+ Add Secret")
                            .fill(theme::panel_alt())
                            .corner_radius(CornerRadius::same(4)),
                    )
                    .clicked()
                {
                    add_new = true;
                }
            });

        if let Some(i) = edit_row {
            let row = self.game_settings.secrets_draft[i].clone();
            self.game_settings.secret_edit = Some(SecretDraft {
                index: Some(i),
                name: row.name,
                new_value: String::new(),
                domain: row.domain,
                error: None,
            });
        } else if add_new {
            self.game_settings.secret_edit = Some(SecretDraft {
                index: None,
                name: String::new(),
                new_value: String::new(),
                domain: "*".into(),
                error: None,
            });
        }
        if let Some(i) = delete_row {
            self.game_settings.secrets_draft.remove(i);
        }

        if let Some(url) = open_url {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    fn draw_edit_secret_subview(&mut self, ui: &mut egui::Ui) {
        let mut cancel = false;
        let mut apply = false;

        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new("← Back")
                        .fill(theme::panel_alt())
                        .corner_radius(CornerRadius::same(4)),
                )
                .clicked()
            {
                cancel = true;
            }
            ui.add_space(8.0);
            let is_new = self.game_settings.secret_edit.as_ref().is_some_and(|e| e.index.is_none());
            ui.label(
                RichText::new(if is_new { "Add Local Secret" } else { "Edit Secret" })
                    .size(18.0)
                    .strong()
                    .color(Color32::WHITE),
            );
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(10.0);

        ui.label(
            RichText::new("You are editing a draft. Your changes won't be saved until you click Apply, then Save.")
                .size(12.0)
                .color(theme::text_dim()),
        );
        ui.add_space(12.0);

        if let Some(ed) = self.game_settings.secret_edit.as_mut() {
            setting_row(ui, "Name", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ed.name)
                        .desired_width(360.0)
                        .hint_text("e.g. API_KEY"),
                );
            });
            ui.add_space(10.0);
            setting_row(ui, if ed.index.is_some() { "New Value" } else { "Value" }, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ed.new_value)
                        .password(true)
                        .desired_width(360.0)
                        .hint_text("Enter secret value"),
                );
                if ed.index.is_some() {
                    ui.label(
                        RichText::new("Leave empty to keep the current value. Enter \"<blank>\" without quotes to save an empty value.")
                            .size(11.0)
                            .color(theme::text_dim()),
                    );
                }
            });
            ui.add_space(10.0);
            setting_row(ui, "Domain", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ed.domain)
                        .desired_width(360.0)
                        .hint_text("* or api.example.com"),
                );
            });

            if let Some(err) = &ed.error {
                ui.add_space(8.0);
                ui.label(RichText::new(err).size(12.0).color(theme::error()));
            }

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Apply").strong().color(Color32::WHITE))
                            .fill(STUDIO_BLUE)
                            .corner_radius(CornerRadius::same(4))
                            .min_size(Vec2::new(88.0, 28.0)),
                    )
                    .clicked()
                {
                    apply = true;
                }
                if ui.button("Discard Draft").clicked() {
                    cancel = true;
                }
            });
        }

        if apply {
            if let Some(mut ed) = self.game_settings.secret_edit.take() {
                let name = ed.name.trim().to_string();
                let domain = ed.domain.trim().to_string();
                let dup = self
                    .game_settings
                    .secrets_draft
                    .iter()
                    .enumerate()
                    .any(|(idx, r)| Some(idx) != ed.index && r.name == name);
                let err = if name.is_empty() {
                    Some("Secret name cannot be empty.".into())
                } else if name.len() > 256 {
                    Some("Secret name cannot be longer than 256 characters.".into())
                } else if dup {
                    Some("Secret name has been used.".into())
                } else if domain.is_empty() {
                    Some("Domain cannot be empty.".into())
                } else if domain.len() > 1024 {
                    Some("Domain name cannot be longer than 1024 characters.".into())
                } else {
                    None
                };
                if let Some(e) = err {
                    ed.error = Some(e);
                    self.game_settings.secret_edit = Some(ed);
                } else {
                    match ed.index {
                        Some(idx) => {
                            let old = self.game_settings.secrets_draft[idx].encoded_value.clone();
                            let (encoded_value, changed) = transform_secret_value(&ed.new_value, &old);
                            self.game_settings.secrets_draft[idx] = SecretRow {
                                name,
                                encoded_value,
                                domain,
                                updated: changed || self.game_settings.secrets_draft[idx].updated,
                            };
                        }
                        None => {
                            let (encoded_value, _) = transform_secret_value(&ed.new_value, "");
                            self.game_settings.secrets_draft.push(SecretRow {
                                name,
                                encoded_value,
                                domain,
                                updated: true,
                            });
                        }
                    }
                    self.game_settings
                        .secrets_draft
                        .sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
                }
            }
        } else if cancel {
            self.game_settings.secret_edit = None;
        }
    }

    // ------------------------------------------------------------------ Page 5: Monetization

    fn draw_monetization_page(
        &mut self,
        ui: &mut egui::Ui,
        trigger_retry: &mut bool,
        trigger_publish_save: &mut bool,
        actions: &mut MonetizationActions,
    ) {
        if !self.draw_cloud_gate(ui, trigger_retry, trigger_publish_save) {
            return;
        }
        let Some(universe_id) = self.game.doc.cloud.as_ref().map(|o| o.universe_id) else {
            return;
        };
        let Some(snap_ref) = self.game_settings.snapshot.as_ref() else {
            return;
        };
        let tax_rate = snap_ref.monetization.tax_rate;
        let min_fee = snap_ref.monetization.minimum_fee;
        let active_vip_servers = snap_ref.monetization.active_vip_servers;
        let active_vip_subscriptions = snap_ref.monetization.active_vip_subscriptions;
        let rewarded_ads_eligible = snap_ref.monetization.rewarded_ads_eligible;
        let can_manage_config = snap_ref.can_manage_config;
        let was_allow_private_servers = self
            .game_settings
            .cloud_base
            .as_ref()
            .map(|b| b.allow_private_servers)
            .unwrap_or(snap_ref.config.allow_private_servers);

        let mut open_url: Option<String> = None;
        let mut ask_disable_private_servers = false;
        let mut need_thumbs: Vec<u64> = Vec::new();

        {
            let vip_cooldown = self.game_settings.vip_cooldown_err.as_deref();
            if let Some(d) = self.game_settings.cloud_draft.as_mut() {
                // 1. Paid Access
                setting_row(ui, "Paid Access", |ui| {
                    toggle_row(
                        ui,
                        &mut d.is_for_sale,
                        "Require players to purchase access with Robux before playing.",
                    );
                    if d.is_for_sale {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Price (Robux):");
                            ui.add(egui::TextEdit::singleline(&mut d.price_text).desired_width(90.0));
                            ui.label(RichText::new("(25 – 1,000)").size(11.5).color(theme::text_dim()));
                        });
                        match validate_paid_access_price(&d.price_text) {
                            Ok(price) => {
                                let (fee, earn) = marketplace_fee_and_earnings(price, tax_rate, min_fee);
                                ui.label(
                                    RichText::new(format!(
                                        "Marketplace fee ({:.0}%): R$ {fee}  ·  You earn: R$ {earn} per sale",
                                        tax_rate * 100.0
                                    ))
                                    .size(11.5)
                                    .color(theme::text_dim()),
                                );
                            }
                            Err(_) => {
                                ui.label(
                                    RichText::new("Enter a valid Robux price between 25 and 1,000.")
                                        .size(11.5)
                                        .color(theme::error()),
                                );
                            }
                        }
                    }
                });

                ui.add_space(14.0);

                // 2. Private Servers (VIP Servers)
                setting_row(ui, "Private Servers", |ui| {
                    let prev_private = d.allow_private_servers;
                    toggle_row(
                        ui,
                        &mut d.allow_private_servers,
                        "Allow players to create private servers for themselves and their friends.",
                    );
                    let has_active_vip = active_vip_servers > 0 || active_vip_subscriptions > 0;
                    if prev_private
                        && !d.allow_private_servers
                        && was_allow_private_servers
                        && has_active_vip
                    {
                        d.allow_private_servers = true;
                        ask_disable_private_servers = true;
                    }
                    if !d.allow_private_servers && was_allow_private_servers && has_active_vip {
                        ui.add_space(6.0);
                        Self::draw_warning_banner(
                            ui,
                            &format!(
                                "Turning off Private Servers will cancel {active_vip_subscriptions} active subscription(s) and shut down {active_vip_servers} active server(s) when you Save."
                            ),
                        );
                    }
                    if d.allow_private_servers {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Monthly Price (Robux):");
                            ui.add(
                                egui::TextEdit::singleline(&mut d.private_server_price_text)
                                    .desired_width(90.0),
                            );
                            ui.label(
                                RichText::new("(0 = Free, or ≥ 10)")
                                    .size(11.5)
                                    .color(theme::text_dim()),
                            );
                        });
                        match validate_private_server_price(&d.private_server_price_text) {
                            Ok(0) => {
                                ui.label(
                                    RichText::new("Free private servers.")
                                        .size(11.5)
                                        .color(STUDIO_GREEN),
                                );
                            }
                            Ok(price) => {
                                let (fee, earn) = marketplace_fee_and_earnings(price, tax_rate, min_fee);
                                ui.label(
                                    RichText::new(format!(
                                        "Marketplace fee ({:.0}%): R$ {fee}  ·  You earn: R$ {earn} / month",
                                        tax_rate * 100.0
                                    ))
                                    .size(11.5)
                                    .color(theme::text_dim()),
                                );
                            }
                            Err(_) => {
                                ui.label(
                                    RichText::new("Price must be 0 (Free) or at least 10 Robux.")
                                        .size(11.5)
                                        .color(theme::error()),
                                );
                            }
                        }
                    }
                    if has_active_vip {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Active private servers: {active_vip_servers}  ·  Active subscriptions: {active_vip_subscriptions}"
                            ))
                            .size(11.5)
                            .color(theme::text_dim()),
                        );
                    }
                    if let Some(cool) = vip_cooldown {
                        ui.label(RichText::new(cool).size(11.5).color(theme::error()));
                    }
                    ui.add_space(4.0);
                    if link_button(ui, "Manage Private Servers ↗") {
                        open_url = Some(creator_hub::private_servers(universe_id));
                    }
                });

                ui.add_space(14.0);

                // Rewarded On-Demand Ads
                setting_row(ui, "Rewarded Ads", |ui| {
                    ui.add_enabled_ui(rewarded_ads_eligible != Some(false), |ui| {
                        toggle_row(
                            ui,
                            &mut d.allow_rewarded_ads,
                            "Allow players to opt in to rewarded video ads for in-experience rewards.",
                        );
                    });
                    if rewarded_ads_eligible == Some(false) {
                        ui.label(
                            RichText::new("This experience does not currently meet Roblox's rewarded ads eligibility criteria.")
                                .size(11.5)
                                .color(theme::text_dim()),
                        );
                    }
                });
            }
        }

        if ask_disable_private_servers {
            self.game_settings.confirm_disable_private_servers = true;
        }

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(12.0);

        // 3. Game Passes (Dev Passes)
        section_heading(ui, "Game Passes", "One-time permanent passes and perks for players");
        ui.add_space(6.0);
        let mut edit_gp: Option<GamePass> = None;
        let mut new_gp = false;

        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let passes = self
                    .game_settings
                    .snapshot
                    .as_ref()
                    .map(|s| s.monetization.game_passes.as_slice())
                    .unwrap_or(&[]);
                if passes.is_empty() {
                    ui.label(RichText::new("No game passes yet.").size(12.0).color(theme::text_dim()));
                } else {
                    let remote_textures = &self.game_settings.remote_textures;
                    let remote_requested = &self.game_settings.remote_requested;
                    let copied_id = &mut self.game_settings.copied_id;
                    egui::Grid::new("gs_game_passes")
                        .num_columns(6)
                        .striped(true)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Icon").strong().size(12.0));
                            ui.label(RichText::new("ID").strong().size(12.0));
                            ui.label(RichText::new("Name").strong().size(12.0));
                            ui.label(RichText::new("Price").strong().size(12.0));
                            ui.label(RichText::new("Status").strong().size(12.0));
                            ui.label(RichText::new("Action").strong().size(12.0));
                            ui.end_row();
                            for gp in passes {
                                let tex = gp.icon_image_asset_id.and_then(|id| {
                                    if id > 0
                                        && !remote_textures.contains_key(&id)
                                        && !remote_requested.contains_key(&id)
                                    {
                                        need_thumbs.push(id);
                                    }
                                    remote_textures.get(&id)
                                });
                                draw_monetization_icon(ui, tex, "coin");
                                let id_str = gp.id.to_string();
                                draw_copyable_id(ui, &id_str, "Game Pass", copied_id);
                                let name_resp = ui.label(RichText::new(&gp.name).size(12.0));
                                if !gp.description.is_empty() {
                                    name_resp.on_hover_text(&gp.description);
                                }
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if gp.is_for_sale {
                                        let price = gp.price_in_robux.unwrap_or(0);
                                        ui.label(RichText::new(format!("R$ {price}")).size(12.0));
                                    } else {
                                        ui.label(RichText::new("Off Sale").size(12.0).color(theme::text_dim()));
                                    }
                                    if gp.is_regional_pricing_enabled {
                                        draw_regional_pill(ui);
                                    }
                                });
                                let (st_lbl, st_col) = if gp.is_for_sale {
                                    ("For Sale", STUDIO_GREEN)
                                } else {
                                    ("Off Sale", theme::text_dim())
                                };
                                ui.label(RichText::new(st_lbl).size(11.5).color(st_col));
                                if ui
                                    .add_enabled_ui(can_manage_config, |ui| ui.small_button("Edit"))
                                    .inner
                                    .clicked()
                                {
                                    edit_gp = Some(gp.clone());
                                }
                                ui.end_row();
                            }
                        });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            can_manage_config,
                            egui::Button::new("+ Create Game Pass")
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        new_gp = true;
                    }
                    if link_button(ui, "Open Passes on Creator Hub ↗") {
                        open_url = Some(creator_hub::passes(universe_id));
                    }
                });
            });

        if let Some(gp) = edit_gp {
            self.game_settings.game_pass_draft = Some(GamePassDraft {
                game_pass_id: Some(gp.id),
                old_icon_asset_id: gp.icon_image_asset_id,
                name: gp.name,
                description: gp.description,
                is_for_sale: gp.is_for_sale,
                price_text: gp.price_in_robux.map(|p| p.to_string()).unwrap_or_else(|| "50".into()),
                is_regional_pricing_enabled: gp.is_regional_pricing_enabled,
                icon: None,
                error: None,
                busy: false,
            });
        } else if new_gp {
            self.game_settings.game_pass_draft = Some(GamePassDraft {
                game_pass_id: None,
                old_icon_asset_id: None,
                name: String::new(),
                description: String::new(),
                is_for_sale: true,
                price_text: "50".into(),
                is_regional_pricing_enabled: false,
                icon: None,
                error: None,
                busy: false,
            });
        }

        if let Some(gp) = self.game_settings.game_pass_draft.as_mut() {
            ui.add_space(8.0);
            let mut close_gp = false;
            egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, STUDIO_BLUE))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let title = if gp.game_pass_id.is_some() {
                        "Edit Game Pass"
                    } else {
                        "New Game Pass"
                    };
                    ui.label(RichText::new(title).strong().size(13.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut gp.name)
                                .desired_width(240.0)
                                .hint_text("Up to 50 characters"),
                        );
                        let nlen = gp.name.chars().count();
                        let col = if nlen > NAME_LIMIT { theme::error() } else { theme::text_dim() };
                        ui.label(RichText::new(format!("{nlen}/{NAME_LIMIT}")).size(11.0).color(col));
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Description:");
                        ui.add(egui::TextEdit::singleline(&mut gp.description).desired_width(340.0));
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut gp.is_for_sale, "For Sale");
                        ui.add_space(8.0);
                        ui.label("Price (R$):");
                        ui.add_enabled(
                            gp.is_for_sale,
                            egui::TextEdit::singleline(&mut gp.price_text).desired_width(80.0),
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut gp.is_regional_pricing_enabled, "Regional Pricing");
                    });
                    if gp.is_for_sale {
                        match gp.price_text.trim().parse::<u64>() {
                            Ok(price) if price >= 1 => {
                                let (fee, earn) = marketplace_fee_and_earnings(price, tax_rate, min_fee);
                                ui.label(
                                    RichText::new(format!(
                                        "Marketplace fee ({:.0}%): R$ {fee}  ·  You earn: R$ {earn} per sale",
                                        tax_rate * 100.0
                                    ))
                                    .size(11.5)
                                    .color(theme::text_dim()),
                                );
                            }
                            _ => {
                                ui.label(
                                    RichText::new("Price must be at least 1 Robux when For Sale.")
                                        .size(11.5)
                                        .color(theme::error()),
                                );
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !gp.busy,
                                egui::Button::new("Upload Icon…")
                                    .fill(theme::panel_alt())
                                    .corner_radius(CornerRadius::same(4)),
                            )
                            .clicked()
                        {
                            actions.pick_icon = Some(IconPickTarget::GamePass);
                        }
                        if let Some(icon) = &gp.icon {
                            ui.label(RichText::new(&icon.filename).size(11.5).color(theme::text()));
                            if ui.small_button("Clear").clicked() {
                                gp.icon = None;
                            }
                        } else {
                            ui.label(
                                RichText::new("Optional (PNG, JPG, BMP, TGA)")
                                    .size(11.5)
                                    .color(theme::text_dim()),
                            );
                        }
                    });
                    if let Some(e) = &gp.error {
                        ui.add_space(4.0);
                        ui.label(RichText::new(e).size(11.5).color(theme::error()));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let valid = validate_game_pass_draft(&gp.name, gp.is_for_sale, &gp.price_text).is_ok();
                        if ui
                            .add_enabled(
                                valid && !gp.busy,
                                egui::Button::new(RichText::new("Save Game Pass").color(Color32::WHITE))
                                    .fill(STUDIO_BLUE)
                                    .corner_radius(CornerRadius::same(4)),
                            )
                            .clicked()
                        {
                            actions.save_game_pass = Some(gp.clone());
                        }
                        if ui.add_enabled(!gp.busy, egui::Button::new("Cancel")).clicked() {
                            close_gp = true;
                        }
                        if gp.busy {
                            ui.spinner();
                        }
                    });
                });
            if close_gp {
                self.game_settings.game_pass_draft = None;
            }
        }

        ui.add_space(14.0);

        // 4. Developer Products
        section_heading(ui, "Developer Products", "Consumable in-experience purchases");
        ui.add_space(6.0);
        let mut edit_dp: Option<DeveloperProduct> = None;
        let mut new_dp = false;

        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let products = self
                    .game_settings
                    .snapshot
                    .as_ref()
                    .map(|s| s.monetization.dev_products.as_slice())
                    .unwrap_or(&[]);
                if products.is_empty() {
                    ui.label(RichText::new("No developer products yet.").size(12.0).color(theme::text_dim()));
                } else {
                    let remote_textures = &self.game_settings.remote_textures;
                    let remote_requested = &self.game_settings.remote_requested;
                    let copied_id = &mut self.game_settings.copied_id;
                    egui::Grid::new("gs_dev_products")
                        .num_columns(5)
                        .striped(true)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Icon").strong().size(12.0));
                            ui.label(RichText::new("Product ID").strong().size(12.0));
                            ui.label(RichText::new("Name").strong().size(12.0));
                            ui.label(RichText::new("Price").strong().size(12.0));
                            ui.label(RichText::new("Action").strong().size(12.0));
                            ui.end_row();
                            for p in products {
                                let tex = p.icon_image_asset_id.and_then(|id| {
                                    if id > 0
                                        && !remote_textures.contains_key(&id)
                                        && !remote_requested.contains_key(&id)
                                    {
                                        need_thumbs.push(id);
                                    }
                                    remote_textures.get(&id)
                                });
                                draw_monetization_icon(ui, tex, "coin");
                                let id_str = p.product_id.to_string();
                                draw_copyable_id(ui, &id_str, "Product", copied_id);
                                let name_resp = ui.label(RichText::new(&p.name).size(12.0));
                                if !p.description.is_empty() {
                                    name_resp.on_hover_text(&p.description);
                                }
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if p.is_for_sale {
                                        ui.label(RichText::new(format!("R$ {}", p.price_in_robux)).size(12.0));
                                    } else {
                                        ui.label(RichText::new("Off Sale").size(12.0).color(theme::text_dim()));
                                    }
                                    if p.is_regional_pricing_enabled {
                                        draw_regional_pill(ui);
                                    }
                                });
                                if ui
                                    .add_enabled_ui(can_manage_config, |ui| ui.small_button("Edit"))
                                    .inner
                                    .clicked()
                                {
                                    edit_dp = Some(p.clone());
                                }
                                ui.end_row();
                            }
                        });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            can_manage_config,
                            egui::Button::new("+ Create Developer Product")
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        new_dp = true;
                    }
                    if link_button(ui, "Open on Creator Hub ↗") {
                        open_url = Some(creator_hub::developer_products(universe_id));
                    }
                });
            });

        if let Some(p) = edit_dp {
            self.game_settings.dev_product_draft = Some(DevProductDraft {
                product_id: Some(p.product_id),
                old_icon_asset_id: p.icon_image_asset_id,
                name: p.name,
                price_text: p.price_in_robux.to_string(),
                description: p.description,
                is_for_sale: p.is_for_sale,
                is_regional_pricing_enabled: p.is_regional_pricing_enabled,
                store_page_enabled: p.store_page_enabled,
                icon: None,
                error: None,
                busy: false,
            });
        } else if new_dp {
            self.game_settings.dev_product_draft = Some(DevProductDraft {
                product_id: None,
                old_icon_asset_id: None,
                name: String::new(),
                price_text: "50".into(),
                description: String::new(),
                is_for_sale: true,
                is_regional_pricing_enabled: false,
                store_page_enabled: false,
                icon: None,
                error: None,
                busy: false,
            });
        }

        if let Some(dp) = self.game_settings.dev_product_draft.as_mut() {
            ui.add_space(8.0);
            let mut close_dp = false;
            egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, STUDIO_BLUE))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let title = if dp.product_id.is_some() {
                        "Edit Developer Product"
                    } else {
                        "New Developer Product"
                    };
                    ui.label(RichText::new(title).strong().size(13.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut dp.name)
                                .desired_width(240.0)
                                .hint_text("Up to 50 characters"),
                        );
                        let nlen = dp.name.chars().count();
                        let col = if nlen > NAME_LIMIT { theme::error() } else { theme::text_dim() };
                        ui.label(RichText::new(format!("{nlen}/{NAME_LIMIT}")).size(11.0).color(col));
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Description:");
                        ui.add(egui::TextEdit::singleline(&mut dp.description).desired_width(340.0));
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut dp.is_for_sale, "For Sale");
                        ui.add_space(8.0);
                        ui.label("Price (R$):");
                        ui.add_enabled(
                            dp.is_for_sale,
                            egui::TextEdit::singleline(&mut dp.price_text).desired_width(80.0),
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut dp.is_regional_pricing_enabled, "Regional Pricing");
                        ui.add_space(8.0);
                        ui.checkbox(&mut dp.store_page_enabled, "Store Page");
                    });
                    if dp.is_for_sale {
                        match dp.price_text.trim().parse::<u64>() {
                            Ok(price) if price >= 1 => {
                                let (fee, earn) = marketplace_fee_and_earnings(price, tax_rate, min_fee);
                                ui.label(
                                    RichText::new(format!(
                                        "Marketplace fee ({:.0}%): R$ {fee}  ·  You earn: R$ {earn} per sale",
                                        tax_rate * 100.0
                                    ))
                                    .size(11.5)
                                    .color(theme::text_dim()),
                                );
                            }
                            _ => {
                                ui.label(
                                    RichText::new("Price must be at least 1 Robux when For Sale.")
                                        .size(11.5)
                                        .color(theme::error()),
                                );
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !dp.busy,
                                egui::Button::new("Upload Icon…")
                                    .fill(theme::panel_alt())
                                    .corner_radius(CornerRadius::same(4)),
                            )
                            .clicked()
                        {
                            actions.pick_icon = Some(IconPickTarget::DevProduct);
                        }
                        if let Some(icon) = &dp.icon {
                            ui.label(RichText::new(&icon.filename).size(11.5).color(theme::text()));
                            if ui.small_button("Clear").clicked() {
                                dp.icon = None;
                            }
                        } else {
                            ui.label(
                                RichText::new("Optional (PNG, JPG, BMP, TGA)")
                                    .size(11.5)
                                    .color(theme::text_dim()),
                            );
                        }
                    });
                    if let Some(e) = &dp.error {
                        ui.add_space(4.0);
                        ui.label(RichText::new(e).size(11.5).color(theme::error()));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let valid = validate_dev_product_draft(&dp.name, dp.is_for_sale, &dp.price_text).is_ok();
                        if ui
                            .add_enabled(
                                valid && !dp.busy,
                                egui::Button::new(RichText::new("Save Product").color(Color32::WHITE))
                                    .fill(STUDIO_BLUE)
                                    .corner_radius(CornerRadius::same(4)),
                            )
                            .clicked()
                        {
                            actions.save_dev_product = Some(dp.clone());
                        }
                        if ui.add_enabled(!dp.busy, egui::Button::new("Cancel")).clicked() {
                            close_dp = true;
                        }
                        if dp.busy {
                            ui.spinner();
                        }
                    });
                });
            if close_dp {
                self.game_settings.dev_product_draft = None;
            }
        }

        ui.add_space(14.0);

        // 5. Experience Subscriptions
        section_heading(ui, "Experience Subscriptions", "Recurring subscriptions for players");
        ui.add_space(6.0);
        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let subs = self
                    .game_settings
                    .snapshot
                    .as_ref()
                    .map(|s| s.monetization.subscriptions.as_slice())
                    .unwrap_or(&[]);
                if subs.is_empty() {
                    ui.label(
                        RichText::new("No experience subscriptions configured yet.")
                            .size(12.0)
                            .color(theme::text_dim()),
                    );
                } else {
                    let copied_id = &mut self.game_settings.copied_id;
                    egui::Grid::new("gs_subscriptions")
                        .num_columns(5)
                        .striped(true)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("ID").strong().size(12.0));
                            ui.label(RichText::new("Name").strong().size(12.0));
                            ui.label(RichText::new("Price").strong().size(12.0));
                            ui.label(RichText::new("Period").strong().size(12.0));
                            ui.label(RichText::new("Status").strong().size(12.0));
                            ui.end_row();
                            for sub in subs {
                                draw_copyable_id(ui, &sub.id, "Subscription", copied_id);
                                let name_resp = ui.label(RichText::new(&sub.name).size(12.0));
                                if !sub.description.is_empty() {
                                    name_resp.on_hover_text(&sub.description);
                                }
                                let price_label = if !sub.display_price.is_empty() {
                                    Cow::Borrowed(sub.display_price.as_str())
                                } else if let Some(robux) = sub.price_in_robux {
                                    Cow::Owned(format!("R$ {robux}"))
                                } else if !sub.price_tier.is_empty() {
                                    Cow::Borrowed(sub.price_tier.as_str())
                                } else {
                                    Cow::Borrowed("—")
                                };
                                ui.label(RichText::new(price_label.as_ref()).size(12.0));
                                let period = if sub.period.is_empty() { "—" } else { sub.period.as_str() };
                                ui.label(RichText::new(period).size(12.0));
                                let (st_lbl, st_col) = if sub.active {
                                    ("Active", STUDIO_GREEN)
                                } else if !sub.state.is_empty() {
                                    (sub.state.as_str(), theme::text_dim())
                                } else {
                                    ("Inactive", theme::text_dim())
                                };
                                ui.label(RichText::new(st_lbl).size(11.5).color(st_col));
                                ui.end_row();
                            }
                        });
                }
                ui.add_space(6.0);
                if link_button(ui, "Manage Subscriptions on Creator Hub ↗") {
                    open_url = Some(creator_hub::subscriptions(universe_id));
                }
            });

        ui.add_space(14.0);

        // 6. Badges (Create & Edit on native; read-only on wasm32)
        #[cfg(not(target_arch = "wasm32"))]
        section_heading(
            ui,
            "Badges",
            "Create and edit experience badges (free daily quota; paid badges on Creator Hub)",
        );
        #[cfg(target_arch = "wasm32")]
        section_heading(
            ui,
            "Badges",
            "Read-only overview on Web — create & edit badges on Creator Hub",
        );
        ui.add_space(6.0);
        #[cfg(not(target_arch = "wasm32"))]
        let mut edit_badge: Option<ExperienceBadge> = None;
        #[cfg(not(target_arch = "wasm32"))]
        let mut new_badge = false;

        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let badges = self
                    .game_settings
                    .snapshot
                    .as_ref()
                    .map(|s| s.monetization.badges.as_slice())
                    .unwrap_or(&[]);
                if badges.is_empty() {
                    ui.label(
                        RichText::new("No badges found for this experience.")
                            .size(12.0)
                            .color(theme::text_dim()),
                    );
                } else {
                    let remote_textures = &self.game_settings.remote_textures;
                    let remote_requested = &self.game_settings.remote_requested;
                    let copied_id = &mut self.game_settings.copied_id;
                    #[cfg(not(target_arch = "wasm32"))]
                    let cols = 5;
                    #[cfg(target_arch = "wasm32")]
                    let cols = 4;
                    egui::Grid::new("gs_badges_table")
                        .num_columns(cols)
                        .striped(true)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Icon").strong().size(12.0));
                            ui.label(RichText::new("ID").strong().size(12.0));
                            ui.label(RichText::new("Name").strong().size(12.0));
                            ui.label(RichText::new("Status").strong().size(12.0));
                            #[cfg(not(target_arch = "wasm32"))]
                            ui.label(RichText::new("Action").strong().size(12.0));
                            ui.end_row();
                            for b in badges {
                                let tex = if b.icon_image_id > 0 {
                                    if !remote_textures.contains_key(&b.icon_image_id)
                                        && !remote_requested.contains_key(&b.icon_image_id)
                                    {
                                        need_thumbs.push(b.icon_image_id);
                                    }
                                    remote_textures.get(&b.icon_image_id)
                                } else {
                                    None
                                };
                                draw_monetization_icon(ui, tex, "award");
                                let id_str = b.id.to_string();
                                draw_copyable_id(ui, &id_str, "Badge", copied_id);
                                let name_resp = ui.label(RichText::new(&b.name).size(12.0));
                                if !b.description.is_empty() {
                                    name_resp.on_hover_text(&b.description);
                                }
                                let (lbl, col) = if b.enabled {
                                    ("Enabled", STUDIO_GREEN)
                                } else {
                                    ("Disabled", theme::text_dim())
                                };
                                ui.label(RichText::new(lbl).size(11.5).color(col));
                                #[cfg(not(target_arch = "wasm32"))]
                                if ui
                                    .add_enabled_ui(can_manage_config, |ui| ui.small_button("Edit"))
                                    .inner
                                    .clicked()
                                {
                                    edit_badge = Some(b.clone());
                                }
                                ui.end_row();
                            }
                        });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if ui
                        .add_enabled(
                            can_manage_config,
                            egui::Button::new("+ Create Badge")
                                .fill(theme::panel_alt())
                                .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        new_badge = true;
                    }
                    if link_button(ui, "Manage Badges on Creator Hub ↗") {
                        open_url = Some(creator_hub::badges(universe_id));
                    }
                });
            });

        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(b) = edit_badge {
                self.game_settings.badge_draft = Some(BadgeDraft {
                    badge_id: Some(b.id),
                    old_icon_asset_id: (b.icon_image_id > 0).then_some(b.icon_image_id),
                    name: b.name,
                    description: b.description,
                    enabled: b.enabled,
                    icon: None,
                    error: None,
                    busy: false,
                });
            } else if new_badge {
                self.game_settings.badge_draft = Some(BadgeDraft {
                    badge_id: None,
                    old_icon_asset_id: None,
                    name: String::new(),
                    description: String::new(),
                    enabled: true,
                    icon: None,
                    error: None,
                    busy: false,
                });
            }

            if let Some(bd) = self.game_settings.badge_draft.as_mut() {
                ui.add_space(8.0);
                let mut close_bd = false;
                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .stroke(Stroke::new(1.0, STUDIO_BLUE))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let title = if bd.badge_id.is_some() { "Edit Badge" } else { "New Badge" };
                        ui.label(RichText::new(title).strong().size(13.0));
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Name:");
                            ui.add(
                                egui::TextEdit::singleline(&mut bd.name)
                                    .desired_width(240.0)
                                    .hint_text("Up to 50 characters"),
                            );
                            let nlen = bd.name.chars().count();
                            let col = if nlen > NAME_LIMIT { theme::error() } else { theme::text_dim() };
                            ui.label(RichText::new(format!("{nlen}/{NAME_LIMIT}")).size(11.0).color(col));
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Description:");
                            ui.add(egui::TextEdit::singleline(&mut bd.description).desired_width(340.0));
                        });
                        ui.add_space(6.0);
                        ui.checkbox(&mut bd.enabled, "Enabled (players can earn this badge)");
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !bd.busy,
                                    egui::Button::new("Upload Icon…")
                                        .fill(theme::panel_alt())
                                        .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                actions.pick_icon = Some(IconPickTarget::Badge);
                            }
                            if let Some(icon) = &bd.icon {
                                ui.label(RichText::new(&icon.filename).size(11.5).color(theme::text()));
                                if ui.small_button("Clear").clicked() {
                                    bd.icon = None;
                                }
                            } else {
                                ui.label(
                                    RichText::new("Optional (PNG, JPG, BMP, TGA)")
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                );
                            }
                        });
                        if bd.badge_id.is_none() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Uses free daily badge quota (expected cost: 0 R$). Create paid badges on Creator Hub.")
                                    .size(11.0)
                                    .color(theme::text_dim()),
                            );
                        }
                        if let Some(e) = &bd.error {
                            ui.add_space(4.0);
                            ui.label(RichText::new(e).size(11.5).color(theme::error()));
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let valid = validate_badge_draft(&bd.name).is_ok();
                            if ui
                                .add_enabled(
                                    valid && !bd.busy,
                                    egui::Button::new(RichText::new("Save Badge").color(Color32::WHITE))
                                        .fill(STUDIO_BLUE)
                                        .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                actions.save_badge = Some(bd.clone());
                            }
                            if ui.add_enabled(!bd.busy, egui::Button::new("Cancel")).clicked() {
                                close_bd = true;
                            }
                            if bd.busy {
                                ui.spinner();
                            }
                        });
                    });
                if close_bd {
                    self.game_settings.badge_draft = None;
                }
            }
        }

        // Lazily kick off unrequested item icon thumbnails after borrowing ends.
        for asset_id in need_thumbs {
            self.request_remote_asset_image(asset_id, "150x150");
        }

        if let Some(url) = open_url {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    // ------------------------------------------------------------------ Page 6: World (local DataModel)

    fn draw_world_page(&mut self, ui: &mut egui::Ui) {
        section_heading(
            ui,
            "Physics & Character",
            "Edits Workspace & StarterPlayer properties directly in this place (undoable, works offline).",
        );
        ui.add_space(10.0);

        let d = &mut self.game_settings.local_draft;

        // Gravity + Studio's 3 presets
        setting_row(ui, "Gravity", |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut d.gravity)
                        .range(0.0..=1000.0)
                        .speed(0.5)
                        .suffix(" studs/s²"),
                );
                ui.add_space(8.0);
                for (name, val) in [("Classic", 196.2f32), ("Action", 75.0), ("Realistic", 35.0)] {
                    let active = (d.gravity - val).abs() < 0.05;
                    let btn = egui::Button::new(RichText::new(name).size(11.5))
                        .fill(if active { theme::select_bg() } else { theme::panel_alt() })
                        .corner_radius(CornerRadius::same(3));
                    if ui.add(btn).clicked() {
                        d.gravity = val;
                    }
                }
            });
            ui.label(
                RichText::new("Sets `Workspace.Gravity` (default 196.2 studs/s²).")
                    .size(11.5)
                    .color(theme::text_dim()),
            );
        });

        ui.add_space(12.0);

        // WalkSpeed
        setting_row(ui, "Walk Speed", |ui| {
            ui.add(
                egui::DragValue::new(&mut d.walk_speed)
                    .range(0.0..=500.0)
                    .speed(0.25)
                    .suffix(" studs/s"),
            );
            ui.label(
                RichText::new("Sets `StarterPlayer.CharacterWalkSpeed` (default 16).")
                    .size(11.5)
                    .color(theme::text_dim()),
            );
        });

        ui.add_space(12.0);

        // Jump Height vs Jump Power
        setting_row(ui, "Jump Mode", |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.use_jump_power, false, "Jump Height");
                ui.add_space(10.0);
                ui.radio_value(&mut d.use_jump_power, true, "Jump Power");
            });
            ui.add_space(4.0);
            if d.use_jump_power {
                ui.add(
                    egui::DragValue::new(&mut d.jump_power)
                        .range(0.0..=1000.0)
                        .speed(0.5),
                );
                ui.label(
                    RichText::new("Sets `StarterPlayer.CharacterJumpPower` (default 50).")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
            } else {
                ui.add(
                    egui::DragValue::new(&mut d.jump_height)
                        .range(0.0..=500.0)
                        .speed(0.1)
                        .suffix(" studs"),
                );
                ui.label(
                    RichText::new("Sets `StarterPlayer.CharacterJumpHeight` (default 7.2 studs).")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
            }
        });

        ui.add_space(12.0);

        // Max Slope Angle
        setting_row(ui, "Max Slope Angle", |ui| {
            ui.add(
                egui::DragValue::new(&mut d.max_slope_angle)
                    .range(0.0..=89.9)
                    .speed(0.5)
                    .suffix("°"),
            );
            ui.label(
                RichText::new("Sets `StarterPlayer.CharacterMaxSlopeAngle` (default 89°).")
                    .size(11.5)
                    .color(theme::text_dim()),
            );
        });

        ui.add_space(12.0);

        // Auto Jump
        setting_row(ui, "Auto Jump", |ui| {
            toggle_row(
                ui,
                &mut d.auto_jump,
                "Automatically jump over low obstacles on touch devices (`StarterPlayer.AutoJumpEnabled`).",
            );
        });

        ui.add_space(14.0);
        ui.separator();
        ui.add_space(12.0);

        // Avatar Type (synced with StarterPlayer.GameSettingsAvatar & AvatarSettings)
        setting_row(ui, "Avatar Type", |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.avatar_type, 1, "R15");
                ui.add_space(10.0);
                ui.radio_value(&mut d.avatar_type, 0, "R6");
                ui.add_space(10.0);
                ui.radio_value(&mut d.avatar_type, 2, "Player Choice");
            });
            ui.label(
                RichText::new("Updates `StarterPlayer.GameSettingsAvatar` and syncs to Roblox on Publish.")
                    .size(11.5)
                    .color(theme::text_dim()),
            );
        });
    }

    // ------------------------------------------------------------------ Page 7: Additional Settings (CreatorHubPage)

    fn draw_creator_hub_page(&mut self, ui: &mut egui::Ui, trigger_publish_save: &mut bool) {
        ui.label(
            RichText::new("We have streamlined Game Settings in Studio")
                .size(15.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("Additional settings can be found on Creator Hub")
                .size(12.5)
                .color(theme::text_dim()),
        );
        ui.add_space(14.0);

        let Some(o) = self.game.doc.cloud.clone() else {
            self.draw_unpublished_banner(
                ui,
                trigger_publish_save,
                Some("Once saved to Roblox, direct Creator Hub links for this experience will appear here."),
            );
            return;
        };

        let u = o.universe_id;
        let links = [
            ("Audience > Access", "Manage playable devices, paid access, and private servers.", creator_hub::access(u)),
            ("Configure > Settings", "Set experience icon and manage content settings.", creator_hub::configure(u)),
            ("Configure > Questionnaire", "Set your experience's content maturity label.", creator_hub::questionnaire(u)),
            ("Configure > Places", "Access place settings and thumbnails.", creator_hub::places(u)),
            ("Monetization > Game Passes", "Create and manage game passes.", creator_hub::passes(u)),
            ("Monetization > Developer Products", "Create and manage developer products.", creator_hub::developer_products(u)),
            ("Monetization > Subscriptions", "Create and manage experience subscriptions.", creator_hub::subscriptions(u)),
            ("Engagement > Badges", "Create and manage badges.", creator_hub::badges(u)),
            ("Audience > Localization", "Manage language support and translation settings.", creator_hub::localization(u)),
        ];

        for (title, desc, url) in links {
            let resp = egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(title).strong().size(13.0).color(STUDIO_BLUE));
                            ui.label(RichText::new(desc).size(12.0).color(theme::text_dim()));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            rustudio_engine::ti::paint(ui.painter(), ir, "external-link", theme::text_dim());
                        });
                    });
                })
                .response
                .interact(Sense::click())
                .on_hover_text(&url);
            if resp.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            ui.add_space(6.0);
        }
    }

    // ------------------------------------------------------------------ Modals

    fn draw_confirm_modals(&mut self, ctx: &egui::Context) {
        if self.game_settings.confirm_discard {
            let mut choice: Option<bool> = None;
            egui::Modal::new(egui::Id::new("gs_discard_modal")).show(ctx, |ui| {
                ui.set_max_width(380.0);
                ui.label(RichText::new("Discard Changes?").strong().size(15.0));
                ui.add_space(6.0);
                ui.label("You have unsaved Experience Settings changes. Would you like to discard all changes?");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Discard").strong().color(theme::text_on(theme::error())))
                                .fill(theme::error())
                                .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui.button("Keep Editing").clicked() {
                        choice = Some(false);
                    }
                });
            });
            if let Some(discard) = choice {
                self.game_settings.confirm_discard = false;
                if discard {
                    if let Some(base) = &self.game_settings.cloud_base {
                        self.game_settings.cloud_draft = Some(base.clone());
                    } else if let Some(snap) = &self.game_settings.snapshot {
                        let base = CloudDraft::from_snapshot(snap);
                        self.game_settings.cloud_draft = Some(base.clone());
                        self.game_settings.cloud_base = Some(base);
                    }
                    self.game_settings.local_draft = self.game_settings.local_base.clone();
                    self.game_settings.secrets_draft = self.game_settings.secrets_base.clone();
                    self.game_settings.pending_icon = None;
                    self.game_settings.pending_icon_tex = None;
                    self.game_settings.pending_thumbs.clear();
                    self.game_settings.pending_thumb_tex.clear();
                    self.game_settings.secret_edit = None;
                    self.game_settings.confirm_disable_private_servers = false;
                    self.cloud.settings_open = false;
                }
            }
        }

        if self.game_settings.confirm_console {
            let mut choice: Option<bool> = None;
            egui::Modal::new(egui::Id::new("gs_console_agreement")).show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.label(RichText::new("Console Content Guidelines").strong().size(15.0));
                ui.add_space(6.0);
                ui.label(
                    "By enabling Console playability, you confirm that your experience follows Roblox's Console Content Guidelines (including gamepad navigation support and no prohibited content).",
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Agree & Enable Console").strong().color(Color32::WHITE))
                                .fill(STUDIO_BLUE)
                                .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
            if let Some(agree) = choice {
                self.game_settings.confirm_console = false;
                if agree {
                    if let Some(d) = self.game_settings.cloud_draft.as_mut() {
                        if !d.playable_devices.iter().any(|x| x == "Console") {
                            d.playable_devices.push("Console".to_string());
                        }
                    }
                }
            }
        }

        if self.game_settings.confirm_disable_private_servers {
            let (active_servers, active_subs) = self
                .game_settings
                .snapshot
                .as_ref()
                .map(|s| (s.monetization.active_vip_servers, s.monetization.active_vip_subscriptions))
                .unwrap_or((0, 0));
            let mut choice: Option<bool> = None;
            egui::Modal::new(egui::Id::new("gs_disable_private_servers_modal")).show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.label(RichText::new("Disable Private Servers?").strong().size(15.0));
                ui.add_space(6.0);
                ui.label(format!(
                    "This experience currently has {active_servers} active private server(s) and {active_subs} active subscription(s). Disabling Private Servers will cancel all active subscriptions and shut down existing private servers when you save."
                ));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Disable Private Servers")
                                    .strong()
                                    .color(theme::text_on(theme::error())),
                            )
                            .fill(theme::error())
                            .corner_radius(CornerRadius::same(4)),
                        )
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
            if let Some(confirm) = choice {
                self.game_settings.confirm_disable_private_servers = false;
                if confirm {
                    if let Some(d) = self.game_settings.cloud_draft.as_mut() {
                        d.allow_private_servers = false;
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ Layout primitives

fn section_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add(egui::Label::new(RichText::new(title).size(14.5).strong().color(Color32::WHITE)).wrap());
    ui.add(egui::Label::new(RichText::new(subtitle).size(11.5).color(theme::text_dim())).wrap());
}

fn setting_row(ui: &mut egui::Ui, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    if ui.available_width() < 460.0 {
        ui.vertical(|ui| {
            ui.add(
                egui::Label::new(RichText::new(label).size(13.0).strong().color(theme::text())).wrap(),
            );
            ui.add_space(4.0);
            body(ui);
        });
        return;
    }
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(LABEL_COL_WIDTH, 22.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_min_width(LABEL_COL_WIDTH);
                ui.set_max_width(LABEL_COL_WIDTH);
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(RichText::new(label).size(13.0).color(theme::text())).wrap(),
                );
            },
        );
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width().max(160.0));
            body(ui);
        });
    });
}

fn toggle_row(ui: &mut egui::Ui, value: &mut bool, description: &str) {
    ui.horizontal(|ui| {
        studio_toggle(ui, value);
        ui.add_space(6.0);
        ui.label(
            RichText::new(if *value { "On" } else { "Off" })
                .size(12.0)
                .strong()
                .color(if *value { STUDIO_BLUE } else { theme::text_dim() }),
        );
    });
    ui.add_space(3.0);
    ui.add(
        egui::Label::new(RichText::new(description).size(11.5).color(theme::text_dim())).wrap(),
    );
}

/// Studio-style pill toggle switch (exact visual feel of Studio's `ToggleButton`).
fn studio_toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired = Vec2::new(36.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let p = ui.painter();
    let radius = rect.height() * 0.5;
    let bg = if *on {
        if resp.hovered() { STUDIO_BLUE_HOVER } else { STUDIO_BLUE }
    } else if resp.hovered() {
        Color32::from_rgb(76, 80, 92)
    } else {
        Color32::from_rgb(60, 63, 74)
    };
    p.rect_filled(rect, radius, bg);
    let knob_x = if *on { rect.max.x - radius } else { rect.min.x + radius };
    p.circle_filled(Pos2::new(knob_x, rect.center().y), radius - 3.0, Color32::WHITE);
    resp
}

fn link_button(ui: &mut egui::Ui, text: &str) -> bool {
    ui.add(
        egui::Button::new(RichText::new(text).size(11.5).color(STUDIO_BLUE))
            .frame(false),
    )
    .clicked()
}

fn draw_monetization_icon(
    ui: &mut egui::Ui,
    tex: Option<&egui::TextureHandle>,
    fallback_icon: &'static str,
) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(4), theme::panel_alt());
    if let Some(t) = tex {
        ui.painter().image(
            t.id(),
            r,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        rustudio_engine::ti::paint(ui.painter(), r.shrink(6.0), fallback_icon, theme::text_dim());
    }
    ui.painter().rect_stroke(
        r,
        CornerRadius::same(4),
        Stroke::new(1.0, theme::divider()),
        egui::StrokeKind::Inside,
    );
}

fn draw_copyable_id(
    ui: &mut egui::Ui,
    id: &str,
    kind: &str,
    copied_id: &mut Option<(String, f64)>,
) {
    let now = ui.input(|i| i.time);
    let just_copied = copied_id
        .as_ref()
        .is_some_and(|(s, t)| s == id && (now - *t) < 1.5);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let btn = ui
            .add(
                egui::Button::new(
                    RichText::new(id)
                        .monospace()
                        .size(12.0)
                        .color(if just_copied { STUDIO_GREEN } else { theme::text() }),
                )
                .frame(false),
            )
            .on_hover_text(if just_copied {
                format!("Copied {kind} ID!")
            } else {
                format!("Click to copy {kind} ID")
            });
        let (ir, icon_resp) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::click());
        let icon_name = if just_copied { "check" } else { "copy" };
        let icon_col = if just_copied {
            STUDIO_GREEN
        } else if btn.hovered() || icon_resp.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        };
        rustudio_engine::ti::paint(ui.painter(), ir, icon_name, icon_col);
        if btn.clicked() || icon_resp.clicked() {
            ui.ctx().copy_text(id.to_string());
            *copied_id = Some((id.to_string(), now));
        }
    });
}

fn draw_regional_pill(ui: &mut egui::Ui) {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(0, 162, 255, 32))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new("Regional").size(10.0).color(STUDIO_BLUE));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_json_roundtrip_matches_studio_format() {
        let rows = vec![
            SecretRow {
                name: "B_TOKEN".into(),
                encoded_value: base64_encode(b"hello"),
                domain: "api.example.com".into(),
                updated: false,
            },
            SecretRow {
                name: "a_key".into(),
                encoded_value: base64_encode(b"world"),
                domain: "*".into(),
                updated: true,
            },
        ];
        let json = encode_secrets_json(&rows);
        assert!(json.contains("\"a_key\""));
        assert!(json.contains("d29ybGQ="));
        let parsed = parse_secrets_json(&json);
        assert_eq!(parsed.len(), 2);
        // Sorted case-insensitively like Studio's SecretUtils.sortAndReindexSecretsTableRows
        assert_eq!(parsed[0].name, "a_key");
        assert_eq!(parsed[0].domain, "*");
        assert_eq!(parsed[1].name, "B_TOKEN");
        assert_eq!(parsed[1].encoded_value, "aGVsbG8=");
    }

    #[test]
    fn transform_secret_value_handles_empty_blank_and_new_secret() {
        assert_eq!(transform_secret_value("", "cHJldg=="), ("cHJldg==".into(), false));
        assert_eq!(transform_secret_value("<blank>", "cHJldg=="), ("".into(), true));
        assert_eq!(transform_secret_value("abc", "cHJldg=="), ("YWJj".into(), true));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn activation_error_wraps_above_permissions_with_a_questionnaire_link() {
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc.cloud = Some(rustudio_account::CloudOrigin { universe_id: 55, ..Default::default() });
        ed.cloud.settings_open = true;
        let mut snap = GameSettingsSnapshot::default();
        snap.config.universe_id = 55;
        snap.can_manage_config = true;
        let mut draft = CloudDraft::from_snapshot(&snap);
        draft.playability = Playability::Public;
        let state = &mut ed.game_settings;
        state.loaded_universe = Some(55);
        state.page = SettingsPage::Permissions;
        state.snapshot = Some(snap);
        state.cloud_draft = Some(draft);
        let message = "Complete the content rating questionnaire in Creator Hub, then save again. Roblox activation returned HTTP 403: You are not authorized to configure this universe.";
        state.save_status = Some(Err(message.into()));

        let frame = |ed: &mut Editor| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 800.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| ed.game_settings_window(ui.ctx()));
            output.textures_delta.clear();
            output.shapes
        };
        frame(ed); // Initial window layout.
        let shapes = frame(ed);
        for label in [message, "Content rating questionnaire ↗"] {
            assert!(shapes.iter().any(|s| {
                matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == label
                    && !t.galley.elided && s.clip_rect.contains_rect(t.galley.rect.translate(t.pos.to_vec2())))
            }), "Missing or clipped text: {label}");
        }
    }

    #[test]
    fn build_config_patch_only_includes_changed_fields() {
        let mut st = GameSettingsState::default();
        let mut snap = GameSettingsSnapshot::default();
        snap.can_manage_config = true;
        snap.config.name = "Old Name".into();
        snap.config.description = "Old Desc".into();
        snap.config.genre = "All".into();
        snap.config.playable_devices = vec!["Computer".into()];
        snap.config.is_active = true;
        let base = CloudDraft::from_snapshot(&snap);
        let mut draft = base.clone();
        draft.name = "New Name".into();
        draft.allow_third_party_sales = true;
        st.snapshot = Some(snap);
        st.cloud_base = Some(base);
        st.cloud_draft = Some(draft);

        let patch = st.build_config_patch();
        let val = patch.to_json();
        let obj = val.as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert_eq!(obj["name"], "New Name");
        assert_eq!(obj["permissions"]["IsThirdPartyPurchaseAllowed"], true);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn basic_info_shows_auto_fill_questionnaires_and_updates_maturity_on_completion() {
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc.cloud = Some(rustudio_account::CloudOrigin {
            universe_id: 77,
            ..Default::default()
        });
        ed.cloud.settings_open = true;
        let mut snap = GameSettingsSnapshot::default();
        snap.config.universe_id = 77;
        snap.can_manage_config = true;
        let draft = CloudDraft::from_snapshot(&snap);
        let state = &mut ed.game_settings;
        state.loaded_universe = Some(77);
        state.page = SettingsPage::BasicInfo;
        state.snapshot = Some(snap);
        state.cloud_draft = Some(draft);
        state.save_status = Some(Err(
            "This experience needs a content rating. Complete the questionnaire in Creator Hub, then save again."
                .into(),
        ));

        let mut auto_fill_clicked = false;
        let frame = |ed: &mut Editor, auto_fill: &mut bool| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 2000.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ed.poll_game_settings(ui.ctx());
                let mut retry = false;
                let mut pub_save = false;
                let mut pick_icon = false;
                let mut pick_thumb = false;
                ed.draw_basic_info_page(
                    ui,
                    &mut retry,
                    &mut pub_save,
                    &mut pick_icon,
                    &mut pick_thumb,
                    auto_fill,
                );
            });
            output.textures_delta.clear();
            output.shapes
        };
        frame(ed, &mut auto_fill_clicked);
        let shapes = frame(ed, &mut auto_fill_clicked);
        for label in ["Manage Genre ↗", "Maturity Questionnaire ↗", "Auto-Fill Questionnaires"] {
            assert!(
                shapes.iter().any(|s| {
                    matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == label)
                }),
                "Expected '{label}' button in Basic Info"
            );
        }

        ed.game_settings.questionnaire_busy = true;
        ed.game_settings
            .tx
            .send(WorkerMsg::QuestionnaireCompleted {
                universe_id: 77,
                result: Ok(AutoFillQuestionnaireResult {
                    questionnaires_submitted: 2,
                    questions_answered: 14,
                    guidelines: Some(rustudio_account::game_settings::AgeGuidelines {
                        content_maturity: "minimal".into(),
                        display_name: "Minimal".into(),
                    }),
                    publish_pending: false,
                }),
            })
            .unwrap();
        let shapes = frame(ed, &mut auto_fill_clicked);
        assert!(!ed.game_settings.questionnaire_busy);
        assert_eq!(
            ed.game_settings
                .snapshot
                .as_ref()
                .unwrap()
                .guidelines
                .as_ref()
                .unwrap()
                .display_name,
            "Minimal"
        );
        assert!(matches!(ed.game_settings.questionnaire_status, Some(Ok(_))));
        assert!(matches!(ed.game_settings.save_status, Some(Ok(_))));
        assert!(
            shapes.iter().any(|s| {
                matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == "Minimal")
            }),
            "Expected updated Content Maturity label 'Minimal' in Basic Info"
        );
    }

    #[test]
    fn cloud_base_tracks_dirty_state_without_reallocating_and_resets_cleanly() {
        let mut st = GameSettingsState::default();
        let mut snap = GameSettingsSnapshot::default();
        snap.can_manage_config = true;
        snap.config.name = "Obby".into();
        snap.config.is_for_sale = false;
        snap.config.allow_private_servers = true;
        snap.config.private_server_price = Some(100);
        let base = CloudDraft::from_snapshot(&snap);
        st.snapshot = Some(snap);
        st.cloud_base = Some(base.clone());
        st.cloud_draft = Some(base);

        assert!(matches!(st.cloud_base(), Some(Cow::Borrowed(_))));
        assert!(!st.cloud_dirty());
        assert!(!st.page_dirty(SettingsPage::Monetization));

        st.cloud_draft.as_mut().unwrap().allow_private_servers = false;
        assert!(st.cloud_dirty());
        assert!(st.page_dirty(SettingsPage::Monetization));
        assert!(!st.page_dirty(SettingsPage::BasicInfo));
        assert_eq!(st.build_config_patch().allow_private_servers, Some(false));

        st.confirm_disable_private_servers = true;
        st.reset_for_new_place();
        assert!(st.cloud_base.is_none());
        assert!(st.cloud_draft.is_none());
        assert!(!st.confirm_disable_private_servers);
        assert!(!st.cloud_dirty());
    }

    #[test]
    fn monetization_price_and_draft_validators_match_studio_rules() {
        assert_eq!(validate_paid_access_price("25"), Ok(25));
        assert_eq!(validate_paid_access_price(" 1000 "), Ok(1000));
        assert!(validate_paid_access_price("24").is_err());
        assert!(validate_paid_access_price("1001").is_err());
        assert!(validate_paid_access_price("abc").is_err());

        assert_eq!(validate_private_server_price("0"), Ok(0));
        assert_eq!(validate_private_server_price("10"), Ok(10));
        assert_eq!(validate_private_server_price("250"), Ok(250));
        assert!(validate_private_server_price("1").is_err());
        assert!(validate_private_server_price("9").is_err());
        assert!(validate_private_server_price("").is_err());

        assert_eq!(validate_game_pass_draft("VIP", true, "150"), Ok(Some(150)));
        assert_eq!(validate_game_pass_draft("VIP", false, ""), Ok(None));
        assert_eq!(validate_game_pass_draft("VIP", false, "0"), Ok(None));
        assert!(validate_game_pass_draft("", true, "50").is_err());
        assert!(validate_game_pass_draft(&"a".repeat(51), true, "50").is_err());
        assert!(validate_game_pass_draft("VIP", true, "0").is_err());
        assert!(validate_game_pass_draft("VIP", true, "abc").is_err());

        assert_eq!(validate_dev_product_draft("100 Coins", true, "25"), Ok(25));
        assert_eq!(validate_dev_product_draft("100 Coins", false, ""), Ok(0));
        assert_eq!(validate_dev_product_draft("100 Coins", false, "0"), Ok(0));
        assert!(validate_dev_product_draft("   ", true, "25").is_err());
        assert!(validate_dev_product_draft(&"x".repeat(51), true, "25").is_err());
        assert!(validate_dev_product_draft("100 Coins", true, "0").is_err());
        assert!(validate_dev_product_draft("100 Coins", false, "nope").is_err());

        #[cfg(not(target_arch = "wasm32"))]
        {
            assert!(validate_badge_draft("Welcome").is_ok());
            assert!(validate_badge_draft("   ").is_err());
            assert!(validate_badge_draft(&"b".repeat(51)).is_err());
        }

        assert_eq!(marketplace_fee_and_earnings(0, 0.3, 1), (0, 0));
        assert_eq!(marketplace_fee_and_earnings(100, 0.3, 1), (30, 70));
        assert_eq!(marketplace_fee_and_earnings(2, 0.3, 1), (1, 1));
        assert_eq!(marketplace_fee_and_earnings(1, 0.3, 1), (1, 0));

        assert_eq!(mime_for_image_filename("icon.png"), "image/png");
        assert_eq!(mime_for_image_filename("icon.JPG"), "image/jpeg");
        assert_eq!(mime_for_image_filename("icon.bmp"), "image/bmp");
        assert_eq!(mime_for_image_filename("icon.tga"), "image/x-tga");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn monetization_page_renders_all_sections_and_applies_targeted_worker_updates() {
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc.cloud = Some(rustudio_account::CloudOrigin {
            universe_id: 99,
            ..Default::default()
        });
        let mut snap = GameSettingsSnapshot::default();
        snap.config.universe_id = 99;
        snap.can_manage_config = true;
        snap.config.allow_private_servers = true;
        snap.config.private_server_price = Some(100);
        snap.monetization.tax_rate = 0.3;
        snap.monetization.minimum_fee = 1;
        snap.monetization.active_vip_servers = 2;
        snap.monetization.active_vip_subscriptions = 4;
        snap.monetization.game_passes = vec![GamePass {
            id: 5001,
            product_id: 5002,
            name: "VIP Pass".into(),
            description: "All perks".into(),
            price_in_robux: Some(250),
            is_for_sale: true,
            is_regional_pricing_enabled: true,
            icon_image_asset_id: None,
            created: String::new(),
            updated: String::new(),
        }];
        snap.monetization.dev_products = vec![DeveloperProduct {
            id: 6001,
            product_id: 6002,
            name: "500 Coins".into(),
            price_in_robux: 75,
            description: "Coin pack".into(),
            icon_image_asset_id: None,
            is_for_sale: true,
            is_regional_pricing_enabled: false,
            store_page_enabled: true,
        }];
        snap.monetization.subscriptions = vec![rustudio_account::game_settings::ExperienceSubscription {
            id: "EXP-SUB-1".into(),
            name: "Creator Club".into(),
            description: "Monthly rewards".into(),
            period: "Month".into(),
            price_tier: "Tier1".into(),
            price_in_robux: None,
            display_price: "$4.99".into(),
            active: true,
            state: "Active".into(),
            icon_image_asset_id: None,
        }];
        snap.monetization.badges = vec![ExperienceBadge {
            id: 7001,
            name: "First Join".into(),
            description: "Welcome".into(),
            enabled: true,
            icon_image_id: 0,
        }];
        let base = CloudDraft::from_snapshot(&snap);
        ed.game_settings.loaded_universe = Some(99);
        ed.game_settings.page = SettingsPage::Monetization;
        ed.game_settings.snapshot = Some(snap);
        ed.game_settings.cloud_base = Some(base.clone());
        ed.game_settings.cloud_draft = Some(base);

        let frame = |ed: &mut Editor| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 2400.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ed.poll_game_settings(ui.ctx());
                let mut retry = false;
                let mut pub_save = false;
                let mut actions = MonetizationActions::default();
                ed.draw_monetization_page(ui, &mut retry, &mut pub_save, &mut actions);
            });
            output.textures_delta.clear();
            output.shapes
        };

        let shapes = frame(ed);
        for label in [
            "Game Passes",
            "VIP Pass",
            "Regional",
            "Developer Products",
            "500 Coins",
            "Experience Subscriptions",
            "Creator Club",
            "$4.99",
            "Badges",
            "First Join",
            "Manage Private Servers ↗",
        ] {
            assert!(
                shapes.iter().any(|s| {
                    matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == label)
                }),
                "Expected '{label}' on Monetization page"
            );
        }

        // Targeted worker updates replace only their own list.
        ed.game_settings
            .tx
            .send(WorkerMsg::GamePassSaved {
                universe_id: 99,
                result: Ok(vec![GamePass {
                    id: 5009,
                    name: "Super Pass".into(),
                    price_in_robux: Some(400),
                    is_for_sale: true,
                    ..Default::default()
                }]),
            })
            .unwrap();
        ed.game_settings
            .tx
            .send(WorkerMsg::BadgeSaved {
                universe_id: 99,
                result: Ok(vec![ExperienceBadge {
                    id: 7009,
                    name: "Winner".into(),
                    description: "Won a round".into(),
                    enabled: true,
                    icon_image_id: 0,
                }]),
            })
            .unwrap();
        frame(ed);

        let mon = &ed.game_settings.snapshot.as_ref().unwrap().monetization;
        assert_eq!(mon.game_passes.len(), 1);
        assert_eq!(mon.game_passes[0].name, "Super Pass");
        assert_eq!(mon.dev_products.len(), 1);
        assert_eq!(mon.dev_products[0].name, "500 Coins");
        assert_eq!(mon.subscriptions.len(), 1);
        assert_eq!(mon.badges.len(), 1);
        assert_eq!(mon.badges[0].name, "Winner");
    }
}
