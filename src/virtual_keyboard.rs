//! Optional floating Virtual Keyboard for Mobile & Tablet Studio.
//!
//! Designed alongside the unified Virtual Mouse (`virtual_mouse::VirtualMousePad`):
//! - **Collapsed Quick-Key Bar**: a slim draggable glass pill with sticky
//!   `Ctrl`/`Shift`/`Alt` modifiers, customizable pinned hotkeys (default
//!   `R`, `T`, `SPC`, `DEL`, `ESC` — ideal for Moon Animator & Studio plugins),
//!   and an expand button.
//! - **Expanded Compact Keyboard**: a translucent draggable 5-row keyboard
//!   (`Esc`/numbers/`Fn`→`F1–F12`, QWERTY, ASDF, ZXCV, Space + Arrows) with an
//!   inline **Edit Bar** mode to pin/unpin up to 8 keys onto the Quick-Key Bar.
//! - Injects genuine `egui::Event::Key` + `raw.modifiers` (and `Event::Text`
//!   when a text field has focus) in `raw_input_hook`, so plugins
//!   (`UserInputService`, `PluginMouse`), Studio shortcuts, and Playtest all
//!   receive real key-down / key-up / modifier transitions automatically.

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};

use crate::android_bridge::{self, HapticKind};
use crate::mobile_ui::{glass_ink, glass_surface, glass_text};
use rustudio_engine::theme;

/// Hold duration (seconds) on a modifier key without chording another key to
/// latch it on (matches `VIRTUAL_CURSOR_LATCH_HOLD_S`).
pub const VIRTUAL_KEY_LATCH_HOLD_S: f64 = 0.28;

/// Maximum number of customizable quick keys on the collapsed Quick-Key Bar.
pub const MAX_PINNED_KEYS: usize = 8;

/// Default pinned keys on the Quick-Key Bar (Moon Animator & general Studio).
pub const DEFAULT_PINNED_KEYS: &[&str] = &["R", "T", "Space", "Delete", "Escape"];

#[cfg(target_arch = "wasm32")]
const VIRTUAL_KEYBOARD_MOBILE_STORAGE_KEY: &str = "rustudio_mobile_virtual_keyboard_v1";
#[cfg(target_arch = "wasm32")]
const VIRTUAL_KEYBOARD_DESKTOP_STORAGE_KEY: &str = "rustudio_desktop_virtual_keyboard_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VirtualModifier {
    Shift,
    Ctrl,
    Alt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModifierMode {
    #[default]
    Off,
    /// Armed for the next key press, then automatically clears after release.
    OneShot,
    /// Latched until tapped again (double-tap or long-press).
    Latched,
}

#[derive(Debug, Clone, Copy)]
pub struct VirtualKeySpec {
    /// Stable identifier used for persistence and lookup (e.g. `"R"`, `"Space"`).
    pub id: &'static str,
    /// Compact display label on a key cap.
    pub label: &'static str,
    /// Optional shifted label shown when Shift is active.
    pub shift_label: Option<&'static str>,
    /// Corresponding `egui::Key`.
    pub key: egui::Key,
    /// Optional printable text `(unshifted, shifted)` emitted when a text field has focus.
    pub text: Option<(&'static str, &'static str)>,
}

/// Complete catalog of keys supported by the Virtual Keyboard.
pub const KEY_CATALOG: &[VirtualKeySpec] = &[
    // Top row (numbers + punctuation + control)
    VirtualKeySpec { id: "Escape", label: "ESC", shift_label: None, key: egui::Key::Escape, text: None },
    VirtualKeySpec { id: "1", label: "1", shift_label: Some("!"), key: egui::Key::Num1, text: Some(("1", "!")) },
    VirtualKeySpec { id: "2", label: "2", shift_label: Some("@"), key: egui::Key::Num2, text: Some(("2", "@")) },
    VirtualKeySpec { id: "3", label: "3", shift_label: Some("#"), key: egui::Key::Num3, text: Some(("3", "#")) },
    VirtualKeySpec { id: "4", label: "4", shift_label: Some("$"), key: egui::Key::Num4, text: Some(("4", "$")) },
    VirtualKeySpec { id: "5", label: "5", shift_label: Some("%"), key: egui::Key::Num5, text: Some(("5", "%")) },
    VirtualKeySpec { id: "6", label: "6", shift_label: Some("^"), key: egui::Key::Num6, text: Some(("6", "^")) },
    VirtualKeySpec { id: "7", label: "7", shift_label: Some("&"), key: egui::Key::Num7, text: Some(("7", "&")) },
    VirtualKeySpec { id: "8", label: "8", shift_label: Some("*"), key: egui::Key::Num8, text: Some(("8", "*")) },
    VirtualKeySpec { id: "9", label: "9", shift_label: Some("("), key: egui::Key::Num9, text: Some(("9", "(")) },
    VirtualKeySpec { id: "0", label: "0", shift_label: Some(")"), key: egui::Key::Num0, text: Some(("0", ")")) },
    VirtualKeySpec { id: "-", label: "-", shift_label: Some("_"), key: egui::Key::Minus, text: Some(("-", "_")) },
    VirtualKeySpec { id: "=", label: "=", shift_label: Some("+"), key: egui::Key::Equals, text: Some(("=", "+")) },
    VirtualKeySpec { id: "Backspace", label: "BKSP", shift_label: None, key: egui::Key::Backspace, text: None },
    // Function keys (Fn layer)
    VirtualKeySpec { id: "F1", label: "F1", shift_label: None, key: egui::Key::F1, text: None },
    VirtualKeySpec { id: "F2", label: "F2", shift_label: None, key: egui::Key::F2, text: None },
    VirtualKeySpec { id: "F3", label: "F3", shift_label: None, key: egui::Key::F3, text: None },
    VirtualKeySpec { id: "F4", label: "F4", shift_label: None, key: egui::Key::F4, text: None },
    VirtualKeySpec { id: "F5", label: "F5", shift_label: None, key: egui::Key::F5, text: None },
    VirtualKeySpec { id: "F6", label: "F6", shift_label: None, key: egui::Key::F6, text: None },
    VirtualKeySpec { id: "F7", label: "F7", shift_label: None, key: egui::Key::F7, text: None },
    VirtualKeySpec { id: "F8", label: "F8", shift_label: None, key: egui::Key::F8, text: None },
    VirtualKeySpec { id: "F9", label: "F9", shift_label: None, key: egui::Key::F9, text: None },
    VirtualKeySpec { id: "F10", label: "F10", shift_label: None, key: egui::Key::F10, text: None },
    VirtualKeySpec { id: "F11", label: "F11", shift_label: None, key: egui::Key::F11, text: None },
    VirtualKeySpec { id: "F12", label: "F12", shift_label: None, key: egui::Key::F12, text: None },
    VirtualKeySpec { id: "Insert", label: "INS", shift_label: None, key: egui::Key::Insert, text: None },
    // QWERTY row
    VirtualKeySpec { id: "Tab", label: "TAB", shift_label: None, key: egui::Key::Tab, text: None },
    VirtualKeySpec { id: "Q", label: "Q", shift_label: None, key: egui::Key::Q, text: Some(("q", "Q")) },
    VirtualKeySpec { id: "W", label: "W", shift_label: None, key: egui::Key::W, text: Some(("w", "W")) },
    VirtualKeySpec { id: "E", label: "E", shift_label: None, key: egui::Key::E, text: Some(("e", "E")) },
    VirtualKeySpec { id: "R", label: "R", shift_label: None, key: egui::Key::R, text: Some(("r", "R")) },
    VirtualKeySpec { id: "T", label: "T", shift_label: None, key: egui::Key::T, text: Some(("t", "T")) },
    VirtualKeySpec { id: "Y", label: "Y", shift_label: None, key: egui::Key::Y, text: Some(("y", "Y")) },
    VirtualKeySpec { id: "U", label: "U", shift_label: None, key: egui::Key::U, text: Some(("u", "U")) },
    VirtualKeySpec { id: "I", label: "I", shift_label: None, key: egui::Key::I, text: Some(("i", "I")) },
    VirtualKeySpec { id: "O", label: "O", shift_label: None, key: egui::Key::O, text: Some(("o", "O")) },
    VirtualKeySpec { id: "P", label: "P", shift_label: None, key: egui::Key::P, text: Some(("p", "P")) },
    VirtualKeySpec { id: "[", label: "[", shift_label: Some("{"), key: egui::Key::OpenBracket, text: Some(("[", "{")) },
    VirtualKeySpec { id: "]", label: "]", shift_label: Some("}"), key: egui::Key::CloseBracket, text: Some(("]", "}")) },
    VirtualKeySpec { id: "\\", label: "\\", shift_label: Some("|"), key: egui::Key::Backslash, text: Some(("\\", "|")) },
    // ASDF row
    VirtualKeySpec { id: "A", label: "A", shift_label: None, key: egui::Key::A, text: Some(("a", "A")) },
    VirtualKeySpec { id: "S", label: "S", shift_label: None, key: egui::Key::S, text: Some(("s", "S")) },
    VirtualKeySpec { id: "D", label: "D", shift_label: None, key: egui::Key::D, text: Some(("d", "D")) },
    VirtualKeySpec { id: "F", label: "F", shift_label: None, key: egui::Key::F, text: Some(("f", "F")) },
    VirtualKeySpec { id: "G", label: "G", shift_label: None, key: egui::Key::G, text: Some(("g", "G")) },
    VirtualKeySpec { id: "H", label: "H", shift_label: None, key: egui::Key::H, text: Some(("h", "H")) },
    VirtualKeySpec { id: "J", label: "J", shift_label: None, key: egui::Key::J, text: Some(("j", "J")) },
    VirtualKeySpec { id: "K", label: "K", shift_label: None, key: egui::Key::K, text: Some(("k", "K")) },
    VirtualKeySpec { id: "L", label: "L", shift_label: None, key: egui::Key::L, text: Some(("l", "L")) },
    VirtualKeySpec { id: ";", label: ";", shift_label: Some(":"), key: egui::Key::Semicolon, text: Some((";", ":")) },
    VirtualKeySpec { id: "'", label: "'", shift_label: Some("\""), key: egui::Key::Quote, text: Some(("'", "\"")) },
    VirtualKeySpec { id: "Enter", label: "ENTER", shift_label: None, key: egui::Key::Enter, text: None },
    // ZXCV row
    VirtualKeySpec { id: "Z", label: "Z", shift_label: None, key: egui::Key::Z, text: Some(("z", "Z")) },
    VirtualKeySpec { id: "X", label: "X", shift_label: None, key: egui::Key::X, text: Some(("x", "X")) },
    VirtualKeySpec { id: "C", label: "C", shift_label: None, key: egui::Key::C, text: Some(("c", "C")) },
    VirtualKeySpec { id: "V", label: "V", shift_label: None, key: egui::Key::V, text: Some(("v", "V")) },
    VirtualKeySpec { id: "B", label: "B", shift_label: None, key: egui::Key::B, text: Some(("b", "B")) },
    VirtualKeySpec { id: "N", label: "N", shift_label: None, key: egui::Key::N, text: Some(("n", "N")) },
    VirtualKeySpec { id: "M", label: "M", shift_label: None, key: egui::Key::M, text: Some(("m", "M")) },
    VirtualKeySpec { id: ",", label: ",", shift_label: Some("<"), key: egui::Key::Comma, text: Some((",", "<")) },
    VirtualKeySpec { id: ".", label: ".", shift_label: Some(">"), key: egui::Key::Period, text: Some((".", ">")) },
    VirtualKeySpec { id: "/", label: "/", shift_label: Some("?"), key: egui::Key::Slash, text: Some(("/", "?")) },
    VirtualKeySpec { id: "Up", label: "↑", shift_label: None, key: egui::Key::ArrowUp, text: None },
    VirtualKeySpec { id: "Delete", label: "DEL", shift_label: None, key: egui::Key::Delete, text: None },
    // Bottom row
    VirtualKeySpec { id: "`", label: "`", shift_label: Some("~"), key: egui::Key::Backtick, text: Some(("`", "~")) },
    VirtualKeySpec { id: "Home", label: "HOME", shift_label: None, key: egui::Key::Home, text: None },
    VirtualKeySpec { id: "Space", label: "SPC", shift_label: None, key: egui::Key::Space, text: Some((" ", " ")) },
    VirtualKeySpec { id: "End", label: "END", shift_label: None, key: egui::Key::End, text: None },
    VirtualKeySpec { id: "Left", label: "←", shift_label: None, key: egui::Key::ArrowLeft, text: None },
    VirtualKeySpec { id: "Down", label: "↓", shift_label: None, key: egui::Key::ArrowDown, text: None },
    VirtualKeySpec { id: "Right", label: "→", shift_label: None, key: egui::Key::ArrowRight, text: None },
];

pub fn find_key(id: &str) -> Option<&'static VirtualKeySpec> {
    KEY_CATALOG.iter().find(|k| k.id == id)
}

/// A pinned Quick-Key Bar entry: either a single key (e.g. `"R"`) or a key
/// combination with modifiers (e.g. `"Ctrl+Z"`, `"Ctrl+Shift+Z"`, `"Alt+A"`).
#[derive(Debug, Clone, Copy)]
pub struct PinnedKeySpec {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub spec: &'static VirtualKeySpec,
}

impl PartialEq for PinnedKeySpec {
    fn eq(&self, other: &Self) -> bool {
        self.ctrl == other.ctrl
            && self.shift == other.shift
            && self.alt == other.alt
            && self.spec.id == other.spec.id
    }
}

impl Eq for PinnedKeySpec {}

impl PinnedKeySpec {
    pub const fn plain(spec: &'static VirtualKeySpec) -> Self {
        Self { ctrl: false, shift: false, alt: false, spec }
    }

    pub const fn has_modifiers(&self) -> bool {
        self.ctrl || self.shift || self.alt
    }

    pub fn modifiers(&self) -> egui::Modifiers {
        egui::Modifiers {
            alt: self.alt,
            ctrl: self.ctrl,
            shift: self.shift,
            mac_cmd: false,
            command: self.ctrl,
        }
    }

    pub fn canonical_id(&self) -> String {
        format_pinned_entry(self.ctrl, self.shift, self.alt, self.spec.id)
    }

    /// Compact modifier badge rendered at the top of a combo keycap.
    pub fn mod_badge(&self) -> Option<&'static str> {
        match (self.ctrl, self.shift, self.alt) {
            (false, false, false) => None,
            (true, false, false) => Some("CTRL"),
            (false, true, false) => Some("⇧"),
            (false, false, true) => Some("ALT"),
            (true, true, false) => Some("C+⇧"),
            (true, false, true) => Some("C+A"),
            (false, true, true) => Some("⇧+A"),
            (true, true, true) => Some("C⇧A"),
        }
    }

    /// Concise single-line label used in the Quick Keys preview chips.
    pub fn chip_label(&self) -> String {
        if !self.has_modifiers() {
            return self.spec.label.to_string();
        }
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.shift {
            s.push_str("⇧+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        s.push_str(self.spec.label);
        s
    }
}

pub fn format_pinned_entry(ctrl: bool, shift: bool, alt: bool, key_id: &str) -> String {
    let mut out = String::new();
    if ctrl {
        out.push_str("Ctrl+");
    }
    if shift {
        out.push_str("Shift+");
    }
    if alt {
        out.push_str("Alt+");
    }
    out.push_str(key_id);
    out
}

pub fn parse_pinned_entry(raw: &str) -> Option<PinnedKeySpec> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut rest = raw.trim();
    loop {
        if let Some((head, tail)) = rest.split_once('+') {
            if head.eq_ignore_ascii_case("ctrl") || head.eq_ignore_ascii_case("control") {
                ctrl = true;
                rest = tail;
                continue;
            }
            if head.eq_ignore_ascii_case("shift") {
                shift = true;
                rest = tail;
                continue;
            }
            if head.eq_ignore_ascii_case("alt") {
                alt = true;
                rest = tail;
                continue;
            }
        }
        break;
    }
    let spec = find_key(rest)?;
    Some(PinnedKeySpec { ctrl, shift, alt, spec })
}

/// Any entry that can live on the customizable Quick-Key Bar: a single key, a
/// modifier+key combo, or a standalone sticky/latchable modifier (`Ctrl`/`Shift`/`Alt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedEntry {
    Key(PinnedKeySpec),
    Modifier(VirtualModifier),
}

impl PinnedEntry {
    pub fn canonical_id(&self) -> String {
        match *self {
            Self::Key(k) => k.canonical_id(),
            Self::Modifier(VirtualModifier::Ctrl) => "Ctrl".to_string(),
            Self::Modifier(VirtualModifier::Shift) => "Shift".to_string(),
            Self::Modifier(VirtualModifier::Alt) => "Alt".to_string(),
        }
    }

    pub fn chip_label(&self) -> String {
        match *self {
            Self::Key(k) => k.chip_label(),
            Self::Modifier(VirtualModifier::Ctrl) => "CTRL".to_string(),
            Self::Modifier(VirtualModifier::Shift) => "⇧".to_string(),
            Self::Modifier(VirtualModifier::Alt) => "ALT".to_string(),
        }
    }

    pub fn is_accent(&self) -> bool {
        match *self {
            Self::Key(k) => k.has_modifiers(),
            Self::Modifier(_) => true,
        }
    }
}

pub fn parse_pinned_item(raw: &str) -> Option<PinnedEntry> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("ctrl") || trimmed.eq_ignore_ascii_case("control") {
        return Some(PinnedEntry::Modifier(VirtualModifier::Ctrl));
    }
    if trimmed.eq_ignore_ascii_case("shift") {
        return Some(PinnedEntry::Modifier(VirtualModifier::Shift));
    }
    if trimmed.eq_ignore_ascii_case("alt") {
        return Some(PinnedEntry::Modifier(VirtualModifier::Alt));
    }
    parse_pinned_entry(trimmed).map(PinnedEntry::Key)
}

#[derive(Debug, Clone, Copy)]
enum RowItem {
    Key(&'static str, f32),
    Mod(VirtualModifier, &'static str, f32),
    FnToggle(f32),
}

/// Every row sums to 14.4 units for crisp edge-to-edge alignment.
const ROW_1_NORMAL: &[RowItem] = &[
    RowItem::Key("Escape", 1.1),
    RowItem::Key("1", 1.0),
    RowItem::Key("2", 1.0),
    RowItem::Key("3", 1.0),
    RowItem::Key("4", 1.0),
    RowItem::Key("5", 1.0),
    RowItem::Key("6", 1.0),
    RowItem::Key("7", 1.0),
    RowItem::Key("8", 1.0),
    RowItem::Key("9", 1.0),
    RowItem::Key("0", 1.0),
    RowItem::Key("-", 1.0),
    RowItem::Key("=", 1.0),
    RowItem::Key("Backspace", 1.3),
];

const ROW_1_FN: &[RowItem] = &[
    RowItem::Key("Escape", 1.1),
    RowItem::Key("F1", 1.0),
    RowItem::Key("F2", 1.0),
    RowItem::Key("F3", 1.0),
    RowItem::Key("F4", 1.0),
    RowItem::Key("F5", 1.0),
    RowItem::Key("F6", 1.0),
    RowItem::Key("F7", 1.0),
    RowItem::Key("F8", 1.0),
    RowItem::Key("F9", 1.0),
    RowItem::Key("F10", 1.0),
    RowItem::Key("F11", 1.0),
    RowItem::Key("F12", 1.0),
    RowItem::Key("Insert", 1.3),
];

const ROW_2: &[RowItem] = &[
    RowItem::Key("Tab", 1.4),
    RowItem::Key("Q", 1.0),
    RowItem::Key("W", 1.0),
    RowItem::Key("E", 1.0),
    RowItem::Key("R", 1.0),
    RowItem::Key("T", 1.0),
    RowItem::Key("Y", 1.0),
    RowItem::Key("U", 1.0),
    RowItem::Key("I", 1.0),
    RowItem::Key("O", 1.0),
    RowItem::Key("P", 1.0),
    RowItem::Key("[", 1.0),
    RowItem::Key("]", 1.0),
    RowItem::Key("\\", 1.0),
];

const ROW_3: &[RowItem] = &[
    RowItem::Mod(VirtualModifier::Ctrl, "CTRL", 1.6),
    RowItem::Key("A", 1.0),
    RowItem::Key("S", 1.0),
    RowItem::Key("D", 1.0),
    RowItem::Key("F", 1.0),
    RowItem::Key("G", 1.0),
    RowItem::Key("H", 1.0),
    RowItem::Key("J", 1.0),
    RowItem::Key("K", 1.0),
    RowItem::Key("L", 1.0),
    RowItem::Key(";", 1.0),
    RowItem::Key("'", 1.0),
    RowItem::Key("Enter", 1.8),
];

const ROW_4: &[RowItem] = &[
    RowItem::Mod(VirtualModifier::Shift, "⇧", 1.8),
    RowItem::Key("Z", 1.0),
    RowItem::Key("X", 1.0),
    RowItem::Key("C", 1.0),
    RowItem::Key("V", 1.0),
    RowItem::Key("B", 1.0),
    RowItem::Key("N", 1.0),
    RowItem::Key("M", 1.0),
    RowItem::Key(",", 1.0),
    RowItem::Key(".", 1.0),
    RowItem::Key("/", 1.0),
    RowItem::Key("Up", 1.2),
    RowItem::Key("Delete", 1.4),
];

const ROW_5: &[RowItem] = &[
    RowItem::FnToggle(1.3),
    RowItem::Mod(VirtualModifier::Alt, "ALT", 1.4),
    RowItem::Key("`", 1.0),
    RowItem::Key("Home", 1.3),
    RowItem::Key("Space", 4.6),
    RowItem::Key("End", 1.2),
    RowItem::Key("Left", 1.2),
    RowItem::Key("Down", 1.2),
    RowItem::Key("Right", 1.2),
];

/// Minimum and maximum uniform scale factor for the Virtual Keyboard & Quick Bar.
pub const VIRTUAL_KEY_MIN_SCALE: f32 = 0.65;
pub const VIRTUAL_KEY_MAX_SCALE: f32 = 1.80;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedVirtualKeyboard {
    enabled: bool,
    #[serde(default)]
    expanded: bool,
    #[serde(default)]
    bar_vertical: bool,
    #[serde(default)]
    pinned_keys: Vec<String>,
    #[serde(default)]
    bar_pos: Option<[f32; 2]>,
    #[serde(default)]
    bar_scale: Option<f32>,
    #[serde(default)]
    panel_pos: Option<[f32; 2]>,
    #[serde(default)]
    panel_scale: Option<f32>,
}

impl Default for PersistedVirtualKeyboard {
    fn default() -> Self {
        Self {
            enabled: false,
            expanded: false,
            bar_vertical: false,
            pinned_keys: default_pinned_keys(),
            bar_pos: None,
            bar_scale: None,
            panel_pos: None,
            panel_scale: None,
        }
    }
}

fn default_pinned_keys() -> Vec<String> {
    DEFAULT_PINNED_KEYS.iter().map(|s| (*s).to_string()).collect()
}

fn sanitize_pinned_keys(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for id in raw {
        if let Some(parsed) = parse_pinned_item(&id) {
            let canon = parsed.canonical_id();
            if !out.contains(&canon) {
                out.push(canon);
                if out.len() >= MAX_PINNED_KEYS {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        default_pinned_keys()
    } else {
        out
    }
}

#[cfg(all(not(test), not(target_arch = "wasm32")))]
fn virtual_keyboard_config_path(mobile_ui: bool) -> std::path::PathBuf {
    let file = if mobile_ui {
        "mobile_virtual_keyboard.json"
    } else {
        "desktop_virtual_keyboard.json"
    };
    rustudio_core::paths::config().join("rustudio").join(file)
}

#[cfg(not(target_arch = "wasm32"))]
fn load_virtual_keyboard_from_path(path: &std::path::Path) -> PersistedVirtualKeyboard {
    let Ok(bytes) = std::fs::read(path) else {
        return PersistedVirtualKeyboard::default();
    };
    let Ok(mut parsed) = serde_json::from_slice::<PersistedVirtualKeyboard>(&bytes) else {
        return PersistedVirtualKeyboard::default();
    };
    parsed.pinned_keys = sanitize_pinned_keys(parsed.pinned_keys);
    parsed
}

#[cfg(not(target_arch = "wasm32"))]
fn save_virtual_keyboard_to_path(path: &std::path::Path, cfg: &PersistedVirtualKeyboard) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, json);
    }
}

fn load_virtual_keyboard_config(mobile_ui: bool) -> PersistedVirtualKeyboard {
    #[cfg(test)]
    {
        let _ = mobile_ui;
        return PersistedVirtualKeyboard::default();
    }
    #[cfg(all(not(test), target_arch = "wasm32"))]
    {
        let key = if mobile_ui {
            VIRTUAL_KEYBOARD_MOBILE_STORAGE_KEY
        } else {
            VIRTUAL_KEYBOARD_DESKTOP_STORAGE_KEY
        };
        let parsed = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|s| s.get_item(key).ok().flatten())
            .and_then(|raw| serde_json::from_str::<PersistedVirtualKeyboard>(&raw).ok());
        if let Some(mut cfg) = parsed {
            cfg.pinned_keys = sanitize_pinned_keys(cfg.pinned_keys);
            cfg
        } else {
            PersistedVirtualKeyboard::default()
        }
    }
    #[cfg(all(not(test), not(target_arch = "wasm32")))]
    {
        load_virtual_keyboard_from_path(&virtual_keyboard_config_path(mobile_ui))
    }
}

fn save_virtual_keyboard_config(mobile_ui: bool, cfg: &PersistedVirtualKeyboard) {
    #[cfg(all(not(test), target_arch = "wasm32"))]
    {
        let key = if mobile_ui {
            VIRTUAL_KEYBOARD_MOBILE_STORAGE_KEY
        } else {
            VIRTUAL_KEYBOARD_DESKTOP_STORAGE_KEY
        };
        if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            if let Ok(raw) = serde_json::to_string(cfg) {
                let _ = s.set_item(key, &raw);
            }
        }
    }
    #[cfg(all(not(test), not(target_arch = "wasm32")))]
    {
        save_virtual_keyboard_to_path(&virtual_keyboard_config_path(mobile_ui), cfg);
    }
    #[cfg(test)]
    let _ = (mobile_ui, cfg);
}

#[derive(Debug, Clone)]
struct PendingVirtualKey {
    spec: &'static VirtualKeySpec,
    pressed: bool,
    modifiers: egui::Modifiers,
    consumes_oneshot: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct ModifierSlot {
    mode: ModifierMode,
    held: bool,
    touch: Option<(egui::TouchId, f64, bool, bool)>, // (id, start_t, used_as_chord, latched_on_hold)
}

impl ModifierSlot {
    fn is_active(&self) -> bool {
        self.held || self.mode != ModifierMode::Off
    }

    fn reset(&mut self) {
        self.mode = ModifierMode::Off;
        self.held = false;
        self.touch = None;
    }
}

#[derive(Debug, Clone, Copy)]
enum HitTarget {
    Key(PinnedKeySpec),
    Modifier(VirtualModifier),
    FnToggle,
}

/// Floating on-screen Virtual Keyboard state for Mobile & Tablet Studio.
#[derive(Debug, Clone)]
pub struct VirtualKeyboardState {
    pub enabled: bool,
    pub expanded: bool,
    pub bar_vertical: bool,
    pub pin_edit_mode: bool,
    pub fn_layer: bool,
    pub pinned_keys: Vec<String>,
    pub bar_pos: Option<Pos2>,
    pub bar_scale: f32,
    pub panel_pos: Option<Pos2>,
    pub panel_scale: f32,
    pub panel_rect: Rect,
    /// True during any frame where `inject_into_raw_input` delivered virtual
    /// keyboard keys or modifier transitions, allowing `plugin_keys` to route
    /// them to plugins even if a plugin widget was recently tapped.
    pub frame_has_virtual_keys: bool,
    pin_edit_ctrl: bool,
    pin_edit_shift: bool,
    pin_edit_alt: bool,
    shift: ModifierSlot,
    ctrl: ModifierSlot,
    alt: ModifierSlot,
    key_touches: Vec<(egui::TouchId, PinnedKeySpec)>,
    drag_touch: Option<(egui::TouchId, Pos2)>,
    resize_touch: Option<(egui::TouchId, Pos2)>,
    mouse_held_key: Option<PinnedKeySpec>,
    mouse_held_mod: Option<(VirtualModifier, f64, bool, bool)>,
    keys_down: Vec<PinnedKeySpec>,
    pending_events: Vec<PendingVirtualKey>,
    deferred_releases: Vec<PendingVirtualKey>,
    clear_oneshot_next_frame: bool,
    last_injected_mods: egui::Modifiers,
    /// Tracks which UI mode (`mobile_ui()`) this keyboard state belongs to so
    /// Mobile UI and Desktop UI persist completely independent settings/layouts.
    mode_mobile: bool,
}

impl Default for VirtualKeyboardState {
    fn default() -> Self {
        let mode_mobile = rustudio_core::rustudio_settings::mobile_ui();
        let cfg = load_virtual_keyboard_config(mode_mobile);
        let opt_pos = |p: Option<[f32; 2]>| {
            p.filter(|v| v[0].is_finite() && v[1].is_finite())
                .map(|v| Pos2::new(v[0], v[1]))
        };
        let opt_scale = |s: Option<f32>| {
            s.filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.clamp(VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE))
                .unwrap_or(1.0)
        };
        Self {
            enabled: cfg.enabled,
            expanded: cfg.expanded,
            bar_vertical: cfg.bar_vertical,
            pin_edit_mode: false,
            fn_layer: false,
            pinned_keys: cfg.pinned_keys,
            bar_pos: opt_pos(cfg.bar_pos),
            bar_scale: opt_scale(cfg.bar_scale),
            panel_pos: opt_pos(cfg.panel_pos),
            panel_scale: opt_scale(cfg.panel_scale),
            panel_rect: Rect::NOTHING,
            frame_has_virtual_keys: false,
            pin_edit_ctrl: false,
            pin_edit_shift: false,
            pin_edit_alt: false,
            shift: ModifierSlot::default(),
            ctrl: ModifierSlot::default(),
            alt: ModifierSlot::default(),
            key_touches: Vec::new(),
            drag_touch: None,
            resize_touch: None,
            mouse_held_key: None,
            mouse_held_mod: None,
            keys_down: Vec::new(),
            pending_events: Vec::new(),
            deferred_releases: Vec::new(),
            clear_oneshot_next_frame: false,
            last_injected_mods: egui::Modifiers::NONE,
            mode_mobile,
        }
    }
}

impl VirtualKeyboardState {
    /// Reloads persisted Virtual Keyboard state when switching between Mobile
    /// UI and Desktop UI so each mode keeps independent enabled/position/scale/pins.
    pub fn sync_mode(&mut self, mobile_ui: bool) {
        if self.mode_mobile == mobile_ui {
            return;
        }
        self.mode_mobile = mobile_ui;
        let cfg = load_virtual_keyboard_config(mobile_ui);
        let opt_pos = |p: Option<[f32; 2]>| {
            p.filter(|v| v[0].is_finite() && v[1].is_finite())
                .map(|v| Pos2::new(v[0], v[1]))
        };
        let opt_scale = |s: Option<f32>| {
            s.filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v.clamp(VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE))
                .unwrap_or(1.0)
        };
        self.enabled = cfg.enabled;
        self.expanded = cfg.expanded;
        self.bar_vertical = cfg.bar_vertical;
        self.pinned_keys = cfg.pinned_keys;
        self.bar_pos = opt_pos(cfg.bar_pos);
        self.bar_scale = opt_scale(cfg.bar_scale);
        self.panel_pos = opt_pos(cfg.panel_pos);
        self.panel_scale = opt_scale(cfg.panel_scale);
        self.panel_rect = Rect::NOTHING;
        self.pin_edit_mode = false;
        self.drag_touch = None;
        self.resize_touch = None;
        self.key_touches.clear();
        self.mouse_held_key = None;
        self.mouse_held_mod = None;
    }

    fn persist(&self) {
        save_virtual_keyboard_config(
            self.mode_mobile,
            &PersistedVirtualKeyboard {
                enabled: self.enabled,
                expanded: self.expanded,
                bar_vertical: self.bar_vertical,
                pinned_keys: self.pinned_keys.clone(),
                bar_pos: self.bar_pos.map(|p| [p.x, p.y]),
                bar_scale: Some(self.bar_scale),
                panel_pos: self.panel_pos.map(|p| [p.x, p.y]),
                panel_scale: Some(self.panel_scale),
            },
        );
    }

    fn clear_pin_edit_modifiers(&mut self) {
        self.pin_edit_ctrl = false;
        self.pin_edit_shift = false;
        self.pin_edit_alt = false;
    }

    fn toggle_pin_edit_modifier(&mut self, kind: VirtualModifier) {
        match kind {
            VirtualModifier::Ctrl => self.pin_edit_ctrl = !self.pin_edit_ctrl,
            VirtualModifier::Shift => self.pin_edit_shift = !self.pin_edit_shift,
            VirtualModifier::Alt => self.pin_edit_alt = !self.pin_edit_alt,
        }
    }

    fn pin_edit_modifier_active(&self, kind: VirtualModifier) -> bool {
        match kind {
            VirtualModifier::Ctrl => self.pin_edit_ctrl,
            VirtualModifier::Shift => self.pin_edit_shift,
            VirtualModifier::Alt => self.pin_edit_alt,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            if !enabled {
                self.release_all_active();
                self.pin_edit_mode = false;
                self.clear_pin_edit_modifiers();
                self.panel_rect = Rect::NOTHING;
            }
            self.persist();
        }
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        if self.expanded != expanded {
            self.expanded = expanded;
            if !expanded {
                self.pin_edit_mode = false;
                self.clear_pin_edit_modifiers();
            }
            self.persist();
        }
    }

    pub fn is_pinned(&self, entry: &str) -> bool {
        let Some(parsed) = parse_pinned_item(entry) else {
            return false;
        };
        let canon = parsed.canonical_id();
        self.pinned_keys.iter().any(|k| k == &canon)
    }

    pub fn is_pinned_combo(&self, ctrl: bool, shift: bool, alt: bool, key_id: &str) -> bool {
        let canon = format_pinned_entry(ctrl, shift, alt, key_id);
        self.pinned_keys.iter().any(|k| k == &canon)
    }

    /// Toggles a key, key combo, or standalone modifier (`"R"`, `"Ctrl+Z"`, `"Ctrl"`)
    /// in the customizable Quick-Key Bar (1..=MAX_PINNED_KEYS).
    /// Returns true if the pinned list changed.
    pub fn toggle_pinned(&mut self, entry: &str) -> bool {
        let Some(parsed) = parse_pinned_item(entry) else {
            return false;
        };
        let canon = parsed.canonical_id();
        if let Some(idx) = self.pinned_keys.iter().position(|k| k == &canon) {
            if self.pinned_keys.len() <= 1 {
                return false;
            }
            self.pinned_keys.remove(idx);
            self.persist();
            true
        } else if self.pinned_keys.len() < MAX_PINNED_KEYS {
            self.pinned_keys.push(canon);
            self.persist();
            true
        } else {
            false
        }
    }

    pub fn toggle_pinned_combo(&mut self, ctrl: bool, shift: bool, alt: bool, key_id: &str) -> bool {
        let entry = format_pinned_entry(ctrl, shift, alt, key_id);
        self.toggle_pinned(&entry)
    }

    pub fn reset_pinned_keys(&mut self) {
        self.pinned_keys = default_pinned_keys();
        self.persist();
    }

    pub fn active_modifiers(&self) -> egui::Modifiers {
        let mut shift = self.shift.is_active();
        let mut ctrl = self.ctrl.is_active();
        let mut alt = self.alt.is_active();
        for k in &self.keys_down {
            shift |= k.shift;
            ctrl |= k.ctrl;
            alt |= k.alt;
        }
        egui::Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd: false,
            command: ctrl,
        }
    }

    fn mod_slot(&self, kind: VirtualModifier) -> &ModifierSlot {
        match kind {
            VirtualModifier::Shift => &self.shift,
            VirtualModifier::Ctrl => &self.ctrl,
            VirtualModifier::Alt => &self.alt,
        }
    }

    fn mod_slot_mut(&mut self, kind: VirtualModifier) -> &mut ModifierSlot {
        match kind {
            VirtualModifier::Shift => &mut self.shift,
            VirtualModifier::Ctrl => &mut self.ctrl,
            VirtualModifier::Alt => &mut self.alt,
        }
    }

    pub fn is_touch_owned(&self, id: egui::TouchId) -> bool {
        self.key_touches.iter().any(|(tid, _)| *tid == id)
            || self.drag_touch.is_some_and(|(tid, _)| tid == id)
            || self.resize_touch.is_some_and(|(tid, _)| tid == id)
            || self.shift.touch.is_some_and(|(tid, _, _, _)| tid == id)
            || self.ctrl.touch.is_some_and(|(tid, _, _, _)| tid == id)
            || self.alt.touch.is_some_and(|(tid, _, _, _)| tid == id)
    }

    pub fn has_pending_work(&self) -> bool {
        !self.pending_events.is_empty()
            || !self.deferred_releases.is_empty()
            || self.clear_oneshot_next_frame
            || self.last_injected_mods != self.active_modifiers()
            || self.shift.touch.is_some()
            || self.ctrl.touch.is_some()
            || self.alt.touch.is_some()
            || self.mouse_held_mod.is_some()
    }

    pub fn press_key(&mut self, spec: &'static VirtualKeySpec) {
        self.press_pinned(PinnedKeySpec::plain(spec));
    }

    pub fn press_pinned(&mut self, pinned: PinnedKeySpec) {
        // Mark any currently held modifier touch as having been used as a chord
        // so lifting the modifier thumb afterward won't leave it armed.
        for kind in [VirtualModifier::Shift, VirtualModifier::Ctrl, VirtualModifier::Alt] {
            let slot = self.mod_slot_mut(kind);
            if let Some((_, _, used_as_chord, _)) = &mut slot.touch {
                *used_as_chord = true;
            }
        }
        if let Some((_, _, used_as_chord, _)) = &mut self.mouse_held_mod {
            *used_as_chord = true;
        }
        if !self.keys_down.contains(&pinned) {
            self.keys_down.push(pinned);
        }
        let mods = self.active_modifiers();
        self.pending_events.push(PendingVirtualKey {
            spec: pinned.spec,
            pressed: true,
            modifiers: mods,
            consumes_oneshot: false,
        });
    }

    pub fn release_key(&mut self, spec: &'static VirtualKeySpec) {
        self.release_pinned(PinnedKeySpec::plain(spec));
    }

    pub fn release_pinned(&mut self, pinned: PinnedKeySpec) {
        let was_down = self.keys_down.contains(&pinned);
        if !was_down {
            return;
        }
        // Capture modifiers BEFORE removing `pinned` so the release event
        // carries the combo's modifiers (e.g. LeftControl held across Z Up).
        let mods = self.active_modifiers();
        self.keys_down.retain(|k| *k != pinned);
        let has_oneshot = self.shift.mode == ModifierMode::OneShot
            || self.ctrl.mode == ModifierMode::OneShot
            || self.alt.mode == ModifierMode::OneShot;
        let ev = PendingVirtualKey {
            spec: pinned.spec,
            pressed: false,
            modifiers: mods,
            consumes_oneshot: has_oneshot,
        };
        // If this key's press is still waiting in `pending_events` (same-frame
        // quick tap), defer its release by one frame so `key_down` / `IsKeyDown`
        // observes the key held for at least one full frame.
        let pressed_this_frame = self
            .pending_events
            .iter()
            .any(|p| p.pressed && p.spec.id == pinned.spec.id);
        if pressed_this_frame {
            self.deferred_releases.push(ev);
        } else {
            self.pending_events.push(ev);
        }
    }

    pub fn begin_modifier(&mut self, kind: VirtualModifier, touch_id: Option<egui::TouchId>, now: f64) {
        let slot = self.mod_slot_mut(kind);
        slot.held = true;
        if let Some(id) = touch_id {
            slot.touch = Some((id, now, false, false));
        }
    }

    pub fn tick_modifier_holds(&mut self, now: f64) -> bool {
        let mut latched_any = false;
        for kind in [VirtualModifier::Shift, VirtualModifier::Ctrl, VirtualModifier::Alt] {
            let slot = self.mod_slot_mut(kind);
            if let Some((_, start_t, used_as_chord, latched_on_hold)) = &mut slot.touch {
                if !*used_as_chord
                    && !*latched_on_hold
                    && slot.mode != ModifierMode::Latched
                    && (now - *start_t) >= VIRTUAL_KEY_LATCH_HOLD_S
                {
                    slot.mode = ModifierMode::Latched;
                    *latched_on_hold = true;
                    latched_any = true;
                }
            }
        }
        if let Some((kind, start_t, used_as_chord, latched_on_hold)) = self.mouse_held_mod {
            if !used_as_chord
                && !latched_on_hold
                && self.mod_slot(kind).mode != ModifierMode::Latched
                && (now - start_t) >= VIRTUAL_KEY_LATCH_HOLD_S
            {
                self.mouse_held_mod = Some((kind, start_t, used_as_chord, true));
                self.mod_slot_mut(kind).mode = ModifierMode::Latched;
                latched_any = true;
            }
        }
        latched_any
    }

    pub fn end_modifier(&mut self, kind: VirtualModifier) {
        let slot = self.mod_slot_mut(kind);
        let info = slot.touch.take();
        slot.held = false;
        let (used_as_chord, latched_on_hold) = info
            .map(|(_, _, chord, latched)| (chord, latched))
            .unwrap_or((false, false));
        if used_as_chord || latched_on_hold {
            return;
        }
        slot.mode = match slot.mode {
            ModifierMode::Off => ModifierMode::OneShot,
            ModifierMode::OneShot => ModifierMode::Latched,
            ModifierMode::Latched => ModifierMode::Off,
        };
    }

    fn end_mouse_modifier(&mut self) {
        let Some((kind, _, used_as_chord, latched_on_hold)) = self.mouse_held_mod.take() else {
            return;
        };
        let slot = self.mod_slot_mut(kind);
        slot.held = false;
        if used_as_chord || latched_on_hold {
            return;
        }
        slot.mode = match slot.mode {
            ModifierMode::Off => ModifierMode::OneShot,
            ModifierMode::OneShot => ModifierMode::Latched,
            ModifierMode::Latched => ModifierMode::Off,
        };
    }

    fn clear_oneshot_modifiers(&mut self) {
        for kind in [VirtualModifier::Shift, VirtualModifier::Ctrl, VirtualModifier::Alt] {
            let slot = self.mod_slot_mut(kind);
            if slot.mode == ModifierMode::OneShot {
                slot.mode = ModifierMode::Off;
            }
        }
    }

    pub fn release_all_active(&mut self) {
        let mods = self.active_modifiers();
        let down = std::mem::take(&mut self.keys_down);
        for pinned in down {
            self.pending_events.push(PendingVirtualKey {
                spec: pinned.spec,
                pressed: false,
                modifiers: mods,
                consumes_oneshot: false,
            });
        }
        self.key_touches.clear();
        self.drag_touch = None;
        self.mouse_held_key = None;
        self.mouse_held_mod = None;
        self.shift.reset();
        self.ctrl.reset();
        self.alt.reset();
        self.clear_oneshot_next_frame = false;
    }

    /// Injects queued Virtual Keyboard key events and active modifiers into
    /// `raw` at the start of the frame (`raw_input_hook`).
    pub fn inject_into_raw_input(&mut self, raw: &mut egui::RawInput, text_focus_active: bool) {
        if self.clear_oneshot_next_frame {
            self.clear_oneshot_next_frame = false;
            self.clear_oneshot_modifiers();
        }

        let drained = std::mem::take(&mut self.pending_events);
        if !self.deferred_releases.is_empty() {
            self.pending_events.append(&mut self.deferred_releases);
        }

        let mut effective_mods = self.active_modifiers();
        let mut schedule_clear_oneshot = false;
        for ev in &drained {
            effective_mods.shift |= ev.modifiers.shift;
            effective_mods.ctrl |= ev.modifiers.ctrl;
            effective_mods.command |= ev.modifiers.command;
            effective_mods.alt |= ev.modifiers.alt;
            if ev.consumes_oneshot {
                schedule_clear_oneshot = true;
            }
        }
        if schedule_clear_oneshot {
            self.clear_oneshot_next_frame = true;
        }

        let mods_changed = effective_mods != self.last_injected_mods;
        self.last_injected_mods = effective_mods;
        self.frame_has_virtual_keys = !drained.is_empty() || mods_changed;

        if mods_changed {
            raw.events.push(egui::Event::ModifiersChanged(effective_mods));
        } else if !effective_mods.is_none() {
            for ev in &mut raw.events {
                if let egui::Event::ModifiersChanged(m) = ev {
                    m.shift |= effective_mods.shift;
                    m.ctrl |= effective_mods.ctrl;
                    m.command |= effective_mods.command;
                    m.alt |= effective_mods.alt;
                }
            }
        }

        for ev in drained {
            raw.events.push(egui::Event::Key {
                key: ev.spec.key,
                physical_key: Some(ev.spec.key),
                pressed: ev.pressed,
                repeat: false,
                modifiers: ev.modifiers,
            });
            if ev.pressed
                && text_focus_active
                && !ev.modifiers.ctrl
                && !ev.modifiers.command
                && !ev.modifiers.alt
            {
                if let Some((normal, shifted)) = ev.spec.text {
                    let s = if ev.modifiers.shift { shifted } else { normal };
                    raw.events.push(egui::Event::Text(s.to_string()));
                }
            }
        }
    }

    fn key_is_down(&self, id: &str) -> bool {
        self.keys_down.iter().any(|k| !k.has_modifiers() && k.spec.id == id)
    }

    fn pinned_is_down(&self, pinned: PinnedKeySpec) -> bool {
        self.keys_down.contains(&pinned)
    }

    /// Renders the floating Virtual Keyboard overlay (either collapsed
    /// Quick-Key Bar or expanded Compact Keyboard) and processes touch/pointer
    /// interactions.
    pub fn show_ui(
        &mut self,
        ctx: &egui::Context,
        screen: Rect,
        insets: [f32; 4],
        portrait: bool,
        drawer_shift: f32,
        default_bar_top: bool,
    ) {
        if !self.enabled {
            self.panel_rect = Rect::NOTHING;
            return;
        }

        let (now, touch_events, any_touches, no_touches) = ctx.input(|i| {
            let evs: Vec<(egui::TouchId, egui::TouchPhase, Pos2)> = i
                .events
                .iter()
                .filter_map(|ev| match *ev {
                    egui::Event::Touch { id, phase, pos, .. } => Some((id, phase, pos)),
                    _ => None,
                })
                .collect();
            let any_t = i.any_touches();
            (i.time, evs, any_t, !any_t && !i.pointer.any_down())
        });
        let touch_mode = !touch_events.is_empty()
            || any_touches
            || !self.key_touches.is_empty()
            || self.drag_touch.is_some()
            || self.resize_touch.is_some()
            || self.shift.touch.is_some()
            || self.ctrl.touch.is_some()
            || self.alt.touch.is_some();

        let mut hit_targets: Vec<(Rect, HitTarget)> = Vec::new();
        let mut drag_rect = Rect::NOTHING;
        let mut resize_rect = Rect::NOTHING;
        let mut toggle_expand = false;
        let mut toggle_bar_vertical = false;
        let mut toggle_pin_edit = false;
        let mut reset_pins = false;
        let mut drag_delta_mouse = Vec2::ZERO;
        let mut resize_delta_mouse = Vec2::ZERO;
        let mut persist_layout = false;
        let mut mouse_clicked_key: Option<PinnedKeySpec> = None;
        let mut mouse_pressed_key: Option<PinnedKeySpec> = None;
        let mut mouse_pressed_mod: Option<VirtualModifier> = None;
        let mut mouse_clicked_pin_mod: Option<VirtualModifier> = None;
        let mut unpin_entry: Option<String> = None;
        let mut mouse_clicked_fn = false;

        let safe_left = screen.min.x + insets[0].max(6.0);
        let safe_right = (screen.max.x - insets[2].max(6.0) - drawer_shift).max(safe_left + 180.0);
        let safe_top = screen.min.y + insets[1].max(6.0);
        let safe_bottom = (screen.max.y - insets[3].max(6.0)).max(safe_top + 120.0);
        let safe_w = (safe_right - safe_left).max(200.0);
        let safe_h = (safe_bottom - safe_top).max(120.0);

        let mut base_bar_size = Vec2::ZERO;
        let mut bar_max_scale = VIRTUAL_KEY_MAX_SCALE;
        let mut base_panel_size = Vec2::ZERO;
        let mut panel_max_scale = VIRTUAL_KEY_MAX_SCALE;
        let mut reset_scale = false;

        if !self.expanded {
            // === Collapsed Quick-Key Bar (horizontal or vertical, only user-pinned items) ===
            let pinned_items: Vec<PinnedEntry> = self
                .pinned_keys
                .iter()
                .filter_map(|id| parse_pinned_item(id))
                .collect();
            let vertical = self.bar_vertical;
            let base_gap = 3.0f32;
            let base_pad = 5.0f32;
            let count = pinned_items.len().max(1);
            let (base_bar_w, base_bar_h, base_key_w, base_key_h) = if !vertical {
                let base_grip_w = 13.0f32;
                let base_expand_w = 28.0f32;
                let base_util_w = 16.0f32; // stacked frameless [ rotate / resize ]
                let base_fixed_w = base_pad * 2.0
                    + base_grip_w
                    + base_expand_w
                    + base_util_w
                    + base_gap * 2.0;
                let avail_for_keys = (safe_w - 8.0 - base_fixed_w - base_gap * (count as f32)).max(60.0);
                let kw = (avail_for_keys / count as f32).clamp(28.0, 40.0);
                let bw = (base_fixed_w + count as f32 * kw + count as f32 * base_gap)
                    .min((safe_w - 4.0).max(140.0));
                let bh = 30.0 + base_pad * 2.0;
                (bw, bh, kw, 30.0)
            } else {
                let base_grip_h = 13.0f32;
                let base_expand_h = 24.0f32;
                let base_util_h = 16.0f32; // side-by-side frameless [ rotate | resize ]
                let base_fixed_h = base_pad * 2.0
                    + base_grip_h
                    + base_expand_h
                    + base_util_h
                    + base_gap * 2.0;
                let avail_for_keys = (safe_h - 64.0 - base_fixed_h - base_gap * (count as f32)).max(60.0);
                let kh = (avail_for_keys / count as f32).clamp(22.0, 34.0);
                let kw = 38.0f32;
                let bw = kw + base_pad * 2.0;
                let bh = (base_fixed_h + count as f32 * kh + count as f32 * base_gap)
                    .min((safe_h - 48.0).max(140.0));
                (bw, bh, kw, kh)
            };
            base_bar_size = Vec2::new(base_bar_w, base_bar_h);

            bar_max_scale = ((safe_w - 6.0) / base_bar_w)
                .min((safe_h - 48.0) / base_bar_h)
                .clamp(VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE);
            let scale = self.bar_scale.clamp(VIRTUAL_KEY_MIN_SCALE, bar_max_scale);

            let gap = (base_gap * scale).max(1.5);
            let pad = (base_pad * scale).round().clamp(3.0, 14.0);
            let frame_cr = (12.0 * scale).round().clamp(8.0, 20.0) as u8;
            let key_cr = (7.0 * scale).round().clamp(4.0, 12.0) as u8;

            let (bar_w, bar_h, inner_w, key_w, key_h) = if !vertical {
                let grip_w = 13.0 * scale;
                let expand_w = 28.0 * scale;
                let util_w = 16.0 * scale;
                let kh = (base_key_h * scale).max(20.0);
                let bw = (base_bar_w * scale).min((safe_w - 4.0).max(120.0));
                let bh = kh + pad * 2.0;
                let iw = (bw - pad * 2.0).max(100.0);
                let used_fixed = grip_w + expand_w + util_w + gap * ((2 + count) as f32);
                let kw = ((iw - used_fixed) / count as f32).max(20.0);
                (bw, bh, iw, kw, kh)
            } else {
                let grip_h = 13.0 * scale;
                let expand_h = 24.0 * scale;
                let util_h = 16.0 * scale;
                let kw = (base_key_w * scale).max(28.0);
                let bw = kw + pad * 2.0;
                let bh = (base_bar_h * scale).min((safe_h - 48.0).max(120.0));
                let ih = (bh - pad * 2.0).max(90.0);
                let used_fixed = grip_h + expand_h + util_h + gap * ((2 + count) as f32);
                let kh = ((ih - used_fixed) / count as f32).max(18.0);
                (bw, bh, kw, kw, kh)
            };

            let default_pos = if !vertical {
                let default_y = if default_bar_top {
                    (safe_top + 52.0).clamp(safe_top, (safe_bottom - bar_h).max(safe_top))
                } else {
                    (safe_bottom - bar_h - 32.0).clamp(safe_top, (safe_bottom - bar_h).max(safe_top))
                };
                Pos2::new(
                    (safe_left + (safe_w - bar_w) * 0.5).clamp(safe_left, (safe_right - bar_w).max(safe_left)),
                    default_y,
                )
            } else {
                Pos2::new(
                    (safe_left + 8.0).clamp(safe_left, (safe_right - bar_w).max(safe_left)),
                    (safe_top + (safe_h - bar_h) * 0.42).clamp(safe_top + 48.0, (safe_bottom - bar_h).max(safe_top)),
                )
            };
            let pos = self
                .bar_pos
                .map(|p| {
                    Pos2::new(
                        p.x.clamp(safe_left, (safe_right - bar_w).max(safe_left)),
                        p.y.clamp(safe_top, (safe_bottom - bar_h).max(safe_top)),
                    )
                })
                .unwrap_or(default_pos);

            let shifted = self.shift.is_active();
            let area_resp = egui::Area::new(egui::Id::new("mobile_virtual_keyboard_bar"))
                .order(egui::Order::Tooltip)
                .fixed_pos(pos)
                .interactable(true)
                .show(ctx, |ui| {
                    let frame = egui::Frame::NONE
                        .fill(glass_surface(238))
                        .stroke(Stroke::new(1.0, glass_ink(58)))
                        .corner_radius(CornerRadius::same(frame_cr))
                        .inner_margin(egui::Margin::same(pad as i8));
                    frame.show(ui, |ui| {
                        ui.set_width(inner_w);
                        let mut paint_pinned_items = |ui: &mut egui::Ui| {
                            for &item in &pinned_items {
                                let (r, resp) = ui.allocate_exact_size(Vec2::new(key_w, key_h), Sense::click_and_drag());
                                match item {
                                    PinnedEntry::Modifier(kind) => {
                                        hit_targets.push((r, HitTarget::Modifier(kind)));
                                        let slot = self.mod_slot(kind);
                                        let lbl = match kind {
                                            VirtualModifier::Ctrl => "CTRL",
                                            VirtualModifier::Shift => "⇧",
                                            VirtualModifier::Alt => "ALT",
                                        };
                                        paint_modifier_cap(ui.painter(), r, lbl, slot.mode, slot.held, 10.0 * scale, key_cr);
                                        if !touch_mode
                                            && resp.is_pointer_button_down_on()
                                            && ctx.input(|i| i.pointer.primary_pressed())
                                        {
                                            mouse_pressed_mod = Some(kind);
                                        }
                                    }
                                    PinnedEntry::Key(pinned) => {
                                        hit_targets.push((r, HitTarget::Key(pinned)));
                                        let down = self.pinned_is_down(pinned);
                                        let lbl = if !pinned.has_modifiers() && shifted {
                                            pinned.spec.shift_label.unwrap_or(pinned.spec.label)
                                        } else {
                                            pinned.spec.label
                                        };
                                        let base_fs = if lbl.len() > 2 { 9.5 } else { 11.5 };
                                        paint_pinned_key_cap(ui.painter(), r, pinned, lbl, down, base_fs * scale, key_cr);
                                        if !touch_mode {
                                            if resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) {
                                                mouse_pressed_key = Some(pinned);
                                            } else if resp.clicked() && self.mouse_held_key.is_none() {
                                                mouse_clicked_key = Some(pinned);
                                            }
                                        }
                                    }
                                }
                            }
                        };

                        if !vertical {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(gap, 0.0);

                                // Left drag grip (double-tap/click rotates Horizontal <-> Vertical)
                                let (gr, gresp) = ui.allocate_exact_size(Vec2::new(13.0 * scale, key_h), Sense::click_and_drag());
                                drag_rect = gr;
                                if gresp.double_clicked() {
                                    toggle_bar_vertical = true;
                                }
                                if !touch_mode && gresp.dragged() {
                                    drag_delta_mouse = gresp.drag_delta();
                                }
                                if !touch_mode && gresp.drag_stopped() {
                                    persist_layout = true;
                                }
                                paint_grip_dots(ui.painter(), gr, gresp.dragged() || self.drag_touch.is_some());

                                paint_pinned_items(ui);

                                // Expand full keyboard button
                                let (er, eresp) = ui.allocate_exact_size(Vec2::new(28.0 * scale, key_h), Sense::click());
                                let p = ui.painter();
                                p.rect_filled(er, CornerRadius::same(key_cr), glass_ink(if eresp.hovered() { 34 } else { 20 }));
                                p.rect_stroke(er, CornerRadius::same(key_cr), Stroke::new(1.0, glass_ink(44)), egui::StrokeKind::Inside);
                                let icon_pad = (er.width().min(er.height()) * 0.22).clamp(4.0, 10.0);
                                rustudio_engine::ti::paint(p, er.shrink(icon_pad), "keyboard", theme::text());
                                if eresp.clicked() {
                                    toggle_expand = true;
                                }

                                // Right-end frameless utility column: [ Rotate / Resize ]
                                let util_w = 16.0 * scale;
                                let half_h = ((key_h - 1.0) * 0.5).max(10.0);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 1.0);
                                    let (rotr, rotresp) = ui.allocate_exact_size(Vec2::new(util_w, half_h), Sense::click());
                                    let rot_col = if rotresp.hovered() || rotresp.is_pointer_button_down_on() {
                                        theme::accent()
                                    } else {
                                        glass_ink(145)
                                    };
                                    let ic_sz = Vec2::splat((rotr.width().min(rotr.height()) * 0.85).clamp(10.0, 18.0));
                                    rustudio_engine::ti::paint(
                                        ui.painter(),
                                        Rect::from_center_size(rotr.center(), ic_sz),
                                        "rotate-clockwise-2",
                                        rot_col,
                                    );
                                    if rotresp.clicked() {
                                        toggle_bar_vertical = true;
                                    }

                                    let (rr, rresp) = ui.allocate_exact_size(Vec2::new(util_w, half_h), Sense::click_and_drag());
                                    resize_rect = rr;
                                    if rresp.hovered() || rresp.dragged() {
                                        ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                                    }
                                    if rresp.double_clicked() {
                                        reset_scale = true;
                                    }
                                    if !touch_mode && rresp.dragged() {
                                        resize_delta_mouse = rresp.drag_delta();
                                    }
                                    if !touch_mode && rresp.drag_stopped() {
                                        persist_layout = true;
                                    }
                                    let rz_active = rresp.dragged() || self.resize_touch.is_some();
                                    paint_resize_grip(ui.painter(), rr, rz_active);
                                });
                            });
                        } else {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(0.0, gap);

                                // Top horizontal drag grip (double-tap/click rotates Vertical <-> Horizontal)
                                let (gr, gresp) = ui.allocate_exact_size(Vec2::new(key_w, 13.0 * scale), Sense::click_and_drag());
                                drag_rect = gr;
                                if gresp.double_clicked() {
                                    toggle_bar_vertical = true;
                                }
                                if !touch_mode && gresp.dragged() {
                                    drag_delta_mouse = gresp.drag_delta();
                                }
                                if !touch_mode && gresp.drag_stopped() {
                                    persist_layout = true;
                                }
                                paint_grip_dots(ui.painter(), gr, gresp.dragged() || self.drag_touch.is_some());

                                paint_pinned_items(ui);

                                // Expand full keyboard button
                                let (er, eresp) = ui.allocate_exact_size(Vec2::new(key_w, 24.0 * scale), Sense::click());
                                let p = ui.painter();
                                p.rect_filled(er, CornerRadius::same(key_cr), glass_ink(if eresp.hovered() { 34 } else { 20 }));
                                p.rect_stroke(er, CornerRadius::same(key_cr), Stroke::new(1.0, glass_ink(44)), egui::StrokeKind::Inside);
                                let ic_sz = Vec2::splat((er.height() * 0.62).clamp(11.0, 20.0));
                                rustudio_engine::ti::paint(p, Rect::from_center_size(er.center(), ic_sz), "keyboard", theme::text());
                                if eresp.clicked() {
                                    toggle_expand = true;
                                }

                                // Bottom frameless utility row: [ Rotate | Resize ]
                                let util_h = 16.0 * scale;
                                let half_w = ((key_w - 2.0) * 0.5).max(12.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                                    let (rotr, rotresp) = ui.allocate_exact_size(Vec2::new(half_w, util_h), Sense::click());
                                    let rot_col = if rotresp.hovered() || rotresp.is_pointer_button_down_on() {
                                        theme::accent()
                                    } else {
                                        glass_ink(145)
                                    };
                                    let ic_sz = Vec2::splat((rotr.width().min(rotr.height()) * 0.82).clamp(10.0, 18.0));
                                    rustudio_engine::ti::paint(
                                        ui.painter(),
                                        Rect::from_center_size(rotr.center(), ic_sz),
                                        "rotate-clockwise-2",
                                        rot_col,
                                    );
                                    if rotresp.clicked() {
                                        toggle_bar_vertical = true;
                                    }

                                    let (rr, rresp) = ui.allocate_exact_size(Vec2::new(half_w, util_h), Sense::click_and_drag());
                                    resize_rect = rr;
                                    if rresp.hovered() || rresp.dragged() {
                                        ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                                    }
                                    if rresp.double_clicked() {
                                        reset_scale = true;
                                    }
                                    if !touch_mode && rresp.dragged() {
                                        resize_delta_mouse = rresp.drag_delta();
                                    }
                                    if !touch_mode && rresp.drag_stopped() {
                                        persist_layout = true;
                                    }
                                    let rz_active = rresp.dragged() || self.resize_touch.is_some();
                                    paint_resize_grip(ui.painter(), rr, rz_active);
                                });
                            });
                        }
                    });
                });

            ctx.move_to_top(area_resp.response.layer_id);
            self.panel_rect = area_resp.response.rect;
            if drag_delta_mouse != Vec2::ZERO {
                self.bar_pos = Some(pos + drag_delta_mouse);
            }
            if reset_scale {
                self.bar_scale = 1.0;
                persist_layout = true;
            } else if resize_delta_mouse != Vec2::ZERO {
                self.bar_scale = apply_uniform_resize(
                    self.bar_scale,
                    resize_delta_mouse,
                    base_bar_size,
                    VIRTUAL_KEY_MIN_SCALE,
                    bar_max_scale,
                );
            }
        } else {
            // === Expanded Compact 5-Row Keyboard (uniform proportional scaling) ===
            let compact_h = screen.height() < 460.0;
            let base_key_gap = if safe_w < 420.0 { 2.0f32 } else { 3.0 };
            let base_pad = if safe_w < 420.0 { 5.0f32 } else { 7.0 };
            let base_panel_w = (safe_w - 8.0).min(if portrait { 420.0 } else { 520.0 }).max(280.0);
            let base_row_h = if compact_h { 25.0f32 } else if portrait { 30.0 } else { 29.0 };
            let base_header_h = 24.0f32;
            let base_footer_h = 8.0f32;
            let base_panel_h = base_pad * 2.0 + base_header_h + 4.0 + (base_row_h * 5.0) + (base_key_gap * 4.0) + base_footer_h;
            base_panel_size = Vec2::new(base_panel_w, base_panel_h);

            panel_max_scale = ((safe_w - 6.0) / base_panel_w)
                .min((safe_h - 48.0) / base_panel_h)
                .clamp(VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE);
            let scale = self.panel_scale.clamp(VIRTUAL_KEY_MIN_SCALE, panel_max_scale);

            let key_gap = (base_key_gap * scale).max(1.5);
            let pad = (base_pad * scale).round().clamp(4.0, 14.0);
            let footer_h = (base_footer_h * scale).clamp(6.0, 14.0);
            let panel_w = base_panel_w * scale;
            let row_h = base_row_h * scale;
            let header_h = base_header_h * scale;
            let pin_preview_h = if self.pin_edit_mode {
                (20.0 * scale).clamp(16.0, 28.0) + key_gap
            } else {
                0.0
            };
            let est_h = pad * 2.0 + header_h + pin_preview_h + 4.0 * scale + (row_h * 5.0) + (key_gap * 4.0) + footer_h;
            let frame_cr = (14.0 * scale).round().clamp(9.0, 22.0) as u8;
            let key_cr = (7.0 * scale).round().clamp(4.0, 12.0) as u8;

            let default_pos = Pos2::new(
                (safe_left + (safe_w - panel_w) * 0.5).clamp(safe_left, (safe_right - panel_w).max(safe_left)),
                (safe_bottom - est_h - 8.0).clamp(safe_top + 48.0, (safe_bottom - est_h).max(safe_top)),
            );
            let pos = self
                .panel_pos
                .map(|p| {
                    Pos2::new(
                        p.x.clamp(safe_left, (safe_right - panel_w).max(safe_left)),
                        p.y.clamp(safe_top, (safe_bottom - est_h).max(safe_top)),
                    )
                })
                .unwrap_or(default_pos);

            let inner_w = panel_w - pad * 2.0;
            let shifted = self.shift.is_active();
            let pin_edit = self.pin_edit_mode;
            let fn_on = self.fn_layer;
            let resizing_now = self.resize_touch.is_some()
                || ctx.is_being_dragged(egui::Id::new("mobile_vk_panel_resize"));

            let area_resp = egui::Area::new(egui::Id::new("mobile_virtual_keyboard_panel"))
                .order(egui::Order::Tooltip)
                .fixed_pos(pos)
                .interactable(true)
                .show(ctx, |ui| {
                    let frame = egui::Frame::NONE
                        .fill(glass_surface(242))
                        .stroke(Stroke::new(
                            1.0,
                            if pin_edit {
                                theme::accent().gamma_multiply(0.9)
                            } else {
                                glass_ink(58)
                            },
                        ))
                        .corner_radius(CornerRadius::same(frame_cr))
                        .inner_margin(egui::Margin {
                            left: pad as i8,
                            right: pad as i8,
                            top: pad as i8,
                            bottom: (pad + footer_h).round().min(28.0) as i8,
                        });
                    frame.show(ui, |ui| {
                        ui.set_width(inner_w);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(0.0, key_gap);

                            // Header strip: grip + title/status + Quick Keys + Reset + Collapse
                            ui.horizontal(|ui| {
                                let hdr_gap = (4.0 * scale).max(2.0);
                                ui.spacing_mut().item_spacing = Vec2::new(hdr_gap, 0.0);
                                let reset_w = 40.0 * scale;
                                let pin_w = (if pin_edit { 48.0 } else { 66.0 }) * scale;
                                let col_w = 28.0 * scale;
                                let right_w = if pin_edit {
                                    reset_w + pin_w + col_w + hdr_gap * 3.0
                                } else {
                                    pin_w + col_w + hdr_gap * 2.0
                                };
                                let drag_w = (inner_w - right_w - hdr_gap).max(60.0);
                                let (dr, dresp) = ui.allocate_exact_size(Vec2::new(drag_w, header_h), Sense::drag());
                                drag_rect = dr;
                                if !touch_mode && dresp.dragged() {
                                    drag_delta_mouse = dresp.drag_delta();
                                }
                                if !touch_mode && dresp.drag_stopped() {
                                    persist_layout = true;
                                }
                                let p = ui.painter().clone();
                                let grip_r = Rect::from_min_size(dr.min, Vec2::new(14.0 * scale, header_h));
                                paint_grip_dots(&p, grip_r, dresp.dragged() || self.drag_touch.is_some());
                                let title = if pin_edit {
                                    let combo_prefix = format_pinned_entry(
                                        self.pin_edit_ctrl,
                                        self.pin_edit_shift,
                                        self.pin_edit_alt,
                                        "",
                                    );
                                    if combo_prefix.is_empty() {
                                        format!("Tap keys or mods+key ({}/{})", self.pinned_keys.len(), MAX_PINNED_KEYS)
                                    } else {
                                        format!("Tap key for {combo_prefix}… ({}/{})", self.pinned_keys.len(), MAX_PINNED_KEYS)
                                    }
                                } else if resizing_now {
                                    format!("Virtual Keyboard · {}%", (scale * 100.0).round() as i32)
                                } else {
                                    "Virtual Keyboard".to_string()
                                };
                                let title_fs = (11.0 * scale).clamp(9.0, 16.0);
                                p.text(
                                    Pos2::new(grip_r.max.x + 4.0 * scale, dr.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    title,
                                    egui::FontId::proportional(title_fs),
                                    if pin_edit { theme::accent() } else { glass_text(210) },
                                );

                                let btn_h = (header_h - 2.0).max(16.0);
                                let btn_fs = (10.0 * scale).clamp(8.5, 14.0);
                                let btn_cr = (6.0 * scale).round().clamp(4.0, 10.0) as u8;

                                // Reset quick keys button (only in Quick Keys edit mode)
                                if pin_edit {
                                    let (rr, rresp) = ui.allocate_exact_size(Vec2::new(reset_w, btn_h), Sense::click());
                                    p.rect_filled(rr, CornerRadius::same(btn_cr), glass_ink(if rresp.hovered() { 32 } else { 18 }));
                                    p.text(rr.center(), egui::Align2::CENTER_CENTER, "Reset", egui::FontId::proportional(btn_fs), glass_text(220));
                                    if rresp.clicked() {
                                        reset_pins = true;
                                    }
                                }

                                // Quick Keys / Done button
                                let pin_lbl = if pin_edit { "Done" } else { "Quick Keys" };
                                let (pr, presp) = ui.allocate_exact_size(Vec2::new(pin_w, btn_h), Sense::click());
                                let pfill = if pin_edit {
                                    theme::accent()
                                } else {
                                    glass_ink(if presp.hovered() { 34 } else { 20 })
                                };
                                p.rect_filled(pr, CornerRadius::same(btn_cr), pfill);
                                p.rect_stroke(pr, CornerRadius::same(btn_cr), Stroke::new(1.0, glass_ink(40)), egui::StrokeKind::Inside);
                                p.text(
                                    pr.center(),
                                    egui::Align2::CENTER_CENTER,
                                    pin_lbl,
                                    egui::FontId::proportional(btn_fs),
                                    if pin_edit { Color32::WHITE } else { glass_text(235) },
                                );
                                if presp.clicked() {
                                    toggle_pin_edit = true;
                                }

                                // Collapse button (back to Quick-Key Bar)
                                let (cr, cresp) = ui.allocate_exact_size(Vec2::new(col_w, btn_h), Sense::click());
                                p.rect_filled(cr, CornerRadius::same(btn_cr), glass_ink(if cresp.hovered() { 34 } else { 20 }));
                                p.rect_stroke(cr, CornerRadius::same(btn_cr), Stroke::new(1.0, glass_ink(40)), egui::StrokeKind::Inside);
                                rustudio_engine::ti::paint(&p, cr.shrink((5.0 * scale).clamp(3.0, 9.0)), "chevron-down", theme::text());
                                if cresp.clicked() {
                                    toggle_expand = true;
                                }
                            });

                            ui.add_space(1.0);

                            // Live Quick-Key Bar preview chips in Quick Keys edit mode (tap any chip to unpin;
                            // when a single modifier is armed, also offer `+ Pin CTRL/⇧/ALT` for standalone modifier pinning)
                            if pin_edit {
                                let chip_h = (20.0 * scale).clamp(16.0, 28.0);
                                let chip_gap = (3.0 * scale).max(2.0);
                                let chip_cr = (5.0 * scale).round().clamp(4.0, 8.0) as u8;
                                let chip_fs = (9.5 * scale).clamp(8.0, 13.0);
                                let can_remove = self.pinned_keys.len() > 1;
                                let chips: Vec<(String, String, bool)> = self
                                    .pinned_keys
                                    .iter()
                                    .filter_map(|raw| {
                                        parse_pinned_item(raw).map(|p| (raw.clone(), p.chip_label(), p.is_accent()))
                                    })
                                    .collect();
                                let single_armed_mod = match (self.pin_edit_ctrl, self.pin_edit_shift, self.pin_edit_alt) {
                                    (true, false, false) => Some(("Ctrl", "+ Pin CTRL")),
                                    (false, true, false) => Some(("Shift", "+ Pin ⇧")),
                                    (false, false, true) => Some(("Alt", "+ Pin ALT")),
                                    _ => None,
                                }
                                .filter(|(id, _)| !self.is_pinned(id) && self.pinned_keys.len() < MAX_PINNED_KEYS);
                                let total_items = chips.len() + usize::from(single_armed_mod.is_some());
                                let max_chip_w = ((inner_w - chip_gap * (total_items.saturating_sub(1) as f32))
                                    / total_items.max(1) as f32)
                                    .max(28.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(chip_gap, 0.0);
                                    for (raw_id, label, is_accent) in &chips {
                                        let text = if can_remove {
                                            format!("{label} ×")
                                        } else {
                                            label.clone()
                                        };
                                        let est_w = (text.chars().count() as f32 * chip_fs * 0.62 + 12.0 * scale)
                                            .clamp(32.0 * scale, max_chip_w);
                                        let (cr, cresp) = ui.allocate_exact_size(Vec2::new(est_w, chip_h), Sense::click());
                                        let p = ui.painter();
                                        let fill = if *is_accent {
                                            theme::accent().gamma_multiply(if cresp.hovered() && can_remove { 0.42 } else { 0.28 })
                                        } else {
                                            glass_ink(if cresp.hovered() && can_remove { 36 } else { 22 })
                                        };
                                        let stroke = if *is_accent {
                                            theme::accent().gamma_multiply(0.85)
                                        } else {
                                            glass_ink(48)
                                        };
                                        p.rect_filled(cr, CornerRadius::same(chip_cr), fill);
                                        p.rect_stroke(cr, CornerRadius::same(chip_cr), Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
                                        let fs = fit_key_font_size(cr, &text, chip_fs);
                                        p.text(cr.center(), egui::Align2::CENTER_CENTER, &text, egui::FontId::proportional(fs), glass_text(240));
                                        if can_remove && cresp.clicked() {
                                            unpin_entry = Some(raw_id.clone());
                                        }
                                    }
                                    if let Some((mod_id, btn_text)) = single_armed_mod {
                                        let est_w = (btn_text.chars().count() as f32 * chip_fs * 0.62 + 12.0 * scale)
                                            .clamp(44.0 * scale, max_chip_w.max(66.0 * scale));
                                        let (ar, aresp) = ui.allocate_exact_size(Vec2::new(est_w, chip_h), Sense::click());
                                        let p = ui.painter();
                                        p.rect_filled(
                                            ar,
                                            CornerRadius::same(chip_cr),
                                            if aresp.hovered() { theme::accent() } else { theme::accent().gamma_multiply(0.82) },
                                        );
                                        let fs = fit_key_font_size(ar, btn_text, chip_fs);
                                        p.text(ar.center(), egui::Align2::CENTER_CENTER, btn_text, egui::FontId::proportional(fs), Color32::WHITE);
                                        if aresp.clicked() {
                                            unpin_entry = Some(mod_id.to_string());
                                        }
                                    }
                                });
                            }

                            // 5 Key Rows
                            let rows: [&[RowItem]; 5] = [
                                if fn_on { ROW_1_FN } else { ROW_1_NORMAL },
                                ROW_2,
                                ROW_3,
                                ROW_4,
                                ROW_5,
                            ];
                            for row in rows {
                                let total_weight: f32 = row
                                    .iter()
                                    .map(|it| match *it {
                                        RowItem::Key(_, w) | RowItem::Mod(_, _, w) | RowItem::FnToggle(w) => w,
                                    })
                                    .sum();
                                let usable_w = (inner_w - key_gap * (row.len().saturating_sub(1) as f32)).max(100.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(key_gap, 0.0);
                                    for item in row {
                                        let weight = match *item {
                                            RowItem::Key(_, w) | RowItem::Mod(_, _, w) | RowItem::FnToggle(w) => w,
                                        };
                                        let w = (usable_w * (weight / total_weight)).max(14.0);
                                        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::click_and_drag());
                                        match *item {
                                            RowItem::Key(id, _) => {
                                                let Some(spec) = find_key(id) else { continue };
                                                let target_pinned = PinnedKeySpec::plain(spec);
                                                hit_targets.push((r, HitTarget::Key(target_pinned)));
                                                let down = !pin_edit && self.key_is_down(spec.id);
                                                let pinned = self.is_pinned_combo(
                                                    self.pin_edit_ctrl,
                                                    self.pin_edit_shift,
                                                    self.pin_edit_alt,
                                                    spec.id,
                                                );
                                                let lbl = if spec.id == "Space" {
                                                    "SPACE"
                                                } else if shifted && !pin_edit {
                                                    spec.shift_label.unwrap_or(spec.label)
                                                } else {
                                                    spec.label
                                                };
                                                let base_fs = if spec.id == "Space" {
                                                    10.0
                                                } else if lbl.len() >= 4 {
                                                    if base_panel_w < 380.0 { 7.8 } else { 8.5 }
                                                } else if lbl.len() == 3 {
                                                    9.5
                                                } else if base_panel_w < 380.0 {
                                                    10.5
                                                } else {
                                                    11.5
                                                };
                                                paint_key_cap(ui.painter(), r, lbl, down, pin_edit, pinned, base_fs * scale, key_cr);
                                                if !touch_mode {
                                                    if pin_edit {
                                                        if resp.clicked() {
                                                            mouse_clicked_key = Some(target_pinned);
                                                        }
                                                    } else if resp.is_pointer_button_down_on()
                                                        && ctx.input(|i| i.pointer.primary_pressed())
                                                    {
                                                        mouse_pressed_key = Some(target_pinned);
                                                    } else if resp.clicked() && self.mouse_held_key.is_none() {
                                                        mouse_clicked_key = Some(target_pinned);
                                                    }
                                                }
                                            }
                                            RowItem::Mod(kind, lbl, _) => {
                                                hit_targets.push((r, HitTarget::Modifier(kind)));
                                                let (mode, held) = if pin_edit {
                                                    let on = self.pin_edit_modifier_active(kind);
                                                    (if on { ModifierMode::OneShot } else { ModifierMode::Off }, false)
                                                } else {
                                                    let slot = self.mod_slot(kind);
                                                    (slot.mode, slot.held)
                                                };
                                                paint_modifier_cap(
                                                    ui.painter(),
                                                    r,
                                                    lbl,
                                                    mode,
                                                    held,
                                                    (if lbl.len() >= 3 { 9.5 } else { 12.0 }) * scale,
                                                    key_cr,
                                                );
                                                if !touch_mode {
                                                    if pin_edit {
                                                        if resp.clicked() {
                                                            mouse_clicked_pin_mod = Some(kind);
                                                        }
                                                    } else if resp.is_pointer_button_down_on()
                                                        && ctx.input(|i| i.pointer.primary_pressed())
                                                    {
                                                        mouse_pressed_mod = Some(kind);
                                                    }
                                                }
                                            }
                                            RowItem::FnToggle(_) => {
                                                hit_targets.push((r, HitTarget::FnToggle));
                                                paint_key_cap(ui.painter(), r, "FN", fn_on, false, false, 9.5 * scale, key_cr);
                                                if !touch_mode && resp.clicked() {
                                                    mouse_clicked_fn = true;
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                        });

                        // Uniform-scale resize handle tucked cleanly in bottom-right footer (never overlaps Right arrow key)
                        let keys_bottom = ui.min_rect().max.y;
                        let outer_r = Rect::from_min_max(
                            Pos2::new(ui.min_rect().min.x - pad, ui.min_rect().min.y - pad),
                            Pos2::new(ui.min_rect().max.x + pad, keys_bottom + pad + footer_h),
                        );
                        let r_rect = Rect::from_min_max(
                            Pos2::new(outer_r.max.x - 24.0, keys_bottom + 1.0),
                            outer_r.max,
                        );
                        resize_rect = r_rect;
                        let r_resp = ui.interact(r_rect, egui::Id::new("mobile_vk_panel_resize"), Sense::click_and_drag());
                        if r_resp.hovered() || r_resp.dragged() {
                            ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                        }
                        if r_resp.double_clicked() {
                            reset_scale = true;
                        }
                        if !touch_mode && r_resp.dragged() {
                            resize_delta_mouse = r_resp.drag_delta();
                        }
                        if !touch_mode && r_resp.drag_stopped() {
                            persist_layout = true;
                        }
                        let rz_active = r_resp.dragged() || self.resize_touch.is_some();
                        paint_corner_resize_grip(ui.painter(), outer_r, rz_active);
                    });
                });

            ctx.move_to_top(area_resp.response.layer_id);
            self.panel_rect = area_resp.response.rect;
            if drag_delta_mouse != Vec2::ZERO {
                self.panel_pos = Some(pos + drag_delta_mouse);
            }
            if reset_scale {
                self.panel_scale = 1.0;
                persist_layout = true;
            } else if resize_delta_mouse != Vec2::ZERO {
                self.panel_scale = apply_uniform_resize(
                    self.panel_scale,
                    resize_delta_mouse,
                    base_panel_size,
                    VIRTUAL_KEY_MIN_SCALE,
                    panel_max_scale,
                );
            }
        }

        // Apply header button actions
        if toggle_expand {
            self.set_expanded(!self.expanded);
            android_bridge::haptic(HapticKind::Tick);
        }
        if toggle_bar_vertical {
            self.bar_vertical = !self.bar_vertical;
            // Re-center custom bar position smoothly around its previous center on flip.
            if let Some(old_pos) = self.bar_pos {
                let prev = self.panel_rect;
                if prev.is_positive() {
                    let center = prev.center();
                    let next_half = Vec2::new(prev.height() * 0.5, prev.width() * 0.5);
                    self.bar_pos = Some(center - next_half);
                } else {
                    self.bar_pos = Some(old_pos);
                }
            }
            persist_layout = true;
            android_bridge::haptic(HapticKind::Tick);
        }
        if toggle_pin_edit {
            self.pin_edit_mode = !self.pin_edit_mode;
            self.clear_pin_edit_modifiers();
            android_bridge::haptic(HapticKind::Tick);
        }
        if reset_pins {
            self.reset_pinned_keys();
            self.clear_pin_edit_modifiers();
            android_bridge::haptic(HapticKind::Tick);
        }
        if let Some(entry) = unpin_entry {
            if self.toggle_pinned(&entry) {
                android_bridge::haptic(HapticKind::Tick);
            }
        }

        // Process multi-touch on keys, modifiers, drag grip, and resize corner
        if touch_mode {
            for (id, phase, tpos) in touch_events {
                match phase {
                    egui::TouchPhase::Start => {
                        if self.resize_touch.is_none() && resize_rect.expand(6.0).contains(tpos) {
                            self.resize_touch = Some((id, tpos));
                            android_bridge::haptic(HapticKind::Tick);
                            continue;
                        }
                        if self.drag_touch.is_none() && drag_rect.expand(4.0).contains(tpos) {
                            self.drag_touch = Some((id, tpos));
                            continue;
                        }
                        if let Some((_, target)) = hit_targets.iter().find(|(r, _)| r.expand(1.5).contains(tpos)) {
                            match *target {
                                HitTarget::Key(pinned) => {
                                    if self.pin_edit_mode {
                                        if self.toggle_pinned_combo(
                                            self.pin_edit_ctrl,
                                            self.pin_edit_shift,
                                            self.pin_edit_alt,
                                            pinned.spec.id,
                                        ) {
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                    } else {
                                        self.key_touches.push((id, pinned));
                                        self.press_pinned(pinned);
                                        android_bridge::haptic(HapticKind::Tick);
                                    }
                                }
                                HitTarget::Modifier(kind) => {
                                    if self.pin_edit_mode {
                                        self.toggle_pin_edit_modifier(kind);
                                        android_bridge::haptic(HapticKind::Tick);
                                    } else {
                                        self.begin_modifier(kind, Some(id), now);
                                        android_bridge::haptic(HapticKind::Tick);
                                    }
                                }
                                HitTarget::FnToggle => {
                                    self.fn_layer = !self.fn_layer;
                                    android_bridge::haptic(HapticKind::Tick);
                                }
                            }
                        }
                    }
                    egui::TouchPhase::Move => {
                        if let Some((tid, last)) = &mut self.resize_touch {
                            if *tid == id {
                                let d = tpos - *last;
                                *last = tpos;
                                if self.expanded {
                                    self.panel_scale = apply_uniform_resize(
                                        self.panel_scale,
                                        d,
                                        base_panel_size,
                                        VIRTUAL_KEY_MIN_SCALE,
                                        panel_max_scale,
                                    );
                                } else {
                                    self.bar_scale = apply_uniform_resize(
                                        self.bar_scale,
                                        d,
                                        base_bar_size,
                                        VIRTUAL_KEY_MIN_SCALE,
                                        bar_max_scale,
                                    );
                                }
                                continue;
                            }
                        }
                        if let Some((tid, last)) = &mut self.drag_touch {
                            if *tid == id {
                                let d = tpos - *last;
                                *last = tpos;
                                if self.expanded {
                                    let cur = self.panel_pos.unwrap_or(self.panel_rect.min);
                                    self.panel_pos = Some(cur + d);
                                } else {
                                    let cur = self.bar_pos.unwrap_or(self.panel_rect.min);
                                    self.bar_pos = Some(cur + d);
                                }
                            }
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if self.resize_touch.is_some_and(|(tid, _)| tid == id) {
                            self.resize_touch = None;
                            persist_layout = true;
                        }
                        if self.drag_touch.is_some_and(|(tid, _)| tid == id) {
                            self.drag_touch = None;
                            persist_layout = true;
                        }
                        if let Some(pos_idx) = self.key_touches.iter().position(|(tid, _)| *tid == id) {
                            let (_, pinned) = self.key_touches.remove(pos_idx);
                            if !self.key_touches.iter().any(|(_, p)| *p == pinned) {
                                self.release_pinned(pinned);
                            }
                        }
                        for kind in [VirtualModifier::Shift, VirtualModifier::Ctrl, VirtualModifier::Alt] {
                            if self.mod_slot(kind).touch.is_some_and(|(tid, _, _, _)| tid == id) {
                                self.end_modifier(kind);
                            }
                        }
                    }
                }
            }
        } else {
            // Single-pointer / desktop mouse fallback
            if mouse_clicked_fn {
                self.fn_layer = !self.fn_layer;
                android_bridge::haptic(HapticKind::Tick);
            }
            if let Some(kind) = mouse_clicked_pin_mod {
                self.toggle_pin_edit_modifier(kind);
                android_bridge::haptic(HapticKind::Tick);
            }
            if let Some(pinned) = mouse_pressed_key {
                self.mouse_held_key = Some(pinned);
                self.press_pinned(pinned);
                android_bridge::haptic(HapticKind::Tick);
            } else if let Some(pinned) = mouse_clicked_key {
                if self.pin_edit_mode {
                    if self.toggle_pinned_combo(
                        self.pin_edit_ctrl,
                        self.pin_edit_shift,
                        self.pin_edit_alt,
                        pinned.spec.id,
                    ) {
                        android_bridge::haptic(HapticKind::Tick);
                    }
                } else {
                    self.press_pinned(pinned);
                    self.release_pinned(pinned);
                    android_bridge::haptic(HapticKind::Tick);
                }
            }
            if let Some(kind) = mouse_pressed_mod {
                self.mouse_held_mod = Some((kind, now, false, false));
                self.mod_slot_mut(kind).held = true;
                android_bridge::haptic(HapticKind::Tick);
            }
            let primary_down = ctx.input(|i| i.pointer.primary_down());
            if !primary_down {
                if let Some(pinned) = self.mouse_held_key.take() {
                    self.release_pinned(pinned);
                }
                if self.mouse_held_mod.is_some() {
                    self.end_mouse_modifier();
                }
            }
        }

        if persist_layout {
            self.persist();
        }

        if self.tick_modifier_holds(now) {
            android_bridge::haptic(HapticKind::Click);
            ctx.request_repaint();
        }

        if no_touches {
            if self.drag_touch.take().is_some() || self.resize_touch.take().is_some() {
                self.persist();
            }
            if !self.key_touches.is_empty() {
                let leftover = std::mem::take(&mut self.key_touches);
                for (_, pinned) in leftover {
                    self.release_pinned(pinned);
                }
            }
            for kind in [VirtualModifier::Shift, VirtualModifier::Ctrl, VirtualModifier::Alt] {
                if self.mod_slot(kind).touch.is_some() {
                    self.end_modifier(kind);
                }
            }
        }

        if self.has_pending_work() {
            ctx.request_repaint();
        }
    }
}

fn apply_uniform_resize(
    scale: f32,
    delta: Vec2,
    base_sz: Vec2,
    min_scale: f32,
    max_scale: f32,
) -> f32 {
    let denom = base_sz.x * base_sz.x + base_sz.y * base_sz.y;
    if denom <= 1.0 {
        return scale.clamp(min_scale, max_scale);
    }
    let ds = (delta.x * base_sz.x + delta.y * base_sz.y) / denom;
    (scale + ds).clamp(min_scale, max_scale)
}

fn fit_key_font_size(r: Rect, label: &str, desired: f32) -> f32 {
    let chars = label.chars().count().max(1) as f32;
    let max_by_w = ((r.width() - 4.0).max(6.0) / (chars * 0.62)).max(6.5);
    let max_by_h = (r.height() * 0.58).max(6.5);
    desired.min(max_by_w).min(max_by_h).max(6.5)
}

fn paint_grip_dots(p: &egui::Painter, r: Rect, active: bool) {
    let col = glass_ink(if active { 185 } else { 90 });
    if r.width() > r.height() {
        let spacing = (r.width() * 0.19).clamp(3.5, 7.0);
        let dy = (r.height() * 0.16).clamp(1.6, 3.0);
        let dot_r = (r.height() * 0.09).clamp(1.0, 1.8);
        for col_i in -1..=1 {
            for row_y in [-dy, dy] {
                p.circle_filled(r.center() + Vec2::new(col_i as f32 * spacing, row_y), dot_r, col);
            }
        }
    } else {
        let spacing = (r.height() * 0.19).clamp(3.5, 7.0);
        let dx = (r.width() * 0.16).clamp(1.6, 3.0);
        let dot_r = (r.width() * 0.09).clamp(1.0, 1.8);
        for row in -1..=1 {
            for col_x in [-dx, dx] {
                p.circle_filled(r.center() + Vec2::new(col_x, row as f32 * spacing), dot_r, col);
            }
        }
    }
}

fn paint_resize_grip(p: &egui::Painter, r: Rect, active: bool) {
    let col = if active { theme::accent() } else { glass_ink(115) };
    let b = r.max - Vec2::new(2.0, 2.0);
    let span = r.width().min(r.height()).clamp(8.0, 14.0);
    for frac in [0.35f32, 0.68, 1.0] {
        let s = span * frac;
        p.line_segment(
            [Pos2::new(b.x - s, b.y), Pos2::new(b.x, b.y - s)],
            Stroke::new(1.15, col),
        );
    }
}

fn paint_corner_resize_grip(p: &egui::Painter, outer_r: Rect, active: bool) {
    let col = if active { theme::accent() } else { glass_ink(115) };
    let b = outer_r.max - Vec2::new(4.0, 3.0);
    for step in [3.5f32, 7.0, 10.5] {
        p.line_segment(
            [Pos2::new(b.x - step, b.y), Pos2::new(b.x, b.y - step)],
            Stroke::new(1.2, col),
        );
    }
}

fn paint_pinned_key_cap(
    p: &egui::Painter,
    r: Rect,
    pinned: PinnedKeySpec,
    label: &str,
    down: bool,
    font_size: f32,
    corner_radius: u8,
) {
    let Some(badge) = pinned.mod_badge() else {
        paint_key_cap(p, r, label, down, false, false, font_size, corner_radius);
        return;
    };
    let fill = if down {
        theme::accent()
    } else {
        theme::accent().gamma_multiply(0.18)
    };
    let stroke_col = if down {
        Color32::WHITE
    } else {
        theme::accent().gamma_multiply(0.68)
    };
    p.rect_filled(r, CornerRadius::same(corner_radius), fill);
    p.rect_stroke(r, CornerRadius::same(corner_radius), Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);

    let top_r = Rect::from_min_max(r.min, Pos2::new(r.max.x, r.min.y + r.height() * 0.44));
    let bot_r = Rect::from_min_max(Pos2::new(r.min.x, r.min.y + r.height() * 0.36), r.max);
    let badge_fs = fit_key_font_size(top_r, badge, (font_size * 0.66).clamp(6.5, 11.0));
    let key_fs = fit_key_font_size(bot_r, label, font_size * 0.92);
    p.text(
        Pos2::new(r.center().x, r.min.y + r.height() * 0.26),
        egui::Align2::CENTER_CENTER,
        badge,
        egui::FontId::proportional(badge_fs),
        if down { Color32::WHITE } else { theme::accent() },
    );
    p.text(
        Pos2::new(r.center().x, r.min.y + r.height() * 0.68),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(key_fs),
        if down { Color32::WHITE } else { glass_text(245) },
    );
}

fn paint_key_cap(
    p: &egui::Painter,
    r: Rect,
    label: &str,
    down: bool,
    pin_edit: bool,
    pinned: bool,
    font_size: f32,
    corner_radius: u8,
) {
    let fill = if down {
        theme::accent()
    } else if pin_edit && pinned {
        theme::accent().gamma_multiply(0.32)
    } else {
        glass_ink(22)
    };
    let stroke_col = if down {
        Color32::WHITE
    } else if pin_edit && pinned {
        theme::accent()
    } else {
        glass_ink(42)
    };
    p.rect_filled(r, CornerRadius::same(corner_radius), fill);
    p.rect_stroke(r, CornerRadius::same(corner_radius), Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
    let fs = fit_key_font_size(r, label, font_size);
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(fs),
        if down { Color32::WHITE } else { glass_text(240) },
    );
    if pin_edit && pinned {
        p.circle_filled(Pos2::new(r.max.x - 4.5, r.min.y + 4.5), 2.3, theme::accent());
    }
}

fn paint_modifier_cap(
    p: &egui::Painter,
    r: Rect,
    label: &str,
    mode: ModifierMode,
    held: bool,
    font_size: f32,
    corner_radius: u8,
) {
    let latched = mode == ModifierMode::Latched;
    let oneshot = mode == ModifierMode::OneShot;
    let active = held || latched || oneshot;
    let fill = if latched {
        theme::select()
    } else if held || oneshot {
        theme::accent()
    } else {
        glass_ink(16)
    };
    let stroke_col = if active { Color32::WHITE } else { glass_ink(44) };
    p.rect_filled(r, CornerRadius::same(corner_radius), fill);
    p.rect_stroke(r, CornerRadius::same(corner_radius), Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
    let fs = fit_key_font_size(r, label, font_size);
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(fs),
        if active { Color32::WHITE } else { glass_text(220) },
    );
    if latched || oneshot {
        let dot_col = if latched { Color32::WHITE } else { Color32::from_rgba_unmultiplied(255, 255, 255, 185) };
        p.circle_filled(Pos2::new(r.max.x - 4.5, r.min.y + 4.5), if latched { 2.3 } else { 1.7 }, dot_col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_weights_align_and_all_keys_resolve() {
        for (idx, row) in [ROW_1_NORMAL, ROW_1_FN, ROW_2, ROW_3, ROW_4, ROW_5].iter().enumerate() {
            let mut sum = 0.0f32;
            for item in *row {
                match *item {
                    RowItem::Key(id, w) => {
                        assert!(find_key(id).is_some(), "missing catalog entry for key {id}");
                        sum += w;
                    }
                    RowItem::Mod(_, _, w) | RowItem::FnToggle(w) => sum += w,
                }
            }
            assert!((sum - 14.4).abs() < 1e-3, "row {idx} weight sum was {sum}, expected 14.4");
        }
    }

    #[test]
    fn quick_tap_injects_press_then_next_frame_release() {
        let mut vk = VirtualKeyboardState::default();
        vk.set_enabled(true);
        let r_spec = find_key("R").unwrap();
        vk.press_key(r_spec);
        vk.release_key(r_spec);

        let mut raw1 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw1, false);
        assert!(vk.frame_has_virtual_keys);
        assert_eq!(raw1.events.len(), 1);
        assert!(matches!(
            raw1.events[0],
            egui::Event::Key {
                key: egui::Key::R,
                physical_key: Some(egui::Key::R),
                pressed: true,
                repeat: false,
                ..
            }
        ));

        let mut raw2 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw2, false);
        assert!(vk.frame_has_virtual_keys);
        assert_eq!(raw2.events.len(), 1);
        assert!(matches!(
            raw2.events[0],
            egui::Event::Key {
                key: egui::Key::R,
                pressed: false,
                ..
            }
        ));

        let mut raw3 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw3, false);
        assert!(!vk.frame_has_virtual_keys);
        assert!(raw3.events.is_empty());
    }

    #[test]
    fn oneshot_modifier_wraps_key_press_and_release_then_clears() {
        let mut vk = VirtualKeyboardState::default();
        vk.set_enabled(true);
        // Short tap on Ctrl -> OneShot
        vk.begin_modifier(VirtualModifier::Ctrl, Some(egui::TouchId(1)), 1.0);
        vk.end_modifier(VirtualModifier::Ctrl);
        assert_eq!(vk.ctrl.mode, ModifierMode::OneShot);

        // Tap Z
        let z_spec = find_key("Z").unwrap();
        vk.press_key(z_spec);
        vk.release_key(z_spec);

        // Frame 1: ModifiersChanged(Ctrl) + Z pressed
        let mut raw1 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw1, false);
        assert!(raw1.events.iter().any(|e| matches!(e, egui::Event::ModifiersChanged(m) if m.ctrl && m.command)));
        assert!(raw1.events.iter().any(|e| matches!(
            e,
            egui::Event::Key { key: egui::Key::Z, pressed: true, modifiers, .. } if modifiers.ctrl
        )));

        // Frame 2: Z released (Ctrl still active on this frame)
        let mut raw2 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw2, false);
        assert!(vk.active_modifiers().ctrl);
        assert!(raw2.events.iter().any(|e| matches!(
            e,
            egui::Event::Key { key: egui::Key::Z, pressed: false, modifiers, .. } if modifiers.ctrl
        )));

        // Frame 3: OneShot Ctrl clears cleanly and emits ModifiersChanged(NONE)
        let mut raw3 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw3, false);
        assert!(raw3.events.iter().any(|e| matches!(e, egui::Event::ModifiersChanged(m) if !m.ctrl)));
        assert_eq!(vk.ctrl.mode, ModifierMode::Off);
    }

    #[test]
    fn modifier_hold_latches_and_text_emits_only_with_text_focus() {
        let mut vk = VirtualKeyboardState::default();
        vk.set_enabled(true);
        vk.begin_modifier(VirtualModifier::Shift, Some(egui::TouchId(2)), 5.0);
        assert!(!vk.tick_modifier_holds(5.1));
        assert!(vk.tick_modifier_holds(5.0 + VIRTUAL_KEY_LATCH_HOLD_S + 0.05));
        vk.end_modifier(VirtualModifier::Shift);
        assert_eq!(vk.shift.mode, ModifierMode::Latched);

        let r_spec = find_key("R").unwrap();
        vk.press_key(r_spec);
        let mut raw = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw, true);
        assert!(raw.events.iter().any(|e| matches!(e, egui::Event::Text(s) if s == "R")));

        // Latched shift remains on until tapped again
        vk.release_key(r_spec);
        let mut raw2 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw2, false);
        assert_eq!(vk.shift.mode, ModifierMode::Latched);

        // Disabling releases everything cleanly
        vk.set_enabled(false);
        assert_eq!(vk.shift.mode, ModifierMode::Off);
    }

    #[test]
    fn pinned_keys_customizing_limits_and_persistence() {
        let mut vk = VirtualKeyboardState::default();
        assert_eq!(vk.pinned_keys, default_pinned_keys());
        assert!(vk.toggle_pinned("7"));
        assert!(vk.is_pinned("7"));
        assert!(vk.toggle_pinned("="));
        assert!(vk.toggle_pinned("Z"));
        assert_eq!(vk.pinned_keys.len(), MAX_PINNED_KEYS);
        // Capped at MAX_PINNED_KEYS
        assert!(!vk.toggle_pinned("Q"));
        // Unpin down to 1 key, cannot remove last key
        for id in ["R", "T", "Space", "Delete", "Escape", "7", "="] {
            assert!(vk.toggle_pinned(id));
        }
        assert_eq!(vk.pinned_keys.len(), 1);
        assert!(!vk.toggle_pinned("Z"));
        vk.reset_pinned_keys();
        assert_eq!(vk.pinned_keys, default_pinned_keys());

        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = std::env::temp_dir().join(format!("rustudio_vk_test_{}", std::process::id()));
            let path = dir.join("mobile_virtual_keyboard.json");
            let _ = std::fs::remove_file(&path);
            let def = load_virtual_keyboard_from_path(&path);
            assert!(!def.enabled);
            let cfg = PersistedVirtualKeyboard {
                enabled: true,
                expanded: true,
                bar_vertical: true,
                pinned_keys: vec!["R".into(), "7".into(), "InvalidKey".into()],
                bar_pos: Some([42.0, 88.0]),
                bar_scale: Some(1.25),
                panel_pos: Some([120.0, 200.0]),
                panel_scale: Some(1.15),
            };
            save_virtual_keyboard_to_path(&path, &cfg);
            let loaded = load_virtual_keyboard_from_path(&path);
            assert!(loaded.enabled);
            assert!(loaded.expanded);
            assert!(loaded.bar_vertical);
            assert_eq!(loaded.pinned_keys, vec!["R".to_string(), "7".to_string()]);
            assert_eq!(loaded.bar_pos, Some([42.0, 88.0]));
            assert_eq!(loaded.bar_scale, Some(1.25));
            assert_eq!(loaded.panel_pos, Some([120.0, 200.0]));
            assert_eq!(loaded.panel_scale, Some(1.15));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn uniform_resize_preserves_aspect_and_clamps() {
        let base = Vec2::new(500.0, 200.0);
        // Dragging along the diagonal scales 1:1
        let grown = apply_uniform_resize(1.0, base * 0.25, base, VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE);
        assert!((grown - 1.25).abs() < 1e-3, "got {grown}");
        // Clamped at min and max
        let tiny = apply_uniform_resize(1.0, Vec2::new(-5000.0, -5000.0), base, VIRTUAL_KEY_MIN_SCALE, VIRTUAL_KEY_MAX_SCALE);
        assert_eq!(tiny, VIRTUAL_KEY_MIN_SCALE);
        let huge = apply_uniform_resize(1.0, Vec2::new(5000.0, 5000.0), base, VIRTUAL_KEY_MIN_SCALE, 1.4);
        assert_eq!(huge, 1.4);
        // Width-clamped keycap text never overflows narrow keys
        let narrow = Rect::from_min_size(Pos2::ZERO, Vec2::new(22.0, 28.0));
        let fs = fit_key_font_size(narrow, "HOME", 14.0);
        assert!(fs * 4.0 * 0.62 <= narrow.width());
    }

    #[test]
    fn pinned_key_combos_parse_persist_and_inject_cleanly() {
        let mut vk = VirtualKeyboardState::default();
        vk.set_enabled(true);

        // Pin Ctrl+Z and Ctrl+Shift+Z (canonicalization + duplicate guard)
        assert!(vk.toggle_pinned_combo(true, false, false, "Z"));
        assert!(vk.is_pinned("Ctrl+Z"));
        assert!(vk.is_pinned("ctrl+Z"));
        assert!(vk.is_pinned_combo(true, false, false, "Z"));
        assert!(!vk.is_pinned_combo(false, false, false, "Z"));

        assert!(vk.toggle_pinned("shift+ctrl+Z"));
        assert!(vk.is_pinned("Ctrl+Shift+Z"));

        let combo = parse_pinned_entry("Ctrl+Shift+Z").expect("valid combo");
        assert!(combo.ctrl && combo.shift && !combo.alt);
        assert_eq!(combo.spec.key, egui::Key::Z);
        assert_eq!(combo.mod_badge(), Some("C+⇧"));

        // Quick tap on pinned combo injects ModifiersChanged(Ctrl+Shift) + Z down,
        // then Z up (still with Ctrl+Shift), then ModifiersChanged(NONE).
        vk.press_pinned(combo);
        vk.release_pinned(combo);

        let mut raw1 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw1, false);
        assert!(raw1.events.iter().any(|e| matches!(
            e,
            egui::Event::ModifiersChanged(m) if m.ctrl && m.command && m.shift && !m.alt
        )));
        assert!(raw1.events.iter().any(|e| matches!(
            e,
            egui::Event::Key { key: egui::Key::Z, pressed: true, modifiers, .. }
                if modifiers.ctrl && modifiers.shift
        )));

        let mut raw2 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw2, false);
        assert!(raw2.events.iter().any(|e| matches!(
            e,
            egui::Event::Key { key: egui::Key::Z, pressed: false, modifiers, .. }
                if modifiers.ctrl && modifiers.shift
        )));
        assert!(vk.has_pending_work(), "must schedule follow-up frame to release combo modifiers");

        let mut raw3 = egui::RawInput::default();
        vk.inject_into_raw_input(&mut raw3, false);
        assert!(raw3.events.iter().any(|e| matches!(
            e,
            egui::Event::ModifiersChanged(m) if !m.ctrl && !m.shift && !m.alt
        )));
        assert!(!vk.has_pending_work());

        // Unpin combo via toggle_pinned
        assert!(vk.toggle_pinned("Ctrl+Shift+Z"));
        assert!(!vk.is_pinned("Ctrl+Shift+Z"));

        // Pin and unpin standalone modifiers ("Ctrl", "Shift", "Alt")
        assert!(vk.toggle_pinned("ctrl"));
        assert!(vk.is_pinned("Ctrl"));
        assert_eq!(parse_pinned_item("Ctrl"), Some(PinnedEntry::Modifier(VirtualModifier::Ctrl)));
        assert!(vk.toggle_pinned("Ctrl"));
        assert!(!vk.is_pinned("Ctrl"));
    }
}
