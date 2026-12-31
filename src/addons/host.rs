//! Programmable Luau addon runtime host (Desktop & `wasm32`).
//!
//! Each enabled, permission-approved programmable addon runs inside its own
//! isolated `mlua::Lua` VM with `lua.sandbox(true)`, dangerous stdlib globals
//! stripped (`os`, `io`, `debug`, `loadfile`, `dofile`, `collectgarbage`),
//! memory caps, and per-callback execution time budgets enforced via
//! `lua.set_interrupt` using `rustudio_core::time::Instant`.
//!
//! Capabilities (`commands`, `ui`, `storage`, `notifications`) strictly gate
//! the `rustudio` global API. Runtime errors and timeouts are isolated per
//! addon so a buggy script never crashes RusTudio.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::rc::Rc;

use egui::{CornerRadius, Margin, RichText, Stroke};
use mlua::{
    Error as LuaError, Function, Lua, RegistryKey, Result as LuaResult, Table, UserDataMethods,
    Value, VmState,
};
use rustudio_addons::{AddonRuntimeFiles, AddonSource, Capability, LoadedAddon};
use rustudio_core::doc::Document;
use rustudio_core::time::{Duration, Instant};
use rustudio_engine::{theme, ti};

use super::AddonsSnapshot;
use super::doc_bridge::{DocCommand, DocMeta, DocNode, DocSnapshot, DocValue};
use super::permissions::{self, PendingPermissionPrompt, PermissionStatus};

/// Maximum wall-clock budget for initial chunk evaluation, `activate()`, and place rescans.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub const ACTIVATE_BUDGET: Duration = Duration::from_millis(300);
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub const ACTIVATE_BUDGET: Duration = Duration::from_millis(150);

/// Maximum wall-clock budget for per-frame `on_render`, command callbacks, and `deactivate()`.
///
/// Mobile targets use a wider budget to absorb slower ARM CPUs, app-resume surface rebuilds,
/// and low-memory trims without falsely tripping on normal addon UI frames.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub const CALLBACK_BUDGET: Duration = Duration::from_millis(120);
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub const CALLBACK_BUDGET: Duration = Duration::from_millis(48);
/// Consecutive callback timeouts before an addon is automatically paused.
const MAX_CONSECUTIVE_TIMEOUTS: u32 = 3;
/// Maximum serialized JSON size for per-addon KV storage (1 MiB).
pub const MAX_STORAGE_BYTES: usize = 1024 * 1024;
/// Maximum number of log lines kept in each addon's diagnostic ring buffer.
const MAX_ADDON_LOGS: usize = 200;
/// Maximum nested `ui:horizontal` / `ui:vertical` / `ui:collapsing` / `ui:scroll` depth.
const MAX_UI_NESTING: u32 = 16;
/// Toast notification display duration.
const TOAST_DURATION: Duration = Duration::from_secs(4);
/// Maximum concurrent toasts retained.
const MAX_TOASTS: usize = 5;
/// Per-addon Luau VM memory cap.
#[cfg(not(target_arch = "wasm32"))]
const MAX_ADDON_MEMORY_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
const MAX_ADDON_MEMORY_BYTES: usize = 24 * 1024 * 1024;
/// Minimum interval between automatic `explorer.on_badges` refreshes during streaming edits.
const BADGE_REFRESH_DEBOUNCE: Duration = Duration::from_millis(400);
/// Maximum concurrent in-flight `rustudio.http.request` calls per addon.
const MAX_CONCURRENT_HTTP: usize = 16;
/// Maximum HTTP response body size returned to an addon (8 MiB).
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
struct AddonHttpResponse {
    ok: bool,
    status: u16,
    body: Vec<u8>,
    headers: HashMap<String, String>,
    error: Option<String>,
}

/// Severity / visual style for `rustudio.notify(message, kind?)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    Info,
    Success,
    Warn,
    Error,
}

impl NotifyKind {
    fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("success" | "ok") => NotifyKind::Success,
            Some("warn" | "warning") => NotifyKind::Warn,
            Some("error" | "err") => NotifyKind::Error,
            _ => NotifyKind::Info,
        }
    }
}

/// Non-blocking toast notification emitted by an addon with `notifications` capability.
#[derive(Clone, Debug)]
pub struct AddonToast {
    pub addon_id: String,
    pub addon_name: String,
    pub message: String,
    pub kind: NotifyKind,
    pub created_at: Instant,
}

/// One diagnostic log line recorded via `rustudio.log` / `rustudio.warn` / `print`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonLogEntry {
    pub is_warn: bool,
    pub message: String,
}

/// Metadata for a command registered by a programmable addon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredCommand {
    /// Globally unique command ID (`"{addon_id}:{local_id}"`).
    pub full_id: String,
    pub local_id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub title: String,
    pub category: String,
    pub shortcut: String,
    pub description: String,
}

/// Metadata for a dockable panel registered by a programmable addon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredPanel {
    /// Globally unique panel ID (`"{addon_id}:{local_id}"`).
    pub full_id: String,
    pub local_id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub title: String,
    pub default_open: bool,
    pub dock: String,
}

/// Current lifecycle status of a programmable addon inside [`AddonHost`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddonRuntimeStatus {
    Inactive,
    Running,
    AwaitingPermissions(BTreeSet<Capability>),
    PermissionDenied,
    Error(String),
}

/// Side-effect requested by rendering an addon panel placeholder or error banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelUiAction {
    None,
    OpenManageAddons,
    ReloadAddon,
}

// ------------------------------------------------------------------ Phase 2B: Script Editor Extension Types

/// Cursor shape requested by a script editor addon (e.g., Vim Normal vs Insert mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EditorCursorStyle {
    #[default]
    Line,
    Block,
    Underline,
}

impl EditorCursorStyle {
    fn configured(key: &str) -> Self {
        match rustudio_core::rustudio_settings::performance_value(key) {
            "block" => Self::Block,
            "underline" => Self::Underline,
            _ => Self::Line,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "line" | "bar" | "beam" => Some(Self::Line),
            "block" => Some(Self::Block),
            "underline" | "under" => Some(Self::Underline),
            _ => None,
        }
    }
}

/// Compact mode/status pill displayed in the script editor footer bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorStatusBadge {
    pub text: String,
    pub color: Option<egui::Color32>,
}

/// One byte-range text replacement returned by `rustudio.editor.on_key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptTextEdit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Key or text event dispatched to `rustudio.editor.on_key` handlers.
#[derive(Clone, Debug, Default)]
pub struct ScriptKeyEvent<'a> {
    pub script_id: &'a str,
    pub is_text: bool,
    pub key: &'a str,
    pub text: &'a str,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub command: bool,
    pub source: &'a str,
    pub cursor_byte: usize,
    pub anchor_byte: usize,
    pub line: usize,
    pub col: usize,
    pub read_clipboard: Option<fn(bool) -> Option<String>>,
}

/// Outcome returned by dispatching a key/text event to script editor addons.
#[derive(Clone, Debug, Default)]
pub struct ScriptKeyOutcome {
    pub consumed: bool,
    pub edits: Vec<ScriptTextEdit>,
    /// Optional new `(primary_byte, secondary_byte)` cursor/selection.
    pub cursor: Option<(usize, usize)>,
    pub scroll_to_cursor: bool,
    pub open_find: bool,
    pub(crate) open_vim_command: bool,
    pub copy_text: Option<String>,
    /// Negative steps undo, positive steps redo in this script only.
    pub history: i32,
}

/// Diagnostic contributed by `rustudio.editor.on_change`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonScriptDiag {
    pub is_error: bool,
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub message: String,
}

/// Line-level gutter/inline decoration contributed by `rustudio.editor.on_change`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonLineDecoration {
    pub line: usize,
    pub text: Option<String>,
    pub color: Option<egui::Color32>,
    pub gutter_color: Option<egui::Color32>,
    pub tooltip: Option<String>,
}

/// Completion item contributed by `rustudio.editor.on_complete`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonCompletionItem {
    pub label: String,
    pub insert_text: String,
    pub detail: String,
    pub kind: String,
    pub sort_boost: i32,
}

/// Hover card info contributed by `rustudio.editor.on_hover`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonHoverInfo {
    pub title: String,
    pub detail: Option<String>,
}

// ------------------------------------------------------------------ Phase 2C: Explorer, Properties & Doc Types

/// Compact right-aligned badge pill rendered on an Explorer row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerBadge {
    pub text: String,
    pub color: Option<egui::Color32>,
    pub tooltip: Option<String>,
}

/// Metadata for an Explorer context-menu item registered by an addon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerContextAction {
    pub full_id: String,
    pub local_id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub title: String,
    pub class_filters: Vec<String>,
    pub min_selection: usize,
    pub max_selection: Option<usize>,
}

/// Metadata for a custom collapsible Properties inspector section registered by an addon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertiesSection {
    pub full_id: String,
    pub local_id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub title: String,
    pub class_filters: Vec<String>,
    pub default_open: bool,
}

/// Metadata for a ribbon toolbar icon button registered by an addon (`rustudio.ui.register_toolbar_button` / `rustudio.ribbon.register_button`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredToolbarButton {
    pub full_id: String,
    pub local_id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub label: String,
    pub icon: String,
    /// Lowercase ribbon tab names (`"home"`, `"model"`, `"avatar"`, `"ui"`, `"script"`, `"plugins"`, or `"all"`).
    pub tabs: Vec<String>,
    pub tooltip: String,
    pub color: Option<egui::Color32>,
    pub active: bool,
    pub enabled: bool,
    /// Optional bound addon panel (`"<addon_id>:<local_panel_id>"`) for auto-toggle & active state.
    pub panel_full_id: Option<String>,
}

fn class_matches_filters(class: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters
        .iter()
        .any(|f| class == f || rustudio_core::doc::is_a(class, f))
}

fn parse_hex_color32(raw: &str) -> Option<egui::Color32> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    match s.len() {
        6 => {
            let r = u8::from_str_radix(&s[0..2], 16).ok()?;
            let g = u8::from_str_radix(&s[2..4], 16).ok()?;
            let b = u8::from_str_radix(&s[4..6], 16).ok()?;
            Some(egui::Color32::from_rgb(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&s[0..2], 16).ok()?;
            let g = u8::from_str_radix(&s[2..4], 16).ok()?;
            let b = u8::from_str_radix(&s[4..6], 16).ok()?;
            let a = u8::from_str_radix(&s[6..8], 16).ok()?;
            Some(egui::Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ Per-VM execution budget

#[derive(Debug)]
struct CallBudget {
    active: bool,
    start: Instant,
    limit: Duration,
    ticks: u32,
    timed_out: bool,
}

impl Default for CallBudget {
    fn default() -> Self {
        Self {
            active: false,
            start: Instant::now(),
            limit: CALLBACK_BUDGET,
            ticks: 0,
            timed_out: false,
        }
    }
}

struct BudgetGuard<'a> {
    lua: &'a Lua,
}

impl<'a> BudgetGuard<'a> {
    fn enter(lua: &'a Lua, limit: Duration) -> Self {
        if let Some(cell) = lua.app_data_ref::<RefCell<CallBudget>>() {
            let mut b = cell.borrow_mut();
            b.active = true;
            b.start = Instant::now();
            b.limit = limit;
            b.ticks = 0;
            b.timed_out = false;
        }
        Self { lua }
    }

    fn timed_out(&self) -> bool {
        self.lua
            .app_data_ref::<RefCell<CallBudget>>()
            .is_some_and(|c| c.borrow().timed_out)
    }
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        if let Some(cell) = self.lua.app_data_ref::<RefCell<CallBudget>>() {
            cell.borrow_mut().active = false;
        }
    }
}

// ------------------------------------------------------------------ Per-addon persistent KV store

/// Size-capped JSON key-value store backing `rustudio.storage.*`.
pub struct AddonKvStore {
    addon_id: String,
    data: BTreeMap<String, serde_json::Value>,
    max_bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    storage_dir: Option<PathBuf>,
    persist: bool,
}

impl AddonKvStore {
    /// Opens (or creates in memory) the KV store for `addon_id`.
    pub fn open(
        addon_id: &str,
        #[cfg(not(target_arch = "wasm32"))] storage_dir_override: Option<&Path>,
        persist: bool,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let storage_dir = if persist {
            Some(
                storage_dir_override
                    .map(Path::to_path_buf)
                    .unwrap_or_else(default_storage_dir),
            )
        } else {
            None
        };

        let mut store = Self {
            addon_id: addon_id.to_string(),
            data: BTreeMap::new(),
            max_bytes: MAX_STORAGE_BYTES,
            #[cfg(not(target_arch = "wasm32"))]
            storage_dir,
            persist,
        };
        if persist {
            store.load();
        }
        store
    }

    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.data.get(key)
    }

    pub fn set(&mut self, key: String, value: serde_json::Value) -> Result<(), String> {
        if value.is_null() {
            if self.data.remove(&key).is_some() {
                self.save()?;
            }
            return Ok(());
        }
        let prev = self.data.insert(key.clone(), value);
        let serialized = serde_json::to_string(&self.data).map_err(|e| e.to_string())?;
        if serialized.len() > self.max_bytes {
            // Roll back on quota violation.
            match prev {
                Some(old) => {
                    self.data.insert(key, old);
                }
                None => {
                    self.data.remove(&key);
                }
            }
            return Err(format!(
                "addon storage quota exceeded (max {} bytes)",
                self.max_bytes
            ));
        }
        self.write_serialized(&serialized)
    }

    pub fn delete(&mut self, key: &str) -> Result<bool, String> {
        let removed = self.data.remove(key).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn keys(&self) -> Vec<String> {
        self.data.keys().cloned().collect()
    }

    fn save(&self) -> Result<(), String> {
        if !self.persist {
            return Ok(());
        }
        let serialized = serde_json::to_string(&self.data).map_err(|e| e.to_string())?;
        self.write_serialized(&serialized)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn file_path(&self) -> Option<PathBuf> {
        self.storage_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.json", self.addon_id)))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn load(&mut self) {
        let Some(path) = self.file_path() else {
            return;
        };
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&text) {
                self.data = map;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn write_serialized(&self, serialized: &str) -> Result<(), String> {
        if !self.persist {
            return Ok(());
        }
        let Some(path) = self.file_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create storage dir: {e}"))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serialized).map_err(|e| format!("storage write failed: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("storage rename failed: {e}"))?;
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    fn web_key(&self) -> String {
        format!("rustudio.addon.kv.{}", self.addon_id)
    }

    #[cfg(target_arch = "wasm32")]
    fn load(&mut self) {
        let key = self.web_key();
        if let Some(text) = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|st| st.get_item(&key).ok().flatten())
        {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&text) {
                self.data = map;
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn write_serialized(&self, serialized: &str) -> Result<(), String> {
        if !self.persist {
            return Ok(());
        }
        let Some(st) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
            return Ok(());
        };
        let key = self.web_key();
        if self.data.is_empty() {
            let _ = st.remove_item(&key);
            return Ok(());
        }
        st.set_item(&key, serialized)
            .map_err(|_| "browser localStorage quota exceeded".to_string())
    }
}

fn load_persisted_opened_panels(
    #[cfg(not(target_arch = "wasm32"))] storage_dir_override: Option<&Path>,
) -> HashSet<String> {
    let store = AddonKvStore::open(
        "_rustudio_host",
        #[cfg(not(target_arch = "wasm32"))]
        storage_dir_override,
        true,
    );
    let mut out = HashSet::new();
    if let Some(serde_json::Value::Array(arr)) = store.get("opened_default_panels") {
        for item in arr {
            if let Some(s) = item.as_str() {
                out.insert(s.to_string());
            }
        }
    }
    out
}

fn save_persisted_opened_panels(
    opened: &HashSet<String>,
    #[cfg(not(target_arch = "wasm32"))] storage_dir_override: Option<&Path>,
) {
    let mut store = AddonKvStore::open(
        "_rustudio_host",
        #[cfg(not(target_arch = "wasm32"))]
        storage_dir_override,
        true,
    );
    let mut list: Vec<String> = opened.iter().cloned().collect();
    list.sort();
    let arr = serde_json::Value::Array(list.into_iter().map(serde_json::Value::String).collect());
    let _ = store.set("opened_default_panels".to_string(), arr);
}

#[cfg(not(target_arch = "wasm32"))]
fn default_storage_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTUDIO_ADDON_STORAGE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    rustudio_core::paths::state()
        .join("rustudio")
        .join("addon-storage")
}

// ------------------------------------------------------------------ Shared per-addon bridge

struct CommandSlot {
    meta: RegisteredCommand,
    callback: RegistryKey,
}

struct PanelSlot {
    meta: RegisteredPanel,
    render_fn: RegistryKey,
    last_error: Option<String>,
}

struct ExplorerActionSlot {
    meta: ExplorerContextAction,
    callback: RegistryKey,
}

struct PropertiesSectionSlot {
    meta: PropertiesSection,
    render_fn: RegistryKey,
}

struct ToolbarButtonSlot {
    meta: RegisteredToolbarButton,
    callback: Option<RegistryKey>,
}

struct ModalSlot {
    full_id: String,
    title: String,
    width: f32,
    height: f32,
    open: bool,
    render_fn: RegistryKey,
}

struct ScriptProviderSlot {
    full_id: String,
    title: String,
    active: bool,
    render_fn: RegistryKey,
}

#[derive(Default)]
struct AddonTextureCache {
    entries: HashMap<String, (usize, usize, bool, egui::TextureHandle)>,
}

/// Shared lazy document snapshot cell owned by [`AddonHost`] and borrowed by every [`AddonBridge`].
///
/// Tracks O(1) [`DocMeta`] on every Edit-mode tick and defers building the expensive full
/// [`DocSnapshot`] tree until a Luau addon actually calls a tree-reading `rustudio.doc.*` API
/// or queues document commands.
struct DocSnapshotCell {
    meta: DocMeta,
    snapshot: Rc<DocSnapshot>,
    snapshot_dirty: bool,
    /// Non-null ONLY during synchronous [`AddonHost::with_doc`] scopes on this thread.
    live_doc: Option<*const Document>,
    /// Monotonic count of full `DocSnapshot::from_document` builds (for diagnostics & tests).
    full_build_count: u64,
}

impl Default for DocSnapshotCell {
    fn default() -> Self {
        Self {
            meta: DocMeta::default(),
            snapshot: Rc::new(DocSnapshot::default()),
            snapshot_dirty: false,
            live_doc: None,
            full_build_count: 0,
        }
    }
}

impl DocSnapshotCell {
    fn ensure_snapshot(&mut self) -> (Rc<DocSnapshot>, Option<Duration>) {
        let mut build_elapsed = None;
        if self.snapshot_dirty {
            if let Some(ptr) = self.live_doc {
                // SAFETY: `live_doc` is only populated inside `AddonHost::with_doc(doc, ...)`
                // while `doc: &Document` is immutably borrowed on this thread, and restored
                // unconditionally by `LiveDocGuard::drop`.
                let doc = unsafe { &*ptr };
                let t0 = Instant::now();
                let snap = if !self.snapshot.nodes.is_empty()
                    && self.snapshot.root_ref == Some(doc.dom.root_ref())
                    && self.snapshot.journal_end == doc.journal_end()
                {
                    let mut next = self.snapshot.with_updated_selection(doc);
                    next.title = doc.title.clone();
                    next.cloud = super::doc_bridge::snapshot_cloud_info(doc);
                    Rc::new(next)
                } else {
                    self.full_build_count = self.full_build_count.saturating_add(1);
                    Rc::new(DocSnapshot::from_document(doc))
                };
                build_elapsed = Some(t0.elapsed());
                self.snapshot = snap;
                self.snapshot_dirty = false;
            }
        }
        (Rc::clone(&self.snapshot), build_elapsed)
    }

    fn ensure_snapshot_for_lua(&mut self, lua: &Lua) -> Rc<DocSnapshot> {
        let (snap, elapsed) = self.ensure_snapshot();
        if let Some(dt) = elapsed {
            // Host-side DOM snapshot materialization should not eat into the addon's
            // Lua instruction callback budget on large places.
            if let Some(cell) = lua.app_data_ref::<RefCell<CallBudget>>() {
                let mut b = cell.borrow_mut();
                if b.active {
                    b.start += dt;
                }
            }
        }
        snap
    }
}

struct LiveDocGuard {
    cell: Rc<RefCell<DocSnapshotCell>>,
    prev: Option<*const Document>,
}

impl LiveDocGuard {
    fn enter(cell: &Rc<RefCell<DocSnapshotCell>>, doc: &Document) -> Self {
        let prev = cell.borrow_mut().live_doc.replace(doc as *const Document);
        Self {
            cell: Rc::clone(cell),
            prev,
        }
    }
}

impl Drop for LiveDocGuard {
    fn drop(&mut self) {
        self.cell.borrow_mut().live_doc = self.prev;
    }
}

/// Host-side snapshot of RusTudio's currently signed-in Roblox account.
///
/// Shared between [`AddonHost`] and active [`AddonBridge`] instances so addons
/// granted `Capability::RobloxAuth` can query sign-in metadata and ask
/// `rustudio.http.request({ ..., auth = "roblox" })` to attach RusTudio's
/// session cookie on the Rust side without exposing the raw `.ROBLOSECURITY`
/// cookie value to Luau.
#[derive(Clone, Default)]
pub struct AddonRobloxAuth {
    pub signed_in: bool,
    pub user_id: Option<u64>,
    pub username: String,
    pub display_name: String,
    #[cfg(not(target_arch = "wasm32"))]
    pub client: Option<rustudio_core::assets::SharedClient>,
}

struct AddonBridge {
    addon_id: String,
    addon_name: String,
    granted: BTreeSet<Capability>,
    http_domains: Vec<String>,
    next_http_id: u64,
    pending_http: HashMap<u64, std::sync::mpsc::Receiver<AddonHttpResponse>>,
    roblox_auth: Rc<RefCell<AddonRobloxAuth>>,
    storage: AddonKvStore,
    doc_cell: Rc<RefCell<DocSnapshotCell>>,
    pending_doc_commands: Vec<DocCommand>,
    commands: BTreeMap<String, CommandSlot>,
    panels: BTreeMap<String, PanelSlot>,
    toolbar_buttons: BTreeMap<String, ToolbarButtonSlot>,
    modals: BTreeMap<String, ModalSlot>,
    script_providers: BTreeMap<String, ScriptProviderSlot>,
    on_viewport_overlay: Option<RegistryKey>,
    on_script_key: Option<RegistryKey>,
    on_script_change: Option<RegistryKey>,
    on_script_complete: Option<RegistryKey>,
    on_script_hover: Option<RegistryKey>,
    on_script_format: Option<RegistryKey>,
    editor_cursor_style: Option<EditorCursorStyle>,
    editor_status: Option<EditorStatusBadge>,
    editor_selecting: bool,
    on_selection_changed: Option<RegistryKey>,
    on_place_opened: Option<RegistryKey>,
    on_explorer_badges: Option<RegistryKey>,
    explorer_badges: HashMap<String, Vec<ExplorerBadge>>,
    explorer_actions: BTreeMap<String, ExplorerActionSlot>,
    properties_sections: BTreeMap<String, PropertiesSectionSlot>,
    logs: VecDeque<AddonLogEntry>,
    pending_output: Vec<(bool, String)>,
    pending_toasts: Vec<AddonToast>,
    pending_default_open: Vec<String>,
}

impl AddonBridge {
    fn push_log(&mut self, is_warn: bool, msg: String) {
        if self.logs.len() >= MAX_ADDON_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(AddonLogEntry {
            is_warn,
            message: msg.clone(),
        });
        self.pending_output
            .push((is_warn, format!("[addon:{}] {msg}", self.addon_id)));
    }
}

/// One live sandboxed Luau addon VM.
struct AddonInstance {
    lua: Lua,
    builtin_vim: bool,
    bridge: Rc<RefCell<AddonBridge>>,
    deactivate_fn: Option<RegistryKey>,
    source_fingerprint: u64,
    granted: BTreeSet<Capability>,
    consecutive_timeouts: u32,
}

impl AddonInstance {
    fn deactivate(&mut self) {
        if let Some(key) = self.deactivate_fn.take() {
            if let Ok(func) = self.lua.registry_value::<Function>(&key) {
                let _guard = BudgetGuard::enter(&self.lua, CALLBACK_BUDGET);
                if let Err(e) = func.call::<()>(()) {
                    self.bridge
                        .borrow_mut()
                        .push_log(true, format!("deactivate() error: {e}"));
                }
            }
            let _ = self.lua.remove_registry_value(key);
        }
        // Release registry keys cleanly before dropping the VM.
        let mut br = self.bridge.borrow_mut();
        for (_, slot) in std::mem::take(&mut br.commands) {
            let _ = self.lua.remove_registry_value(slot.callback);
        }
        for (_, slot) in std::mem::take(&mut br.panels) {
            let _ = self.lua.remove_registry_value(slot.render_fn);
        }
        for (_, slot) in std::mem::take(&mut br.toolbar_buttons) {
            if let Some(cb) = slot.callback {
                let _ = self.lua.remove_registry_value(cb);
            }
        }
        for (_, slot) in std::mem::take(&mut br.modals) {
            let _ = self.lua.remove_registry_value(slot.render_fn);
        }
        for (_, slot) in std::mem::take(&mut br.script_providers) {
            let _ = self.lua.remove_registry_value(slot.render_fn);
        }
        for key_opt in [
            br.on_script_key.take(),
            br.on_script_change.take(),
            br.on_script_complete.take(),
            br.on_script_hover.take(),
            br.on_script_format.take(),
            br.on_selection_changed.take(),
            br.on_place_opened.take(),
            br.on_explorer_badges.take(),
            br.on_viewport_overlay.take(),
        ] {
            if let Some(k) = key_opt {
                let _ = self.lua.remove_registry_value(k);
            }
        }
        for (_, slot) in std::mem::take(&mut br.explorer_actions) {
            let _ = self.lua.remove_registry_value(slot.callback);
        }
        for (_, slot) in std::mem::take(&mut br.properties_sections) {
            let _ = self.lua.remove_registry_value(slot.render_fn);
        }
        if !br.explorer_badges.is_empty() {
            br.explorer_badges.clear();
            super::bump_explorer_decor_rev();
        }
        br.editor_cursor_style = None;
        br.editor_status = None;
        br.pending_http.clear();
    }
}

/// Host managing all active programmable Luau addons, their commands, panels,
/// logs, toasts, and pending permission prompts.
pub struct AddonHost {
    synced_rev: u64,
    /// Enabled addon load order (top = highest precedence) for deterministic hook dispatch.
    load_order: Vec<String>,
    doc_cell: Rc<RefCell<DocSnapshotCell>>,
    roblox_auth: Rc<RefCell<AddonRobloxAuth>>,
    pending_doc_commands: Vec<DocCommand>,
    last_badge_refresh: Option<Instant>,
    badges_dirty: bool,
    instances: BTreeMap<String, AddonInstance>,
    statuses: BTreeMap<String, AddonRuntimeStatus>,
    /// Retained logs even after an addon errors or deactivates so users can inspect failures.
    retained_logs: BTreeMap<String, VecDeque<AddonLogEntry>>,
    /// Queue of user addons awaiting capability review.
    pending_prompts: VecDeque<PendingPermissionPrompt>,
    /// Addon IDs whose modal prompt was dismissed with "Decide Later" this session.
    dismissed_prompts: HashSet<String>,
    /// Panel IDs for which `default_open` was already honored this session.
    opened_default_panels: HashSet<String>,
    pending_output: Vec<(bool, String)>,
    pending_default_open: Vec<String>,
    toasts: Vec<AddonToast>,
    #[cfg(not(target_arch = "wasm32"))]
    storage_dir_override: Option<PathBuf>,
    persist_storage: bool,
}

impl Default for AddonHost {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let persist_storage = !rustudio_core::deterministic()
            || std::env::var_os("RUSTUDIO_ADDON_STORAGE_DIR").is_some();
        #[cfg(target_arch = "wasm32")]
        let persist_storage = true;

        let opened_default_panels = if persist_storage {
            load_persisted_opened_panels(
                #[cfg(not(target_arch = "wasm32"))]
                None,
            )
        } else {
            HashSet::new()
        };

        Self {
            synced_rev: u64::MAX,
            load_order: Vec::new(),
            doc_cell: Rc::new(RefCell::new(DocSnapshotCell::default())),
            roblox_auth: Rc::new(RefCell::new(AddonRobloxAuth::default())),
            pending_doc_commands: Vec::new(),
            last_badge_refresh: None,
            badges_dirty: false,
            instances: BTreeMap::new(),
            statuses: BTreeMap::new(),
            retained_logs: BTreeMap::new(),
            pending_prompts: VecDeque::new(),
            dismissed_prompts: HashSet::new(),
            opened_default_panels,
            pending_output: Vec::new(),
            pending_default_open: Vec::new(),
            toasts: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            storage_dir_override: None,
            persist_storage,
        }
    }
}

impl AddonHost {
    /// Creates a host backed by a custom storage directory (used in unit tests).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_storage_dir(dir: PathBuf) -> Self {
        Self {
            storage_dir_override: Some(dir),
            persist_storage: true,
            ..Default::default()
        }
    }

    /// Creates a host with non-persisted in-memory KV storage (used in unit tests).
    pub fn in_memory() -> Self {
        Self {
            persist_storage: false,
            ..Default::default()
        }
    }

    /// Reconciles live VMs whenever the addon registry, enabled toggles, or
    /// permission grants have changed.
    pub fn sync_if_needed(&mut self) {
        let rev = super::host_sync_rev();
        if rev == self.synced_rev {
            return;
        }
        let snap = super::snapshot();
        self.sync_with_snapshot(&snap);
        self.synced_rev = rev;
    }

    /// Reconciles live VMs against `snap` and the permission store.
    pub fn sync_with_snapshot(&mut self, snap: &AddonsSnapshot) {
        let mut active_programmable_ids: HashSet<String> = HashSet::new();
        self.pending_prompts.clear();
        self.load_order = snap
            .addons
            .iter()
            .filter(|a| {
                snap.enabled
                    .get(&a.manifest.id)
                    .copied()
                    .unwrap_or(a.default_enabled)
            })
            .map(|a| a.manifest.id.clone())
            .collect();

        for addon in &snap.addons {
            let id = &addon.manifest.id;
            if !addon.manifest.is_luau_runtime() {
                continue;
            }
            let enabled = snap
                .enabled
                .get(id)
                .copied()
                .unwrap_or(addon.default_enabled);
            if !enabled {
                self.deactivate_addon(id);
                self.statuses
                    .insert(id.clone(), AddonRuntimeStatus::Inactive);
                continue;
            }

            let Some(rt_files) = &addon.runtime_files else {
                self.deactivate_addon(id);
                self.statuses.insert(
                    id.clone(),
                    AddonRuntimeStatus::Error(
                        "missing or unreadable runtime entrypoint (see Load Diagnostics)".into(),
                    ),
                );
                continue;
            };

            let (requested_caps, _) = addon.manifest.permissions.parse_capabilities();
            let is_builtin = matches!(addon.source, AddonSource::BuiltIn);
            match permissions::check_addon(id, is_builtin, &requested_caps) {
                PermissionStatus::Granted(granted) => {
                    active_programmable_ids.insert(id.clone());
                    self.dismissed_prompts.remove(id);
                    let fp = fingerprint_runtime(rt_files);
                    let already_ok = self.instances.get(id).is_some_and(|inst| {
                        inst.source_fingerprint == fp && inst.granted == granted
                    });
                    if !already_ok {
                        self.deactivate_addon(id);
                        match self.spawn_instance(addon, rt_files, granted) {
                            Ok(inst) => {
                                let br = Rc::clone(&inst.bridge);
                                self.drain_bridge_events(&br);
                                self.instances.insert(id.clone(), inst);
                                self.statuses
                                    .insert(id.clone(), AddonRuntimeStatus::Running);
                            }
                            Err(err) => {
                                self.record_error(id, err);
                            }
                        }
                    }
                }
                PermissionStatus::NeedsReview {
                    requested,
                    newly_added,
                } => {
                    self.deactivate_addon(id);
                    self.statuses.insert(
                        id.clone(),
                        AddonRuntimeStatus::AwaitingPermissions(requested.clone()),
                    );
                    if !self.dismissed_prompts.contains(id) {
                        self.pending_prompts.push_back(PendingPermissionPrompt {
                            addon_id: id.clone(),
                            addon_name: addon.manifest.name.clone(),
                            version: addon.manifest.version.clone(),
                            author: addon.manifest.author.clone(),
                            source_label: addon.source.label().to_string(),
                            requested,
                            newly_added,
                        });
                    }
                }
                PermissionStatus::Denied { .. } => {
                    self.deactivate_addon(id);
                    self.dismissed_prompts.remove(id);
                    self.statuses
                        .insert(id.clone(), AddonRuntimeStatus::PermissionDenied);
                }
            }
        }

        // Deactivate any previously running addon that was uninstalled or disabled.
        let stale: Vec<String> = self
            .instances
            .keys()
            .filter(|id| !active_programmable_ids.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            self.deactivate_addon(&id);
            if !snap.addons.iter().any(|a| a.manifest.id == id) {
                self.statuses.remove(&id);
            }
        }

        self.sync_shared_panel_titles();
        if self.doc_cell.borrow().meta.root_ref.is_some() && self.has_explorer_badge_hooks() {
            self.refresh_explorer_badges();
        }
    }

    /// Directly loads & activates a programmable addon with an explicit capability set
    /// (bypassing global registry & permission store — ideal for deterministic unit tests).
    pub fn activate_addon_direct(
        &mut self,
        addon: &LoadedAddon,
        granted: BTreeSet<Capability>,
    ) -> Result<(), String> {
        let id = addon.manifest.id.clone();
        self.deactivate_addon(&id);
        let rt_files = addon
            .runtime_files
            .as_ref()
            .ok_or_else(|| format!("addon {id:?} has no loaded runtime_files"))?;
        match self.spawn_instance(addon, rt_files, granted) {
            Ok(inst) => {
                let br = Rc::clone(&inst.bridge);
                self.drain_bridge_events(&br);
                self.instances.insert(id.clone(), inst);
                if !self.load_order.iter().any(|existing| existing == &id) {
                    self.load_order.push(id.clone());
                }
                self.statuses.insert(id, AddonRuntimeStatus::Running);
                self.sync_shared_panel_titles();
                if self.doc_cell.borrow().meta.root_ref.is_some() && self.has_explorer_badge_hooks() {
                    self.refresh_explorer_badges();
                }
                Ok(())
            }
            Err(err) => {
                self.record_error(&id, err.clone());
                Err(err)
            }
        }
    }

    /// Deactivates a running addon, running its optional `deactivate()` hook and
    /// releasing its VM, commands, and panels.
    pub fn deactivate_addon(&mut self, addon_id: &str) {
        if let Some(mut inst) = self.instances.remove(addon_id) {
            inst.deactivate();
            let br = Rc::clone(&inst.bridge);
            self.drain_bridge_events(&br);
            let logs = inst.bridge.borrow().logs.clone();
            if !logs.is_empty() {
                self.retained_logs.insert(addon_id.to_string(), logs);
            }
        }
        self.sync_shared_panel_titles();
        if self.doc_cell.borrow().meta.root_ref.is_some() && self.has_explorer_badge_hooks() {
            self.refresh_explorer_badges();
        }
    }

    /// Forces a clean reload of one addon on the next sync.
    pub fn reload_addon(&mut self, addon_id: &str) {
        self.deactivate_addon(addon_id);
        self.statuses.remove(addon_id);
        self.synced_rev = u64::MAX;
        super::bump_host_sync_rev();
    }

    /// Invokes a registered addon command (`"{addon_id}:{local_id}"`) under the
    /// callback time budget.
    pub fn invoke_command(&mut self, full_command_id: &str) -> Result<(), String> {
        let owner_id = self
            .instances
            .iter()
            .find_map(|(aid, inst)| {
                inst.bridge
                    .borrow()
                    .commands
                    .contains_key(full_command_id)
                    .then(|| aid.clone())
            })
            .ok_or_else(|| format!("addon command {full_command_id:?} is not registered"))?;

        let (result, timed_out) = {
            let inst = self.instances.get(&owner_id).unwrap();
            let func = {
                let br = inst.bridge.borrow();
                let slot = br
                    .commands
                    .get(full_command_id)
                    .ok_or_else(|| format!("command {full_command_id:?} missing"))?;
                inst.lua
                    .registry_value::<Function>(&slot.callback)
                    .map_err(|e| e.to_string())?
            };
            let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
            let res = func.call::<()>(());
            (res, guard.timed_out())
        };

        if let Some(inst) = self.instances.get_mut(&owner_id) {
            if timed_out {
                inst.consecutive_timeouts += 1;
            } else {
                inst.consecutive_timeouts = 0;
            }
        }

        if let Some(br) = self.instances.get(&owner_id).map(|i| Rc::clone(&i.bridge)) {
            self.drain_bridge_events(&br);
        }
        self.sync_shared_panel_titles();

        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                let msg = format!("command {full_command_id:?} failed: {e}");
                self.push_addon_log(&owner_id, true, msg.clone());
                if self
                    .instances
                    .get(&owner_id)
                    .is_some_and(|i| i.consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS)
                {
                    let auto_msg = format!(
                        "addon paused after {MAX_CONSECUTIVE_TIMEOUTS} consecutive timeouts: {e}"
                    );
                    self.deactivate_addon(&owner_id);
                    self.record_error(&owner_id, auto_msg);
                }
                Err(msg)
            }
        }
    }

    /// Renders a dockable addon panel (`Tab::Addon(full_panel_id)`).
    ///
    /// If the owning addon is disabled, awaiting permissions, errored, or
    /// uninstalled, draws a clean placeholder instead of panicking.
    pub fn render_panel(&mut self, ui: &mut egui::Ui, full_panel_id: &str) -> PanelUiAction {
        // Locate owning running instance.
        let owner = self.instances.iter().find_map(|(aid, inst)| {
            inst.bridge
                .borrow()
                .panels
                .contains_key(full_panel_id)
                .then(|| aid.clone())
        });

        let Some(owner_id) = owner else {
            return self.draw_unavailable_panel_placeholder(ui, full_panel_id);
        };

        // Check if this panel previously errored.
        let prior_error = self
            .instances
            .get(&owner_id)
            .and_then(|inst| {
                inst.bridge
                    .borrow()
                    .panels
                    .get(full_panel_id)
                    .and_then(|s| s.last_error.clone())
            });
        if let Some(err) = prior_error {
            return draw_panel_error_banner(ui, &owner_id, &err);
        }

        let (call_res, timed_out) = {
            let inst = self.instances.get(&owner_id).unwrap();
            let func_res = {
                let br = inst.bridge.borrow();
                br.panels
                    .get(full_panel_id)
                    .ok_or_else(|| LuaError::RuntimeError("panel unregistered".into()))
                    .and_then(|slot| inst.lua.registry_value::<Function>(&slot.render_fn))
            };
            match func_res {
                Ok(func) => {
                    let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                    let res = egui::Frame::new()
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| invoke_ui_callback(&inst.lua, ui, &func))
                        .inner;
                    (res, guard.timed_out())
                }
                Err(e) => (Err(e), false),
            }
        };

        let mut transient_timeout = false;
        if let Some(inst) = self.instances.get_mut(&owner_id) {
            if timed_out {
                inst.consecutive_timeouts += 1;
            } else {
                inst.consecutive_timeouts = 0;
            }
            if let Err(ref e) = call_res {
                let err_str = e.to_string();
                let mut br = inst.bridge.borrow_mut();
                if timed_out && inst.consecutive_timeouts < MAX_CONSECUTIVE_TIMEOUTS {
                    transient_timeout = true;
                    br.push_log(
                        true,
                        format!(
                            "panel {full_panel_id:?} transient timeout ({}/{MAX_CONSECUTIVE_TIMEOUTS}): {err_str}",
                            inst.consecutive_timeouts
                        ),
                    );
                } else {
                    br.push_log(true, format!("panel {full_panel_id:?} error: {err_str}"));
                    if let Some(slot) = br.panels.get_mut(full_panel_id) {
                        slot.last_error = Some(err_str);
                    }
                }
            }
        }

        if let Some(br) = self.instances.get(&owner_id).map(|i| Rc::clone(&i.bridge)) {
            if !br.borrow().pending_http.is_empty() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(80));
            }
            self.drain_bridge_events(&br);
        }

        if transient_timeout {
            // Transient single-frame hiccup (e.g. mobile app resume / memory trim):
            // retry cleanly on the next frame rather than permanently latching an error banner.
            ui.ctx().request_repaint();
            return PanelUiAction::None;
        }

        if let Err(e) = call_res {
            let err_str = e.to_string();
            if self
                .instances
                .get(&owner_id)
                .is_some_and(|i| i.consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS)
            {
                let auto_msg = format!(
                    "addon paused after {MAX_CONSECUTIVE_TIMEOUTS} consecutive timeouts: {err_str}"
                );
                self.deactivate_addon(&owner_id);
                self.record_error(&owner_id, auto_msg);
            }
            return draw_panel_error_banner(ui, &owner_id, &err_str);
        }

        PanelUiAction::None
    }

    // ------------------------------------------------------------------ Phase 2B: Script Editor Hooks

    /// Active running addon IDs ordered strictly by load order (highest precedence first).
    fn ordered_instance_ids(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.instances.len());
        let mut seen = HashSet::new();
        for id in &self.load_order {
            if self.instances.contains_key(id) && seen.insert(id.as_str()) {
                out.push(id.clone());
            }
        }
        for id in self.instances.keys() {
            if seen.insert(id.as_str()) {
                out.push(id.clone());
            }
        }
        out
    }

    /// Returns `true` if any active addon has registered an `on_key` script editor handler.
    pub fn has_script_key_handlers(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_script_key.is_some())
    }

    /// The browser textarea can't consume modal keys before insertion or draw custom cursors.
    pub(crate) fn allows_dom_editor(&self) -> bool {
        !self.has_script_key_handlers() && self.editor_cursor_style() == EditorCursorStyle::Line
    }

    /// Returns `true` if any active addon has registered an `on_change` analyzer/decorator.
    pub fn has_script_analysis_handlers(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_script_change.is_some())
    }

    /// Returns `true` if any active addon has registered an `on_complete` provider.
    pub fn has_script_completion_handlers(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_script_complete.is_some())
    }

    /// Returns `true` if any active addon has registered an `on_hover` provider.
    pub fn has_script_hover_handlers(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_script_hover.is_some())
    }

    /// Returns `true` if any active addon has registered an `on_format` document formatter.
    pub fn has_script_formatter(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_script_format.is_some())
    }

    /// Honor explicit addon cursors; Vim uses block for navigation and line for typing.
    pub fn editor_cursor_style(&self) -> EditorCursorStyle {
        for id in self.ordered_instance_ids() {
            if let Some(inst) = self.instances.get(&id) {
                if let Some(style) = inst.bridge.borrow().editor_cursor_style {
                    if id == rustudio_addons::VIM_MODE_ADDON_ID {
                        return EditorCursorStyle::configured(if style == EditorCursorStyle::Block {
                            "vim_cursor"
                        } else {
                            "vim_insert_cursor"
                        });
                    }
                    return style;
                }
            }
        }
        EditorCursorStyle::configured("script_cursor")
    }

    pub(crate) fn vim_active(&self) -> bool {
        self.instances.get(rustudio_addons::VIM_MODE_ADDON_ID)
            .is_some_and(|vim| vim.builtin_vim)
    }

    pub(crate) fn vim_inserting(&self) -> bool {
        // Read the mode signal before user cursor preferences remap it.
        self.instances.get(rustudio_addons::VIM_MODE_ADDON_ID)
            .is_some_and(|vim| vim.builtin_vim && vim.bridge.borrow().editor_cursor_style == Some(EditorCursorStyle::Line))
    }

    pub(crate) fn vim_selecting(&self) -> bool {
        self.instances.get(rustudio_addons::VIM_MODE_ADDON_ID)
            .is_some_and(|vim| vim.bridge.borrow().editor_selecting)
    }

    /// Highest-precedence footer status badge requested by active script editor addons.
    pub fn editor_status_badge(&self) -> Option<EditorStatusBadge> {
        for id in self.ordered_instance_ids() {
            if let Some(inst) = self.instances.get(&id) {
                if let Some(badge) = inst.bridge.borrow().editor_status.clone() {
                    return Some(badge);
                }
            }
        }
        None
    }

    fn finish_hook_call(
        &mut self,
        addon_id: &str,
        hook_name: &str,
        timed_out: bool,
        err: Option<LuaError>,
    ) {
        if let Some(inst) = self.instances.get_mut(addon_id) {
            if timed_out {
                inst.consecutive_timeouts += 1;
            } else {
                inst.consecutive_timeouts = 0;
            }
            if let Some(ref e) = err {
                inst.bridge
                    .borrow_mut()
                    .push_log(true, format!("{hook_name} error: {e}"));
                let _ = inst.lua.gc_collect();
            }
        }
        if let Some(br) = self.instances.get(addon_id).map(|i| Rc::clone(&i.bridge)) {
            self.drain_bridge_events(&br);
        }
        if let Some(e) = err {
            if self
                .instances
                .get(addon_id)
                .is_some_and(|i| i.consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS)
            {
                let auto_msg = format!(
                    "addon paused after {MAX_CONSECUTIVE_TIMEOUTS} consecutive timeouts in {hook_name}: {e}"
                );
                self.deactivate_addon(addon_id);
                self.record_error(addon_id, auto_msg);
            }
        }
    }

    /// Dispatches a script editor key or text event across active addons in load order.
    /// Stops at the first addon returning `consumed = true`.
    pub fn dispatch_script_key(&mut self, ev: &ScriptKeyEvent<'_>) -> ScriptKeyOutcome {
        let ids = if matches!(ev.key, "MouseSelection" | "HistorySelection") {
            vec![rustudio_addons::VIM_MODE_ADDON_ID.to_owned()]
        } else {
            self.ordered_instance_ids()
        };
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_script_key
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<Option<ScriptKeyOutcome>> = (|| {
                    let tbl = inst.lua.create_table()?;
                    tbl.set("script_id", ev.script_id)?;
                    tbl.set("kind", if ev.is_text { "text" } else { "key" })?;
                    tbl.set("key", ev.key)?;
                    tbl.set("text", ev.text)?;
                    tbl.set("ctrl", ev.ctrl)?;
                    tbl.set("shift", ev.shift)?;
                    tbl.set("alt", ev.alt)?;
                    tbl.set("command", ev.command)?;
                    tbl.set("source", ev.source)?;
                    tbl.set("cursor", ev.cursor_byte)?;
                    tbl.set("anchor", ev.anchor_byte)?;
                    tbl.set("line", ev.line)?;
                    tbl.set("col", ev.col)?;
                    if inst.builtin_vim && matches!(ev.text, "p" | "P" | "+") {
                        if let Some(read) = ev.read_clipboard {
                            tbl.set(
                                "read_clipboard",
                                inst.lua.create_function(move |_, explicit: Option<bool>| {
                                    Ok(read(explicit.unwrap_or(false)))
                                })?,
                            )?;
                        }
                    }
                    let ret: Value = func.call(tbl)?;
                    match ret {
                        Value::Nil | Value::Boolean(false) => Ok(None),
                        Value::Boolean(true) => Ok(Some(ScriptKeyOutcome {
                            consumed: true,
                            ..Default::default()
                        })),
                        Value::Table(res_tbl) => {
                            let consumed = res_tbl.get::<Option<bool>>("consumed")?.unwrap_or(false);
                            let mut edits = Vec::new();
                            if let Some(edits_tbl) = res_tbl.get::<Option<Table>>("edits")? {
                                for pair in edits_tbl.sequence_values::<Table>() {
                                    let et = pair?;
                                    let start = et.get::<usize>("start")?;
                                    let end = et.get::<usize>("end")?;
                                    let text = if et.get::<Option<bool>>("toggle_comment")?.unwrap_or(false) {
                                        let block = ev.source.get(start..end).ok_or_else(|| {
                                            mlua::Error::runtime("invalid comment range")
                                        })?;
                                        crate::script_editor::edit_ops::comment_replacement(block).0
                                    } else {
                                        et.get::<String>("text")?
                                    };
                                    edits.push(ScriptTextEdit { start, end, text });
                                }
                            }
                            let cursor = match res_tbl.get::<Value>("cursor")? {
                                Value::Integer(i) if i >= 0 => {
                                    let b = i as usize;
                                    Some((b, b))
                                }
                                Value::Number(n) if n.is_finite() && n >= 0.0 => {
                                    let b = n as usize;
                                    Some((b, b))
                                }
                                Value::Table(ct) => {
                                    let primary = ct.get::<usize>("primary")?;
                                    let secondary =
                                        ct.get::<Option<usize>>("secondary")?.unwrap_or(primary);
                                    Some((primary, secondary))
                                }
                                _ => None,
                            };
                            if let Some(style_str) =
                                res_tbl.get::<Option<String>>("cursor_style")?
                            {
                                if let Some(style) = EditorCursorStyle::parse(&style_str) {
                                    inst.bridge.borrow_mut().editor_cursor_style = Some(style);
                                }
                            }
                            if let Some(selecting) = res_tbl.get::<Option<bool>>("selecting")? {
                                inst.bridge.borrow_mut().editor_selecting = selecting;
                            }
                            match res_tbl.get::<Value>("status")? {
                                Value::Boolean(false) => {
                                    inst.bridge.borrow_mut().editor_status = None;
                                }
                                Value::String(s) => {
                                    let txt = s.to_str()?.to_string();
                                    inst.bridge.borrow_mut().editor_status = if txt.is_empty() {
                                        None
                                    } else {
                                        Some(EditorStatusBadge {
                                            text: txt,
                                            color: None,
                                        })
                                    };
                                }
                                Value::Table(st_tbl) => {
                                    let txt =
                                        st_tbl.get::<Option<String>>("text")?.unwrap_or_default();
                                    let col = st_tbl
                                        .get::<Option<String>>("color")?
                                        .and_then(|c| parse_hex_color32(&c));
                                    inst.bridge.borrow_mut().editor_status = if txt.is_empty() {
                                        None
                                    } else {
                                        Some(EditorStatusBadge {
                                            text: txt,
                                            color: col,
                                        })
                                    };
                                }
                                _ => {}
                            }
                            let open_find =
                                res_tbl.get::<Option<bool>>("open_find")?.unwrap_or(false);
                            let scroll_to_cursor = res_tbl
                                .get::<Option<bool>>("scroll_to_cursor")?
                                .unwrap_or(cursor.is_some() || !edits.is_empty());
                            Ok(Some(ScriptKeyOutcome {
                                consumed,
                                edits,
                                cursor,
                                scroll_to_cursor,
                                open_find,
                                open_vim_command: inst.builtin_vim && res_tbl.get::<bool>("open_vim_command")?,
                                copy_text: if inst.builtin_vim { res_tbl.get("copy_text")? } else { None },
                                history: res_tbl.get::<Option<i32>>("history")?.unwrap_or(0).clamp(-500, 500),
                            }))
                        }
                        _ => Ok(None),
                    }
                })();
                (res, guard.timed_out())
            };

            match call_res {
                Ok(Some(outcome)) => {
                    self.finish_hook_call(&addon_id, "editor.on_key", timed_out, None);
                    if outcome.consumed
                        || !outcome.edits.is_empty()
                        || outcome.cursor.is_some()
                        || outcome.open_find
                        || outcome.history != 0
                    {
                        return outcome;
                    }
                }
                Ok(None) => {
                    self.finish_hook_call(&addon_id, "editor.on_key", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "editor.on_key", timed_out, Some(e));
                }
            }
        }
        ScriptKeyOutcome::default()
    }

    /// Collects diagnostics and line decorations from all active `editor.on_change` hooks.
    pub fn collect_script_analysis(
        &mut self,
        script_id: &str,
        name: &str,
        class_name: &str,
        source: &str,
    ) -> (Vec<AddonScriptDiag>, Vec<AddonLineDecoration>) {
        let mut out_diags = Vec::new();
        let mut out_decor = Vec::new();
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_script_change
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<(Vec<AddonScriptDiag>, Vec<AddonLineDecoration>)> = (|| {
                    let doc = inst.lua.create_table()?;
                    doc.set("script_id", script_id)?;
                    doc.set("name", name)?;
                    doc.set("class_name", class_name)?;
                    doc.set("source", source)?;
                    let ret: Value = func.call(doc)?;
                    let mut diags = Vec::new();
                    let mut decor = Vec::new();
                    if let Value::Table(tbl) = ret {
                        if let Some(dtbl) = tbl.get::<Option<Table>>("diagnostics")? {
                            for item in dtbl.sequence_values::<Table>() {
                                let d = item?;
                                let line = d.get::<Option<usize>>("line")?.unwrap_or(1).max(1);
                                let col = d.get::<Option<usize>>("col")?.unwrap_or(1).max(1);
                                let end_line =
                                    d.get::<Option<usize>>("end_line")?.unwrap_or(line).max(line);
                                let end_col =
                                    d.get::<Option<usize>>("end_col")?.unwrap_or(col).max(1);
                                let sev = d
                                    .get::<Option<String>>("severity")?
                                    .unwrap_or_else(|| "warning".into());
                                let is_error = sev.eq_ignore_ascii_case("error");
                                let message = d.get::<String>("message")?;
                                diags.push(AddonScriptDiag {
                                    is_error,
                                    line,
                                    col,
                                    end_line,
                                    end_col,
                                    message,
                                });
                            }
                        }
                        if let Some(gtbl) = tbl.get::<Option<Table>>("decorations")? {
                            for item in gtbl.sequence_values::<Table>() {
                                let g = item?;
                                let line = g.get::<Option<usize>>("line")?.unwrap_or(1).max(1);
                                let text = g
                                    .get::<Option<String>>("text")?
                                    .filter(|s| !s.is_empty());
                                let color = g
                                    .get::<Option<String>>("color")?
                                    .and_then(|c| parse_hex_color32(&c));
                                let gutter_color = g
                                    .get::<Option<String>>("gutter_color")?
                                    .and_then(|c| parse_hex_color32(&c));
                                let tooltip = g
                                    .get::<Option<String>>("tooltip")?
                                    .filter(|s| !s.is_empty());
                                decor.push(AddonLineDecoration {
                                    line,
                                    text,
                                    color,
                                    gutter_color,
                                    tooltip,
                                });
                            }
                        }
                    }
                    Ok((diags, decor))
                })();
                (res, guard.timed_out())
            };

            match call_res {
                Ok((diags, decor)) => {
                    out_diags.extend(diags);
                    out_decor.extend(decor);
                    self.finish_hook_call(&addon_id, "editor.on_change", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "editor.on_change", timed_out, Some(e));
                }
            }
        }
        (out_diags, out_decor)
    }

    /// Collects custom completion items from all active `editor.on_complete` hooks.
    pub fn collect_script_completions(
        &mut self,
        script_id: &str,
        source: &str,
        cursor_byte: usize,
        line: usize,
        col: usize,
        prefix: &str,
    ) -> Vec<AddonCompletionItem> {
        let mut out = Vec::new();
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_script_complete
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<Vec<AddonCompletionItem>> = (|| {
                    let ctx = inst.lua.create_table()?;
                    ctx.set("script_id", script_id)?;
                    ctx.set("source", source)?;
                    ctx.set("cursor", cursor_byte)?;
                    ctx.set("line", line)?;
                    ctx.set("col", col)?;
                    ctx.set("prefix", prefix)?;
                    let ret: Value = func.call(ctx)?;
                    let mut items = Vec::new();
                    if let Value::Table(tbl) = ret {
                        for entry in tbl.sequence_values::<Table>() {
                            let e = entry?;
                            let label = e.get::<String>("label")?;
                            if label.trim().is_empty() {
                                continue;
                            }
                            let insert_text = e
                                .get::<Option<String>>("insert_text")?
                                .unwrap_or_else(|| label.clone());
                            let detail = e.get::<Option<String>>("detail")?.unwrap_or_default();
                            let kind = e
                                .get::<Option<String>>("kind")?
                                .unwrap_or_else(|| "plugin".into());
                            let sort_boost = e.get::<Option<i32>>("sort_boost")?.unwrap_or(0);
                            items.push(AddonCompletionItem {
                                label,
                                insert_text,
                                detail,
                                kind,
                                sort_boost,
                            });
                        }
                    }
                    Ok(items)
                })();
                (res, guard.timed_out())
            };
            match call_res {
                Ok(items) => {
                    out.extend(items);
                    self.finish_hook_call(&addon_id, "editor.on_complete", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "editor.on_complete", timed_out, Some(e));
                }
            }
        }
        out
    }

    /// Queries active `editor.on_hover` hooks in load order, returning the first non-nil result.
    pub fn collect_script_hover(
        &mut self,
        script_id: &str,
        source: &str,
        byte_offset: usize,
        line: usize,
        col: usize,
        word: &str,
    ) -> Option<AddonHoverInfo> {
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_script_hover
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<Option<AddonHoverInfo>> = (|| {
                    let ctx = inst.lua.create_table()?;
                    ctx.set("script_id", script_id)?;
                    ctx.set("source", source)?;
                    ctx.set("byte_offset", byte_offset)?;
                    ctx.set("line", line)?;
                    ctx.set("col", col)?;
                    ctx.set("word", word)?;
                    let ret: Value = func.call(ctx)?;
                    match ret {
                        Value::Table(tbl) => {
                            let title = tbl.get::<Option<String>>("title")?.unwrap_or_default();
                            if title.is_empty() {
                                return Ok(None);
                            }
                            let detail = tbl
                                .get::<Option<String>>("detail")?
                                .or(tbl.get::<Option<String>>("docs")?)
                                .filter(|s| !s.is_empty());
                            Ok(Some(AddonHoverInfo { title, detail }))
                        }
                        Value::String(s) => {
                            let title = s.to_str()?.to_string();
                            if title.is_empty() {
                                Ok(None)
                            } else {
                                Ok(Some(AddonHoverInfo { title, detail: None }))
                            }
                        }
                        _ => Ok(None),
                    }
                })();
                (res, guard.timed_out())
            };
            match call_res {
                Ok(Some(info)) => {
                    self.finish_hook_call(&addon_id, "editor.on_hover", timed_out, None);
                    return Some(info);
                }
                Ok(None) => {
                    self.finish_hook_call(&addon_id, "editor.on_hover", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "editor.on_hover", timed_out, Some(e));
                }
            }
        }
        None
    }

    /// Runs the highest-precedence registered `editor.on_format` formatter on `source`.
    pub fn format_script(
        &mut self,
        script_id: &str,
        name: &str,
        source: &str,
        indent_spaces: bool,
        indent_width: usize,
    ) -> Option<String> {
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_script_format
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, ACTIVATE_BUDGET);
                let res: LuaResult<Option<String>> = (|| {
                    let doc = inst.lua.create_table()?;
                    doc.set("script_id", script_id)?;
                    doc.set("name", name)?;
                    doc.set("source", source)?;
                    doc.set("indent_spaces", indent_spaces)?;
                    doc.set("indent_width", indent_width)?;
                    let ret: Value = func.call(doc)?;
                    match ret {
                        Value::String(s) => Ok(Some(s.to_str()?.to_string())),
                        _ => Ok(None),
                    }
                })();
                (res, guard.timed_out())
            };
            match call_res {
                Ok(Some(formatted)) => {
                    self.finish_hook_call(&addon_id, "editor.on_format", timed_out, None);
                    return Some(formatted);
                }
                Ok(None) => {
                    self.finish_hook_call(&addon_id, "editor.on_format", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "editor.on_format", timed_out, Some(e));
                }
            }
        }
        None
    }

    // ------------------------------------------------------------------ Phase 2C: Document, Explorer & Properties Hooks

    /// Synchronizes RusTudio's current signed-in Roblox account state for
    /// addons granted `Capability::RobloxAuth`.
    pub fn sync_roblox_auth(
        &mut self,
        signed_in: bool,
        user_id: Option<u64>,
        username: Option<&str>,
        display_name: Option<&str>,
        #[cfg(not(target_arch = "wasm32"))] client: Option<rustudio_core::assets::SharedClient>,
    ) {
        let mut auth = self.roblox_auth.borrow_mut();
        auth.signed_in = signed_in;
        auth.user_id = if signed_in { user_id } else { None };
        auth.username = if signed_in {
            username.unwrap_or("").to_string()
        } else {
            String::new()
        };
        auth.display_name = if signed_in {
            display_name.unwrap_or("").to_string()
        } else {
            String::new()
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            auth.client = if signed_in { client } else { None };
        }
    }

    /// Scopes an immutable reference to `doc` for synchronous addon callbacks so any
    /// `rustudio.doc.*` tree read can lazily materialize a fresh [`DocSnapshot`] on demand.
    pub fn with_doc<R>(&mut self, doc: &Document, f: impl FnOnce(&mut Self) -> R) -> R {
        let _guard = LiveDocGuard::enter(&self.doc_cell, doc);
        f(self)
    }

    fn has_on_place_opened_hooks(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_place_opened.is_some())
    }

    fn has_on_selection_changed_hooks(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_selection_changed.is_some())
    }

    fn has_explorer_badge_hooks(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_explorer_badges.is_some())
    }

    /// Lazily tracks `doc` metadata and fires `doc.on_place_opened`, `doc.on_selection_changed`,
    /// and debounced `explorer.on_badges` hooks without eagerly cloning the full DOM tree.
    ///
    /// Full [`DocSnapshot`] materialization is deferred until a Luau hook or interactive
    /// callback (wrapped in [`Self::with_doc`]) actually reads a tree-level `rustudio.doc.*` API.
    pub fn sync_document_lazy(&mut self, doc: &Document) {
        if self.instances.is_empty() {
            return;
        }
        let needs_doc_access = self.instances.values().any(|i| {
            let br = i.bridge.borrow();
            br.granted.contains(&Capability::DocRead) || br.granted.contains(&Capability::DocWrite)
        });
        if !needs_doc_access {
            return;
        }
        if self.doc_cell.borrow().meta.matches_document(doc) {
            if self.badges_dirty
                && self.has_explorer_badge_hooks()
                && self
                    .last_badge_refresh
                    .is_none_or(|t| t.elapsed() >= BADGE_REFRESH_DEBOUNCE)
            {
                self.badges_dirty = false;
                self.with_doc(doc, |h| h.refresh_explorer_badges());
            }
            return;
        }

        let (place_changed, selection_changed, tree_changed, had_root, next_meta) = {
            let mut cell = self.doc_cell.borrow_mut();
            let had_root = cell.meta.root_ref.is_some();
            let place_changed = cell.meta.root_ref != Some(doc.dom.root_ref())
                || (had_root && cell.meta.title != doc.title);
            let selection_changed = cell.meta.selection_refs != doc.selection;
            let tree_changed =
                place_changed || cell.meta.journal_end != doc.journal_end() || !had_root;

            let next_meta = DocMeta::from_document(doc);
            cell.meta = next_meta.clone();

            if tree_changed {
                cell.snapshot_dirty = true;
            } else if selection_changed && !cell.snapshot_dirty {
                let updated = cell.snapshot.with_updated_selection(doc);
                cell.snapshot = Rc::new(updated);
            }
            (place_changed, selection_changed, tree_changed, had_root, next_meta)
        };

        let fire_place = place_changed && self.has_on_place_opened_hooks();
        let fire_sel = selection_changed && self.has_on_selection_changed_hooks();
        let has_badges = self.has_explorer_badge_hooks();
        let fire_badges = tree_changed && has_badges;

        if fire_place || fire_sel || fire_badges {
            self.with_doc(doc, |host| {
                if fire_place {
                    host.fire_place_opened(&next_meta);
                }
                if fire_sel {
                    host.fire_selection_changed(&next_meta);
                }
                if fire_badges {
                    let immediate = place_changed
                        || !had_root
                        || host
                            .last_badge_refresh
                            .is_none_or(|t| t.elapsed() >= BADGE_REFRESH_DEBOUNCE);
                    if immediate {
                        host.badges_dirty = false;
                        host.refresh_explorer_badges();
                    } else {
                        host.badges_dirty = true;
                    }
                }
            });
        }
    }

    /// Synchronizes `doc` and eagerly ensures the cached [`DocSnapshot`] is materialized
    /// (for callers/tests that invoke addon commands later without [`Self::with_doc`]).
    pub fn sync_document(&mut self, doc: &Document) {
        self.sync_document_lazy(doc);
        if self.doc_cell.borrow().snapshot_dirty {
            let _ = self.doc_snapshot_for(doc);
        }
    }

    /// Returns the latest cached [`DocSnapshot`] (materializing it if inside [`Self::with_doc`]).
    pub fn doc_snapshot(&self) -> Rc<DocSnapshot> {
        self.doc_cell.borrow_mut().ensure_snapshot().0
    }

    /// Ensures and returns a fresh [`DocSnapshot`] for `doc`.
    pub fn doc_snapshot_for(&mut self, doc: &Document) -> Rc<DocSnapshot> {
        self.with_doc(doc, |h| h.doc_cell.borrow_mut().ensure_snapshot().0)
    }

    /// Drains all undoable [`DocCommand`]s queued by active addons since the last drain.
    pub fn drain_doc_commands(&mut self) -> Vec<DocCommand> {
        // Also harvest any commands sitting in bridges that haven't drained yet.
        let bridges: Vec<Rc<RefCell<AddonBridge>>> = self
            .instances
            .values()
            .map(|i| Rc::clone(&i.bridge))
            .collect();
        for br in bridges {
            self.drain_bridge_events(&br);
        }
        std::mem::take(&mut self.pending_doc_commands)
    }

    fn fire_place_opened(&mut self, meta: &DocMeta) {
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_place_opened
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<()> = (|| {
                    let info = inst.lua.create_table()?;
                    info.set("title", meta.title.as_str())?;
                    info.set("root_id", meta.root_id.as_str())?;
                    func.call::<()>(info)
                })();
                (res, guard.timed_out())
            };
            self.finish_hook_call(&addon_id, "doc.on_place_opened", timed_out, call_res.err());
        }
    }

    fn fire_selection_changed(&mut self, meta: &DocMeta) {
        let ids = self.ordered_instance_ids();
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_selection_changed
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res: LuaResult<()> = (|| {
                    let tbl = inst.lua.create_table()?;
                    for (idx, id) in meta.selection.iter().enumerate() {
                        tbl.set(idx + 1, id.as_str())?;
                    }
                    func.call::<()>(tbl)
                })();
                (res, guard.timed_out())
            };
            self.finish_hook_call(
                &addon_id,
                "doc.on_selection_changed",
                timed_out,
                call_res.err(),
            );
        }
    }

    /// Recomputes dynamic Explorer row badges from all active `explorer.on_badges` hooks.
    pub fn refresh_explorer_badges(&mut self) {
        self.last_badge_refresh = Some(Instant::now());
        self.badges_dirty = false;
        let ids = self.ordered_instance_ids();
        let mut any_changed = false;
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_explorer_badges
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let guard = BudgetGuard::enter(&inst.lua, ACTIVATE_BUDGET);
                let res: LuaResult<HashMap<String, Vec<ExplorerBadge>>> = (|| {
                    let ret: Value = func.call(())?;
                    match ret {
                        Value::Table(tbl) => parse_explorer_badge_map(&tbl),
                        _ => Ok(HashMap::new()),
                    }
                })();
                let _ = inst.lua.gc_collect();
                (res, guard.timed_out())
            };
            match call_res {
                Ok(map) => {
                    if let Some(inst) = self.instances.get(&addon_id) {
                        let mut br = inst.bridge.borrow_mut();
                        if br.explorer_badges != map {
                            br.explorer_badges = map;
                            any_changed = true;
                        }
                    }
                    self.finish_hook_call(&addon_id, "explorer.on_badges", timed_out, None);
                }
                Err(e) => {
                    self.finish_hook_call(&addon_id, "explorer.on_badges", timed_out, Some(e));
                }
            }
        }
        if any_changed {
            super::bump_explorer_decor_rev();
        }
    }

    /// Returns up to 3 right-aligned Explorer row badges for `ref_id` across active addons.
    pub fn explorer_badges_for(&self, ref_id: &str) -> Vec<ExplorerBadge> {
        if !self
            .instances
            .values()
            .any(|i| !i.bridge.borrow().explorer_badges.is_empty())
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            if let Some(list) = br.explorer_badges.get(ref_id) {
                for b in list {
                    out.push(b.clone());
                    if out.len() >= 3 {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// Lists matching Explorer context-menu actions for an instance of `target_class`
    /// with `sel_count` selected instances.
    pub fn explorer_context_actions_for(
        &self,
        target_class: &str,
        sel_count: usize,
    ) -> Vec<ExplorerContextAction> {
        let mut out = Vec::new();
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            for slot in br.explorer_actions.values() {
                let m = &slot.meta;
                if sel_count < m.min_selection {
                    continue;
                }
                if m.max_selection.is_some_and(|max| sel_count > max) {
                    continue;
                }
                if class_matches_filters(target_class, &m.class_filters) {
                    out.push(m.clone());
                }
            }
        }
        out
    }

    /// Invokes a registered Explorer context-menu action with `{ target_id, selection }`.
    pub fn invoke_explorer_context_action(
        &mut self,
        full_id: &str,
        target_id: &str,
        selection_ids: &[String],
    ) {
        let owner_id = self.instances.iter().find_map(|(aid, inst)| {
            inst.bridge
                .borrow()
                .explorer_actions
                .contains_key(full_id)
                .then(|| aid.clone())
        });
        let Some(addon_id) = owner_id else {
            return;
        };
        let (call_res, timed_out) = {
            let Some(inst) = self.instances.get(&addon_id) else {
                return;
            };
            let func_opt = {
                let br = inst.bridge.borrow();
                br.explorer_actions
                    .get(full_id)
                    .and_then(|s| inst.lua.registry_value::<Function>(&s.callback).ok())
            };
            let Some(func) = func_opt else {
                return;
            };
            let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
            let target_meta = {
                let snap = self.doc_cell.borrow_mut().ensure_snapshot_for_lua(&inst.lua);
                snap.nodes
                    .get(target_id)
                    .map(|n| (n.name.clone(), n.class.clone()))
            };
            let res: LuaResult<()> = (|| {
                let ctx = inst.lua.create_table()?;
                ctx.set("target_id", target_id)?;
                if let Some((tname, tclass)) = target_meta {
                    ctx.set("target_name", tname)?;
                    ctx.set("target_class", tclass)?;
                }
                let sel_tbl = inst.lua.create_table()?;
                for (i, id) in selection_ids.iter().enumerate() {
                    sel_tbl.set(i + 1, id.as_str())?;
                }
                ctx.set("selection", sel_tbl)?;
                func.call::<()>(ctx)
            })();
            (res, guard.timed_out())
        };
        self.finish_hook_call(
            &addon_id,
            &format!("explorer.context_action({full_id})"),
            timed_out,
            call_res.err(),
        );
    }

    /// Lists all active addon ribbon toolbar buttons matching `tab_key` (`"home"`, `"model"`,
    /// `"avatar"`, `"ui"`, `"script"`, `"plugins"`) or `"all"`, ordered by addon load order.
    pub fn toolbar_buttons_for_tab(&self, tab_key: &str) -> Vec<RegisteredToolbarButton> {
        let key = tab_key.to_ascii_lowercase();
        let mut out = Vec::new();
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            for slot in br.toolbar_buttons.values() {
                if slot.meta.tabs.iter().any(|t| t == "all" || t == &key) {
                    out.push(slot.meta.clone());
                }
            }
        }
        out
    }

    /// Lists all ribbon toolbar buttons registered by one specific addon.
    pub fn toolbar_buttons_for_addon(&self, addon_id: &str) -> Vec<RegisteredToolbarButton> {
        self.instances
            .get(addon_id)
            .map(|inst| {
                inst.bridge
                    .borrow()
                    .toolbar_buttons
                    .values()
                    .map(|s| s.meta.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Invokes a ribbon toolbar button by `full_id`. Returns `Some(panel_full_id)` when the button
    /// is bound to a panel with no custom callback (caller should toggle that panel).
    pub fn invoke_toolbar_button(&mut self, full_id: &str) -> Option<String> {
        let owner_id = self.instances.iter().find_map(|(aid, inst)| {
            inst.bridge
                .borrow()
                .toolbar_buttons
                .contains_key(full_id)
                .then(|| aid.clone())
        })?;
        let (has_cb, panel_to_toggle) = {
            let inst = self.instances.get(&owner_id)?;
            let br = inst.bridge.borrow();
            let slot = br.toolbar_buttons.get(full_id)?;
            if !slot.meta.enabled {
                return None;
            }
            (slot.callback.is_some(), slot.meta.panel_full_id.clone())
        };
        if !has_cb {
            return panel_to_toggle;
        }
        let (call_res, timed_out) = {
            let inst = self.instances.get(&owner_id)?;
            let func_opt = {
                let br = inst.bridge.borrow();
                br.toolbar_buttons
                    .get(full_id)
                    .and_then(|s| s.callback.as_ref())
                    .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
            };
            let Some(func) = func_opt else {
                return panel_to_toggle;
            };
            let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
            let res = func.call::<()>(());
            (res, guard.timed_out())
        };
        self.finish_hook_call(
            &owner_id,
            &format!("ui.toolbar_button({full_id})"),
            timed_out,
            call_res.err(),
        );
        None
    }

    /// Renders all open custom addon modal dialogs (`rustudio.ui.register_modal` / `open_modal`).
    pub fn render_modals(&mut self, ctx: &egui::Context) {
        let mut open_modals: Vec<(String, String, String, f32, f32)> = Vec::new();
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            for slot in br.modals.values() {
                if slot.open {
                    open_modals.push((
                        addon_id.clone(),
                        slot.full_id.clone(),
                        slot.title.clone(),
                        slot.width,
                        slot.height,
                    ));
                }
            }
        }
        if open_modals.is_empty() {
            return;
        }

        let esc_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let screen = ctx.content_rect();
        // Subtle dimmed backdrop behind open addon modals.
        egui::Area::new(egui::Id::new("addon_modal_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .interactable(true)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter()
                    .rect_filled(r, 0.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 110));
            });

        for (addon_id, full_id, title, width, height) in open_modals {
            let mut still_open = !esc_pressed;
            let mut hook_result: Option<(Result<(), LuaError>, bool)> = None;
            let safe = screen.shrink(12.0);
            let max_size = egui::vec2(
                (screen.width() - 32.0).max(320.0),
                (screen.height() - 32.0).max(240.0),
            );
            let def_size = egui::vec2(width, height).min(max_size);
            let def_pos = egui::pos2(
                (screen.center().x - def_size.x * 0.5).max(safe.min.x),
                (screen.center().y - def_size.y * 0.5).max(safe.min.y),
            );
            egui::Window::new(&title)
                .id(egui::Id::new(("addon_modal", &full_id)))
                .open(&mut still_open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(true)
                .movable(true)
                .constrain_to(safe)
                .default_pos(def_pos)
                .default_size(def_size)
                .min_size(egui::vec2(260.0, 140.0))
                .max_size(max_size)
                .frame(
                    egui::Frame::window(&ctx.global_style())
                        .fill(rustudio_engine::theme::panel())
                        .stroke(egui::Stroke::new(1.0, rustudio_engine::theme::divider()))
                        .inner_margin(egui::Margin::same(12)),
                )
                .show(ctx, |ui| {
                    let Some(inst) = self.instances.get(&addon_id) else {
                        return;
                    };
                    let func_opt = {
                        let br = inst.bridge.borrow();
                        br.modals
                            .get(&full_id)
                            .and_then(|s| inst.lua.registry_value::<Function>(&s.render_fn).ok())
                    };
                    let Some(func) = func_opt else {
                        return;
                    };
                    let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                    let res = invoke_ui_callback(&inst.lua, ui, &func);
                    hook_result = Some((res, guard.timed_out()));
                });

            if !still_open {
                if let Some(inst) = self.instances.get(&addon_id) {
                    if let Some(slot) = inst.bridge.borrow_mut().modals.get_mut(&full_id) {
                        slot.open = false;
                    }
                }
            }
            if let Some((res, timed_out)) = hook_result {
                self.finish_hook_call(
                    &addon_id,
                    &format!("ui.modal({full_id})"),
                    timed_out,
                    res.err(),
                );
            }
        }
    }

    /// Returns `true` if any active addon registered a 3D viewport overlay (`rustudio.viewport.on_overlay`).
    pub fn has_viewport_overlays(&self) -> bool {
        self.instances
            .values()
            .any(|i| i.bridge.borrow().on_viewport_overlay.is_some())
    }

    /// Runs all active `rustudio.viewport.on_overlay` callbacks in load order, drawing
    /// 3D world-space gizmos, wireframes, spheres, labels, and HUD widgets into `painter`.
    pub fn render_viewport_overlays(
        &mut self,
        painter: &egui::Painter,
        rect: egui::Rect,
        cam: &rustudio_render::camera::Camera,
        scene: &rustudio_render::scene::Scene,
    ) {
        if !self.has_viewport_overlays() {
            return;
        }
        let ids = self.ordered_instance_ids();
        let snap = self.doc_snapshot();
        // Precompute world-space AABB/bounds table keyed by ref_id for all rendered parts
        // (and Models via union of descendant part AABBs) lazily on demand inside the userdata.
        let mut part_bounds: HashMap<String, ([f32; 3], [f32; 3])> = HashMap::new();
        for p in scene.parts.iter() {
            let id = super::doc_bridge::ref_id(p.r);
            let h = p.size * 0.5;
            let r = p.xf.rot;
            let ext = glam::Vec3::new(
                r.x_axis.x.abs() * h.x + r.y_axis.x.abs() * h.y + r.z_axis.x.abs() * h.z,
                r.x_axis.y.abs() * h.x + r.y_axis.y.abs() * h.y + r.z_axis.y.abs() * h.z,
                r.x_axis.z.abs() * h.x + r.y_axis.z.abs() * h.y + r.z_axis.z.abs() * h.z,
            );
            part_bounds.insert(id, (p.xf.pos.to_array(), (ext * 2.0).to_array()));
        }
        let part_bounds = Rc::new(part_bounds);
        let clipped_painter = painter.with_clip_rect(rect);
        for addon_id in ids {
            let (call_res, timed_out) = {
                let Some(inst) = self.instances.get(&addon_id) else {
                    continue;
                };
                let func_opt = {
                    let br = inst.bridge.borrow();
                    br.on_viewport_overlay
                        .as_ref()
                        .and_then(|k| inst.lua.registry_value::<Function>(k).ok())
                };
                let Some(func) = func_opt else {
                    continue;
                };
                let mut vp_ctx = AddonViewportCtx {
                    rect,
                    painter: clipped_painter.clone(),
                    cam: cam.clone(),
                    part_bounds: Rc::clone(&part_bounds),
                    snap: Rc::clone(&snap),
                };
                let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                let res = inst.lua.scope(|scope| {
                    let ud = scope.create_any_userdata_ref_mut(&mut vp_ctx)?;
                    func.call::<()>(ud)
                });
                (res, guard.timed_out())
            };
            self.finish_hook_call(&addon_id, "viewport.on_overlay", timed_out, call_res.err());
        }
    }

    /// Returns `(addon_id, full_id, title)` of the highest-precedence active custom
    /// `Tab::Script` editor provider, if any.
    pub fn active_script_provider(&self) -> Option<(String, String, String)> {
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            for slot in br.script_providers.values() {
                if slot.active {
                    return Some((addon_id.clone(), slot.full_id.clone(), slot.title.clone()));
                }
            }
        }
        None
    }

    /// Deactivates all active custom `Tab::Script` providers (returning to RusTudio's built-in editor).
    pub fn disable_active_script_provider(&mut self) {
        for inst in self.instances.values() {
            let mut br = inst.bridge.borrow_mut();
            for slot in br.script_providers.values_mut() {
                slot.active = false;
            }
        }
    }

    /// Renders the active custom `Tab::Script` editor provider. Returns `Some(new_source)`
    /// if the provider modified the script text this frame.
    pub fn render_script_provider(
        &mut self,
        ui: &mut egui::Ui,
        ref_id: &str,
        name: &str,
        class_name: &str,
        full_path: &str,
        source: &str,
    ) -> Option<String> {
        let (addon_id, full_id, _title) = self.active_script_provider()?;
        let new_source_cell: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let (call_res, timed_out) = {
            let inst = self.instances.get(&addon_id)?;
            let func_opt = {
                let br = inst.bridge.borrow();
                br.script_providers
                    .get(&full_id)
                    .and_then(|s| inst.lua.registry_value::<Function>(&s.render_fn).ok())
            };
            let func = func_opt?;
            let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
            let src_out = Rc::clone(&new_source_cell);
            let res: LuaResult<()> = inst.lua.scope(|scope| {
                let ui_ud = scope.create_any_userdata_ref_mut(ui)?;
                let ctx_tbl = inst.lua.create_table()?;
                ctx_tbl.set("id", ref_id)?;
                ctx_tbl.set("name", name)?;
                ctx_tbl.set("class_name", class_name)?;
                ctx_tbl.set("full_path", full_path)?;
                ctx_tbl.set("source", source)?;
                let set_fn = scope.create_function(move |_, (_self, next): (Value, String)| {
                    *src_out.borrow_mut() = Some(next);
                    Ok(())
                })?;
                ctx_tbl.set("set_source", set_fn)?;
                func.call::<()>((ui_ud, ctx_tbl))
            });
            (res, guard.timed_out())
        };
        self.finish_hook_call(
            &addon_id,
            &format!("editor.provider({full_id})"),
            timed_out,
            call_res.err(),
        );
        let out = new_source_cell.borrow_mut().take();
        out
    }

    /// Returns `true` if any active addon registered a Properties section matching `class`.
    pub fn has_properties_sections_for(&self, class: &str) -> bool {
        self.instances.values().any(|inst| {
            inst.bridge
                .borrow()
                .properties_sections
                .values()
                .any(|s| class_matches_filters(class, &s.meta.class_filters))
        })
    }

    /// Renders all matching custom collapsible addon sections at the bottom of the
    /// Properties panel for the current selection.
    pub fn render_properties_sections(
        &mut self,
        ui: &mut egui::Ui,
        primary_id: &str,
        primary_class: &str,
        primary_name: &str,
        selection_ids: &[String],
    ) {
        let mut sections: Vec<(String, PropertiesSection)> = Vec::new();
        for addon_id in self.ordered_instance_ids() {
            let Some(inst) = self.instances.get(&addon_id) else {
                continue;
            };
            let br = inst.bridge.borrow();
            for slot in br.properties_sections.values() {
                if class_matches_filters(primary_class, &slot.meta.class_filters) {
                    sections.push((addon_id.clone(), slot.meta.clone()));
                }
            }
        }
        if sections.is_empty() {
            return;
        }

        ui.add_space(6.0);
        for (addon_id, meta) in sections {
            egui::CollapsingHeader::new(
                RichText::new(&meta.title)
                    .size(12.0)
                    .strong()
                    .color(theme::text()),
            )
            .id_salt(("addon_props_sec", &meta.full_id))
            .default_open(meta.default_open)
            .show(ui, |ui| {
                let (call_res, timed_out) = {
                    let Some(inst) = self.instances.get(&addon_id) else {
                        return;
                    };
                    let func_opt = {
                        let br = inst.bridge.borrow();
                        br.properties_sections
                            .get(&meta.full_id)
                            .and_then(|s| inst.lua.registry_value::<Function>(&s.render_fn).ok())
                    };
                    let Some(func) = func_opt else {
                        return;
                    };
                    let guard = BudgetGuard::enter(&inst.lua, CALLBACK_BUDGET);
                    let res: LuaResult<()> = (|| {
                        let ctx_tbl = inst.lua.create_table()?;
                        ctx_tbl.set("primary_id", primary_id)?;
                        ctx_tbl.set("primary_class", primary_class)?;
                        ctx_tbl.set("primary_name", primary_name)?;
                        let sel_tbl = inst.lua.create_table()?;
                        for (i, id) in selection_ids.iter().enumerate() {
                            sel_tbl.set(i + 1, id.as_str())?;
                        }
                        ctx_tbl.set("selection", sel_tbl)?;
                        inst.lua.scope(|scope| {
                            let ud = scope.create_any_userdata_ref_mut(ui)?;
                            func.call::<()>((ud, ctx_tbl))
                        })
                    })();
                    (res, guard.timed_out())
                };
                self.finish_hook_call(
                    &addon_id,
                    &format!("properties.section({})", meta.full_id),
                    timed_out,
                    call_res.err(),
                );
            });
        }
    }

    fn draw_unavailable_panel_placeholder(
        &self,
        ui: &mut egui::Ui,
        full_panel_id: &str,
    ) -> PanelUiAction {
        let addon_id = full_panel_id.split(':').next().unwrap_or(full_panel_id);
        let status = self.runtime_status(addon_id);
        let mut action = PanelUiAction::None;

        egui::Frame::new()
            .inner_margin(Margin::symmetric(14, 14))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(16.0);
                    match status {
                        AddonRuntimeStatus::AwaitingPermissions(_) => {
                            ui.label(
                                RichText::new("Permissions Required")
                                    .strong()
                                    .size(13.5)
                                    .color(theme::warn()),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Addon '{addon_id}' is waiting for permission review in Manage Addons."
                                ))
                                .small()
                                .color(theme::text_dim()),
                            );
                        }
                        AddonRuntimeStatus::PermissionDenied => {
                            ui.label(
                                RichText::new("Addon Permissions Denied")
                                    .strong()
                                    .size(13.5)
                                    .color(theme::error()),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Permissions for '{addon_id}' were denied. Review permissions in Manage Addons or close this tab."
                                ))
                                .small()
                                .color(theme::text_dim()),
                            );
                        }
                        AddonRuntimeStatus::Error(err) => {
                            ui.label(
                                RichText::new("Addon Runtime Error")
                                    .strong()
                                    .size(13.5)
                                    .color(theme::error()),
                            );
                            ui.add_space(4.0);
                            ui.label(RichText::new(err).small().monospace().color(theme::text_dim()));
                            ui.add_space(8.0);
                            if ui.button("Reload Addon").clicked() {
                                action = PanelUiAction::ReloadAddon;
                            }
                        }
                        AddonRuntimeStatus::Inactive | AddonRuntimeStatus::Running => {
                            ui.label(
                                RichText::new("Addon Disabled")
                                    .strong()
                                    .size(13.5)
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Addon disabled — enable in Manage Addons or close this tab.",
                                )
                                .small()
                                .color(theme::text_dim()),
                            );
                        }
                    }
                    ui.add_space(10.0);
                    if ui.button("Open Manage Addons…").clicked() {
                        action = PanelUiAction::OpenManageAddons;
                    }
                });
            });

        action
    }

    /// Returns all currently registered commands across active addons.
    pub fn commands(&self) -> Vec<RegisteredCommand> {
        let mut out = Vec::new();
        for inst in self.instances.values() {
            let br = inst.bridge.borrow();
            for slot in br.commands.values() {
                out.push(slot.meta.clone());
            }
        }
        out
    }

    /// Returns commands registered by one specific addon.
    pub fn commands_for_addon(&self, addon_id: &str) -> Vec<RegisteredCommand> {
        self.instances
            .get(addon_id)
            .map(|inst| {
                inst.bridge
                    .borrow()
                    .commands
                    .values()
                    .map(|s| s.meta.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns all currently registered panels across active addons.
    pub fn panels(&self) -> Vec<RegisteredPanel> {
        let mut out = Vec::new();
        for inst in self.instances.values() {
            let br = inst.bridge.borrow();
            for slot in br.panels.values() {
                out.push(slot.meta.clone());
            }
        }
        out
    }

    /// Returns panels registered by one specific addon.
    pub fn panels_for_addon(&self, addon_id: &str) -> Vec<RegisteredPanel> {
        self.instances
            .get(addon_id)
            .map(|inst| {
                inst.bridge
                    .borrow()
                    .panels
                    .values()
                    .map(|s| s.meta.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Display title for an addon panel ID (`"{addon_id}:{panel_id}"`).
    pub fn panel_title(&self, full_panel_id: &str) -> Option<String> {
        for inst in self.instances.values() {
            if let Some(slot) = inst.bridge.borrow().panels.get(full_panel_id) {
                return Some(slot.meta.title.clone());
            }
        }
        None
    }

    pub fn runtime_status(&self, addon_id: &str) -> AddonRuntimeStatus {
        self.statuses
            .get(addon_id)
            .cloned()
            .unwrap_or(AddonRuntimeStatus::Inactive)
    }

    pub fn addon_logs(&self, addon_id: &str) -> Vec<AddonLogEntry> {
        if let Some(inst) = self.instances.get(addon_id) {
            return inst.bridge.borrow().logs.iter().cloned().collect();
        }
        self.retained_logs
            .get(addon_id)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Drains queued Output panel lines (`(is_warn, message)`).
    pub fn drain_output_lines(&mut self) -> Vec<(bool, String)> {
        std::mem::take(&mut self.pending_output)
    }

    /// Drains newly registered `default_open = true` panel IDs to open in the dock.
    pub fn drain_default_open_panels(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_default_open)
    }

    /// Next pending permission review modal prompt (if any).
    pub fn current_permission_prompt(&self) -> Option<&PendingPermissionPrompt> {
        self.pending_prompts.front()
    }

    /// Dismisses the floating modal prompt for `addon_id` until next reload/re-enable
    /// (the inline review card remains available inside `Manage Addons`).
    pub fn dismiss_permission_prompt(&mut self, addon_id: &str) {
        self.dismissed_prompts.insert(addon_id.to_string());
        self.pending_prompts.retain(|p| p.addon_id != addon_id);
    }

    /// Expires old toasts and returns active ones for rendering.
    pub fn active_toasts(&mut self) -> &[AddonToast] {
        self.toasts
            .retain(|t| t.created_at.elapsed() < TOAST_DURATION);
        &self.toasts
    }

    pub fn has_active_toasts(&self) -> bool {
        !self.toasts.is_empty()
    }

    fn drain_bridge_events(&mut self, bridge: &Rc<RefCell<AddonBridge>>) {
        let mut br = bridge.borrow_mut();
        self.pending_output.extend(br.pending_output.drain(..));
        for toast in br.pending_toasts.drain(..) {
            if self.toasts.len() >= MAX_TOASTS {
                self.toasts.remove(0);
            }
            self.toasts.push(toast);
        }
        let mut opened_changed = false;
        for panel_id in br.pending_default_open.drain(..) {
            if self.opened_default_panels.insert(panel_id.clone()) {
                self.pending_default_open.push(panel_id);
                opened_changed = true;
            }
        }
        if opened_changed && self.persist_storage {
            save_persisted_opened_panels(
                &self.opened_default_panels,
                #[cfg(not(target_arch = "wasm32"))]
                self.storage_dir_override.as_deref(),
            );
        }
        self.pending_doc_commands
            .extend(br.pending_doc_commands.drain(..));
    }

    fn push_addon_log(&mut self, addon_id: &str, is_warn: bool, msg: String) {
        if let Some(br) = self.instances.get(addon_id).map(|i| Rc::clone(&i.bridge)) {
            br.borrow_mut().push_log(is_warn, msg);
            self.drain_bridge_events(&br);
        } else {
            let entry = self.retained_logs.entry(addon_id.to_string()).or_default();
            if entry.len() >= MAX_ADDON_LOGS {
                entry.pop_front();
            }
            entry.push_back(AddonLogEntry {
                is_warn,
                message: msg.clone(),
            });
            self.pending_output
                .push((is_warn, format!("[addon:{addon_id}] {msg}")));
        }
    }

    fn record_error(&mut self, addon_id: &str, err: String) {
        self.push_addon_log(addon_id, true, err.clone());
        self.statuses
            .insert(addon_id.to_string(), AddonRuntimeStatus::Error(err));
    }

    fn sync_shared_panel_titles(&self) {
        let mut titles = HashMap::new();
        for inst in self.instances.values() {
            let br = inst.bridge.borrow();
            for (full_id, slot) in &br.panels {
                titles.insert(full_id.clone(), slot.meta.title.clone());
                super::set_panel_dock(full_id, &slot.meta.dock);
            }
        }
        super::replace_panel_titles(titles);
    }

    fn spawn_instance(
        &self,
        addon: &LoadedAddon,
        rt_files: &AddonRuntimeFiles,
        granted: BTreeSet<Capability>,
    ) -> Result<AddonInstance, String> {
        let lua = Lua::new();
        let _ = lua.set_memory_limit(MAX_ADDON_MEMORY_BYTES);
        lua.set_app_data(RefCell::new(CallBudget::default()));
        lua.set_app_data(RefCell::new(UiNestingDepth(0)));
        lua.set_app_data(RefCell::new(AddonTextureCache::default()));

        // Install interrupt watchdog using `rustudio_core::time::Instant` (Desktop + wasm32).
        lua.set_interrupt(|lua| {
            if let Some(cell) = lua.app_data_ref::<RefCell<CallBudget>>() {
                let mut b = cell.borrow_mut();
                if b.active {
                    b.ticks = b.ticks.wrapping_add(1);
                    if b.ticks & 0x7f == 0 && b.start.elapsed() > b.limit {
                        b.timed_out = true;
                        let ms = b.limit.as_millis();
                        return Err(LuaError::RuntimeError(format!(
                            "addon execution timeout (exceeded {ms}ms budget)"
                        )));
                    }
                }
            }
            Ok(VmState::Continue)
        });

        // Register safe `egui::Ui` builder, 2D `Canvas`, and 3D `Viewport` userdata once on this VM.
        register_egui_ui_type(&lua).map_err(|e| format!("failed to register UI bindings: {e}"))?;
        register_canvas_type(&lua)
            .map_err(|e| format!("failed to register canvas bindings: {e}"))?;
        register_viewport_type(&lua)
            .map_err(|e| format!("failed to register viewport bindings: {e}"))?;

        let storage = AddonKvStore::open(
            &addon.manifest.id,
            #[cfg(not(target_arch = "wasm32"))]
            self.storage_dir_override.as_deref(),
            self.persist_storage,
        );

        let bridge = Rc::new(RefCell::new(AddonBridge {
            addon_id: addon.manifest.id.clone(),
            addon_name: addon.manifest.name.clone(),
            granted: granted.clone(),
            http_domains: addon.manifest.permissions.http_domains.clone(),
            next_http_id: 1,
            pending_http: HashMap::new(),
            roblox_auth: Rc::clone(&self.roblox_auth),
            storage,
            doc_cell: Rc::clone(&self.doc_cell),
            pending_doc_commands: Vec::new(),
            commands: BTreeMap::new(),
            panels: BTreeMap::new(),
            toolbar_buttons: BTreeMap::new(),
            modals: BTreeMap::new(),
            script_providers: BTreeMap::new(),
            on_viewport_overlay: None,
            on_script_key: None,
            on_script_change: None,
            on_script_complete: None,
            on_script_hover: None,
            on_script_format: None,
            editor_cursor_style: None,
            editor_status: None,
            editor_selecting: false,
            on_selection_changed: None,
            on_place_opened: None,
            on_explorer_badges: None,
            explorer_badges: HashMap::new(),
            explorer_actions: BTreeMap::new(),
            properties_sections: BTreeMap::new(),
            logs: VecDeque::new(),
            pending_output: Vec::new(),
            pending_toasts: Vec::new(),
            pending_default_open: Vec::new(),
        }));

        install_sandboxed_globals(&lua, addon, rt_files, &bridge)
            .map_err(|e| format!("failed to configure addon sandbox: {e}"))?;

        // Freeze globals and isolate thread environment.
        lua.sandbox(true)
            .map_err(|e| format!("failed to enable Luau sandbox: {e}"))?;

        // Evaluate entry script under `ACTIVATE_BUDGET`.
        let chunk_name = format!("@{}:{}", addon.manifest.id, rt_files.entry_path);
        let deactivate_fn = {
            let _guard = BudgetGuard::enter(&lua, ACTIVATE_BUDGET);
            let ret: Value = lua
                .load(&rt_files.entry_source)
                .set_name(&chunk_name)
                .eval()
                .map_err(|e| format!("entry script error: {e}"))?;

            let (activate_opt, deactivate_opt) = match ret {
                Value::Table(tbl) => (
                    tbl.get::<Option<Function>>("activate")
                        .map_err(|e| format!("invalid activate hook: {e}"))?,
                    tbl.get::<Option<Function>>("deactivate")
                        .map_err(|e| format!("invalid deactivate hook: {e}"))?,
                ),
                _ => {
                    let g = lua.globals();
                    (
                        g.get::<Option<Function>>("activate").unwrap_or(None),
                        g.get::<Option<Function>>("deactivate").unwrap_or(None),
                    )
                }
            };

            if let Some(activate) = activate_opt {
                activate
                    .call::<()>(())
                    .map_err(|e| format!("activate() error: {e}"))?;
            }

            match deactivate_opt {
                Some(f) => Some(
                    lua.create_registry_value(f)
                        .map_err(|e| format!("failed to store deactivate hook: {e}"))?,
                ),
                None => None,
            }
        };

        Ok(AddonInstance {
            builtin_vim: matches!(addon.source, AddonSource::BuiltIn)
                && addon.manifest.id == rustudio_addons::VIM_MODE_ADDON_ID,
            lua,
            bridge,
            deactivate_fn,
            source_fingerprint: fingerprint_runtime(rt_files),
            granted,
            consecutive_timeouts: 0,
        })
    }
}

fn draw_panel_error_banner(ui: &mut egui::Ui, addon_id: &str, err: &str) -> PanelUiAction {
    let mut action = PanelUiAction::None;
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 10))
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(theme::error().gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, theme::error().gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Addon Panel Error ({addon_id})"))
                            .strong()
                            .color(theme::error()),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).small().monospace());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Reload Addon").clicked() {
                            action = PanelUiAction::ReloadAddon;
                        }
                        if ui.button("Manage Addons…").clicked() {
                            action = PanelUiAction::OpenManageAddons;
                        }
                    });
                });
        });
    action
}

/// Renders non-blocking floating addon notification toasts at the bottom-right corner.
pub fn show_toasts_overlay(ctx: &egui::Context, toasts: &[AddonToast]) {
    if toasts.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::new("addon_notifications_overlay"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -32.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.set_max_width(340.0);
            for toast in toasts {
                let accent = match toast.kind {
                    NotifyKind::Info => theme::select(),
                    NotifyKind::Success => theme::success(),
                    NotifyKind::Warn => theme::warn(),
                    NotifyKind::Error => theme::error(),
                };
                egui::Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, accent.gamma_multiply(0.75)))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(&toast.addon_name)
                                .small()
                                .strong()
                                .color(accent),
                        );
                        ui.label(RichText::new(&toast.message).size(12.0));
                    });
                ui.add_space(5.0);
            }
        });
}

// ------------------------------------------------------------------ Sandboxed Globals & `rustudio` API

fn install_sandboxed_globals(
    lua: &Lua,
    addon: &LoadedAddon,
    rt_files: &AddonRuntimeFiles,
    bridge: &Rc<RefCell<AddonBridge>>,
) -> LuaResult<()> {
    let globals = lua.globals();

    // Strip unsafe / non-sandboxed libraries before `lua.sandbox(true)`.
    for banned in ["os", "io", "debug", "loadfile", "dofile", "collectgarbage"] {
        globals.set(banned, Value::Nil)?;
    }

    // Redirect `print(...)` to the addon's log ring buffer & Output.
    {
        let br = Rc::clone(bridge);
        let print_fn = lua.create_function(move |lua, args: mlua::Variadic<Value>| {
            let mut parts = Vec::with_capacity(args.len());
            for v in args {
                let s = match lua.coerce_string(v)? {
                    Some(ls) => ls.to_str()?.to_string(),
                    None => "nil".to_string(),
                };
                parts.push(s);
            }
            br.borrow_mut().push_log(false, parts.join("\t"));
            Ok(())
        })?;
        globals.set("print", print_fn)?;
    }

    // Install sandboxed `require(path)` resolving only relative helper modules inside the addon.
    install_sandboxed_require(lua, addon, rt_files)?;

    // Build `rustudio` global API table.
    let rs_tbl = lua.create_table()?;
    rs_tbl.set("addon_id", addon.manifest.id.as_str())?;
    rs_tbl.set("version", addon.manifest.version.as_str())?;
    rs_tbl.set(
        "platform",
        if cfg!(target_arch = "wasm32") {
            "web"
        } else {
            "desktop"
        },
    )?;

    // `rustudio.has_capability(name) -> bool`
    {
        let br = Rc::clone(bridge);
        rs_tbl.set(
            "has_capability",
            lua.create_function(move |_, name: String| {
                let granted = Capability::parse(&name)
                    .is_some_and(|cap| br.borrow().granted.contains(&cap));
                Ok(granted)
            })?,
        )?;
    }

    // `rustudio.log(msg)` & `rustudio.warn(msg)` (always allowed)
    {
        let br = Rc::clone(bridge);
        rs_tbl.set(
            "log",
            lua.create_function(move |_, msg: String| {
                br.borrow_mut().push_log(false, msg);
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        rs_tbl.set(
            "warn",
            lua.create_function(move |_, msg: String| {
                br.borrow_mut().push_log(true, msg);
                Ok(())
            })?,
        )?;
    }

    // `rustudio.notify(message, kind?)` (requires `notifications`)
    {
        let br = Rc::clone(bridge);
        rs_tbl.set(
            "notify",
            lua.create_function(move |_, (message, kind): (String, Option<String>)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Notifications)?;
                let kind = NotifyKind::parse(kind.as_deref());
                let addon_id = b.addon_id.clone();
                let addon_name = b.addon_name.clone();
                b.pending_toasts.push(AddonToast {
                    addon_id,
                    addon_name,
                    message: message.clone(),
                    kind,
                    created_at: Instant::now(),
                });
                b.push_log(
                    matches!(kind, NotifyKind::Warn | NotifyKind::Error),
                    format!("[notify] {message}"),
                );
                Ok(())
            })?,
        )?;
    }

    // `rustudio.storage` (requires `storage`)
    let storage_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        storage_tbl.set(
            "get",
            lua.create_function(move |lua, key: String| {
                let b = br.borrow();
                require_cap(&b, Capability::Storage)?;
                match b.storage.get(&key) {
                    Some(v) => json_to_lua(lua, v),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        storage_tbl.set(
            "set",
            lua.create_function(move |_, (key, val): (String, Value)| {
                let json = lua_to_json(val, 0)?;
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Storage)?;
                b.storage.set(key, json).map_err(LuaError::RuntimeError)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        storage_tbl.set(
            "delete",
            lua.create_function(move |_, key: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Storage)?;
                b.storage.delete(&key).map_err(LuaError::RuntimeError)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        storage_tbl.set(
            "keys",
            lua.create_function(move |lua, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::Storage)?;
                let tbl = lua.create_table()?;
                for (idx, k) in b.storage.keys().into_iter().enumerate() {
                    tbl.set(idx + 1, k)?;
                }
                Ok(tbl)
            })?,
        )?;
    }
    rs_tbl.set("storage", storage_tbl)?;

    // `rustudio.commands` (requires `commands`)
    let commands_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        commands_tbl.set(
            "register",
            lua.create_function(
                move |lua, (local_id, opts, func): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "command id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::Commands)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let category = opts
                        .get::<Option<String>>("category")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| b.addon_name.clone());
                    let shortcut = opts
                        .get::<Option<String>>("shortcut")?
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let description = opts
                        .get::<Option<String>>("description")?
                        .unwrap_or_default();

                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(func)?;
                    let meta = RegisteredCommand {
                        full_id: full_id.clone(),
                        local_id,
                        addon_id: b.addon_id.clone(),
                        addon_name: b.addon_name.clone(),
                        title,
                        category,
                        shortcut,
                        description,
                    };
                    if let Some(old) = b.commands.insert(full_id, CommandSlot { meta, callback: key }) {
                        let _ = lua.remove_registry_value(old.callback);
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        commands_tbl.set(
            "unregister",
            lua.create_function(move |lua, local_id: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Commands)?;
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                if let Some(old) = b.commands.remove(&full_id) {
                    let _ = lua.remove_registry_value(old.callback);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;
    }
    rs_tbl.set("commands", commands_tbl)?;

    // `rustudio.ui` (requires `ui`)
    let ui_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "register_panel",
            lua.create_function(
                move |lua, (local_id, opts, render_fn): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "panel id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::Ui)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let default_open = opts.get::<Option<bool>>("default_open")?.unwrap_or(false);
                    let dock = opts
                        .get::<Option<String>>("dock")?
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| matches!(s.as_str(), "center" | "bottom" | "left" | "right" | "float"))
                        .unwrap_or_else(|| "right".to_string());
                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(render_fn)?;
                    let meta = RegisteredPanel {
                        full_id: full_id.clone(),
                        local_id,
                        addon_id: b.addon_id.clone(),
                        addon_name: b.addon_name.clone(),
                        title,
                        default_open,
                        dock,
                    };
                    if let Some(old) = b.panels.insert(
                        full_id.clone(),
                        PanelSlot {
                            meta,
                            render_fn: key,
                            last_error: None,
                        },
                    ) {
                        let _ = lua.remove_registry_value(old.render_fn);
                    }
                    if default_open {
                        b.pending_default_open.push(full_id);
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "unregister_panel",
            lua.create_function(move |lua, local_id: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                if let Some(old) = b.panels.remove(&full_id) {
                    let _ = lua.remove_registry_value(old.render_fn);
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "open_panel",
            lua.create_function(move |_, local_id: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                let trimmed = local_id.trim();
                if trimmed.is_empty() {
                    return Ok(false);
                }
                let full_id = if trimmed.contains(':') {
                    trimmed.to_string()
                } else {
                    format!("{}:{trimmed}", b.addon_id)
                };
                b.pending_doc_commands.push(DocCommand::OpenPanel(full_id));
                Ok(true)
            })?,
        )?;
    }

    // Ribbon / toolbar buttons (`rustudio.ui.register_toolbar_button` & `rustudio.ribbon.register_button`)
    let register_toolbar_btn_fn = {
        let br = Rc::clone(bridge);
        lua.create_function(
            move |lua, (local_id, opts, callback): (String, Table, Option<Function>)| {
                let local_id = local_id.trim().to_string();
                if local_id.is_empty() {
                    return Err(LuaError::RuntimeError(
                        "toolbar button id must not be empty".into(),
                    ));
                }
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                let label = opts
                    .get::<Option<String>>("label")?
                    .or(opts.get::<Option<String>>("title")?)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| local_id.clone());
                let icon = opts
                    .get::<Option<String>>("icon")?
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "puzzle".to_string());
                let mut tabs = Vec::new();
                if let Some(t) = opts.get::<Option<String>>("tab")? {
                    let norm = t.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        tabs.push(norm);
                    }
                }
                if let Ok(Value::Table(tbl)) = opts.get::<Value>("tabs") {
                    for s in tbl.sequence_values::<String>() {
                        let norm = s?.trim().to_ascii_lowercase();
                        if !norm.is_empty() && !tabs.contains(&norm) {
                            tabs.push(norm);
                        }
                    }
                }
                if tabs.is_empty() {
                    tabs.push("home".to_string());
                }
                let tooltip = opts.get::<Option<String>>("tooltip")?.unwrap_or_default();
                let color = opts
                    .get::<Option<String>>("color")?
                    .and_then(|c| parse_hex_color32(&c));
                let active = opts.get::<Option<bool>>("active")?.unwrap_or(false);
                let enabled = opts.get::<Option<bool>>("enabled")?.unwrap_or(true);
                let panel_full_id = opts
                    .get::<Option<String>>("panel")?
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .map(|p| {
                        if p.contains(':') {
                            p
                        } else {
                            format!("{}:{p}", b.addon_id)
                        }
                    });
                let full_id = format!("{}:{local_id}", b.addon_id);
                let cb_key = match callback {
                    Some(f) => Some(lua.create_registry_value(f)?),
                    None => None,
                };
                let meta = RegisteredToolbarButton {
                    full_id: full_id.clone(),
                    local_id,
                    addon_id: b.addon_id.clone(),
                    addon_name: b.addon_name.clone(),
                    label,
                    icon,
                    tabs,
                    tooltip,
                    color,
                    active,
                    enabled,
                    panel_full_id,
                };
                if let Some(old) = b.toolbar_buttons.insert(
                    full_id,
                    ToolbarButtonSlot {
                        meta,
                        callback: cb_key,
                    },
                ) {
                    if let Some(old_cb) = old.callback {
                        let _ = lua.remove_registry_value(old_cb);
                    }
                }
                Ok(())
            },
        )?
    };
    let unregister_toolbar_btn_fn = {
        let br = Rc::clone(bridge);
        lua.create_function(move |lua, local_id: String| {
            let mut b = br.borrow_mut();
            require_cap(&b, Capability::Ui)?;
            let full_id = format!("{}:{}", b.addon_id, local_id.trim());
            if let Some(old) = b.toolbar_buttons.remove(&full_id) {
                if let Some(cb) = old.callback {
                    let _ = lua.remove_registry_value(cb);
                }
                Ok(true)
            } else {
                Ok(false)
            }
        })?
    };
    let set_toolbar_btn_state_fn = {
        let br = Rc::clone(bridge);
        lua.create_function(move |_, (local_id, opts): (String, Table)| {
            let mut b = br.borrow_mut();
            require_cap(&b, Capability::Ui)?;
            let full_id = format!("{}:{}", b.addon_id, local_id.trim());
            let Some(slot) = b.toolbar_buttons.get_mut(&full_id) else {
                return Ok(false);
            };
            if let Some(active) = opts.get::<Option<bool>>("active")? {
                slot.meta.active = active;
            }
            if let Some(enabled) = opts.get::<Option<bool>>("enabled")? {
                slot.meta.enabled = enabled;
            }
            if let Some(label) = opts
                .get::<Option<String>>("label")?
                .filter(|s| !s.trim().is_empty())
            {
                slot.meta.label = label;
            }
            if let Some(icon) = opts
                .get::<Option<String>>("icon")?
                .filter(|s| !s.trim().is_empty())
            {
                slot.meta.icon = icon;
            }
            if let Some(tooltip) = opts.get::<Option<String>>("tooltip")? {
                slot.meta.tooltip = tooltip;
            }
            if let Some(color) = opts.get::<Option<String>>("color")? {
                slot.meta.color = parse_hex_color32(&color);
            }
            Ok(true)
        })?
    };
    ui_tbl.set("register_toolbar_button", register_toolbar_btn_fn.clone())?;
    ui_tbl.set(
        "unregister_toolbar_button",
        unregister_toolbar_btn_fn.clone(),
    )?;
    ui_tbl.set(
        "set_toolbar_button_state",
        set_toolbar_btn_state_fn.clone(),
    )?;

    // Custom modal dialogs (`rustudio.ui.register_modal` / `open_modal` / `close_modal`)
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "register_modal",
            lua.create_function(
                move |lua, (local_id, opts, render_fn): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "modal id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::Ui)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let width = opts.get::<Option<f32>>("width")?.unwrap_or(440.0).clamp(260.0, 1200.0);
                    let height = opts.get::<Option<f32>>("height")?.unwrap_or(320.0).clamp(140.0, 900.0);
                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(render_fn)?;
                    let was_open = b.modals.get(&full_id).is_some_and(|s| s.open);
                    let slot = ModalSlot {
                        full_id: full_id.clone(),
                        title,
                        width,
                        height,
                        open: was_open,
                        render_fn: key,
                    };
                    if let Some(old) = b.modals.insert(full_id, slot) {
                        let _ = lua.remove_registry_value(old.render_fn);
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "open_modal",
            lua.create_function(move |_, local_id: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                if let Some(slot) = b.modals.get_mut(&full_id) {
                    slot.open = true;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        ui_tbl.set(
            "close_modal",
            lua.create_function(move |_, local_id: String| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                if let Some(slot) = b.modals.get_mut(&full_id) {
                    slot.open = false;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;
    }
    rs_tbl.set("ui", ui_tbl)?;

    let ribbon_tbl = lua.create_table()?;
    ribbon_tbl.set("register_button", register_toolbar_btn_fn)?;
    ribbon_tbl.set("unregister_button", unregister_toolbar_btn_fn)?;
    ribbon_tbl.set("set_button_state", set_toolbar_btn_state_fn)?;
    rs_tbl.set("ribbon", ribbon_tbl)?;

    // `rustudio.viewport` (3D viewport gizmos & world-space overlays, gated by `ui`)
    let vp_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        vp_tbl.set(
            "on_overlay",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                if let Some(old) = b.on_viewport_overlay.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_viewport_overlay = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    rs_tbl.set("viewport", vp_tbl)?;

    // `rustudio.editor` (Phase 2B: Script Editor extensions, gated by `script_editor.read` / `script_editor.edit`)
    let editor_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "on_key",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorEdit)?;
                if let Some(old) = b.on_script_key.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_script_key = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "on_change",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorRead)?;
                if let Some(old) = b.on_script_change.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_script_change = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "on_complete",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorRead)?;
                if let Some(old) = b.on_script_complete.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_script_complete = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "on_hover",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorRead)?;
                if let Some(old) = b.on_script_hover.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_script_hover = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "on_format",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorEdit)?;
                if let Some(old) = b.on_script_format.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_script_format = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "set_cursor_style",
            lua.create_function(move |_, style: Option<String>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::ScriptEditorEdit)?;
                b.editor_cursor_style = style.as_deref().and_then(EditorCursorStyle::parse);
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "set_status",
            lua.create_function(move |_, (text, color): (Option<String>, Option<String>)| {
                let mut b = br.borrow_mut();
                if !b.granted.contains(&Capability::ScriptEditorRead)
                    && !b.granted.contains(&Capability::ScriptEditorEdit)
                {
                    return require_cap(&b, Capability::ScriptEditorRead);
                }
                b.editor_selecting = false;
                b.editor_status = text.filter(|t| !t.is_empty()).map(|t| EditorStatusBadge {
                    text: t,
                    color: color.as_deref().and_then(parse_hex_color32),
                });
                Ok(())
            })?,
        )?;
    }
    // Custom `Tab::Script` replacement editor provider (`rustudio.editor.register_provider`)
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "register_provider",
            lua.create_function(
                move |lua, (local_id, opts, render_fn): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "script editor provider id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::Ui)?;
                    require_cap(&b, Capability::ScriptEditorEdit)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let active = opts.get::<Option<bool>>("active")?.unwrap_or(false);
                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(render_fn)?;
                    let slot = ScriptProviderSlot {
                        full_id: full_id.clone(),
                        title,
                        active,
                        render_fn: key,
                    };
                    if let Some(old) = b.script_providers.insert(full_id, slot) {
                        let _ = lua.remove_registry_value(old.render_fn);
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "set_provider_active",
            lua.create_function(move |_, (local_id, active): (String, bool)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Ui)?;
                require_cap(&b, Capability::ScriptEditorEdit)?;
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                if let Some(slot) = b.script_providers.get_mut(&full_id) {
                    slot.active = active;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        editor_tbl.set(
            "is_provider_active",
            lua.create_function(move |_, local_id: String| {
                let b = br.borrow();
                let full_id = format!("{}:{}", b.addon_id, local_id.trim());
                Ok(b.script_providers.get(&full_id).is_some_and(|s| s.active))
            })?,
        )?;
    }
    rs_tbl.set("editor", editor_tbl)?;

    // `rustudio.doc` (Phase 2C: curated read/write document bridge, gated by `doc.read` / `doc.write`)
    let doc_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "place_title",
            lua.create_function(move |_, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let title = b.doc_cell.borrow().meta.title.clone();
                Ok(title)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "cloud_info",
            lua.create_function(move |lua, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let cell = b.doc_cell.borrow();
                let Some(ref cloud) = cell.meta.cloud else {
                    return Ok(Value::Nil);
                };
                let tbl = lua.create_table()?;
                tbl.set("place_id", cloud.place_id)?;
                tbl.set("universe_id", cloud.universe_id)?;
                tbl.set("creator_id", cloud.creator_id)?;
                tbl.set("is_group", cloud.is_group)?;
                tbl.set("creator_name", cloud.creator_name.as_str())?;
                Ok(Value::Table(tbl))
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "root",
            lua.create_function(move |_, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let cell = b.doc_cell.borrow();
                Ok((!cell.meta.root_id.is_empty()).then(|| cell.meta.root_id.clone()))
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "get",
            lua.create_function(move |lua, id: String| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                match snap.nodes.get(&id) {
                    Some(node) => doc_node_to_lua(lua, node).map(Value::Table),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "children",
            lua.create_function(
                move |lua, (id, offset, limit): (Option<String>, Option<usize>, Option<usize>)| {
                    let b = br.borrow();
                    require_cap(&b, Capability::DocRead)?;
                    let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                    let target = id.as_deref().unwrap_or(snap.root_id.as_str());
                    let tbl = lua.create_table()?;
                    if let Some(node) = snap.nodes.get(target) {
                        let start = offset.unwrap_or(0).min(node.children_ids.len());
                        let end = match limit {
                            Some(lim) => start.saturating_add(lim).min(node.children_ids.len()),
                            None => node.children_ids.len(),
                        };
                        let mut out_idx = 1usize;
                        for cid in &node.children_ids[start..end] {
                            if let Some(ch) = snap.nodes.get(cid) {
                                tbl.set(out_idx, doc_node_to_lua(lua, ch)?)?;
                                out_idx += 1;
                            }
                        }
                    }
                    Ok(tbl)
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "descendants",
            lua.create_function(move |lua, id: Option<String>| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let target = id.as_deref().unwrap_or(snap.root_id.as_str());
                let tbl = lua.create_table()?;
                for (idx, node) in snap.descendants_of(target).into_iter().enumerate() {
                    tbl.set(idx + 1, doc_node_to_lua(lua, node)?)?;
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        let find_classes_fn = lua.create_function(
            move |lua, (class_arg, offset, limit): (Value, Option<usize>, Option<usize>)| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let mut wanted: Vec<String> = Vec::new();
                match class_arg {
                    Value::String(s) => wanted.push(s.to_str()?.to_string()),
                    Value::Table(tbl) => {
                        for s in tbl.sequence_values::<String>() {
                            wanted.push(s?);
                        }
                    }
                    _ => {
                        return Err(LuaError::RuntimeError(
                            "find_by_class expects a class name string or list of class names"
                                .into(),
                        ));
                    }
                }
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let tbl = lua.create_table()?;
                let skip = offset.unwrap_or(0);
                let max_out = limit.unwrap_or(usize::MAX);
                if max_out == 0 {
                    return Ok(tbl);
                }
                // Match against the small set of distinct class names present in the snapshot
                // instead of scanning every instance in the place with `is_a` reflection checks.
                let matching_classes: Vec<&str> = snap
                    .by_class
                    .keys()
                    .filter(|cls_key| {
                        wanted.iter().any(|w| {
                            cls_key.as_str() == w.as_str()
                                || rustudio_core::doc::is_a(cls_key, w)
                        })
                    })
                    .map(String::as_str)
                    .collect();

                if matching_classes.is_empty() {
                    return Ok(tbl);
                }
                if matching_classes.len() == 1 {
                    // Fast O(limit) path for concrete classes (e.g. Animation, Sound, Script):
                    // `by_class` entries are already stored in DFS pre-order.
                    if let Some(ids) = snap.by_class.get(matching_classes[0]) {
                        let start = skip.min(ids.len());
                        let end = start.saturating_add(max_out).min(ids.len());
                        let mut out_idx = 1usize;
                        for id in &ids[start..end] {
                            if let Some(node) = snap.nodes.get(id) {
                                tbl.set(out_idx, doc_node_to_lua(lua, node)?)?;
                                out_idx += 1;
                            }
                        }
                    }
                    return Ok(tbl);
                }

                // Multi-class path (e.g. BasePart or an array of classes): preserve DFS order
                // with O(1) HashSet class membership checks.
                let class_set: HashSet<&str> = matching_classes.into_iter().collect();
                let mut matched = 0usize;
                let mut out_idx = 1usize;
                for id in snap.order.iter() {
                    if out_idx - 1 >= max_out {
                        break;
                    }
                    if let Some(node) = snap.nodes.get(id) {
                        if class_set.contains(node.class.as_str()) {
                            if matched >= skip {
                                tbl.set(out_idx, doc_node_to_lua(lua, node)?)?;
                                out_idx += 1;
                            }
                            matched += 1;
                        }
                    }
                }
                Ok(tbl)
            },
        )?;
        doc_tbl.set("find_by_class", find_classes_fn.clone())?;
        doc_tbl.set("find_by_classes", find_classes_fn)?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "selection",
            lua.create_function(move |lua, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let cell = b.doc_cell.borrow();
                let tbl = lua.create_table()?;
                for (idx, id) in cell.meta.selection.iter().enumerate() {
                    tbl.set(idx + 1, id.as_str())?;
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "is_a",
            lua.create_function(move |_, (class_name, base_class): (String, String)| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                Ok(class_name == base_class
                    || rustudio_core::doc::is_a(&class_name, &base_class))
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "full_path",
            lua.create_function(move |lua, id: String| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                Ok(snap.nodes.get(&id).map(|n| n.full_path.clone()))
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "get_prop",
            lua.create_function(move |lua, (id, prop): (String, String)| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let Some(node) = snap.nodes.get(&id) else {
                    return Ok(Value::Nil);
                };
                if prop == "Name" {
                    return Ok(Value::String(lua.create_string(&node.name)?));
                }
                if prop == "ClassName" {
                    return Ok(Value::String(lua.create_string(&node.class)?));
                }
                if prop == "Source" {
                    return match &node.source {
                        Some(s) => Ok(Value::String(lua.create_string(s)?)),
                        None => Ok(Value::Nil),
                    };
                }
                match node.props.get(&prop) {
                    Some(v) => doc_value_to_lua(lua, v),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "properties",
            lua.create_function(move |lua, id: String| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let tbl = lua.create_table()?;
                if let Some(node) = snap.nodes.get(&id) {
                    for (k, v) in &node.props {
                        tbl.set(k.as_str(), doc_value_to_lua(lua, v)?)?;
                    }
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "get_attribute",
            lua.create_function(move |lua, (id, attr): (String, String)| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                match snap.nodes.get(&id).and_then(|n| n.attributes.get(&attr)) {
                    Some(v) => doc_value_to_lua(lua, v),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "attributes",
            lua.create_function(move |lua, id: String| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let tbl = lua.create_table()?;
                if let Some(node) = snap.nodes.get(&id) {
                    for (k, v) in &node.attributes {
                        tbl.set(k.as_str(), doc_value_to_lua(lua, v)?)?;
                    }
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "tags",
            lua.create_function(move |lua, id: String| {
                let b = br.borrow();
                require_cap(&b, Capability::DocRead)?;
                let snap = b.doc_cell.borrow_mut().ensure_snapshot_for_lua(lua);
                let tbl = lua.create_table()?;
                if let Some(node) = snap.nodes.get(&id) {
                    for (i, t) in node.tags.iter().enumerate() {
                        tbl.set(i + 1, t.as_str())?;
                    }
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "on_selection_changed",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocRead)?;
                if let Some(old) = b.on_selection_changed.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_selection_changed = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "on_place_opened",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocRead)?;
                if let Some(old) = b.on_place_opened.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_place_opened = Some(lua.create_registry_value(f)?);
                }
                Ok(())
            })?,
        )?;
    }
    // Write methods (`doc.write`)
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "set_selection",
            lua.create_function(move |_, ids: Table| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let mut out = Vec::new();
                for s in ids.sequence_values::<String>() {
                    out.push(s?);
                }
                b.pending_doc_commands.push(DocCommand::SetSelection(out));
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "open_script",
            lua.create_function(move |_, (ref_id, line): (String, Option<usize>)| {
                let mut b = br.borrow_mut();
                if !b.granted.contains(&Capability::DocRead)
                    && !b.granted.contains(&Capability::DocWrite)
                {
                    return require_cap(&b, Capability::DocRead);
                }
                b.pending_doc_commands
                    .push(DocCommand::OpenScript { ref_id, line });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "rename",
            lua.create_function(move |_, (ref_id, name): (String, String)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                b.pending_doc_commands
                    .push(DocCommand::Rename { ref_id, name });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "set_prop",
            lua.create_function(move |_, (ref_id, prop, val): (String, String, Value)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let Some(dv) = lua_to_doc_value(val)? else {
                    return Err(LuaError::RuntimeError(format!(
                        "unsupported property value for {prop:?}"
                    )));
                };
                b.pending_doc_commands.push(DocCommand::SetProp {
                    ref_id,
                    prop,
                    value: dv,
                });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "batch_set_props",
            lua.create_function(move |_, (label, edits_tbl): (String, Table)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let mut edits = Vec::new();
                for entry in edits_tbl.sequence_values::<Table>() {
                    let row = entry?;
                    let ref_id: String = row.get("id")?;
                    let prop: String = row.get("prop")?;
                    let val: Value = row.get("value")?;
                    let Some(dv) = lua_to_doc_value(val)? else {
                        return Err(LuaError::RuntimeError(format!(
                            "unsupported property value for {prop:?}"
                        )));
                    };
                    edits.push((ref_id, prop, dv));
                }
                if !edits.is_empty() {
                    b.pending_doc_commands
                        .push(DocCommand::BatchSetProps { label, edits });
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "set_attribute",
            lua.create_function(move |_, (ref_id, name, val): (String, String, Value)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let value = match val {
                    Value::Nil => None,
                    other => Some(lua_to_doc_value(other)?.ok_or_else(|| {
                        LuaError::RuntimeError(format!("unsupported attribute value for {name:?}"))
                    })?),
                };
                b.pending_doc_commands.push(DocCommand::SetAttribute {
                    ref_id,
                    name,
                    value,
                });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "add_tag",
            lua.create_function(move |_, (ref_id, tag): (String, String)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                b.pending_doc_commands
                    .push(DocCommand::AddTag { ref_id, tag });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "remove_tag",
            lua.create_function(move |_, (ref_id, tag): (String, String)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                b.pending_doc_commands
                    .push(DocCommand::RemoveTag { ref_id, tag });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "create",
            lua.create_function(
                move |_, (class, parent_id, name): (String, String, Option<String>)| {
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::DocWrite)?;
                    b.pending_doc_commands.push(DocCommand::Create {
                        class,
                        parent_id,
                        name,
                    });
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "reparent",
            lua.create_function(move |_, (ids, new_parent_id): (Table, String)| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let mut ref_ids = Vec::new();
                for s in ids.sequence_values::<String>() {
                    ref_ids.push(s?);
                }
                b.pending_doc_commands.push(DocCommand::Reparent {
                    ref_ids,
                    new_parent_id,
                });
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        doc_tbl.set(
            "delete",
            lua.create_function(move |_, ids: Table| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocWrite)?;
                let mut ref_ids = Vec::new();
                for s in ids.sequence_values::<String>() {
                    ref_ids.push(s?);
                }
                b.pending_doc_commands.push(DocCommand::Delete { ref_ids });
                Ok(())
            })?,
        )?;
    }
    rs_tbl.set("doc", doc_tbl)?;

    // `rustudio.http` (non-blocking outbound HTTP(S) gated by `http` + `permissions.http_domains`)
    let http_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        http_tbl.set(
            "request",
            lua.create_function(move |_, opts: Table| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Http)?;
                if b.pending_http.len() >= MAX_CONCURRENT_HTTP {
                    return Err(LuaError::RuntimeError(format!(
                        "too many concurrent HTTP requests (limit {MAX_CONCURRENT_HTTP})"
                    )));
                }
                let url: String = opts.get("url")?;
                let host = extract_http_url_host(&url).ok_or_else(|| {
                    LuaError::RuntimeError(format!(
                        "invalid HTTP(S) url {url:?}: expected http:// or https://"
                    ))
                })?;
                if !is_http_host_allowed(&host, &b.http_domains) {
                    return Err(LuaError::RuntimeError(format!(
                        "HTTP host {host:?} is not allowlisted in permissions.http_domains"
                    )));
                }
                let method = opts
                    .get::<Option<String>>("method")?
                    .unwrap_or_else(|| "GET".to_string())
                    .trim()
                    .to_ascii_uppercase();
                if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
                    return Err(LuaError::RuntimeError(format!(
                        "unsupported HTTP method {method:?}"
                    )));
                }
                let body = opts
                    .get::<Option<mlua::LuaString>>("body")?
                    .map(|s| s.as_bytes().to_vec());
                let mut headers: Vec<(String, String)> = Vec::new();
                if let Some(hdr_tbl) = opts.get::<Option<Table>>("headers")? {
                    for pair in hdr_tbl.pairs::<String, String>() {
                        let (k, v) = pair?;
                        if !k.trim().is_empty() {
                            headers.push((k, v));
                        }
                    }
                }
                let timeout_ms = opts
                    .get::<Option<u64>>("timeout_ms")?
                    .unwrap_or(15_000)
                    .clamp(500, 120_000);
                let auth_mode = opts
                    .get::<Option<String>>("auth")?
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                let use_roblox_auth = match auth_mode.as_str() {
                    "" | "none" => false,
                    "roblox" => {
                        require_cap(&b, Capability::RobloxAuth)?;
                        if !is_roblox_https_url_for_addon(&url) {
                            return Err(LuaError::RuntimeError(format!(
                                "auth = \"roblox\" is only allowed for https://*.roblox.com URLs (got {url:?})"
                            )));
                        }
                        true
                    }
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "unsupported HTTP auth mode {other:?} (expected \"roblox\" or nil)"
                        )));
                    }
                };
                let req_id = b.next_http_id;
                b.next_http_id = b.next_http_id.wrapping_add(1).max(1);
                let rx = if use_roblox_auth {
                    #[cfg(not(target_arch = "wasm32"))]
                    let client = b.roblox_auth.borrow().client.clone();
                    let allowed_domains = b.http_domains.clone();
                    spawn_addon_roblox_http_request(
                        method,
                        url,
                        body,
                        headers,
                        timeout_ms,
                        #[cfg(not(target_arch = "wasm32"))]
                        client,
                        allowed_domains,
                    )
                } else {
                    spawn_addon_http_request(method, url, body, headers, timeout_ms)
                };
                b.pending_http.insert(req_id, rx);
                Ok(req_id)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        http_tbl.set(
            "roblox_auth_status",
            lua.create_function(move |lua, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::RobloxAuth)?;
                let auth = b.roblox_auth.borrow();
                let tbl = lua.create_table()?;
                tbl.set("signed_in", auth.signed_in)?;
                if auth.signed_in {
                    if let Some(uid) = auth.user_id {
                        tbl.set("user_id", uid)?;
                    }
                    if !auth.username.is_empty() {
                        tbl.set("username", auth.username.as_str())?;
                    }
                    if !auth.display_name.is_empty() {
                        tbl.set("display_name", auth.display_name.as_str())?;
                    }
                }
                Ok(tbl)
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        http_tbl.set(
            "poll",
            lua.create_function(move |lua, req_id: u64| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Http)?;
                let Some(rx) = b.pending_http.get(&req_id) else {
                    return Ok(Value::Nil);
                };
                match rx.try_recv() {
                    Ok(resp) => {
                        b.pending_http.remove(&req_id);
                        let tbl = lua.create_table()?;
                        tbl.set("ok", resp.ok)?;
                        tbl.set("status", resp.status)?;
                        tbl.set("body", lua.create_string(&resp.body)?)?;
                        let hdrs = lua.create_table()?;
                        for (k, v) in resp.headers {
                            hdrs.set(k, v)?;
                        }
                        tbl.set("headers", hdrs)?;
                        if let Some(err) = resp.error {
                            tbl.set("error", err)?;
                        }
                        Ok(Value::Table(tbl))
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => Ok(Value::Nil),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        b.pending_http.remove(&req_id);
                        let tbl = lua.create_table()?;
                        tbl.set("ok", false)?;
                        tbl.set("status", 0)?;
                        tbl.set("body", "")?;
                        tbl.set("headers", lua.create_table()?)?;
                        tbl.set("error", "request worker exited unexpectedly")?;
                        Ok(Value::Table(tbl))
                    }
                }
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        http_tbl.set(
            "cancel",
            lua.create_function(move |_, req_id: u64| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::Http)?;
                Ok(b.pending_http.remove(&req_id).is_some())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        http_tbl.set(
            "allowed_domains",
            lua.create_function(move |lua, ()| {
                let b = br.borrow();
                require_cap(&b, Capability::Http)?;
                let tbl = lua.create_table()?;
                for (i, d) in b.http_domains.iter().enumerate() {
                    tbl.set(i + 1, d.as_str())?;
                }
                Ok(tbl)
            })?,
        )?;
    }
    http_tbl.set(
        "json_encode",
        lua.create_function(|_, val: Value| {
            let jv = lua_to_json(val, 0)?;
            serde_json::to_string(&jv)
                .map_err(|e| LuaError::RuntimeError(format!("json_encode failed: {e}")))
        })?,
    )?;
    http_tbl.set(
        "json_decode",
        lua.create_function(|lua, raw: String| {
            let jv: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|e| LuaError::RuntimeError(format!("json_decode failed: {e}")))?;
            json_to_lua(lua, &jv)
        })?,
    )?;
    http_tbl.set(
        "base64_encode",
        lua.create_function(|_, raw: mlua::LuaString| {
            Ok(encode_base64_bytes(raw.as_bytes().as_ref()))
        })?,
    )?;
    http_tbl.set(
        "gunzip",
        lua.create_function(|lua, raw: mlua::LuaString| {
            let bytes = raw.as_bytes();
            if bytes.starts_with(&[0x1f, 0x8b]) {
                use std::io::Read;
                let mut out = Vec::new();
                let mut dec = flate2::read::GzDecoder::new(bytes.as_ref());
                dec.take((MAX_HTTP_BODY_BYTES as u64) + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| LuaError::RuntimeError(format!("gunzip failed: {e}")))?;
                if out.len() > MAX_HTTP_BODY_BYTES {
                    return Err(LuaError::RuntimeError(
                        "gunzip output exceeded size limit".into(),
                    ));
                }
                lua.create_string(&out)
            } else {
                lua.create_string(bytes.as_ref())
            }
        })?,
    )?;
    rs_tbl.set("http", http_tbl)?;

    // `rustudio.explorer` (Explorer row badges & context-menu contributions)
    let explorer_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        explorer_tbl.set(
            "set_badges",
            lua.create_function(move |_, map_tbl: Table| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocRead)?;
                let parsed = parse_explorer_badge_map(&map_tbl)?;
                if b.explorer_badges != parsed {
                    b.explorer_badges = parsed;
                    super::bump_explorer_decor_rev();
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        explorer_tbl.set(
            "clear_badges",
            lua.create_function(move |_, ()| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocRead)?;
                if !b.explorer_badges.is_empty() {
                    b.explorer_badges.clear();
                    super::bump_explorer_decor_rev();
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        explorer_tbl.set(
            "on_badges",
            lua.create_function(move |lua, func: Option<Function>| {
                let mut b = br.borrow_mut();
                require_cap(&b, Capability::DocRead)?;
                if let Some(old) = b.on_explorer_badges.take() {
                    let _ = lua.remove_registry_value(old);
                }
                if let Some(f) = func {
                    b.on_explorer_badges = Some(lua.create_registry_value(f)?);
                } else if !b.explorer_badges.is_empty() {
                    b.explorer_badges.clear();
                    super::bump_explorer_decor_rev();
                }
                Ok(())
            })?,
        )?;
    }
    {
        let br = Rc::clone(bridge);
        explorer_tbl.set(
            "register_context_action",
            lua.create_function(
                move |lua, (local_id, opts, callback): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "context action id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::DocRead)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let class_filters = parse_class_filters(&opts)?;
                    let min_selection = opts.get::<Option<usize>>("min_selection")?.unwrap_or(1);
                    let max_selection = opts.get::<Option<usize>>("max_selection")?;
                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(callback)?;
                    let meta = ExplorerContextAction {
                        full_id: full_id.clone(),
                        local_id,
                        addon_id: b.addon_id.clone(),
                        addon_name: b.addon_name.clone(),
                        title,
                        class_filters,
                        min_selection,
                        max_selection,
                    };
                    if let Some(old) = b.explorer_actions.insert(
                        full_id,
                        ExplorerActionSlot {
                            meta,
                            callback: key,
                        },
                    ) {
                        let _ = lua.remove_registry_value(old.callback);
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    rs_tbl.set("explorer", explorer_tbl)?;

    // `rustudio.properties` (Custom collapsible Properties inspector sections)
    let props_tbl = lua.create_table()?;
    {
        let br = Rc::clone(bridge);
        props_tbl.set(
            "register_section",
            lua.create_function(
                move |lua, (local_id, opts, render_fn): (String, Table, Function)| {
                    let local_id = local_id.trim().to_string();
                    if local_id.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "properties section id must not be empty".into(),
                        ));
                    }
                    let mut b = br.borrow_mut();
                    require_cap(&b, Capability::Ui)?;
                    require_cap(&b, Capability::DocRead)?;
                    let title = opts
                        .get::<Option<String>>("title")?
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| local_id.clone());
                    let class_filters = parse_class_filters(&opts)?;
                    let default_open = opts.get::<Option<bool>>("default_open")?.unwrap_or(true);
                    let full_id = format!("{}:{local_id}", b.addon_id);
                    let key = lua.create_registry_value(render_fn)?;
                    let meta = PropertiesSection {
                        full_id: full_id.clone(),
                        local_id,
                        addon_id: b.addon_id.clone(),
                        addon_name: b.addon_name.clone(),
                        title,
                        class_filters,
                        default_open,
                    };
                    if let Some(old) = b.properties_sections.insert(
                        full_id,
                        PropertiesSectionSlot {
                            meta,
                            render_fn: key,
                        },
                    ) {
                        let _ = lua.remove_registry_value(old.render_fn);
                    }
                    super::bump_explorer_decor_rev();
                    Ok(())
                },
            )?,
        )?;
    }
    rs_tbl.set("properties", props_tbl)?;

    // Metatable for live dynamic `rustudio.theme` ("dark" | "light").
    let mt = lua.create_table()?;
    mt.set(
        "__index",
        lua.create_function(|lua, (_tbl, key): (Value, String)| {
            if key == "theme" {
                let mode = match theme::appearance() {
                    theme::Appearance::Dark => "dark",
                    theme::Appearance::Light => "light",
                };
                return Ok(Value::String(lua.create_string(mode)?));
            }
            Ok(Value::Nil)
        })?,
    )?;
    rs_tbl.set_metatable(Some(mt))?;

    globals.set("rustudio", rs_tbl)?;
    Ok(())
}

fn require_cap(bridge: &AddonBridge, cap: Capability) -> LuaResult<()> {
    if bridge.granted.contains(&cap) {
        Ok(())
    } else {
        Err(LuaError::RuntimeError(format!(
            "addon {:?} lacks required capability {:?}",
            bridge.addon_id,
            cap.id()
        )))
    }
}

fn install_sandboxed_require(
    lua: &Lua,
    addon: &LoadedAddon,
    rt_files: &AddonRuntimeFiles,
) -> LuaResult<()> {
    let addon_id = addon.manifest.id.clone();
    let entry_dir = parent_dir(&rt_files.entry_path).to_string();
    let modules = rt_files.modules.clone();
    let cache: Rc<RefCell<HashMap<String, RegistryKey>>> = Rc::new(RefCell::new(HashMap::new()));
    let loading: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));

    let req_fn = lua.create_function(move |lua, spec: String| {
        let resolved = resolve_module_path(&entry_dir, &spec, &modules).ok_or_else(|| {
            LuaError::RuntimeError(format!(
                "addon {addon_id:?}: module {spec:?} not found in addon package"
            ))
        })?;
        if let Some(key) = cache.borrow().get(&resolved) {
            return lua.registry_value::<Value>(key);
        }
        if !loading.borrow_mut().insert(resolved.clone()) {
            return Err(LuaError::RuntimeError(format!(
                "addon {addon_id:?}: circular require({resolved:?})"
            )));
        }
        let src = modules[&resolved].clone();
        let chunk_name = format!("@{addon_id}:{resolved}");
        let eval_res: LuaResult<Value> = lua.load(&src).set_name(&chunk_name).eval();
        loading.borrow_mut().remove(&resolved);
        let val = eval_res?;
        let key = lua.create_registry_value(val.clone())?;
        cache.borrow_mut().insert(resolved, key);
        Ok(val)
    })?;

    lua.globals().set("require", req_fn)?;
    Ok(())
}

fn parent_dir(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

fn resolve_module_path(
    base_dir: &str,
    spec: &str,
    modules: &BTreeMap<String, String>,
) -> Option<String> {
    let raw = spec.trim().replace('\\', "/");
    if raw.is_empty() || raw.starts_with('/') {
        return None;
    }

    let mut candidates = Vec::new();
    // 1. Relative to entry directory when prefixed with `./` or `../`, or as first probe.
    if !base_dir.is_empty() {
        if let Some(norm) = normalize_rel_path(&format!("{base_dir}/{raw}")) {
            candidates.push(norm);
        }
    }
    // 2. Relative to addon root.
    if let Some(norm) = normalize_rel_path(&raw) {
        if !candidates.contains(&norm) {
            candidates.push(norm);
        }
    }

    for base in candidates {
        for suffix in ["", ".luau", ".lua", "/init.luau", "/init.lua"] {
            let probe = format!("{base}{suffix}");
            if modules.contains_key(&probe) {
                return Some(probe);
            }
        }
    }
    None
}

fn normalize_rel_path(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

// ------------------------------------------------------------------ Safe `egui::Ui` builder userdata

struct UiNestingDepth(u32);

fn invoke_ui_callback(lua: &Lua, ui: &mut egui::Ui, func: &Function) -> LuaResult<()> {
    lua.scope(|scope| {
        let ud = scope.create_any_userdata_ref_mut(ui)?;
        func.call::<()>(ud)
    })
}

fn with_nested_ui(
    lua: &Lua,
    f: impl FnOnce() -> Option<LuaError>,
) -> LuaResult<()> {
    {
        let Some(cell) = lua.app_data_ref::<RefCell<UiNestingDepth>>() else {
            return Err(LuaError::RuntimeError("UI state unavailable".into()));
        };
        let mut depth = cell.borrow_mut();
        if depth.0 >= MAX_UI_NESTING {
            return Err(LuaError::RuntimeError(format!(
                "UI layout nesting limit ({MAX_UI_NESTING}) exceeded"
            )));
        }
        depth.0 += 1;
    }
    let inner_err = f();
    if let Some(cell) = lua.app_data_ref::<RefCell<UiNestingDepth>>() {
        let mut depth = cell.borrow_mut();
        depth.0 = depth.0.saturating_sub(1);
    }
    match inner_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn register_egui_ui_type(lua: &Lua) -> LuaResult<()> {
    lua.register_userdata_type::<egui::Ui>(|reg| {
        reg.add_method("available_width", |_, ui, ()| Ok(ui.available_width()));
        reg.add_method("available_height", |_, ui, ()| Ok(ui.available_height()));
        reg.add_method_mut("request_repaint", |_, ui, ms: Option<u64>| {
            let delay = ms.unwrap_or(150).clamp(50, 5000);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(delay));
            Ok(())
        });
        reg.add_method_mut("label", |_, ui, text: String| {
            ui.label(text);
            Ok(())
        });
        reg.add_method_mut("heading", |_, ui, text: String| {
            ui.heading(text);
            Ok(())
        });
        reg.add_method_mut("small", |_, ui, text: String| {
            ui.label(RichText::new(text).small().color(theme::text_dim()));
            Ok(())
        });
        reg.add_method_mut("monospace", |_, ui, text: String| {
            ui.label(RichText::new(text).monospace());
            Ok(())
        });
        reg.add_method_mut("button", |_, ui, label: String| {
            Ok(ui.button(label).clicked())
        });
        reg.add_method_mut("small_button", |_, ui, label: String| {
            Ok(ui.small_button(label).clicked())
        });
        reg.add_method_mut("checkbox", |_, ui, (label, mut val): (String, bool)| {
            ui.checkbox(&mut val, label);
            Ok(val)
        });
        reg.add_method_mut(
            "text_edit",
            |_, ui, (mut val, hint): (String, Option<String>)| {
                let mut edit = egui::TextEdit::singleline(&mut val);
                if let Some(h) = hint {
                    edit = edit.hint_text(h);
                }
                ui.add(edit);
                Ok(val)
            },
        );
        reg.add_method_mut(
            "slider",
            |_, ui, (mut val, min, max): (f64, f64, f64)| {
                if !val.is_finite() || !min.is_finite() || !max.is_finite() {
                    return Err(LuaError::RuntimeError(
                        "ui:slider arguments must be finite numbers".into(),
                    ));
                }
                let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
                ui.add(egui::Slider::new(&mut val, lo..=hi));
                Ok(val)
            },
        );
        reg.add_method_mut("separator", |_, ui, ()| {
            ui.separator();
            Ok(())
        });
        reg.add_method_mut("space", |_, ui, px: f32| {
            if px.is_finite() {
                ui.add_space(px.clamp(0.0, 200.0));
            }
            Ok(())
        });
        reg.add_method_mut("add_space", |_, ui, px: f32| {
            if px.is_finite() {
                ui.add_space(px.clamp(0.0, 200.0));
            }
            Ok(())
        });
        reg.add_method("available_width", |_, ui, ()| Ok(ui.available_width()));
        reg.add_method("available_height", |_, ui, ()| Ok(ui.available_height()));
        reg.add_method_mut("horizontal", |lua, ui, func: Function| {
            with_nested_ui(lua, || {
                let mut err = None;
                ui.horizontal(|child| {
                    if let Err(e) = invoke_ui_callback(lua, child, &func) {
                        err = Some(e);
                    }
                });
                err
            })
        });
        reg.add_method_mut("horizontal_top", |lua, ui, func: Function| {
            with_nested_ui(lua, || {
                let mut err = None;
                ui.horizontal_top(|child| {
                    if let Err(e) = invoke_ui_callback(lua, child, &func) {
                        err = Some(e);
                    }
                });
                err
            })
        });
        reg.add_method_mut("allocate_ui", |lua, ui, (w, h, func): (f32, f32, Function)| {
            let cw = if w.is_finite() && w > 0.0 {
                w.clamp(24.0, 4096.0)
            } else {
                ui.available_width().max(24.0)
            };
            let ch = if h.is_finite() && h > 0.0 {
                h.clamp(24.0, 4096.0)
            } else {
                ui.available_height().max(24.0)
            };
            with_nested_ui(lua, || {
                let mut err = None;
                ui.allocate_ui_with_layout(
                    egui::vec2(cw, ch),
                    egui::Layout::top_down(egui::Align::Min),
                    |child| {
                        child.set_max_width(cw);
                        if let Err(e) = invoke_ui_callback(lua, child, &func) {
                            err = Some(e);
                        }
                    },
                );
                err
            })
        });
        reg.add_method_mut("horizontal_wrapped", |lua, ui, func: Function| {
            with_nested_ui(lua, || {
                let mut err = None;
                ui.horizontal_wrapped(|child| {
                    if let Err(e) = invoke_ui_callback(lua, child, &func) {
                        err = Some(e);
                    }
                });
                err
            })
        });
        reg.add_method_mut("vertical", |lua, ui, func: Function| {
            with_nested_ui(lua, || {
                let mut err = None;
                ui.vertical(|child| {
                    if let Err(e) = invoke_ui_callback(lua, child, &func) {
                        err = Some(e);
                    }
                });
                err
            })
        });
        reg.add_method_mut(
            "collapsing",
            |lua, ui, (title, func): (String, Function)| {
                with_nested_ui(lua, || {
                    let mut err = None;
                    ui.collapsing(title, |child| {
                        if let Err(e) = invoke_ui_callback(lua, child, &func) {
                            err = Some(e);
                        }
                    });
                    err
                })
            },
        );
        reg.add_method_mut("scroll", |lua, ui, (id, func): (String, Function)| {
            with_nested_ui(lua, || {
                let mut err = None;
                egui::ScrollArea::vertical()
                    .id_salt(id)
                    .show(ui, |child| {
                        if let Err(e) = invoke_ui_callback(lua, child, &func) {
                            err = Some(e);
                        }
                    });
                err
            })
        });
        reg.add_method_mut(
            "colored_label",
            |_, ui, (text, color): (String, Option<String>)| {
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::text);
                ui.label(RichText::new(text).color(col));
                Ok(())
            },
        );
        reg.add_method_mut(
            "selectable",
            |_, ui, (selected, label): (bool, String)| Ok(ui.selectable_label(selected, label).clicked()),
        );
        reg.add_method_mut("pill", |_, ui, (label, color): (String, Option<String>)| {
            let tint = color
                .as_deref()
                .and_then(parse_hex_color32)
                .unwrap_or_else(theme::select);
            let font = egui::FontId::proportional(10.5);
            let sz = ui.fonts_mut(|f| f.layout_no_wrap(label.clone(), font.clone(), tint).size());
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(sz.x + 10.0, (sz.y + 4.0).max(16.0)),
                egui::Sense::hover(),
            );
            let p = ui.painter();
            p.rect_filled(rect, 3.0, tint.gamma_multiply(0.18));
            p.rect_stroke(
                rect,
                3.0,
                Stroke::new(0.8, tint.gamma_multiply(0.45)),
                egui::StrokeKind::Inside,
            );
            p.text(rect.center(), egui::Align2::CENTER_CENTER, label, font, tint);
            Ok(())
        });
        reg.add_method_mut(
            "icon",
            |_, ui, (name, size, color): (String, Option<f32>, Option<String>)| {
                let sz = size.unwrap_or(14.0).clamp(8.0, 48.0);
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::text);
                let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(sz), egui::Sense::hover());
                let has_tabler = ui.ctx().fonts(|f| {
                    f.definitions()
                        .families
                        .contains_key(&egui::FontFamily::Name("tabler".into()))
                });
                if has_tabler {
                    ti::paint(ui.painter(), rect, &name, col);
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "combo",
            |lua, ui, (id, current, options): (String, Value, Table)| {
                let mut opts = Vec::new();
                for v in options.sequence_values::<String>() {
                    opts.push(v?);
                }
                if opts.is_empty() {
                    return Ok(current);
                }
                let (is_string_mode, mut selected) = match &current {
                    Value::String(s) => {
                        let cur = s.to_str()?;
                        let idx = opts
                            .iter()
                            .position(|o| o == cur.as_ref())
                            .map(|i| i + 1)
                            .unwrap_or(1);
                        (true, idx)
                    }
                    Value::Integer(n) => (false, (*n).max(1) as usize),
                    Value::Number(f) => (false, (*f).max(1.0) as usize),
                    _ => {
                        return Err(LuaError::RuntimeError(
                            "ui:combo current selection must be a string or 1-based index".into(),
                        ));
                    }
                };
                selected = selected.clamp(1, opts.len());
                let cur_label = opts[selected - 1].clone();
                egui::ComboBox::from_id_salt(("addon_combo", id))
                    .selected_text(cur_label)
                    .show_ui(ui, |ui| {
                        for (idx, opt) in opts.iter().enumerate() {
                            let one = idx + 1;
                            if ui.selectable_label(selected == one, opt).clicked() {
                                selected = one;
                            }
                        }
                    });
                if is_string_mode {
                    Ok(Value::String(lua.create_string(&opts[selected - 1])?))
                } else {
                    Ok(Value::Integer(selected as mlua::Integer))
                }
            },
        );
        reg.add_method_mut(
            "tree_node",
            |lua, ui, (id, title, arg3, arg4): (String, String, Value, Option<Function>)| {
                let (default_open, func) = match (arg3, arg4) {
                    (Value::Function(f), None) => (false, f),
                    (Value::Boolean(open), Some(f)) => (open, f),
                    _ => {
                        return Err(LuaError::RuntimeError(
                            "ui:tree_node expects (id, title, fn) or (id, title, default_open, fn)"
                                .into(),
                        ));
                    }
                };
                with_nested_ui(lua, || {
                    let mut err = None;
                    egui::CollapsingHeader::new(title)
                        .id_salt(("addon_tree", id))
                        .default_open(default_open)
                        .show(ui, |child| {
                            if let Err(e) = invoke_ui_callback(lua, child, &func) {
                                err = Some(e);
                            }
                        });
                    err
                })
            },
        );
        reg.add_method_mut(
            "code_edit",
            |_, ui, (mut val, hint, rows): (String, Option<String>, Option<usize>)| {
                let mut edit = egui::TextEdit::multiline(&mut val)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(rows.unwrap_or(4).clamp(1, 200));
                if let Some(h) = hint {
                    edit = edit.hint_text(h);
                }
                ui.add(edit);
                Ok(val)
            },
        );
        reg.add_method_mut(
            "color_picker",
            |_, ui, (label, hex): (Option<String>, String)| {
                let c = parse_hex_color32(&hex).unwrap_or(egui::Color32::WHITE);
                let mut srgb = [c.r(), c.g(), c.b()];
                ui.horizontal(|ui| {
                    if let Some(lbl) = label.filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(lbl).small());
                    }
                    egui::color_picker::color_edit_button_srgb(ui, &mut srgb);
                });
                Ok(format!("#{:02x}{:02x}{:02x}", srgb[0], srgb[1], srgb[2]))
            },
        );
        reg.add_method_mut(
            "color_swatch",
            |_, ui, (hex, size, selected): (String, Option<f32>, Option<bool>)| {
                let sz = size.unwrap_or(18.0).clamp(10.0, 64.0);
                let col = parse_hex_color32(&hex).unwrap_or(egui::Color32::WHITE);
                let (rect, resp) =
                    ui.allocate_exact_size(egui::Vec2::splat(sz), egui::Sense::click());
                let p = ui.painter();
                p.rect_filled(rect, 3.0, col);
                let stroke = if selected.unwrap_or(false) {
                    Stroke::new(2.0, egui::Color32::WHITE)
                } else if resp.hovered() {
                    Stroke::new(1.5, theme::select())
                } else {
                    Stroke::new(1.0, theme::divider())
                };
                p.rect_stroke(rect, 3.0, stroke, egui::StrokeKind::Inside);
                Ok(resp.clicked())
            },
        );
        reg.add_method_mut(
            "drag_value",
            |_, ui, (mut val, speed, min, max): (f64, Option<f64>, Option<f64>, Option<f64>)| {
                if !val.is_finite() {
                    val = 0.0;
                }
                let mut dv = egui::DragValue::new(&mut val)
                    .speed(speed.unwrap_or(0.1).abs().clamp(0.0001, 1000.0));
                if let (Some(lo), Some(hi)) = (min, max) {
                    if lo.is_finite() && hi.is_finite() {
                        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                        dv = dv.range(a..=b);
                    }
                }
                ui.add(dv);
                Ok(val)
            },
        );
        reg.add_method_mut(
            "progress_bar",
            |_, ui, (fraction, text): (f32, Option<String>)| {
                let f = if fraction.is_finite() {
                    fraction.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let mut pb = egui::ProgressBar::new(f).desired_width(ui.available_width());
                if let Some(t) = text {
                    pb = pb.text(t);
                }
                ui.add(pb);
                Ok(())
            },
        );
        reg.add_method_mut("frame", |lua, ui, (opts, func): (Table, Function)| {
            let fill = opts
                .get::<Option<String>>("fill")?
                .and_then(|c| parse_hex_color32(&c))
                .unwrap_or_else(theme::panel_dark);
            let stroke_col = opts
                .get::<Option<String>>("stroke")?
                .and_then(|c| parse_hex_color32(&c))
                .unwrap_or_else(theme::divider);
            let rounding = opts.get::<Option<f32>>("rounding")?.unwrap_or(4.0).clamp(0.0, 24.0) as u8;
            let pad = opts.get::<Option<i8>>("padding")?.unwrap_or(8).clamp(0, 32);
            with_nested_ui(lua, || {
                let mut err = None;
                egui::Frame::new()
                    .fill(fill)
                    .stroke(Stroke::new(1.0, stroke_col))
                    .corner_radius(CornerRadius::same(rounding))
                    .inner_margin(Margin::same(pad))
                    .show(ui, |child| {
                        if let Err(e) = invoke_ui_callback(lua, child, &func) {
                            err = Some(e);
                        }
                    });
                err
            })
        });
        reg.add_method_mut(
            "image_rgba",
            |lua,
             ui,
             (key, disp_w, disp_h, tex_w, tex_h, rgba, nearest): (
                String,
                f32,
                f32,
                usize,
                usize,
                mlua::LuaString,
                Option<bool>,
            )| {
                let tex_id = upload_addon_rgba_texture(
                    lua,
                    ui.ctx(),
                    &key,
                    tex_w,
                    tex_h,
                    rgba.as_bytes().as_ref(),
                    nearest.unwrap_or(true),
                )?;
                let w = disp_w.clamp(8.0, 2048.0);
                let h = disp_h.clamp(8.0, 2048.0);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                ui.painter().image(tex_id, rect, uv, egui::Color32::WHITE);
                ui.painter().rect_stroke(
                    rect,
                    3.0,
                    Stroke::new(1.0, theme::divider()),
                    egui::StrokeKind::Inside,
                );
                Ok(resp.hovered())
            },
        );
        reg.add_method_mut(
            "table",
            |lua, ui, (id, headers, func): (String, Table, Function)| {
                let mut hdrs = Vec::new();
                for h in headers.sequence_values::<String>() {
                    hdrs.push(h?);
                }
                with_nested_ui(lua, || {
                    let mut err = None;
                    egui::Grid::new(("addon_table", id))
                        .striped(true)
                        .min_col_width(48.0)
                        .spacing(egui::vec2(10.0, 4.0))
                        .show(ui, |grid_ui| {
                            if !hdrs.is_empty() {
                                for h in &hdrs {
                                    grid_ui.label(
                                        RichText::new(h).small().strong().color(theme::text_dim()),
                                    );
                                }
                                grid_ui.end_row();
                            }
                            let ui_cell = RefCell::new(grid_ui);
                            let res = lua.scope(|scope| {
                                let tbl = lua.create_table()?;
                                let row_fn = scope.create_function(
                                    |_, (_self, cells): (Value, Table)| {
                                        let mut grid = ui_cell.borrow_mut();
                                        for val in cells.sequence_values::<Value>() {
                                            match val? {
                                                Value::String(s) => {
                                                    grid.label(
                                                        RichText::new(s.to_str()?.as_ref()).small(),
                                                    );
                                                }
                                                Value::Table(cell) => {
                                                    let txt = cell
                                                        .get::<Option<String>>("text")?
                                                        .unwrap_or_default();
                                                    let col = cell
                                                        .get::<Option<String>>("color")?
                                                        .and_then(|c| parse_hex_color32(&c));
                                                    let mono = cell
                                                        .get::<Option<bool>>("monospace")?
                                                        .unwrap_or(false);
                                                    let mut rt = RichText::new(txt).small();
                                                    if let Some(c) = col {
                                                        rt = rt.color(c);
                                                    }
                                                    if mono {
                                                        rt = rt.monospace();
                                                    }
                                                    grid.label(rt);
                                                }
                                                other => {
                                                    grid.label(
                                                        RichText::new(format!("{other:?}")).small(),
                                                    );
                                                }
                                            }
                                        }
                                        grid.end_row();
                                        Ok(())
                                    },
                                )?;
                                let btn_fn = scope.create_function(
                                    |_, (_self, cells, btn_label): (Value, Table, String)| {
                                        let mut grid = ui_cell.borrow_mut();
                                        for val in cells.sequence_values::<String>() {
                                            grid.label(RichText::new(val?).small());
                                        }
                                        let clicked = grid.small_button(btn_label).clicked();
                                        grid.end_row();
                                        Ok(clicked)
                                    },
                                )?;
                                tbl.set("row", row_fn)?;
                                tbl.set("button_row", btn_fn)?;
                                func.call::<()>(tbl)
                            });
                            if let Err(e) = res {
                                err = Some(e);
                            }
                        });
                    err
                })
            },
        );
        reg.add_method_mut(
            "canvas",
            |lua, ui, (id, req_w, req_h, func): (String, Option<f32>, Option<f32>, Function)| {
                let avail = ui.available_size_before_wrap();
                let w = match req_w {
                    Some(v) if v.is_finite() && v > 0.0 => v.clamp(40.0, 4096.0),
                    _ => avail.x.max(160.0),
                };
                let h = match req_h {
                    Some(v) if v.is_finite() && v > 0.0 => v.clamp(40.0, 4096.0),
                    _ => avail.y.max(180.0),
                };
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click_and_drag());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 4.0, theme::panel_dark());

                let pointer_local = resp
                    .hover_pos()
                    .or_else(|| resp.interact_pointer_pos())
                    .map(|p| p - rect.min);
                let scroll_delta = if resp.hovered() {
                    ui.input(|i| i.smooth_scroll_delta.y)
                } else {
                    0.0
                };
                let _ = id;
                let pointer_down = (resp.hovered() || resp.dragged() || resp.is_pointer_button_down_on())
                    && ui.input(|i| i.pointer.primary_down());
                let mut canvas_ctx = AddonCanvasCtx {
                    ctx: ui.ctx().clone(),
                    rect,
                    painter,
                    hovered: resp.hovered(),
                    clicked: resp.clicked(),
                    double_clicked: resp.double_clicked(),
                    dragged: resp.dragged(),
                    pointer_down,
                    drag_delta: resp.drag_delta(),
                    pointer_local,
                    scroll_delta,
                };
                let res = lua.scope(|scope| {
                    let ud = scope.create_any_userdata_ref_mut(&mut canvas_ctx)?;
                    func.call::<()>(ud)
                });
                ui.painter().rect_stroke(
                    rect,
                    4.0,
                    Stroke::new(1.0, theme::divider()),
                    egui::StrokeKind::Inside,
                );
                res
            },
        );
    })
}

struct AddonCanvasCtx {
    ctx: egui::Context,
    rect: egui::Rect,
    painter: egui::Painter,
    hovered: bool,
    clicked: bool,
    double_clicked: bool,
    dragged: bool,
    pointer_down: bool,
    drag_delta: egui::Vec2,
    pointer_local: Option<egui::Vec2>,
    scroll_delta: f32,
}

fn upload_addon_rgba_texture(
    lua: &Lua,
    ctx: &egui::Context,
    key: &str,
    tex_w: usize,
    tex_h: usize,
    bytes: &[u8],
    nearest: bool,
) -> LuaResult<egui::TextureId> {
    if tex_w == 0 || tex_h == 0 || tex_w > 512 || tex_h > 512 {
        return Err(LuaError::RuntimeError(
            "RGBA texture dimensions must be between 1 and 512".into(),
        ));
    }
    let expected = tex_w * tex_h * 4;
    if bytes.len() != expected {
        return Err(LuaError::RuntimeError(format!(
            "RGBA buffer length mismatch: expected {expected} bytes ({tex_w}x{tex_h}x4), got {}",
            bytes.len()
        )));
    }
    let img = egui::ColorImage::from_rgba_unmultiplied([tex_w, tex_h], bytes);
    let opts = if nearest {
        egui::TextureOptions::NEAREST
    } else {
        egui::TextureOptions::LINEAR
    };
    let Some(cache_cell) = lua.app_data_ref::<RefCell<AddonTextureCache>>() else {
        return Err(LuaError::RuntimeError(
            "addon texture cache unavailable".into(),
        ));
    };
    let mut cache = cache_cell.borrow_mut();
    if let Some((cw, ch, cnear, handle)) = cache.entries.get_mut(key) {
        if *cw == tex_w && *ch == tex_h && *cnear == nearest {
            handle.set(img, opts);
            return Ok(handle.id());
        }
    }
    if cache.entries.len() >= 32 && !cache.entries.contains_key(key) {
        cache.entries.clear();
    }
    let handle = ctx.load_texture(format!("addon_rgba_{key}"), img, opts);
    let id = handle.id();
    cache
        .entries
        .insert(key.to_string(), (tex_w, tex_h, nearest, handle));
    Ok(id)
}

fn register_canvas_type(lua: &Lua) -> LuaResult<()> {
    lua.register_userdata_type::<AddonCanvasCtx>(|reg| {
        reg.add_method("width", |_, c, ()| Ok(c.rect.width()));
        reg.add_method("height", |_, c, ()| Ok(c.rect.height()));
        reg.add_method("hovered", |_, c, ()| Ok(c.hovered));
        reg.add_method("clicked", |_, c, ()| Ok(c.clicked));
        reg.add_method("double_clicked", |_, c, ()| Ok(c.double_clicked));
        reg.add_method("dragged", |_, c, ()| Ok(c.dragged));
        reg.add_method("pointer_down", |_, c, ()| Ok(c.pointer_down));
        reg.add_method("drag_delta", |_, c, ()| Ok((c.drag_delta.x, c.drag_delta.y)));
        reg.add_method("scroll_delta", |_, c, ()| Ok(c.scroll_delta));
        reg.add_method("pointer_pos", |_, c, ()| match c.pointer_local {
            Some(p) => Ok((Some(p.x), Some(p.y))),
            None => Ok((None, None)),
        });
        reg.add_method_mut("clear", |_, c, color: String| {
            if let Some(col) = parse_hex_color32(&color) {
                c.painter.rect_filled(c.rect, 4.0, col);
            }
            Ok(())
        });
        reg.add_method_mut(
            "line",
            |_, c, (x1, y1, x2, y2, width, color): (f32, f32, f32, f32, f32, Option<String>)| {
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::text_dim);
                let p1 = c.rect.min + egui::vec2(x1, y1);
                let p2 = c.rect.min + egui::vec2(x2, y2);
                c.painter
                    .line_segment([p1, p2], Stroke::new(width.clamp(0.5, 24.0), col));
                Ok(())
            },
        );
        reg.add_method_mut(
            "arrow",
            |_, c, (x1, y1, x2, y2, width, color): (f32, f32, f32, f32, f32, Option<String>)| {
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::select);
                let p1 = c.rect.min + egui::vec2(x1, y1);
                let p2 = c.rect.min + egui::vec2(x2, y2);
                let w = width.clamp(0.5, 24.0);
                c.painter.line_segment([p1, p2], Stroke::new(w, col));
                let dir = p2 - p1;
                let len = dir.length();
                if len > 2.0 {
                    let u = dir / len;
                    let n = egui::vec2(-u.y, u.x);
                    let head = (7.0 + w).min(len * 0.45);
                    let left = p2 - u * head + n * (head * 0.45);
                    let right = p2 - u * head - n * (head * 0.45);
                    c.painter
                        .add(egui::Shape::convex_polygon(vec![p2, left, right], col, Stroke::NONE));
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "bezier",
            |_,
             c,
             (x1, y1, cx1, cy1, cx2, cy2, x2, y2, width, color): (
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                Option<String>,
            )| {
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::select);
                let pts = [
                    c.rect.min + egui::vec2(x1, y1),
                    c.rect.min + egui::vec2(cx1, cy1),
                    c.rect.min + egui::vec2(cx2, cy2),
                    c.rect.min + egui::vec2(x2, y2),
                ];
                let w = width.clamp(0.5, 24.0);
                c.painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                    pts,
                    false,
                    egui::Color32::TRANSPARENT,
                    Stroke::new(w, col),
                ));
                // Small arrowhead at the curve endpoint pointing along tangent (p3 - p2).
                let tan = pts[3] - pts[2];
                let tlen = tan.length();
                if tlen > 1.0 {
                    let u = tan / tlen;
                    let n = egui::vec2(-u.y, u.x);
                    let head = 6.5 + w * 0.6;
                    let left = pts[3] - u * head + n * (head * 0.45);
                    let right = pts[3] - u * head - n * (head * 0.45);
                    c.painter.add(egui::Shape::convex_polygon(
                        vec![pts[3], left, right],
                        col,
                        Stroke::NONE,
                    ));
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "rect",
            |_,
             c,
             (x, y, w, h, rounding, fill, stroke_col, stroke_w): (
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
                Option<String>,
                Option<f32>,
            )| {
                let r = egui::Rect::from_min_size(
                    c.rect.min + egui::vec2(x, y),
                    egui::vec2(w.max(0.0), h.max(0.0)),
                );
                let rad = rounding.unwrap_or(0.0).clamp(0.0, 64.0);
                if let Some(fc) = fill.as_deref().and_then(parse_hex_color32) {
                    c.painter.rect_filled(r, rad, fc);
                }
                if let Some(sc) = stroke_col.as_deref().and_then(parse_hex_color32) {
                    c.painter.rect_stroke(
                        r,
                        rad,
                        Stroke::new(stroke_w.unwrap_or(1.0).clamp(0.5, 16.0), sc),
                        egui::StrokeKind::Inside,
                    );
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "circle",
            |_,
             c,
             (cx, cy, radius, fill, stroke_col, stroke_w): (
                f32,
                f32,
                f32,
                Option<String>,
                Option<String>,
                Option<f32>,
            )| {
                let center = c.rect.min + egui::vec2(cx, cy);
                let r = radius.clamp(0.5, 2000.0);
                if let Some(fc) = fill.as_deref().and_then(parse_hex_color32) {
                    c.painter.circle_filled(center, r, fc);
                }
                if let Some(sc) = stroke_col.as_deref().and_then(parse_hex_color32) {
                    c.painter.circle_stroke(
                        center,
                        r,
                        Stroke::new(stroke_w.unwrap_or(1.0).clamp(0.5, 16.0), sc),
                    );
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "text",
            |_,
             c,
             (x, y, text, size, color, align): (
                f32,
                f32,
                String,
                Option<f32>,
                Option<String>,
                Option<String>,
            )| {
                let pos = c.rect.min + egui::vec2(x, y);
                let sz = size.unwrap_or(12.0).clamp(7.0, 48.0);
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::text);
                let al = match align.as_deref().map(str::trim) {
                    Some("center") => egui::Align2::CENTER_CENTER,
                    Some("right") => egui::Align2::RIGHT_CENTER,
                    _ => egui::Align2::LEFT_CENTER,
                };
                c.painter
                    .text(pos, al, text, egui::FontId::proportional(sz), col);
                Ok(())
            },
        );
        reg.add_method_mut(
            "draw_rgba",
            |lua,
             c,
             (key, x, y, w, h, tex_w, tex_h, rgba, nearest): (
                String,
                f32,
                f32,
                f32,
                f32,
                usize,
                usize,
                mlua::LuaString,
                Option<bool>,
            )| {
                let tex_id = upload_addon_rgba_texture(
                    lua,
                    &c.ctx,
                    &key,
                    tex_w,
                    tex_h,
                    rgba.as_bytes().as_ref(),
                    nearest.unwrap_or(true),
                )?;
                let r = egui::Rect::from_min_size(
                    c.rect.min + egui::vec2(x, y),
                    egui::vec2(w.max(1.0), h.max(1.0)),
                );
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                c.painter.image(tex_id, r, uv, egui::Color32::WHITE);
                Ok(())
            },
        );
    })
}

// ------------------------------------------------------------------ 3D Viewport Overlay Userdata

struct AddonViewportCtx {
    rect: egui::Rect,
    painter: egui::Painter,
    cam: rustudio_render::camera::Camera,
    part_bounds: Rc<HashMap<String, ([f32; 3], [f32; 3])>>,
    snap: Rc<DocSnapshot>,
}

fn register_viewport_type(lua: &Lua) -> LuaResult<()> {
    lua.register_userdata_type::<AddonViewportCtx>(|reg| {
        reg.add_method("width", |_, v, ()| Ok(v.rect.width()));
        reg.add_method("height", |_, v, ()| Ok(v.rect.height()));
        reg.add_method("camera_pos", |_, v, ()| {
            Ok((v.cam.pos.x, v.cam.pos.y, v.cam.pos.z))
        });
        reg.add_method("camera_forward", |_, v, ()| {
            let f = v.cam.forward();
            Ok((f.x, f.y, f.z))
        });
        reg.add_method("project", |_, v, (x, y, z): (f32, f32, f32)| {
            match v.cam.project(v.rect, glam::Vec3::new(x, y, z)) {
                Some(p) => Ok((Some(p.x - v.rect.min.x), Some(p.y - v.rect.min.y))),
                None => Ok((None, None)),
            }
        });
        reg.add_method("part_bounds", |_, v, ref_id: String| {
            if let Some(&(pos, sz)) = v.part_bounds.get(&ref_id) {
                return Ok((
                    Some(pos[0]),
                    Some(pos[1]),
                    Some(pos[2]),
                    Some(sz[0]),
                    Some(sz[1]),
                    Some(sz[2]),
                ));
            }
            // For Models / Folders, compute union AABB of all descendant BaseParts in the Scene.
            let mut lo = glam::Vec3::splat(f32::INFINITY);
            let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
            let mut found = false;
            for node in v.snap.descendants_of(&ref_id) {
                if let Some(&(pos, sz)) = v.part_bounds.get(&node.id) {
                    let p = glam::Vec3::from_array(pos);
                    let h = glam::Vec3::from_array(sz) * 0.5;
                    lo = lo.min(p - h);
                    hi = hi.max(p + h);
                    found = true;
                }
            }
            if found {
                let c = (lo + hi) * 0.5;
                let s = hi - lo;
                Ok((Some(c.x), Some(c.y), Some(c.z), Some(s.x), Some(s.y), Some(s.z)))
            } else {
                Ok((None, None, None, None, None, None))
            }
        });
        reg.add_method_mut(
            "line3d",
            |_,
             v,
             (x1, y1, z1, x2, y2, z2, width, color): (
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
            )| {
                let p1 = v.cam.project(v.rect, glam::Vec3::new(x1, y1, z1));
                let p2 = v.cam.project(v.rect, glam::Vec3::new(x2, y2, z2));
                if let (Some(a), Some(b)) = (p1, p2) {
                    let col = color
                        .as_deref()
                        .and_then(parse_hex_color32)
                        .unwrap_or_else(theme::select);
                    let w = width.unwrap_or(1.5).clamp(0.5, 12.0);
                    v.painter.line_segment([a, b], Stroke::new(w, col));
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "arrow3d",
            |_,
             v,
             (x1, y1, z1, x2, y2, z2, width, color): (
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
            )| {
                let p1 = v.cam.project(v.rect, glam::Vec3::new(x1, y1, z1));
                let p2 = v.cam.project(v.rect, glam::Vec3::new(x2, y2, z2));
                if let (Some(a), Some(b)) = (p1, p2) {
                    let col = color
                        .as_deref()
                        .and_then(parse_hex_color32)
                        .unwrap_or_else(theme::select);
                    let w = width.unwrap_or(1.8).clamp(0.5, 12.0);
                    v.painter.line_segment([a, b], Stroke::new(w, col));
                    let d = b - a;
                    let len = d.length();
                    if len > 4.0 {
                        let u = d / len;
                        let n = egui::vec2(-u.y, u.x);
                        let head = (8.0 + w).min(len * 0.4);
                        v.painter.add(egui::Shape::convex_polygon(
                            vec![b, b - u * head + n * (head * 0.45), b - u * head - n * (head * 0.45)],
                            col,
                            Stroke::NONE,
                        ));
                    }
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "box3d",
            |_,
             v,
             (cx, cy, cz, sx, sy, sz, width, color): (
                f32,
                f32,
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
            )| {
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::select);
                let stroke = Stroke::new(width.unwrap_or(1.5).clamp(0.5, 10.0), col);
                let hx = sx * 0.5;
                let hy = sy * 0.5;
                let hz = sz * 0.5;
                let corners = [
                    glam::Vec3::new(cx - hx, cy - hy, cz - hz),
                    glam::Vec3::new(cx + hx, cy - hy, cz - hz),
                    glam::Vec3::new(cx + hx, cy + hy, cz - hz),
                    glam::Vec3::new(cx - hx, cy + hy, cz - hz),
                    glam::Vec3::new(cx - hx, cy - hy, cz + hz),
                    glam::Vec3::new(cx + hx, cy - hy, cz + hz),
                    glam::Vec3::new(cx + hx, cy + hy, cz + hz),
                    glam::Vec3::new(cx - hx, cy + hy, cz + hz),
                ];
                let proj: [Option<egui::Pos2>; 8] = corners.map(|c| v.cam.project(v.rect, c));
                const EDGES: [(usize, usize); 12] = [
                    (0, 1), (1, 2), (2, 3), (3, 0),
                    (4, 5), (5, 6), (6, 7), (7, 4),
                    (0, 4), (1, 5), (2, 6), (3, 7),
                ];
                for (a, b) in EDGES {
                    if let (Some(pa), Some(pb)) = (proj[a], proj[b]) {
                        v.painter.line_segment([pa, pb], stroke);
                    }
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "sphere3d",
            |_,
             v,
             (cx, cy, cz, radius, width, color): (
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
            )| {
                let r = radius.abs().clamp(0.05, 5000.0);
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or_else(theme::warn);
                let stroke = Stroke::new(width.unwrap_or(1.25).clamp(0.5, 8.0), col);
                let center = glam::Vec3::new(cx, cy, cz);
                let segs = 32usize;
                for plane in 0..3 {
                    let mut prev: Option<egui::Pos2> = None;
                    for i in 0..=segs {
                        let a = (i as f32 / segs as f32) * std::f32::consts::TAU;
                        let (s, c) = a.sin_cos();
                        let off = match plane {
                            0 => glam::Vec3::new(c * r, 0.0, s * r),
                            1 => glam::Vec3::new(c * r, s * r, 0.0),
                            _ => glam::Vec3::new(0.0, s * r, c * r),
                        };
                        let cur = v.cam.project(v.rect, center + off);
                        if let (Some(pa), Some(pb)) = (prev, cur) {
                            v.painter.line_segment([pa, pb], stroke);
                        }
                        prev = cur;
                    }
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "point3d",
            |_,
             v,
             (x, y, z, radius, fill, stroke_col): (
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
                Option<String>,
            )| {
                if let Some(p) = v.cam.project(v.rect, glam::Vec3::new(x, y, z)) {
                    let rad = radius.unwrap_or(4.5).clamp(1.0, 24.0);
                    let fc = fill
                        .as_deref()
                        .and_then(parse_hex_color32)
                        .unwrap_or_else(theme::select);
                    v.painter.circle_filled(p, rad, fc);
                    if let Some(sc) = stroke_col.as_deref().and_then(parse_hex_color32) {
                        v.painter.circle_stroke(p, rad, Stroke::new(1.5, sc));
                    }
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "label3d",
            |_,
             v,
             (x, y, z, text, bg_color, text_color): (
                f32,
                f32,
                f32,
                String,
                Option<String>,
                Option<String>,
            )| {
                if let Some(p) = v.cam.project(v.rect, glam::Vec3::new(x, y, z)) {
                    let font = egui::FontId::proportional(11.0);
                    let fg = text_color
                        .as_deref()
                        .and_then(parse_hex_color32)
                        .unwrap_or(egui::Color32::WHITE);
                    let bg = bg_color
                        .as_deref()
                        .and_then(parse_hex_color32)
                        .unwrap_or(egui::Color32::from_rgba_unmultiplied(18, 22, 34, 220));
                    let gal = v.painter.layout_no_wrap(text, font, fg);
                    let pill = egui::Rect::from_center_size(
                        p - egui::vec2(0.0, 14.0),
                        gal.size() + egui::vec2(10.0, 5.0),
                    );
                    v.painter.rect_filled(pill, 4.0, bg);
                    v.painter.rect_stroke(
                        pill,
                        4.0,
                        Stroke::new(1.0, fg.gamma_multiply(0.45)),
                        egui::StrokeKind::Inside,
                    );
                    v.painter.galley(pill.center() - gal.size() * 0.5, gal, fg);
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "rect2d",
            |_,
             v,
             (x, y, w, h, rounding, fill, stroke_col, stroke_w): (
                f32,
                f32,
                f32,
                f32,
                Option<f32>,
                Option<String>,
                Option<String>,
                Option<f32>,
            )| {
                let r = egui::Rect::from_min_size(
                    v.rect.min + egui::vec2(x, y),
                    egui::vec2(w.max(0.0), h.max(0.0)),
                );
                let rad = rounding.unwrap_or(4.0).clamp(0.0, 32.0);
                if let Some(fc) = fill.as_deref().and_then(parse_hex_color32) {
                    v.painter.rect_filled(r, rad, fc);
                }
                if let Some(sc) = stroke_col.as_deref().and_then(parse_hex_color32) {
                    v.painter.rect_stroke(
                        r,
                        rad,
                        Stroke::new(stroke_w.unwrap_or(1.0).clamp(0.5, 10.0), sc),
                        egui::StrokeKind::Inside,
                    );
                }
                Ok(())
            },
        );
        reg.add_method_mut(
            "text2d",
            |_,
             v,
             (x, y, text, size, color, align): (
                f32,
                f32,
                String,
                Option<f32>,
                Option<String>,
                Option<String>,
            )| {
                let pos = v.rect.min + egui::vec2(x, y);
                let sz = size.unwrap_or(11.5).clamp(8.0, 36.0);
                let col = color
                    .as_deref()
                    .and_then(parse_hex_color32)
                    .unwrap_or(egui::Color32::WHITE);
                let al = match align.as_deref().map(str::trim) {
                    Some("center") => egui::Align2::CENTER_CENTER,
                    Some("right") => egui::Align2::RIGHT_CENTER,
                    _ => egui::Align2::LEFT_CENTER,
                };
                v.painter
                    .text(pos, al, text, egui::FontId::proportional(sz), col);
                Ok(())
            },
        );
    })
}

// ------------------------------------------------------------------ Phase 2C: Doc & Badge Lua conversions

fn doc_node_to_lua(lua: &Lua, node: &DocNode) -> LuaResult<Table> {
    let t = lua.create_table()?;
    t.set("id", node.id.as_str())?;
    t.set("name", node.name.as_str())?;
    t.set("class_name", node.class.as_str())?;
    t.set("full_path", node.full_path.as_str())?;
    if let Some(pid) = &node.parent_id {
        t.set("parent_id", pid.as_str())?;
    }
    if let Some(src) = &node.source {
        t.set("source", src.as_str())?;
    }
    t.set("child_count", node.children_ids.len())?;
    let tags_tbl = lua.create_table()?;
    for (i, tg) in node.tags.iter().enumerate() {
        tags_tbl.set(i + 1, tg.as_str())?;
    }
    t.set("tags", tags_tbl)?;
    Ok(t)
}

fn doc_value_to_lua(lua: &Lua, v: &DocValue) -> LuaResult<Value> {
    match v {
        DocValue::Bool(b) => Ok(Value::Boolean(*b)),
        DocValue::Int(n) => Ok(rustudio_engine::lua_int(*n)),
        DocValue::Float(f) => Ok(Value::Number(*f)),
        DocValue::String(s) | DocValue::Ref(s) => Ok(Value::String(lua.create_string(s)?)),
        DocValue::Vector3([x, y, z]) => {
            let t = lua.create_table()?;
            t.set("x", *x)?;
            t.set("y", *y)?;
            t.set("z", *z)?;
            Ok(Value::Table(t))
        }
        DocValue::Color3([r, g, b]) => {
            let t = lua.create_table()?;
            t.set("r", *r)?;
            t.set("g", *g)?;
            t.set("b", *b)?;
            Ok(Value::Table(t))
        }
    }
}

fn lua_to_doc_value(val: Value) -> LuaResult<Option<DocValue>> {
    match val {
        Value::Boolean(b) => Ok(Some(DocValue::Bool(b))),
        Value::Integer(n) => Ok(Some(DocValue::Int(n as i64))),
        Value::Number(f) if f.is_finite() => Ok(Some(DocValue::Float(f))),
        Value::String(s) => Ok(Some(DocValue::String(s.to_str()?.to_string()))),
        Value::Table(t) => {
            if let (Ok(x), Ok(y), Ok(z)) = (
                t.get::<f32>("x"),
                t.get::<f32>("y"),
                t.get::<f32>("z"),
            ) {
                return Ok(Some(DocValue::Vector3([x, y, z])));
            }
            if let (Ok(r), Ok(g), Ok(b)) = (
                t.get::<f32>("r"),
                t.get::<f32>("g"),
                t.get::<f32>("b"),
            ) {
                return Ok(Some(DocValue::Color3([r, g, b])));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn parse_class_filters(opts: &Table) -> LuaResult<Vec<String>> {
    let mut out = Vec::new();
    match opts.get::<Value>("class_filter")? {
        Value::String(s) => {
            let trimmed = s.to_str()?.trim().to_string();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
        }
        Value::Table(tbl) => {
            for s in tbl.sequence_values::<String>() {
                let trimmed = s?.trim().to_string();
                if !trimmed.is_empty() {
                    out.push(trimmed);
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

fn parse_one_badge(val: Value) -> LuaResult<Option<ExplorerBadge>> {
    match val {
        Value::String(s) => {
            let text = s.to_str()?.trim().to_string();
            Ok((!text.is_empty()).then_some(ExplorerBadge {
                text,
                color: None,
                tooltip: None,
            }))
        }
        Value::Table(t) => {
            let text = t
                .get::<Option<String>>("text")?
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if text.is_empty() {
                return Ok(None);
            }
            let color = t
                .get::<Option<String>>("color")?
                .and_then(|c| parse_hex_color32(&c));
            let tooltip = t
                .get::<Option<String>>("tooltip")?
                .filter(|s| !s.is_empty());
            Ok(Some(ExplorerBadge {
                text,
                color,
                tooltip,
            }))
        }
        _ => Ok(None),
    }
}

fn parse_explorer_badge_map(tbl: &Table) -> LuaResult<HashMap<String, Vec<ExplorerBadge>>> {
    let mut out = HashMap::new();
    for pair in tbl.pairs::<String, Value>() {
        let (ref_id, val) = pair?;
        let mut list = Vec::new();
        match val {
            Value::Table(sub) => {
                // Distinguish single badge `{ text = "..." }` vs array `{ { text = ... }, ... }`.
                if sub.get::<Option<String>>("text")?.is_some() {
                    if let Some(b) = parse_one_badge(Value::Table(sub))? {
                        list.push(b);
                    }
                } else {
                    for item in sub.sequence_values::<Value>() {
                        if let Some(b) = parse_one_badge(item?)? {
                            list.push(b);
                            if list.len() >= 3 {
                                break;
                            }
                        }
                    }
                }
            }
            other => {
                if let Some(b) = parse_one_badge(other)? {
                    list.push(b);
                }
            }
        }
        if !list.is_empty() {
            out.insert(ref_id, list);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ JSON <-> Lua conversion

fn extract_http_url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']')?;
        &bracketed[..end]
    } else {
        authority.split(':').next()?
    };
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn is_http_host_allowed(host: &str, allowed_domains: &[String]) -> bool {
    let host = host.trim().to_ascii_lowercase();
    for raw in allowed_domains {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if let Some(suffix) = pat.strip_prefix("*.") {
            if !suffix.is_empty() && host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if host == pat {
            return true;
        }
    }
    false
}

fn encode_base64_bytes(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn is_roblox_https_url_for_addon(url: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        rustudio_account::is_roblox_https_url(url)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let trimmed = url.trim();
        let Some(rest) = trimmed.strip_prefix("https://") else {
            return false;
        };
        let Some(authority) = rest.split(['/', '?', '#']).next() else {
            return false;
        };
        if authority.is_empty() || authority.contains('@') {
            return false;
        }
        let host = authority.strip_suffix(":443").unwrap_or(authority);
        let mut labels = host.rsplit('.');
        labels.next().is_some_and(|s| s.eq_ignore_ascii_case("com"))
            && labels.next().is_some_and(|s| s.eq_ignore_ascii_case("roblox"))
            && labels.all(|s| {
                !s.is_empty()
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_addon_roblox_http_request(
    method: String,
    url: String,
    body: Option<Vec<u8>>,
    headers: Vec<(String, String)>,
    timeout_ms: u64,
    client: Option<rustudio_core::assets::SharedClient>,
    allowed_domains: Vec<String>,
) -> std::sync::mpsc::Receiver<AddonHttpResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    let session = client.and_then(|shared| {
        shared
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|c| c.session.downloader()))
    });
    let Some(session) = session else {
        let _ = tx.send(AddonHttpResponse {
            ok: false,
            status: 401,
            body: Vec::new(),
            headers: HashMap::new(),
            error: Some("RusTudio is not signed in to a Roblox account".to_string()),
        });
        return rx;
    };
    std::thread::spawn(move || {
        let resp = match session.send_authenticated_request(
            &method,
            &url,
            body.as_deref(),
            &headers,
            std::time::Duration::from_millis(timeout_ms),
            MAX_HTTP_BODY_BYTES,
            |next_url| {
                extract_http_url_host(next_url)
                    .is_some_and(|h| is_http_host_allowed(&h, &allowed_domains))
            },
        ) {
            Ok(r) => AddonHttpResponse {
                ok: (200..300).contains(&r.status),
                status: r.status,
                body: r.body,
                headers: r.headers,
                error: None,
            },
            Err(err) => AddonHttpResponse {
                ok: false,
                status: 0,
                body: Vec::new(),
                headers: HashMap::new(),
                error: Some(err),
            },
        };
        let _ = tx.send(resp);
    });
    rx
}

#[cfg(target_arch = "wasm32")]
fn spawn_addon_roblox_http_request(
    _method: String,
    _url: String,
    _body: Option<Vec<u8>>,
    _headers: Vec<(String, String)>,
    _timeout_ms: u64,
    _allowed_domains: Vec<String>,
) -> std::sync::mpsc::Receiver<AddonHttpResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tx.send(AddonHttpResponse {
        ok: false,
        status: 0,
        body: Vec::new(),
        headers: HashMap::new(),
        error: Some("rustudio.http is only available on Desktop/Mobile native builds".to_string()),
    });
    rx
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_addon_http_request(
    method: String,
    url: String,
    body: Option<Vec<u8>>,
    headers: Vec<(String, String)>,
    timeout_ms: u64,
) -> std::sync::mpsc::Receiver<AddonHttpResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_millis(timeout_ms)))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let result = match method.as_str() {
            "GET" => {
                let mut req = agent.get(&url);
                for (k, v) in &headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call()
            }
            "DELETE" => {
                let mut req = agent.delete(&url);
                for (k, v) in &headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call()
            }
            "POST" => {
                let mut req = agent.post(&url);
                for (k, v) in &headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.send(body.as_deref().unwrap_or(&[]))
            }
            "PUT" => {
                let mut req = agent.put(&url);
                for (k, v) in &headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.send(body.as_deref().unwrap_or(&[]))
            }
            "PATCH" => {
                let mut req = agent.patch(&url);
                for (k, v) in &headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.send(body.as_deref().unwrap_or(&[]))
            }
            other => {
                let _ = tx.send(AddonHttpResponse {
                    ok: false,
                    status: 0,
                    body: Vec::new(),
                    headers: HashMap::new(),
                    error: Some(format!("unsupported HTTP method {other}")),
                });
                return;
            }
        };
        let resp = match result {
            Ok(mut r) => {
                let status = r.status().as_u16();
                let mut resp_headers = HashMap::new();
                for (k, v) in r.headers() {
                    if let Ok(val) = v.to_str() {
                        resp_headers.insert(k.as_str().to_ascii_lowercase(), val.to_string());
                    }
                }
                match r
                    .body_mut()
                    .with_config()
                    .limit(MAX_HTTP_BODY_BYTES as u64)
                    .read_to_vec()
                {
                    Ok(bytes) => AddonHttpResponse {
                        ok: (200..300).contains(&status),
                        status,
                        body: bytes,
                        headers: resp_headers,
                        error: None,
                    },
                    Err(e) => AddonHttpResponse {
                        ok: false,
                        status,
                        body: Vec::new(),
                        headers: resp_headers,
                        error: Some(format!("failed to read HTTP body: {e}")),
                    },
                }
            }
            Err(e) => AddonHttpResponse {
                ok: false,
                status: 0,
                body: Vec::new(),
                headers: HashMap::new(),
                error: Some(e.to_string()),
            },
        };
        let _ = tx.send(resp);
    });
    rx
}

#[cfg(target_arch = "wasm32")]
fn spawn_addon_http_request(
    _method: String,
    _url: String,
    _body: Option<Vec<u8>>,
    _headers: Vec<(String, String)>,
    _timeout_ms: u64,
) -> std::sync::mpsc::Receiver<AddonHttpResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tx.send(AddonHttpResponse {
        ok: false,
        status: 0,
        body: Vec::new(),
        headers: HashMap::new(),
        error: Some("rustudio.http is only available on Desktop/Mobile native builds".to_string()),
    });
    rx
}

fn lua_to_json(val: Value, depth: usize) -> LuaResult<serde_json::Value> {
    if depth > 16 {
        return Err(LuaError::RuntimeError(
            "storage table nesting limit exceeded".into(),
        ));
    }
    match val {
        Value::Nil => Ok(serde_json::Value::Null),
        Value::Boolean(b) => Ok(serde_json::Value::Bool(b)),
        Value::Integer(i) => Ok(serde_json::Value::Number(i.into())),
        Value::Number(n) => {
            if n.is_finite()
                && n.fract() == 0.0
                && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&n)
            {
                Ok(serde_json::Value::Number((n as i64).into()))
            } else {
                serde_json::Number::from_f64(n)
                    .map(serde_json::Value::Number)
                    .ok_or_else(|| {
                        LuaError::RuntimeError("cannot store NaN or infinite number".into())
                    })
            }
        }
        Value::String(s) => Ok(serde_json::Value::String(s.to_str()?.to_string())),
        Value::Table(t) => {
            let mut int_entries: Vec<(i64, serde_json::Value)> = Vec::new();
            let mut str_entries: serde_json::Map<String, serde_json::Value> =
                serde_json::Map::new();
            let mut has_non_int = false;

            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                let jv = lua_to_json(v, depth + 1)?;
                match k {
                    Value::Integer(i) if i >= 1 && !has_non_int => {
                        int_entries.push((i as i64, jv));
                    }
                    Value::Number(n)
                        if !has_non_int && n.is_finite() && n >= 1.0 && n.fract() == 0.0 =>
                    {
                        int_entries.push((n as i64, jv));
                    }
                    Value::String(s) => {
                        if !has_non_int {
                            has_non_int = true;
                            for (idx, val) in int_entries.drain(..) {
                                str_entries.insert(idx.to_string(), val);
                            }
                        }
                        str_entries.insert(s.to_str()?.to_string(), jv);
                    }
                    Value::Integer(i) => {
                        if !has_non_int {
                            has_non_int = true;
                            for (idx, val) in int_entries.drain(..) {
                                str_entries.insert(idx.to_string(), val);
                            }
                        }
                        str_entries.insert(i.to_string(), jv);
                    }
                    _ => {
                        return Err(LuaError::RuntimeError(
                            "storage table keys must be strings or positive integers".into(),
                        ));
                    }
                }
            }

            if !has_non_int && !int_entries.is_empty() {
                int_entries.sort_by_key(|(i, _)| *i);
                let contiguous = int_entries
                    .iter()
                    .enumerate()
                    .all(|(pos, (i, _))| *i == (pos as i64 + 1));
                if contiguous {
                    return Ok(serde_json::Value::Array(
                        int_entries.into_iter().map(|(_, v)| v).collect(),
                    ));
                }
                for (idx, v) in int_entries {
                    str_entries.insert(idx.to_string(), v);
                }
            }
            Ok(serde_json::Value::Object(str_entries))
        }
        _ => Err(LuaError::RuntimeError(
            "storage values must be nil, boolean, number, string, or table".into(),
        )),
    }
}

fn json_to_lua(lua: &Lua, val: &serde_json::Value) -> LuaResult<Value> {
    match val {
        serde_json::Value::Null => Ok(Value::Nil),
        serde_json::Value::Bool(b) => Ok(Value::Boolean(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64().and_then(|v| mlua::Integer::try_from(v).ok()) {
                Ok(Value::Integer(i))
            } else {
                Ok(Value::Number(n.as_f64().unwrap_or(0.0)))
            }
        }
        serde_json::Value::String(s) => Ok(Value::String(lua.create_string(s)?)),
        serde_json::Value::Array(arr) => {
            let tbl = lua.create_table()?;
            for (idx, item) in arr.iter().enumerate() {
                tbl.set(idx + 1, json_to_lua(lua, item)?)?;
            }
            Ok(Value::Table(tbl))
        }
        serde_json::Value::Object(map) => {
            let tbl = lua.create_table()?;
            for (k, v) in map {
                tbl.set(k.as_str(), json_to_lua(lua, v)?)?;
            }
            Ok(Value::Table(tbl))
        }
    }
}

fn fingerprint_runtime(rt: &AddonRuntimeFiles) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rt.engine.hash(&mut h);
    rt.entry_path.hash(&mut h);
    rt.entry_source.hash(&mut h);
    for (k, v) in &rt.modules {
        k.hash(&mut h);
        v.hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_addons::{AddonManifest, Contributes, PermissionsSpec, Platform, RuntimeSpec};

    fn make_addon(id: &str, entry_source: &str, modules: &[(&str, &str)], caps: &[&str]) -> LoadedAddon {
        LoadedAddon {
            manifest: AddonManifest {
                schema: 1,
                id: id.to_string(),
                name: format!("Addon {id}"),
                version: "1.0.0".into(),
                author: "Tester".into(),
                description: "Test programmable addon".into(),
                min_rustudio: None,
                platforms: vec![Platform::Desktop, Platform::Web],
                contributes: Contributes::default(),
                runtime: Some(RuntimeSpec {
                    engine: "luau".into(),
                    entry: "src/init.luau".into(),
                    activation_events: vec!["onStartup".into()],
                }),
                permissions: PermissionsSpec {
                    capabilities: caps.iter().map(|s| (*s).to_string()).collect(),
                    http_domains: Vec::new(),
                    external_editor: false,
                },
            },
            source: AddonSource::Memory("test.rsaddon".into()),
            default_enabled: true,
            ui_theme_ids: Vec::new(),
            script_theme_ids: Vec::new(),
            icon_pack_ids: Vec::new(),
            font_pack_ids: Vec::new(),
            keymap_ids: Vec::new(),
            snippet_pack_ids: Vec::new(),
            runtime_files: Some(AddonRuntimeFiles {
                engine: "luau".into(),
                entry_path: "src/init.luau".into(),
                entry_source: entry_source.to_string(),
                modules: modules
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
            }),
        }
    }

    fn cap_set(list: &[Capability]) -> BTreeSet<Capability> {
        list.iter().copied().collect()
    }

    #[test]
    fn sandbox_blocks_os_io_debug_and_enforces_timeout_on_infinite_loop() {
        let mut host = AddonHost::in_memory();
        let probe = make_addon(
            "test.sandbox",
            r#"
            assert(os == nil, "os must be nil")
            assert(io == nil, "io must be nil")
            assert(debug == nil, "debug must be nil")
            assert(loadfile == nil, "loadfile must be nil")
            assert(dofile == nil, "dofile must be nil")
            assert(rustudio.addon_id == "test.sandbox")
            assert(rustudio.version == "1.0.0")
            assert(rustudio.theme == "dark" or rustudio.theme == "light")
            rustudio.log("sandbox verified")
            "#,
            &[],
            &[],
        );
        host.activate_addon_direct(&probe, BTreeSet::new())
            .expect("sandbox assertions should pass");
        let logs = host.addon_logs("test.sandbox");
        assert!(logs.iter().any(|l| l.message == "sandbox verified"));

        let looper = make_addon("test.looper", "while true do end", &[], &[]);
        let err = host
            .activate_addon_direct(&looper, BTreeSet::new())
            .expect_err("infinite loop must time out");
        assert!(
            err.to_lowercase().contains("timeout"),
            "expected timeout error, got: {err}"
        );
        assert!(matches!(
            host.runtime_status("test.looper"),
            AddonRuntimeStatus::Error(_)
        ));
    }

    #[test]
    fn capability_gating_blocks_ungranted_and_allows_granted() {
        let mut host = AddonHost::in_memory();

        // Without any capabilities, commands / storage / ui / notify must fail.
        let ungranted_src = r#"
            local ok_cmd, err_cmd = pcall(function()
                rustudio.commands.register("hello", { title = "Hi" }, function() end)
            end)
            assert(not ok_cmd and string.find(tostring(err_cmd), "commands"))

            local ok_st, err_st = pcall(function()
                rustudio.storage.set("k", "v")
            end)
            assert(not ok_st and string.find(tostring(err_st), "storage"))

            local ok_ui, err_ui = pcall(function()
                rustudio.ui.register_panel("p", { title = "P" }, function() end)
            end)
            assert(not ok_ui and string.find(tostring(err_ui), "ui"))

            local ok_n, err_n = pcall(function()
                rustudio.notify("blocked")
            end)
            assert(not ok_n and string.find(tostring(err_n), "notifications"))
        "#;
        let addon = make_addon("test.caps", ungranted_src, &[], &[]);
        host.activate_addon_direct(&addon, BTreeSet::new())
            .expect("capability denials should be enforced");

        // With all capabilities granted, all four APIs succeed.
        let granted_src = r#"
            rustudio.storage.set("greeting", "hello")
            assert(rustudio.storage.get("greeting") == "hello")
            rustudio.notify("hello world", "success")
            rustudio.commands.register("ping", { title = "Ping", shortcut = "Alt+Shift+P" }, function()
                rustudio.log("pong")
            end)
            rustudio.ui.register_panel("main", { title = "Test Panel" }, function(ui)
                ui:label("hi")
            end)
        "#;
        let addon2 = make_addon(
            "test.caps_ok",
            granted_src,
            &[],
            &["commands", "ui", "storage", "notifications"],
        );
        host.activate_addon_direct(&addon2, cap_set(Capability::ALL))
            .expect("granted capabilities should succeed");
        assert_eq!(host.commands().len(), 1);
        assert_eq!(host.panels().len(), 1);
        assert_eq!(host.active_toasts().len(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn storage_round_trip_persists_across_host_restarts() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-addon-kv-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let writer = make_addon(
            "test.kv",
            r#"
            rustudio.storage.set("count", 42)
            rustudio.storage.set("cfg", { enabled = true, tags = { "a", "b" } })
            rustudio.storage.set("temp", "bye")
            assert(rustudio.storage.delete("temp") == true)
            assert(rustudio.storage.delete("temp") == false)
            local keys = rustudio.storage.keys()
            assert(#keys == 2)
            "#,
            &[],
            &["storage"],
        );
        {
            let mut host1 = AddonHost::with_storage_dir(dir.clone());
            host1
                .activate_addon_direct(&writer, cap_set(&[Capability::Storage]))
                .expect("write should succeed");
        }

        let reader = make_addon(
            "test.kv",
            r#"
            assert(rustudio.storage.get("count") == 42)
            local cfg = rustudio.storage.get("cfg")
            assert(cfg.enabled == true)
            assert(cfg.tags[1] == "a" and cfg.tags[2] == "b")
            assert(rustudio.storage.get("temp") == nil)
            "#,
            &[],
            &["storage"],
        );
        {
            let mut host2 = AddonHost::with_storage_dir(dir.clone());
            host2
                .activate_addon_direct(&reader, cap_set(&[Capability::Storage]))
                .expect("read after restart should see persisted values");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_registration_helper_require_and_invocation_work() {
        let mut host = AddonHost::in_memory();
        let addon = make_addon(
            "test.cmd",
            r#"
            local helper = require("./helper")
            local M = {}
            function M.activate()
                rustudio.commands.register("greet", {
                    title = "Greet User",
                    category = "Tools",
                    shortcut = "Ctrl+Alt+G",
                    description = "Logs a greeting"
                }, function()
                    rustudio.log(helper.make_msg("RusTudio"))
                end)
            end
            function M.deactivate()
                rustudio.log("deactivated cleanly")
            end
            return M
            "#,
            &[(
                "src/helper.luau",
                r#"return { make_msg = function(who) return "Hello, " .. who end }"#,
            )],
            &["commands"],
        );
        host.activate_addon_direct(&addon, cap_set(&[Capability::Commands]))
            .expect("activate should succeed");

        let cmds = host.commands();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].full_id, "test.cmd:greet");
        assert_eq!(cmds[0].title, "Greet User");
        assert_eq!(cmds[0].shortcut, "Ctrl+Alt+G");

        host.invoke_command("test.cmd:greet")
            .expect("command invocation should succeed");
        assert!(
            host.addon_logs("test.cmd")
                .iter()
                .any(|l| l.message == "Hello, RusTudio")
        );

        host.deactivate_addon("test.cmd");
        assert!(host.commands().is_empty());
        assert!(
            host.addon_logs("test.cmd")
                .iter()
                .any(|l| l.message == "deactivated cleanly")
        );
    }

    #[test]
    fn panel_registration_and_ui_builder_execute_in_headless_egui_pass() {
        let mut host = AddonHost::in_memory();
        let addon = make_addon(
            "test.panel",
            r#"
            local checked = false
            local name = "World"
            local val = 5.0
            local renders = 0
            rustudio.ui.register_panel("inspector", { title = "Custom Inspector", default_open = true }, function(ui)
                renders += 1
                ui:heading("My Addon")
                ui:label("Hello")
                ui:small("Subtitle")
                ui:monospace("code()")
                local _ = ui:button("Click Me")
                checked = ui:checkbox("Enable", checked)
                name = ui:text_edit(name, "Enter name")
                val = ui:slider(val, 0, 10)
                ui:separator()
                ui:space(6)
                ui:horizontal(function(h)
                    h:label("Left")
                    h:label("Right")
                end)
                ui:vertical(function(v)
                    v:label("Top")
                end)
                ui:collapsing("More", function(c)
                    c:label("Hidden")
                end)
                ui:scroll("list_scroll", function(s)
                    s:label("Row 1")
                end)
                rustudio.log("rendered:" .. tostring(renders))
            end)
            "#,
            &[],
            &["ui"],
        );
        host.activate_addon_direct(&addon, cap_set(&[Capability::Ui]))
            .expect("panel registration should succeed");
        assert_eq!(
            host.panel_title("test.panel:inspector").as_deref(),
            Some("Custom Inspector")
        );
        assert_eq!(
            host.drain_default_open_panels(),
            vec!["test.panel:inspector".to_string()]
        );

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let act = host.render_panel(ui, "test.panel:inspector");
            assert_eq!(act, PanelUiAction::None);
        });
        out.textures_delta.clear();
        assert!(
            host.addon_logs("test.panel")
                .iter()
                .any(|l| l.message == "rendered:1"),
            "expected render callback to run inside headless egui pass: {:?}",
            host.addon_logs("test.panel")
        );

        // Disabling the addon renders the placeholder without panicking.
        host.deactivate_addon("test.panel");
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let act = host.render_panel(ui, "test.panel:inspector");
            assert_eq!(act, PanelUiAction::None);
        });
        out2.textures_delta.clear();
    }

    #[test]
    fn script_editor_hooks_enforce_capabilities_and_dispatch_all_phase2b_apis() {
        let mut host = AddonHost::in_memory();

        // Missing capabilities must be rejected cleanly.
        let ungranted = make_addon(
            "test.ed_caps",
            r#"
            local ok1 = pcall(function() rustudio.editor.on_key(function() end) end)
            assert(not ok1)
            local ok2 = pcall(function() rustudio.editor.on_change(function() end) end)
            assert(not ok2)
            local ok3 = pcall(function() rustudio.editor.on_complete(function() end) end)
            assert(not ok3)
            local ok4 = pcall(function() rustudio.editor.on_hover(function() end) end)
            assert(not ok4)
            local ok5 = pcall(function() rustudio.editor.on_format(function() end) end)
            assert(not ok5)
            "#,
            &[],
            &[],
        );
        host.activate_addon_direct(&ungranted, BTreeSet::new())
            .expect("script_editor capability denials must be enforced");

        // Granted script_editor.read + script_editor.edit enables all hooks.
        let ext = make_addon(
            "test.ed_ext",
            r##"
            rustudio.editor.on_key(function()
                return { consumed = true, open_vim_command = true }
            end)
            rustudio.editor.on_change(function(doc)
                local diags = {}
                local decor = {}
                if string.find(doc.source, "TODO") then
                    table.insert(diags, { line = 1, col = 1, severity = "warning", message = "Resolve TODO" })
                    table.insert(decor, { line = 1, text = "<- todo item", color = "#f9e2af", gutter_color = "#f9e2af", tooltip = "Pending TODO" })
                end
                return { diagnostics = diags, decorations = decor }
            end)
            rustudio.editor.on_complete(function(ctx)
                return {
                    { label = "myCustomHelper", insert_text = "myCustomHelper()", detail = "Addon helper", kind = "function", sort_boost = 50 }
                }
            end)
            rustudio.editor.on_hover(function(ctx)
                if ctx.word == "MagicConst" then
                    return { title = "MagicConst: number", detail = "Provided by test addon" }
                end
                return nil
            end)
            rustudio.editor.on_format(function(doc)
                return "-- formatted\n" .. doc.source
            end)
            "##,
            &[],
            &["script_editor.read", "script_editor.edit"],
        );
        host.activate_addon_direct(
            &ext,
            cap_set(&[Capability::ScriptEditorRead, Capability::ScriptEditorEdit]),
        )
        .expect("script editor addon should activate");
        assert!(!host.dispatch_script_key(&ScriptKeyEvent { is_text: true, text: ":", ..Default::default() }).open_vim_command);

        let (diags, decor) =
            host.collect_script_analysis("ref:1", "Main", "Script", "-- TODO: clean up\nlocal MagicConst = 7");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "Resolve TODO");
        assert!(!diags[0].is_error);
        assert_eq!(decor.len(), 1);
        assert_eq!(decor[0].text.as_deref(), Some("<- todo item"));
        assert!(decor[0].gutter_color.is_some());

        let comps = host.collect_script_completions("ref:1", "my", 2, 1, 3, "my");
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].label, "myCustomHelper");
        assert_eq!(comps[0].insert_text, "myCustomHelper()");

        let hov = host.collect_script_hover("ref:1", "local MagicConst = 7", 8, 1, 9, "MagicConst");
        assert_eq!(
            hov,
            Some(AddonHoverInfo {
                title: "MagicConst: number".into(),
                detail: Some("Provided by test addon".into()),
            })
        );
        assert!(host
            .collect_script_hover("ref:1", "local other = 1", 6, 1, 7, "other")
            .is_none());

        let formatted = host.format_script("ref:1", "Main", "print(1)", true, 4);
        assert_eq!(formatted.as_deref(), Some("-- formatted\nprint(1)"));
    }

    #[test]
    fn builtin_vim_mode_addon_handles_motions_operators_registers_and_modes() {
        let reg = rustudio_addons::AddonRegistry::discover(
            &rustudio_addons::DiscoveryConfig::builtins_only(),
        );
        let vim_addon = reg
            .find_addon(rustudio_addons::VIM_MODE_ADDON_ID)
            .expect("built-in rustudio.vim-mode must exist");
        assert!(vim_addon.manifest.is_luau_runtime());
        assert!(vim_addon.runtime_files.is_some());

        let mut host = AddonHost::in_memory();
        assert!(host.allows_dom_editor());
        let (caps, unknown) = vim_addon.manifest.permissions.parse_capabilities();
        assert!(unknown.is_empty(), "unexpected unknown caps: {unknown:?}");
        host.activate_addon_direct(vim_addon, caps)
            .expect("built-in Vim Mode addon must activate cleanly");

        assert!(!host.allows_dom_editor());
        assert_eq!(host.editor_cursor_style(), EditorCursorStyle::Block);
        assert_eq!(
            host.editor_status_badge().map(|b| b.text),
            Some("NORMAL".into())
        );

        let mut src = String::from("local a = 1\nlocal b = 2\nlocal c = 3");
        let mut cursor = 0usize;
        let mut anchor = 0usize;

        let apply_key = |host: &mut AddonHost,
                         src: &mut String,
                         cursor: &mut usize,
                         anchor: &mut usize,
                         is_text: bool,
                         key: &str,
                         text: &str|
         -> ScriptKeyOutcome {
            let ev = ScriptKeyEvent {
                script_id: "ref:vim",
                is_text,
                key,
                text,
                ctrl: false,
                shift: false,
                alt: false,
                command: false,
                source: src.as_str(),
                cursor_byte: *cursor,
                anchor_byte: *anchor,
                line: 1,
                col: 1,
                read_clipboard: None,
            };
            let out = host.dispatch_script_key(&ev);
            if !out.edits.is_empty() {
                let mut sorted = out.edits.clone();
                sorted.sort_by(|a, b| b.start.cmp(&a.start));
                for e in sorted {
                    src.replace_range(e.start..e.end, &e.text);
                }
            }
            if let Some((pri, sec)) = out.cursor {
                *cursor = pri;
                *anchor = sec;
            }
            out
        };

        // `j` moves down to line 2 ("local b = 2"), byte offset 12.
        let r = apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "j");
        assert!(r.consumed);
        assert_eq!(cursor, 12);

        // `w` moves to "b" (offset 18).
        apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "w");
        assert_eq!(&src[cursor..cursor + 1], "b");

        // `dd` deletes line 2 ("local b = 2\n") into register!
        apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "d");
        assert_eq!(
            host.editor_status_badge().map(|b| b.text),
            Some("NORMAL  d".into())
        );
        apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "d");
        assert_eq!(src, "local a = 1\nlocal c = 3");

        // `p` pastes line 2 below line 3 ("local c = 3")!
        apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "p");
        assert_eq!(src, "local a = 1\nlocal c = 3\nlocal b = 2");

        for key in ["a", "A", "I"] {
            apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", key);
            assert_eq!(host.editor_cursor_style(), EditorCursorStyle::Line);
            apply_key(&mut host, &mut src, &mut cursor, &mut anchor, false, "Escape", "");
            assert_eq!(host.editor_cursor_style(), EditorCursorStyle::Block);
        }

        let insert = apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "i");
        assert!(insert.consumed);
        assert_eq!(src, "local a = 1\nlocal c = 3\nlocal b = 2");
        assert!(!host.allows_dom_editor(), "Escape must still reach Vim");
        assert_eq!(host.editor_cursor_style(), EditorCursorStyle::Line);
        assert_eq!(
            host.editor_status_badge().map(|b| b.text),
            Some("INSERT".into())
        );
        let passthrough = apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "z");
        assert!(!passthrough.consumed, "Insert mode must pass normal typing through");

        // Escape restores the navigation cursor.
        let esc = apply_key(&mut host, &mut src, &mut cursor, &mut anchor, false, "Escape", "");
        assert!(esc.consumed);
        assert_eq!(host.editor_cursor_style(), EditorCursorStyle::Block);
        assert_eq!(
            host.editor_status_badge().map(|b| b.text),
            Some("NORMAL".into())
        );

        // `/` requests opening RusTudio's Find bar!
        let find = apply_key(&mut host, &mut src, &mut cursor, &mut anchor, true, "", "/");
        assert!(find.consumed && find.open_find);

        for (before, keys, expected) in [
            ("one two three", "dw", "two three"),
            ("one two three", "ldiw", " two three"),
            ("one two", "cw", " two"),
            ("one two", "vld", "e two"),
            ("abc", "vd", "bc"),
            ("a\nb\nc", "Vjd", "c"),
            ("a\nb\nc", "Gdd", "a\nb"),
            ("a\nb\nc\nd\ne", "2d2d", "e"),
            ("a\nb\nc", "jdG", "a"),
            ("abc", "dl", "bc"),
            ("é日x", "lx", "éx"),
            ("é日x", "2rZ", "ZZx"),
            ("aBc", "2~", "Abc"),
            ("one two", "yiwP", "oneone two"),
            ("a\nb\nc", "Gdgg", ""),
            ("abc", "x2p", "baac"),
            ("aé日 b", "de", "日 b"),
            ("aé日 b", "dE", " b"),
            ("  local a = 1", "gcc", "  -- local a = 1"),
            ("\t-- print('é')", "gcc", "\tprint('é')"),
            ("", "gcc", "-- "),
            ("a\nb\nc", "2gcc", "-- a\n-- b\nc"),
            ("a\nb\nc", "gcj", "-- a\n-- b\nc"),
            ("a\nb\nc", "Ggck", "a\n-- b\n-- c"),
            ("a\nb\nc", "gcG", "-- a\n-- b\n-- c"),
            ("a\nb\nc", "Ggcgg", "-- a\n-- b\n-- c"),
            ("a\nb\nc", "gcw", "-- a\nb\nc"),
            ("a\nb\nc", "vjgc", "-- a\n-- b\nc"),
            ("-- a\n-- b\nc", "jVkgc", "a\nb\nc"),
            ("one two", "yiwgccP", "one-- one two"),
        ] {
            let mut text = before.to_owned();
            let (mut pos, mut mark) = (0, 0);
            for ch in keys.chars() {
                apply_key(&mut host, &mut text, &mut pos, &mut mark, true, "", &ch.to_string());
            }
            assert_eq!(text, expected, "{keys} on {before:?}");
            apply_key(&mut host, &mut text, &mut pos, &mut mark, false, "Escape", "");
        }

        // Text and zero-based UTF-8 byte offsets from Vim 9.2, with shiftwidth=4.
        for (before, keys, expected, cursor) in [
            ("abcde\nx\nabcdef", "3ljj", "abcde\nx\nabcdef", 11),
            ("abcde\nx\nabcdef", "$jj", "abcde\nx\nabcdef", 13),
            ("abcde\nx\nabcdef", "2$", "abcde\nx\nabcdef", 6),
            ("one\n  two\n    three", "99G", "one\n  two\n    three", 14),
            ("one two\n  next", "wdw", "one \n  next", 3),
            ("one two\n  next", "2dw", "\n  next", 0),
            ("one\n\ntwo", "w", "one\n\ntwo", 4),
            ("one\n\ntwo", "Gb", "one\n\ntwo", 4),
            ("one\n\ntwo", "d}", "\ntwo", 0),
            ("one two three", "wge", "one two three", 2),
            ("one two three", "d2iw", "two three", 0),
            ("foo.bar qw", "dW", "qw", 0),
            ("alpha.beta gamma", "WdB", "gamma", 0),
            ("a.b.c def", "diW", " def", 0),
            ("ab", "w", "ab", 1),
            ("foo foobar foo foo", "*n", "foo foobar foo foo", 15),
            ("foo foobar foo foo", "*N", "foo foobar foo foo", 0),
            ("foo foobar foo foo", "#", "foo foobar foo foo", 15),
            ("a,b,c,d", "dt,", ",b,c,d", 0),
            ("a,b,c,d", "2df,", "c,d", 0),
            ("a,b,c,d", "t,;;,", "a,b,c,d", 2),
            ("a,b,c,d", "$dF,", "a,b,cd", 5),
            ("a,b,c,d", "$d2T,", "a,b,d", 4),
            ("a,b,c,d", "f,d;", "ac,d", 1),
            ("a,b,c,d", "v2t,d", ",c,d", 0),
            ("a,b,c", "dfz", "a,b,c", 0),
            ("xéyéz", "2fé", "xéyéz", 4),
            ("call(one, f(two))", "%", "call(one, f(two))", 16),
            ("a(b)c", "%d%", "ac", 1),
            ("call(one, f(two))", "ftdi(", "call(one, f())", 12),
            ("call(one, f(two))", "ftd2ib", "call()", 5),
            ("f(a, b) zz", "va(d", "f zz", 1),
            ("local x = {a, b}", "viBd", "local x = {}", 11),
            ("x = \"a\\\"b\"", "di\"", "x = \"\"", 5),
            ("a = \"b\" .. c", "da\"", "a = .. c", 4),
            ("one.foo bar", "viWU", "ONE.FOO bar", 0),
            ("one two three", "gUiw", "ONE two three", 0),
            ("a\nb\nc", "GVd", "a\nb", 2),
            ("a\nb\nc", "GVkd", "a", 0),
            ("a\nb", "GVyp", "a\nb\nb", 4),
            ("  foo\n  bar", "yyp", "  foo\n  foo\n  bar", 8),
            ("abc\ndef", "Vvld", "c\ndef", 0),
            ("a b c", "vllowd", "a  c", 2),
            ("abc\nd", "v$d", "d", 0),
            ("ab\ncd", "Vjrx", "xx\nxx", 0),
            ("a(é)\nb", "vi(rX", "a(X)\nb", 2),
            ("a\nb\nc", "Vj>", "\ta\n\tb\nc", 1),
            ("  a\n   b", "Vj<", "a\nb", 0),
            ("a\n  b\n  c", "3J", "a b c", 3),
            ("a\n  b", "gJ", "a  b", 1),
            ("a \nb", "J", "a b", 2),
            ("xx abc", "2rZ.", "ZZZabc", 2),
            ("abc def", "x2.", " def", 0),
            ("foo bar baz", "dw.", "baz", 0),
            ("foo bar", "vld.", "bar", 0),
            ("a\nb\nc\nd", "dd.", "c\nd", 0),
            ("one two three", "\"ayiww\"Ayiw$\"ap", "one two threeonetwo", 18),
            ("a\nb\nc", "\"ayyj\"AyyG\"ap", "a\nb\nc\na\nb", 6),
            ("abc def", "\"ayiwwe\"ap.", "abc defabcabc", 12),
            ("éx test", "\"aylw\"ap", "éx téest", 5),
            ("one two three", "yiwwdiw\"0P", "one one three", 6),
            ("one two", "yiww\"_diw\"\"p", "one one", 6),
            ("a\nb\nc", "dddd\"2P", "a\nc", 0),
            ("a\nb\nc", "ddyy\"1P", "a\nb\nc", 0),
            ("abc", "x\"-p", "bac", 1),
            ("ab cd", "yiwwvep\"\"P", "ab acdb", 5),
            ("ab cd", "yiwwveP\"\"P", "ab aabb", 5),
            ("one two", "yiwwgp", "one tonewo", 8),
            ("one two", "yiwwgP", "one onetwo", 7),
            ("a\nb\nc", "yygp", "a\na\nb\nc", 4),
            ("a\nbc", "Gyygp", "a\nbc\nbc", 5),
            ("a\nb\nc", "yygP", "a\na\nb\nc", 2),
            ("foo bar", "viwywgvU", "FOO bar", 0),
            ("ab cd", "yiwwvepgvU", "ab AB", 3),
            ("one\ntwo\nthree", "VjyGgvU", "ONE\nTWO\nthree", 0),
            ("a\nb\nc", "Vj>gv>", "\t\ta\n\t\tb\nc", 2),
            ("abc def", "viwvwvlgvU", "ABC def", 0),
            ("foo foobar foo end foo", "*gnU", "foo foobar FOO end foo", 11),
            ("foo foobar foo end foo", "*2gnU", "foo foobar foo end FOO", 19),
            ("foo foobar foo end foo", "*wgNd", "foo foobar  end foo", 11),
            ("foo foobar foo end foo", "*gngnU", "foo foobar FOO END FOO", 11),
            ("foo foobar foo end foo", "*dgn.", "foo foobar  end ", 15),
            ("foo foobar", "*dgn.", " foobar", 0),
            ("ab cd abbb", "g*gnU", "ab cd ABbb", 6),
            ("ab cd abbb", "g#gnU", "ab cd ABbb", 6),
            ("one\n\nthree", "dip", "\nthree", 0),
            ("one\n\nthree", "jdip", "one\nthree", 4),
            ("one\n\nthree", "Gdap", "one", 0),
            ("one\n   \nthree", "vapd", "three", 0),
            ("one\n\nthree", "d4ip", "one\n\nthree", 0),
            ("one\ntwo\n\n  three\n\nfour", "d2ap", "four", 0),
            ("a\nb\nc\nd", "50%", "a\nb\nc\nd", 2),
            ("a\nb\nc\nd", "d50%", "c\nd", 0),
            ("a\nb\nc", "101%", "a\nb\nc", 0),
        ] {
            let mut text = before.to_owned();
            let (mut pos, mut mark) = (0, 0);
            for ch in keys.chars() {
                let result = apply_key(&mut host, &mut text, &mut pos, &mut mark, true, "", &ch.to_string());
                assert!(result.consumed, "{ch} in {keys} on {before:?}");
            }
            assert_eq!((text.as_str(), pos, mark), (expected, cursor, cursor), "{keys} on {before:?}");
        }

        let key = |text| ScriptKeyEvent {
            is_text: true, text, source: "abc", cursor_byte: 1, anchor_byte: 1,
            read_clipboard: Some(|_| Some("外".into())), ..Default::default()
        };
        host.dispatch_script_key(&key("y"));
        assert_eq!(host.dispatch_script_key(&key("y")).copy_text.as_deref(), Some("abc\n"));
        let paste = host.dispatch_script_key(&key("p"));
        assert_eq!((paste.edits[0].start, paste.edits[0].text.as_str()), (2, "外"));
        host.dispatch_script_key(&key("v"));
        let replace = host.dispatch_script_key(&key("P"));
        let edit = &replace.edits[0];
        assert_eq!((edit.start, edit.end, edit.text.as_str()), (1, 2, "外"));

        assert!(host.dispatch_script_key(&key("d")).copy_text.is_none());
        assert_eq!(host.dispatch_script_key(&key("d")).copy_text.as_deref(), Some("abc\n"));
        host.dispatch_script_key(&key("d"));
        assert_eq!(host.dispatch_script_key(&key("l")).copy_text.as_deref(), Some("b"));
        assert_eq!(host.dispatch_script_key(&key("D")).copy_text.as_deref(), Some("bc"));
        assert!(host.dispatch_script_key(&key("x")).copy_text.is_none());
        for name in ["_", "a"] {
            for ch in ["\"", name, "d"] {
                host.dispatch_script_key(&key(ch));
            }
            assert!(host.dispatch_script_key(&key("d")).copy_text.is_none());
        }
        for ch in ["\"", "a"] {
            host.dispatch_script_key(&key(ch));
        }
        assert_eq!(host.dispatch_script_key(&key("p")).edits[0].text, "\nabc");
        host.dispatch_script_key(&key("V"));
        let deleted = host.dispatch_script_key(&key("d"));
        assert_eq!(deleted.copy_text.as_deref(), Some("abc"));
        assert_eq!((deleted.edits[0].start, deleted.edits[0].end), (0, 3));
        assert_eq!(host.editor_status_badge().unwrap().text, "NORMAL");

        for (start, end) in [(1, 6), (6, 1)] {
            let mut text = "aé日b".to_owned();
            let (mut head, mut anchor) = (start, start);
            apply_key(&mut host, &mut text, &mut head, &mut anchor, true, "", "i");
            anchor = end;
            apply_key(&mut host, &mut text, &mut head, &mut anchor, false, "MouseSelection", "");
            assert_eq!(host.editor_status_badge().unwrap().text, "VISUAL");
            let deleted = apply_key(&mut host, &mut text, &mut head, &mut anchor, true, "", "d");
            assert_eq!(deleted.copy_text.as_deref(), Some("é日"));
            assert_eq!(text, "ab");
        }
    }

    #[test]
    fn vim_local_registers_ignore_stale_clipboard_and_insert_ctrl_r_guards() {
        let reg = rustudio_addons::AddonRegistry::discover(
            &rustudio_addons::DiscoveryConfig::builtins_only(),
        );
        let vim_addon = reg
            .find_addon(rustudio_addons::VIM_MODE_ADDON_ID)
            .expect("built-in rustudio.vim-mode must exist");
        let (caps, _) = vim_addon.manifest.permissions.parse_capabilities();
        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(vim_addon, caps).unwrap();

        let apply = |host: &mut AddonHost,
                     src: &mut String,
                     cursor: &mut usize,
                     anchor: &mut usize,
                     is_text: bool,
                     key: &str,
                     text: &str,
                     read_clipboard: Option<fn(bool) -> Option<String>>|
         -> ScriptKeyOutcome {
            let ev = ScriptKeyEvent {
                script_id: "ref:clip",
                is_text,
                key,
                text,
                source: src.as_str(),
                cursor_byte: *cursor,
                anchor_byte: *anchor,
                read_clipboard,
                ..Default::default()
            };
            let out = host.dispatch_script_key(&ev);
            if !out.edits.is_empty() {
                let mut sorted = out.edits.clone();
                sorted.sort_by(|a, b| b.start.cmp(&a.start));
                for e in sorted {
                    src.replace_range(e.start..e.end, &e.text);
                }
            }
            if let Some((pri, sec)) = out.cursor {
                *cursor = pri;
                *anchor = sec;
            }
            out
        };

        let stale: Option<fn(bool) -> Option<String>> = Some(|_| Some("STALE".into()));

        // `xp` must transpose deleted char, not paste stale OS clipboard.
        let mut src = String::from("abc");
        let (mut cur, mut anc) = (0, 0);
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "x", stale);
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "p", stale);
        assert_eq!(src, "bac");

        // Explicit `"+p` must still read the OS clipboard.
        for ch in ["\"", "+", "p"] {
            apply(&mut host, &mut src, &mut cur, &mut anc, true, "", ch, stale);
        }
        assert_eq!(src, "baSTALEc");

        // `ciw<Esc>p` must paste the deleted word, not stale OS clipboard.
        src = String::from("one two");
        (cur, anc) = (0, 0);
        for ch in ["c", "i", "w"] {
            apply(&mut host, &mut src, &mut cur, &mut anc, true, "", ch, stale);
        }
        apply(&mut host, &mut src, &mut cur, &mut anc, false, "Escape", "", stale);
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "p", stale);
        assert_eq!(src, " onetwo");

        // `s<Esc>p` must paste the deleted character, not stale OS clipboard.
        src = String::from("xy");
        (cur, anc) = (0, 0);
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "s", stale);
        apply(&mut host, &mut src, &mut cur, &mut anc, false, "Escape", "", stale);
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "p", stale);
        assert_eq!(src, "yx");

        // Simulated wasm32 clipboard: returns None unless explicit (`"+`).
        let wasm_clip: Option<fn(bool) -> Option<String>> =
            Some(|explicit| explicit.then(|| "OS".into()));
        src = String::from("line1");
        (cur, anc) = (0, 0);
        for ch in ["y", "y", "p"] {
            apply(&mut host, &mut src, &mut cur, &mut anc, true, "", ch, wasm_clip);
        }
        assert_eq!(src, "line1\nline1");
        for ch in ["\"", "+", "p"] {
            apply(&mut host, &mut src, &mut cur, &mut anc, true, "", ch, wasm_clip);
        }
        assert_eq!(src, "line1\nlOSine1");

        // Normal-mode Ctrl+Shift+R and Ctrl+Alt+R must not trigger redo.
        for (shift, alt) in [(true, false), (false, true)] {
            let out = host.dispatch_script_key(&ScriptKeyEvent {
                script_id: "ref:clip",
                key: "R",
                ctrl: true,
                shift,
                alt,
                source: src.as_str(),
                cursor_byte: cur,
                anchor_byte: anc,
                ..Default::default()
            });
            assert_eq!(out.history, 0);
        }

        // Insert-mode Ctrl+R followed by a non-text key clears the `"` prefix without consuming it.
        apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "i", None);
        let ctrl_r = host.dispatch_script_key(&ScriptKeyEvent {
            script_id: "ref:clip",
            key: "R",
            ctrl: true,
            source: src.as_str(),
            cursor_byte: cur,
            anchor_byte: anc,
            ..Default::default()
        });
        assert!(ctrl_r.consumed);
        assert_eq!(host.editor_status_badge().unwrap().text, "INSERT  \"");
        let arrow = host.dispatch_script_key(&ScriptKeyEvent {
            script_id: "ref:clip",
            key: "ArrowLeft",
            source: src.as_str(),
            cursor_byte: cur,
            anchor_byte: anc,
            ..Default::default()
        });
        assert!(!arrow.consumed);
        assert_eq!(host.editor_status_badge().unwrap().text, "INSERT");
        // Subsequent plain text types normally instead of pasting a register.
        let plain = apply(&mut host, &mut src, &mut cur, &mut anc, true, "", "a", None);
        assert!(!plain.consumed);
    }

    #[test]
    fn vim_end_insert_validates_utf8_boundaries_and_surrounding_text() {
        let reg = rustudio_addons::AddonRegistry::discover(
            &rustudio_addons::DiscoveryConfig::builtins_only(),
        );
        let vim_addon = reg
            .find_addon(rustudio_addons::VIM_MODE_ADDON_ID)
            .expect("built-in rustudio.vim-mode must exist");
        let (caps, _) = vim_addon.manifest.permissions.parse_capabilities();
        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(vim_addon, caps).unwrap();

        let dispatch = |host: &mut AddonHost, src: &str, cur: usize, is_text: bool, key: &str, text: &str| {
            host.dispatch_script_key(&ScriptKeyEvent {
                script_id: "ref:utf8",
                is_text,
                key,
                text,
                source: src,
                cursor_byte: cur,
                anchor_byte: cur,
                ..Default::default()
            })
        };

        // Start counted insert (`3i`) at byte 2 of `"ab"`, then mutate buffer so byte 2
        // falls inside multibyte char `'日'` in `"a日"` (bytes 1..4).
        dispatch(&mut host, "ab", 2, true, "", "3");
        dispatch(&mut host, "ab", 2, true, "", "i");
        let esc = dispatch(&mut host, "a日", 4, false, "Escape", "");
        assert!(esc.consumed);
        assert!(esc.edits.is_empty(), "must not emit counted insert across mid-UTF-8 offset");
        assert_eq!(esc.cursor, Some((1, 1)));
        // `.` must not replay invalid bytes.
        let dot = dispatch(&mut host, "a日", 1, true, "", ".");
        assert!(dot.edits.is_empty());

        // Start counted insert (`3i`) at byte 0 of `"日"` (tail = 3), then replace tail
        // with `"abcd"` and place cursor at 1: tail bytes no longer match `"日"`.
        dispatch(&mut host, "日", 0, true, "", "3");
        dispatch(&mut host, "日", 0, true, "", "i");
        let esc2 = dispatch(&mut host, "abcd", 1, false, "Escape", "");
        assert!(esc2.edits.is_empty(), "must not capture unrelated text when tail changed");

        // Valid multibyte counted insert (`2i` typing `"é日"`) still duplicates cleanly.
        dispatch(&mut host, "hello", 0, true, "", "2");
        dispatch(&mut host, "hello", 0, true, "", "i");
        let esc3 = dispatch(&mut host, "é日hello", 5, false, "Escape", "");
        assert_eq!(esc3.edits.len(), 1);
        assert_eq!((esc3.edits[0].start, esc3.edits[0].end, esc3.edits[0].text.as_str()), (5, 5, "é日"));
    }

    #[test]
    fn doc_capabilities_are_enforced() {
        let addon_no_read = make_addon(
            "test.doc.noread",
            r#"
            local _ = rustudio.doc.descendants()
            "#,
            &[],
            &[],
        );
        let mut host = AddonHost::in_memory();
        let err = host
            .activate_addon_direct(&addon_no_read, BTreeSet::new())
            .expect_err("doc.descendants must fail without doc.read");
        assert!(err.contains("doc.read"), "unexpected error: {err}");

        let addon_no_write = make_addon(
            "test.doc.nowrite",
            r#"
            rustudio.doc.rename("x", "NewName")
            "#,
            &[],
            &["doc.read"],
        );
        let mut caps = BTreeSet::new();
        caps.insert(Capability::DocRead);
        let err = host
            .activate_addon_direct(&addon_no_write, caps)
            .expect_err("doc.rename must fail without doc.write");
        assert!(err.contains("doc.write"), "unexpected error: {err}");
    }

    #[test]
    fn doc_read_and_undoable_write_commands_round_trip() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::Variant;
        use rustudio_core::doc::Document;

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(ws, InstanceBuilder::new("Part").with_name("HeroPart"));
        let folder = doc.insert(ws, InstanceBuilder::new("Folder").with_name("Bucket"));
        let script_ref = doc.insert(
            ws,
            InstanceBuilder::new("Script")
                .with_name("MainScript")
                .with_property("Source", Variant::String("print('hi')".into())),
        );
        doc.selection = vec![part];

        let addon = make_addon(
            "test.doc.rw",
            r#"
            local place_events = 0
            local sel_events = 0
            rustudio.doc.on_place_opened(function(_title) place_events += 1 end)
            rustudio.doc.on_selection_changed(function(_sel) sel_events += 1 end)

            rustudio.commands.register("mutate", { title = "Mutate" }, function()
                local parts = rustudio.doc.find_by_class("BasePart")
                assert(#parts >= 1, "expected BasePart via is_a")
                local hero = nil
                for _, p in ipairs(parts) do
                    if p.name == "HeroPart" then hero = p end
                end
                assert(hero ~= nil, "HeroPart must be found")
                assert(rustudio.doc.is_a(hero.class_name, "BasePart"))
                assert(rustudio.doc.get_prop(hero.id, "Name") == "HeroPart")

                rustudio.doc.rename(hero.id, "RenamedHero")
                rustudio.doc.set_prop(hero.id, "Transparency", 0.5)
                rustudio.doc.add_tag(hero.id, "Collectible")
                rustudio.doc.set_attribute(hero.id, "Power", 42)

                local folders = rustudio.doc.find_by_class("Folder")
                local bucket = nil
                for _, f in ipairs(folders) do
                    if f.name == "Bucket" then bucket = f end
                end
                assert(bucket ~= nil)
                rustudio.doc.create("Part", bucket.id, "SpawnedPart")
                rustudio.doc.reparent({ hero.id }, bucket.id)

                local scripts = rustudio.doc.find_by_class("Script")
                assert(#scripts >= 1)
                rustudio.doc.open_script(scripts[1].id, 3)
                rustudio.doc.set_selection({ bucket.id })
                rustudio.log("events:" .. tostring(place_events) .. "," .. tostring(sel_events))
            end)
            "#,
            &[],
            &["commands", "doc.read", "doc.write"],
        );

        let mut host = AddonHost::in_memory();
        let mut caps = BTreeSet::new();
        caps.insert(Capability::Commands);
        caps.insert(Capability::DocRead);
        caps.insert(Capability::DocWrite);
        host.activate_addon_direct(&addon, caps).unwrap();
        host.sync_document(&doc);

        // Trigger a selection change event
        doc.selection = vec![folder];
        host.sync_document(&doc);

        host.invoke_command("test.doc.rw:mutate").unwrap();
        let cmds = host.drain_doc_commands();
        assert!(!cmds.is_empty());

        let snap = host.doc_snapshot();
        let effects = crate::addons::doc_bridge::apply_doc_commands(&mut doc, &snap, cmds);
        assert!(effects.mutated);
        assert_eq!(effects.open_scripts, vec![(script_ref, Some(3))]);
        assert_eq!(doc.selection, vec![folder]);

        let inst = doc.dom.get_by_ref(part).unwrap();
        assert_eq!(inst.name, "RenamedHero");
        assert_eq!(inst.parent(), folder);
        assert!(matches!(
            inst.properties.get(&rbx_dom_weak::ustr("Transparency")),
            Some(Variant::Float32(f)) if (*f - 0.5).abs() < 1e-4
        ));
        let bucket_children = doc.dom.get_by_ref(folder).unwrap().children();
        assert!(
            bucket_children
                .iter()
                .any(|&r| doc.dom.get_by_ref(r).is_some_and(|i| i.name == "SpawnedPart"))
        );

        // Verify undo reverts addon mutations cleanly!
        assert!(doc.undo().is_some()); // undo reparent
        assert_eq!(doc.dom.get_by_ref(part).unwrap().parent(), ws);
    }

    #[test]
    fn explorer_badges_context_actions_and_properties_sections() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(ws, InstanceBuilder::new("Part").with_name("TaggedPart"));
        let folder = doc.insert(ws, InstanceBuilder::new("Folder").with_name("PlainFolder"));

        let addon = make_addon(
            "test.decor",
            r##"
            rustudio.explorer.on_badges(function()
                local out = {}
                for _, p in ipairs(rustudio.doc.find_by_class("BasePart")) do
                    out[p.id] = { text = "PART", color = "#4ade80", tooltip = "BasePart badge" }
                end
                return out
            end)

            rustudio.explorer.register_context_action("rename_it", {
                title = "Prefix with [X]",
                class_filter = { "BasePart" },
                min_selection = 1,
            }, function(ctx)
                rustudio.doc.rename(ctx.target_id, "[X] " .. ctx.target_name)
                rustudio.ui.open_panel("inspector")
            end)

            rustudio.properties.register_section("extra", {
                title = "Custom Inspector",
                class_filter = { "BasePart" },
                default_open = true,
            }, function(ui, ctx)
                ui:label("Inspecting: " .. ctx.primary_name)
                ui:pill(ctx.primary_class, "#60a5fa")
            end)
            "##,
            &[],
            &["ui", "doc.read", "doc.write"],
        );

        let mut host = AddonHost::in_memory();
        let mut caps = BTreeSet::new();
        caps.insert(Capability::Ui);
        caps.insert(Capability::DocRead);
        caps.insert(Capability::DocWrite);
        host.activate_addon_direct(&addon, caps).unwrap();
        host.sync_document(&doc);

        // Badges appear on Part, not Folder
        let part_id = crate::addons::doc_bridge::ref_id(part);
        let folder_id = crate::addons::doc_bridge::ref_id(folder);
        let badges = host.explorer_badges_for(&part_id);
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].text, "PART");
        assert_eq!(badges[0].tooltip.as_deref(), Some("BasePart badge"));
        assert!(host.explorer_badges_for(&folder_id).is_empty());

        // Context actions filter by Roblox class inheritance (Part is_a BasePart)
        let part_actions = host.explorer_context_actions_for("Part", 1);
        assert_eq!(part_actions.len(), 1);
        assert_eq!(part_actions[0].title, "Prefix with [X]");
        assert!(host.explorer_context_actions_for("Folder", 1).is_empty());

        // Invoking context action queues rename + open_panel
        host.invoke_explorer_context_action(&part_actions[0].full_id, &part_id, &[part_id.clone()]);
        let snap = host.doc_snapshot();
        let effects = crate::addons::doc_bridge::apply_doc_commands(
            &mut doc,
            &snap,
            host.drain_doc_commands(),
        );
        assert_eq!(doc.dom.get_by_ref(part).unwrap().name, "[X] TaggedPart");
        assert_eq!(effects.open_panels, vec!["test.decor:inspector".to_string()]);

        // Properties section matches Part (not Folder) and renders cleanly
        assert!(host.has_properties_sections_for("Part"));
        assert!(!host.has_properties_sections_for("Folder"));
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                host.render_properties_sections(ui, &part_id, "Part", "[X] TaggedPart", &[part_id.clone()]);
            });
        });
        out.textures_delta.clear();
        assert!(host.addon_logs("test.decor").iter().all(|l| !l.is_warn));
    }

    #[test]
    fn ui_canvas_table_and_new_widgets_render_without_error() {
        let addon = make_addon(
            "test.widgets",
            r##"
            local choice = "Alpha"
            local code = "local x = 1"
            rustudio.ui.register_panel("demo", { title = "Widgets" }, function(ui)
                ui:colored_label("Hello", "#4ade80")
                ui:pill("LIVE", "#60a5fa")
                ui:selectable(true, "Selected Item")
                ui:icon("search", 14, "#e2e8f0")
                choice = ui:combo("pick", choice, { "Alpha", "Beta" })
                ui:tree_node("group_1", "Group", true, function(sub)
                    sub:small("Inside tree node")
                end)
                code = ui:code_edit("snippet", code, 3)
                ui:table("tbl", { "Name", "Type" }, function(t)
                    t:row({ "Foo", { text = "Script", color = "#4ea1ff", monospace = true } })
                    t:button_row({ "Bar", "Remote" }, "Go")
                end)
                ui:canvas("cv", 240, 140, function(c)
                    c:clear("#14161f")
                    c:line(0, 0, 240, 140, 1, "#334155")
                    c:arrow(10, 20, 100, 20, 2, "#60a5fa")
                    c:bezier(10, 50, 80, 50, 120, 100, 200, 100, 2, "#f59e0b")
                    c:rect(20, 40, 80, 32, 6, "#1e293b", "#60a5fa", 1.5)
                    c:circle(180, 40, 14, "#4ade80", "#ffffff", 1)
                    c:text(60, 56, "Node", 12, "#ffffff", "center")
                end)
            end)
            "##,
            &[],
            &["ui"],
        );

        let mut host = AddonHost::in_memory();
        let mut caps = BTreeSet::new();
        caps.insert(Capability::Ui);
        host.activate_addon_direct(&addon, caps).unwrap();

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                host.render_panel(ui, "test.widgets:demo");
            });
        });
        out.textures_delta.clear();

        let logs = host.addon_logs("test.widgets");
        assert!(
            logs.iter().all(|l| !l.is_warn),
            "expected zero widget/canvas errors, got: {logs:?}"
        );
    }

    #[test]
    fn toolbar_buttons_register_filter_by_tab_update_state_and_invoke() {
        let addon = make_addon(
            "test.ribbon",
            r##"
            local clicks = 0
            rustudio.ribbon.register_button("ping", {
                label = "Ping",
                icon = "sparkles",
                tabs = { "home", "model" },
                color = "#f59e0b",
                tooltip = "Ping action",
            }, function()
                clicks += 1
                rustudio.ribbon.set_button_state("ping", {
                    active = (clicks % 2 == 1),
                    label = "Ping " .. tostring(clicks),
                })
            end)

            rustudio.ui.register_toolbar_button("toggle_panel", {
                label = "Tool",
                icon = "tools",
                tab = "all",
                panel = "main",
            })
            "##,
            &[],
            &["ui"],
        );

        let mut host = AddonHost::in_memory();
        let mut caps = BTreeSet::new();
        caps.insert(Capability::Ui);
        host.activate_addon_direct(&addon, caps).unwrap();

        let home = host.toolbar_buttons_for_tab("home");
        assert_eq!(home.len(), 2);
        let script = host.toolbar_buttons_for_tab("script");
        assert_eq!(script.len(), 1);
        assert_eq!(script[0].label, "Tool");

        // Invoking callback-backed button updates its active state & label
        assert_eq!(host.invoke_toolbar_button("test.ribbon:ping"), None);
        let updated = host
            .toolbar_buttons_for_addon("test.ribbon")
            .into_iter()
            .find(|b| b.local_id == "ping")
            .unwrap();
        assert!(updated.active);
        assert_eq!(updated.label, "Ping 1");

        // Invoking panel-backed button with no callback returns its bound panel ID
        assert_eq!(
            host.invoke_toolbar_button("test.ribbon:toggle_panel").as_deref(),
            Some("test.ribbon:main")
        );
    }

    #[test]
    fn viewport_overlay_api_projects_and_draws_3d_primitives() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
        use rustudio_core::doc::Document;

        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("TargetPart")
                .with_property("Size", Variant::Vector3(Vector3::new(6.0, 4.0, 8.0)))
                .with_property(
                    "CFrame",
                    Variant::CFrame(CFrame::new(Vector3::new(0.0, 2.0, 0.0), Matrix3::identity())),
                ),
        );
        doc.selection = vec![part];

        let addon = make_addon(
            "test.vp",
            r##"
            rustudio.viewport.on_overlay(function(vp)
                local w = vp:width()
                local h = vp:height()
                local cx, cy, cz = vp:camera_pos()
                local fx, fy, fz = vp:camera_forward()
                assert(w > 0 and h > 0)
                assert(type(cx) == "number" and type(fx) == "number")
                local sel = rustudio.doc.selection()
                for _, id in ipairs(sel) do
                    local cx, cy, cz, sx, sy, sz = vp:part_bounds(id)
                    if cx then
                        vp:box3d(cx, cy, cz, sx, sy, sz, 2.0, "#38bdf8")
                        vp:line3d(cx, cy, cz, cx + 4, cy, cz, 2.0, "#ef4444")
                        vp:arrow3d(cx, cy, cz, cx, cy + 4, cz, 2.0, "#22c55e")
                        vp:sphere3d(cx, cy, cz, 5.0, 1.5, "#f59e0b")
                        vp:point3d(cx, cy, cz, 4.0, "#ffffff")
                        vp:label3d(cx, cy + 3, cz, "Target", "#0f172acc", "#e2e8f0")
                    end
                end
                vp:rect2d(8, 8, 120, 24, 4, "#0f172acc", "#38bdf8", 1.0)
                vp:text2d(16, 14, "HUD OK", 12, "#ffffff")
                rustudio.log("vp_ok")
            end)
            "##,
            &[],
            &["ui", "doc.read"],
        );
        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(&addon, BTreeSet::from([Capability::Ui, Capability::DocRead]))
            .unwrap();
        host.sync_document(&doc);
        assert!(host.has_viewport_overlays());

        let mut scene = rustudio_render::scene::Scene::default();
        scene.sync(&mut doc);
        let cam = rustudio_render::camera::Camera::default();
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
                host.render_viewport_overlays(ui.painter(), rect, &cam, &scene);
            });
        });
        out.textures_delta.clear();

        let logs = host.addon_logs("test.vp");
        assert!(logs.iter().any(|l| l.message == "vp_ok"), "logs: {logs:?}");
        assert!(logs.iter().all(|l| !l.is_warn), "unexpected warnings: {logs:?}");
    }

    #[test]
    fn rgba_textures_widgets_and_custom_modals_render_cleanly() {
        let addon = make_addon(
            "test.widgets",
            r##"
            local buf = buffer.create(4 * 4 * 4)
            for i = 0, 15 do
                buffer.writeu8(buf, i * 4, 255)
                buffer.writeu8(buf, i * 4 + 1, 64)
                buffer.writeu8(buf, i * 4 + 2, 128)
                buffer.writeu8(buf, i * 4 + 3, 255)
            end
            local raw = buffer.tostring(buf)
            local col = "#38bdf8"
            local num = 4.5

            rustudio.ui.register_modal("info", { title = "Info Modal", width = 360, height = 220 }, function(ui)
                ui:heading("Modal Works")
                ui:progress_bar(0.75, "75%")
                rustudio.log("modal_rendered")
            end)

            rustudio.commands.register("open", { title = "Open Modal" }, function()
                rustudio.ui.open_modal("info")
            end)

            rustudio.ui.register_panel("main", { title = "Widgets" }, function(ui)
                ui:frame({ padding = 6 }, function(box)
                    col = box:color_picker("Accent", col)
                    box:color_swatch(col, 18, true)
                    num = box:drag_value(num, 0.5, 0, 10)
                    box:progress_bar(0.5, "Half")
                    box:image_rgba("preview", 32, 32, 4, 4, raw, true)
                    box:canvas("c1", 64, 64, function(c)
                        c:draw_rgba("canvas_tex", 0, 0, 64, 64, 4, 4, raw, true)
                    end)
                end)
                rustudio.log("panel_rendered")
            end)
            "##,
            &[],
            &["ui", "commands"],
        );
        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(&addon, BTreeSet::from([Capability::Ui, Capability::Commands]))
            .unwrap();
        host.invoke_command("test.widgets:open").unwrap();

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                host.render_panel(ui, "test.widgets:main");
            });
            host.render_modals(ui.ctx());
        });
        out.textures_delta.clear();

        let logs = host.addon_logs("test.widgets");
        assert!(logs.iter().any(|l| l.message == "panel_rendered"), "logs: {logs:?}");
        assert!(logs.iter().any(|l| l.message == "modal_rendered"), "logs: {logs:?}");
        assert!(logs.iter().all(|l| !l.is_warn), "unexpected warnings: {logs:?}");
    }

    #[test]
    fn script_provider_replaces_editor_and_writes_back_source() {
        let addon = make_addon(
            "test.custom_ed",
            r##"
            rustudio.editor.register_provider("custom", { title = "Custom Ed", active = true }, function(ui, script)
                ui:label("Editing " .. script.name)
                if not string.find(script.source, "edited") then
                    script:set_source(script.source .. "\n-- edited")
                end
            end)
            "##,
            &[],
            &["ui", "script_editor.edit"],
        );
        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &addon,
            BTreeSet::from([Capability::Ui, Capability::ScriptEditorEdit]),
        )
        .unwrap();
        assert_eq!(
            host.active_script_provider().map(|(_, fid, _)| fid),
            Some("test.custom_ed:custom".to_string())
        );

        let ctx = egui::Context::default();
        let mut edited_out = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                edited_out = host.render_script_provider(
                    ui,
                    "ref-1",
                    "Main",
                    "Script",
                    "ServerScriptService.Main",
                    "print('hi')",
                );
            });
        });
        out.textures_delta.clear();
        assert_eq!(edited_out.as_deref(), Some("print('hi')\n-- edited"));

        host.disable_active_script_provider();
        assert!(host.active_script_provider().is_none());
    }

    #[test]
    fn http_capability_enforces_domain_allowlist_and_round_trips_localhost() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let server_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = r#"[{"oldId":1111111,"newId":2222222}]"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let mut addon = make_addon(
            "test.http_addon",
            &format!(
                r##"
                local req_id = nil
                rustudio.commands.register("check", {{ title = "Check" }}, function()
                    local blocked_ok = pcall(function()
                        rustudio.http.request({{ method = "GET", url = "https://evil.example/data" }})
                    end)
                    assert(not blocked_ok, "non-allowlisted domain must be rejected")

                    local enc = rustudio.http.json_encode({{ ids = {{ 1111111, 2222222 }} }})
                    assert(enc == '{{"ids":[1111111,2222222]}}', "integer JSON expected, got: " .. enc)

                    req_id = rustudio.http.request({{
                        method = "GET",
                        url = "http://127.0.0.1:{port}/",
                    }})
                end)
                rustudio.commands.register("poll", {{ title = "Poll" }}, function()
                    if not req_id then return end
                    local r = rustudio.http.poll(req_id)
                    if r then
                        req_id = nil
                        assert(r.ok == true and r.status == 200)
                        local parsed = rustudio.http.json_decode(r.body)
                        assert(parsed[1].oldId == 1111111 and parsed[1].newId == 2222222)
                        rustudio.log("http_ok")
                    end
                end)
                "##
            ),
            &[],
            &["commands", "http"],
        );
        addon.manifest.permissions.http_domains = vec!["127.0.0.1".to_string()];

        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &addon,
            BTreeSet::from([Capability::Commands, Capability::Http]),
        )
        .unwrap();
        host.invoke_command("test.http_addon:check").unwrap();

        let mut got_ok = false;
        for _ in 0..40 {
            host.invoke_command("test.http_addon:poll").unwrap();
            if host
                .addon_logs("test.http_addon")
                .iter()
                .any(|l| l.message == "http_ok")
            {
                got_ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = server_handle.join();
        assert!(
            got_ok,
            "expected http_ok log, got: {:?}",
            host.addon_logs("test.http_addon")
        );
    }

    #[test]
    fn doc_batch_set_props_preserves_content_variants_and_cloud_info() {
        use rbx_dom_weak::types::{Content, ContentId, Variant};
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_account::cloud::{CloudOrigin, CreatorKind};

        let addon = make_addon(
            "test.batch_doc",
            r##"
            rustudio.commands.register("run", { title = "Run" }, function()
                local info = rustudio.doc.cloud_info()
                assert(info ~= nil and info.place_id == 55667788 and info.is_group == true)
                local anims = rustudio.doc.find_by_class("Animation")
                local meshes = rustudio.doc.find_by_class("MeshPart")
                local scripts = rustudio.doc.find_by_class("Script")
                assert(#anims == 1 and #meshes == 1 and #scripts == 1)
                assert(rustudio.doc.get_prop(meshes[1].id, "MeshContent") == "rbxassetid://23456789")
                rustudio.doc.batch_set_props("Test Batch Replace", {
                    { id = anims[1].id, prop = "AnimationId", value = "rbxassetid://87654321" },
                    { id = meshes[1].id, prop = "MeshId", value = "rbxassetid://98765432" },
                    { id = meshes[1].id, prop = "MeshContent", value = "rbxassetid://98765432" },
                    { id = scripts[1].id, prop = "Source", value = "local a = 'rbxassetid://87654321'\n" },
                })
            end)
            "##,
            &[],
            &["commands", "doc.read", "doc.write"],
        );

        let mut doc = Document::new_place();
        doc.cloud = Some(CloudOrigin {
            universe_id: 990011,
            place_id: 55667788,
            creator_id: 424242,
            creator_type: CreatorKind::Group,
            creator_name: "TestStudio".into(),
            ..Default::default()
        });
        let ws = doc.dom.root_ref();
        let anim_ref = doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("RunAnim")
                .with_property("AnimationId", Variant::ContentId(ContentId::from("rbxassetid://12345678"))),
        );
        let mesh_ref = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("SwordMesh")
                .with_property("MeshId", Variant::ContentId(ContentId::from("rbxassetid://23456789")))
                .with_property("MeshContent", Variant::Content(Content::from_uri("rbxassetid://23456789"))),
        );
        let script_ref = doc.insert(
            ws,
            InstanceBuilder::new("Script")
                .with_name("Loader")
                .with_property(
                    "Source",
                    Variant::String("local a = 'rbxassetid://12345678'\n".into()),
                ),
        );

        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &addon,
            BTreeSet::from([Capability::Commands, Capability::DocRead, Capability::DocWrite]),
        )
        .unwrap();
        host.sync_document(&doc);
        host.invoke_command("test.batch_doc:run").unwrap();

        let snap = host.doc_snapshot();
        let effects = crate::addons::doc_bridge::apply_doc_commands(
            &mut doc,
            &snap,
            host.drain_doc_commands(),
        );
        assert!(effects.mutated);
        assert_eq!(
            doc.prop(anim_ref, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://87654321")))
        );
        assert_eq!(
            doc.prop(mesh_ref, "MeshId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://98765432")))
        );
        assert_eq!(
            doc.prop(mesh_ref, "MeshContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://98765432")))
        );
        assert_eq!(
            doc.prop(script_ref, "Source"),
            Some(Variant::String("local a = 'rbxassetid://87654321'\n".into()))
        );

        // Single Ctrl+Z undo restores all 4 properties at once.
        assert!(doc.undo().is_some());
        assert_eq!(
            doc.prop(anim_ref, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://12345678")))
        );
        assert_eq!(
            doc.prop(mesh_ref, "MeshContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://23456789")))
        );
    }

    #[test]
    fn lazy_doc_sync_defers_full_snapshot_until_tree_read() {
        use rbx_dom_weak::InstanceBuilder;

        let addon = make_addon(
            "test.lazy_doc",
            r##"
            local opened = 0
            local scanned = 0
            rustudio.doc.on_place_opened(function(info)
                opened += 1
                assert(info.title == "LazyPlace")
            end)
            rustudio.commands.register("meta_only", { title = "Meta Only" }, function()
                assert(rustudio.doc.place_title() == "LazyPlace")
                assert(rustudio.doc.root() ~= nil)
                assert(#rustudio.doc.selection() == 1)
            end)
            rustudio.commands.register("scan_tree", { title = "Scan Tree" }, function()
                local parts = rustudio.doc.find_by_class("Part")
                local names = {}
                for _, p in ipairs(parts) do names[p.name] = true end
                assert(names["P1"] and names["P2b"], "expected P1 and P2b in snapshot")
            end)
            "##,
            &[],
            &["commands", "doc.read"],
        );

        let mut doc = rustudio_core::doc::Document::new_place();
        doc.title = "LazyPlace".into();
        let ws = doc.workspace().unwrap();
        let p1 = doc.insert(ws, InstanceBuilder::new("Part").with_name("P1"));
        doc.selection = vec![p1];

        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &addon,
            BTreeSet::from([Capability::Commands, Capability::DocRead]),
        )
        .unwrap();

        // Lazy sync + metadata-only reads must NOT build a full DocSnapshot.
        host.sync_document_lazy(&doc);
        assert_eq!(host.doc_cell.borrow().full_build_count, 0);

        host.with_doc(&doc, |h| h.invoke_command("test.lazy_doc:meta_only"))
            .unwrap();
        assert_eq!(host.doc_cell.borrow().full_build_count, 0);

        // Mutating the document repeatedly (e.g. gizmo drag / rapid edits) must STILL not
        // build a full DocSnapshot while nothing reads the tree.
        let p2 = doc.insert(ws, InstanceBuilder::new("Part").with_name("P2"));
        doc.rename(p2, "P2b");
        host.sync_document_lazy(&doc);
        assert_eq!(host.doc_cell.borrow().full_build_count, 0);

        // The exact first tree read materializes the snapshot once and caches it.
        host.with_doc(&doc, |h| h.invoke_command("test.lazy_doc:scan_tree"))
            .unwrap();
        assert_eq!(host.doc_cell.borrow().full_build_count, 1);

        // Subsequent tree reads on the unchanged doc reuse the cached snapshot.
        host.with_doc(&doc, |h| h.invoke_command("test.lazy_doc:scan_tree"))
            .unwrap();
        assert_eq!(host.doc_cell.borrow().full_build_count, 1);

        // Selection-only changes must not trigger a full rebuild either.
        doc.selection = vec![p2];
        host.sync_document_lazy(&doc);
        host.with_doc(&doc, |h| h.invoke_command("test.lazy_doc:scan_tree"))
            .unwrap();
        assert_eq!(host.doc_cell.borrow().full_build_count, 1);
    }

    #[test]
    fn doc_children_and_find_by_class_support_pagination() {
        use rbx_dom_weak::InstanceBuilder;

        let addon = make_addon(
            "test.doc_pagination",
            r##"
            rustudio.commands.register("check", { title = "Check" }, function()
                local folders = rustudio.doc.find_by_class("Folder")
                local box = nil
                for _, f in ipairs(folders) do
                    if f.name == "BigBox" then box = f.id end
                end
                assert(box ~= nil, "BigBox folder missing")

                -- Paginated children() slices.
                local c1 = rustudio.doc.children(box, 0, 2)
                local c2 = rustudio.doc.children(box, 2, 2)
                local c3 = rustudio.doc.children(box, 4, 2)
                local c4 = rustudio.doc.children(box, 5, 2)
                assert(#c1 == 2 and c1[1].name == "Item1" and c1[2].name == "Item2")
                assert(#c2 == 2 and c2[1].name == "Item3" and c2[2].name == "Item4")
                assert(#c3 == 1 and c3[1].name == "Item5")
                assert(#c4 == 0)

                -- Unpaginated children() still returns all 5.
                local call_all = rustudio.doc.children(box)
                assert(#call_all == 5)

                -- Paginated find_by_class() slices.
                local p1 = rustudio.doc.find_by_class("Animation", 0, 2)
                local p2 = rustudio.doc.find_by_class("Animation", 2, 2)
                local p3 = rustudio.doc.find_by_class("Animation", 4, 2)
                local p4 = rustudio.doc.find_by_class("Animation", 10, 2)
                assert(#p1 == 2 and #p2 == 2 and #p3 == 1 and #p4 == 0)
                local seen = {}
                for _, list in ipairs({ p1, p2, p3 }) do
                    for _, node in ipairs(list) do
                        seen[node.name] = true
                    end
                end
                for i = 1, 5 do
                    assert(seen["Item" .. i], "missing paginated Animation Item" .. i)
                end

                -- Unpaginated find_by_class() still returns all 5.
                assert(#rustudio.doc.find_by_class("Animation") == 5)

                -- Empty class returns 0 in O(1), and multi-class / base-class queries paginate cleanly.
                assert(#rustudio.doc.find_by_class("Sound") == 0)
                local all_bp = rustudio.doc.find_by_class("BasePart")
                assert(#all_bp >= 2, "expected at least 2 BaseParts")
                local bp1 = rustudio.doc.find_by_class("BasePart", 0, 1)
                local bp2 = rustudio.doc.find_by_class("BasePart", 1, #all_bp)
                assert(#bp1 == 1 and #bp2 == #all_bp - 1 and bp1[1].id ~= bp2[1].id)
                local multi = rustudio.doc.find_by_classes({ "Animation", "MeshPart" })
                assert(#multi == 6, "expected 5 Animations + 1 MeshPart")
            end)
            "##,
            &[],
            &["commands", "doc.read"],
        );

        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let folder = doc.insert(ws, InstanceBuilder::new("Folder").with_name("BigBox"));
        for i in 1..=5 {
            doc.insert(
                folder,
                InstanceBuilder::new("Animation").with_name(format!("Item{i}")),
            );
        }
        doc.insert(ws, InstanceBuilder::new("Part").with_name("BlockA"));
        doc.insert(ws, InstanceBuilder::new("MeshPart").with_name("MeshB"));

        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &addon,
            BTreeSet::from([Capability::Commands, Capability::DocRead]),
        )
        .unwrap();
        host.sync_document(&doc);
        host.invoke_command("test.doc_pagination:check").unwrap();
    }

    #[test]
    fn transient_panel_timeout_recovers_while_consecutive_timeouts_pause() {
        let mut host = AddonHost::in_memory();
        let addon = make_addon(
            "test.panel_timeout",
            r#"
            local frame = 0
            rustudio.ui.register_panel("main", { title = "Timeout Test" }, function(ui)
                frame += 1
                if frame == 1 then
                    while true do end
                end
                ui:label("recovered:" .. tostring(frame))
                rustudio.log("recovered:" .. tostring(frame))
            end)
            "#,
            &[],
            &["ui"],
        );
        host.activate_addon_direct(&addon, cap_set(&[Capability::Ui]))
            .expect("activate");

        let ctx = egui::Context::default();
        // Frame 1: single transient timeout must NOT permanently brick the panel.
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(
                host.render_panel(ui, "test.panel_timeout:main"),
                PanelUiAction::None
            );
        });
        out1.textures_delta.clear();
        assert_eq!(
            host.runtime_status("test.panel_timeout"),
            AddonRuntimeStatus::Running
        );
        assert_eq!(host.instances["test.panel_timeout"].consecutive_timeouts, 1);

        // Frame 2: panel renders normally and resets `consecutive_timeouts`.
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(
                host.render_panel(ui, "test.panel_timeout:main"),
                PanelUiAction::None
            );
        });
        out2.textures_delta.clear();
        assert_eq!(host.instances["test.panel_timeout"].consecutive_timeouts, 0);
        assert!(
            host.addon_logs("test.panel_timeout")
                .iter()
                .any(|l| l.message == "recovered:2"),
            "expected panel to recover after transient timeout: {:?}",
            host.addon_logs("test.panel_timeout")
        );

        // Persistent infinite loop still pauses the addon after MAX_CONSECUTIVE_TIMEOUTS frames.
        let runaway = make_addon(
            "test.panel_runaway",
            r#"
            rustudio.ui.register_panel("main", { title = "Runaway" }, function(_ui)
                while true do end
            end)
            "#,
            &[],
            &["ui"],
        );
        host.activate_addon_direct(&runaway, cap_set(&[Capability::Ui]))
            .expect("activate runaway");
        for _ in 0..MAX_CONSECUTIVE_TIMEOUTS {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = host.render_panel(ui, "test.panel_runaway:main");
            });
            out.textures_delta.clear();
        }
        assert!(matches!(
            host.runtime_status("test.panel_runaway"),
            AddonRuntimeStatus::Error(ref msg) if msg.contains("consecutive timeouts")
        ));
    }

    #[test]
    fn http_roblox_auth_capability_status_and_origin_enforcement() {
        // 1. Addon WITHOUT `roblox.auth` cannot query status or send `auth = "roblox"`.
        let mut unprivileged = make_addon(
            "test.http_no_roblox_auth",
            r#"
            rustudio.commands.register("check", { title = "Check" }, function()
                local ok1, err1 = pcall(function()
                    return rustudio.http.roblox_auth_status()
                end)
                assert(not ok1 and tostring(err1):find("roblox.auth", 1, true))
                local ok2, err2 = pcall(function()
                    return rustudio.http.request({
                        method = "GET",
                        url = "https://users.roblox.com/v1/users/authenticated",
                        auth = "roblox",
                    })
                end)
                assert(not ok2 and tostring(err2):find("roblox.auth", 1, true))
                rustudio.log("denied_ok")
            end)
            "#,
            &[],
            &["commands", "http"],
        );
        unprivileged.manifest.permissions.http_domains = vec!["users.roblox.com".to_string()];

        let mut host = AddonHost::in_memory();
        host.activate_addon_direct(
            &unprivileged,
            cap_set(&[Capability::Commands, Capability::Http]),
        )
        .expect("activate unprivileged");
        host.invoke_command("test.http_no_roblox_auth:check").unwrap();
        assert!(
            host.addon_logs("test.http_no_roblox_auth")
                .iter()
                .any(|l| l.message == "denied_ok")
        );

        // 2. Addon WITH `roblox.auth` sees signed-out vs signed-in metadata, cannot send
        //    `auth = "roblox"` to non-`https://*.roblox.com` hosts, and gets a clean 401
        //    when RusTudio is signed out.
        let mut authed = make_addon(
            "test.http_with_roblox_auth",
            r#"
            local pending_id = nil
            rustudio.commands.register("check_signed_out", { title = "Check Out" }, function()
                local st = rustudio.http.roblox_auth_status()
                assert(st.signed_in == false and st.user_id == nil)
                local ok_bad_host, err_bad_host = pcall(function()
                    return rustudio.http.request({
                        method = "GET",
                        url = "https://evil.example.com/steal",
                        auth = "roblox",
                    })
                end)
                assert(not ok_bad_host and tostring(err_bad_host):find("https://*.roblox.com", 1, true))
                local ok_http, err_http = pcall(function()
                    return rustudio.http.request({
                        method = "GET",
                        url = "http://users.roblox.com/v1/users/authenticated",
                        auth = "roblox",
                    })
                end)
                assert(not ok_http and tostring(err_http):find("https://*.roblox.com", 1, true))
                pending_id = rustudio.http.request({
                    method = "GET",
                    url = "https://users.roblox.com/v1/users/authenticated",
                    auth = "roblox",
                })
                local resp = rustudio.http.poll(pending_id)
                assert(resp ~= nil and resp.ok == false and resp.status == 401)
                rustudio.log("signed_out_ok")
            end)
            rustudio.commands.register("check_signed_in", { title = "Check In" }, function()
                local st = rustudio.http.roblox_auth_status()
                assert(st.signed_in == true)
                assert(st.user_id == 12345678)
                assert(st.username == "BuilderBob")
                assert(st.display_name == "Bob")
                rustudio.log("signed_in_ok")
            end)
            "#,
            &[],
            &["commands", "http", "roblox.auth"],
        );
        authed.manifest.permissions.http_domains = vec![
            "users.roblox.com".to_string(),
            "evil.example.com".to_string(),
        ];

        host.activate_addon_direct(
            &authed,
            cap_set(&[Capability::Commands, Capability::Http, Capability::RobloxAuth]),
        )
        .expect("activate authed");
        host.invoke_command("test.http_with_roblox_auth:check_signed_out")
            .unwrap();
        assert!(
            host.addon_logs("test.http_with_roblox_auth")
                .iter()
                .any(|l| l.message == "signed_out_ok")
        );

        host.sync_roblox_auth(
            true,
            Some(12345678),
            Some("BuilderBob"),
            Some("Bob"),
            #[cfg(not(target_arch = "wasm32"))]
            None,
        );
        host.invoke_command("test.http_with_roblox_auth:check_signed_in")
            .unwrap();
        assert!(
            host.addon_logs("test.http_with_roblox_auth")
                .iter()
                .any(|l| l.message == "signed_in_ok")
        );
    }
}
