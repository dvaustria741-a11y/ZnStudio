//! rustudio's own options (File > Studio Settings > "rustudio" page): the
//! behaviours that were only reachable through `RUSTUDIO_*` environment
//! variables. Roblox Studio's settings stay in src/studio_settings.rs; these
//! are rustudio's additions and live in their own file,
//! `$XDG_CONFIG_HOME/rustudio/rustudio-settings.json` (only values that differ
//! from the defaults; real Studio never reads it).
//!
//! Every option is read through one function below: the environment variable
//! when set (always wins, so test harnesses keep their switches),
//! then the saved value, then the default (today's behaviour).
//!
//! The saved file is loaded only by `init(true)`, which main calls for runs a
//! person drives (`layout_store::enabled`). Test, harness, bench, headless and
//! tool runs never call it with true, and `RUSTUDIO_DETERMINISTIC` refuses it
//! outright, so a choice made in the dialog can't change what a test measures.
//! `RUSTUDIO_SETTINGS_FILE=<file>` picks the file for any other run (the UI
//! checks use it), still not under `RUSTUDIO_DETERMINISTIC`.
//!
//! Options a Play session keeps (solver, spin guard, client link, live data) are
//! latched at Play start (`latch_for_play`), so a change applies at the next
//! Play and never in the middle of a session.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::RwLock;
use crate::time::Instant;

use serde_json::Value;

/// Which solver steps the bodies (`RUSTUDIO_SOLVER`, read once per process).
/// Unset or empty = `studio` (the default since the solver landed on master);
/// `rapier` = the old physics, unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolverKind {
    /// `rapier`: rapier's PhysicsPipeline (collision + solver + integration), the
    /// physics before the port; no longer the default.
    Rapier,
    /// `studio` (default; also unset / empty): Studio's legacy solver (dual LDL + PGS, "Solve Batch"), what Studio
    /// 0.747 runs with workspace.NextGenerationPhysicsSolver = Default. Hooks: DUAL,
    /// DUALROWS, JOINT, STEP.
    Studio,
    /// `studio-nextgen`: the primal ("next generation") solver Roblox is rolling
    /// out (NextGenerationPhysicsSolver = Enabled). Hooks: ITER, LINSYS, CONTACT,
    /// JOINT, STEP.
    StudioNextGen,
}

impl SolverKind {
    pub fn name(self) -> &'static str {
        match self {
            SolverKind::Rapier => "rapier",
            SolverKind::Studio => "studio",
            SolverKind::StudioNextGen => "studio-nextgen",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptKind {
    Bool,
    /// (saved value, shown text)
    Choice(&'static [(&'static str, &'static str)]),
    /// Continuous numeric setting with a slider and typed input.
    Float {
        default: f32,
        min: f32,
        max: f32,
        slider_min: f32,
        slider_max: f32,
        log: bool,
    },
    /// Bounded integer setting (e.g. percentage 25%..=100%).
    IntRange {
        min: u64,
        max: u64,
        suffix: &'static str,
    },
    /// One-shot action button row (e.g. reset position & size).
    Action {
        button: &'static str,
    },
    Path,
    /// Dynamic list of UI themes discovered from built-in and installed addons.
    UiTheme,
    /// Dynamic list of Script Editor syntax themes.
    ScriptTheme,
    /// Dynamic list of Icon Packs.
    IconPack,
    /// Dynamic list of Font Packs.
    FontPack,
    /// Dynamic list of Keymap Presets.
    KeymapPreset,
}

/// Default UI theme addon id (`rustudio.studio-dark`).
pub const DEFAULT_UI_THEME: &str = "rustudio.studio-dark";
/// Default script theme id (`studio-settings` = use Studio Settings colors).
pub const DEFAULT_SCRIPT_THEME: &str = "studio-settings";
/// Default icon pack id (`default` = bundled Tabler icons).
pub const DEFAULT_ICON_PACK: &str = "default";
/// Default font pack id (`default` = Builder Sans / Mono).
pub const DEFAULT_FONT_PACK: &str = "default";
/// Default keymap preset id (`default` = RusTudio built-in shortcuts).
pub const DEFAULT_KEYMAP: &str = "default";

pub struct Opt {
    pub key: &'static str,
    pub cat: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    /// The environment variable that overrides it.
    pub env: &'static str,
    pub kind: OptKind,
}

pub const SOLVERS: &[(&str, &str)] = &[("studio", "Studio solver (default)"), ("rapier", "Legacy (rapier)")];

const CURSOR_STYLES: &[(&str, &str)] = &[("beam", "Beam"), ("block", "Block"), ("underline", "Underline")];

/// Screen orientation / rotation lock choices for mobile devices.
pub const ROTATION_LOCK_MODES: &[(&str, &str)] = &[
    ("auto", "Off (Auto)"),
    ("locked", "Locked (Current)"),
    ("landscape", "Landscape"),
    ("portrait", "Portrait"),
];

/// Implementation choice for a tool that exists both natively in rustudio and
/// as a Roblox Studio built-in plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolImpl {
    #[default]
    Rustudio,
    Roblox,
}

impl ToolImpl {
    pub fn id(self) -> &'static str {
        match self {
            ToolImpl::Rustudio => "rustudio",
            ToolImpl::Roblox => "roblox",
        }
    }
}

pub const TOOL_IMPLS: &[(&str, &str)] = &[("rustudio", "rustudio's"), ("roblox", "Roblox's")];

/// Duplicated Studio tools that can use either rustudio's native
/// implementation or Roblox's built-in plugin when built-in plugins are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinTool {
    Toolbox,
    TerrainEditor,
    Draggers,
    ViewSelector,
    RigBuilder,
    MaterialPicker,
    AnimationEditor,
    UiEditor,
}

impl BuiltinTool {
    pub const ALL: [BuiltinTool; 8] = [
        BuiltinTool::Toolbox,
        BuiltinTool::TerrainEditor,
        BuiltinTool::Draggers,
        BuiltinTool::ViewSelector,
        BuiltinTool::RigBuilder,
        BuiltinTool::MaterialPicker,
        BuiltinTool::AnimationEditor,
        BuiltinTool::UiEditor,
    ];

    pub fn key(self) -> &'static str {
        match self {
            BuiltinTool::Toolbox => "builtin_toolbox",
            BuiltinTool::TerrainEditor => "builtin_terrain_editor",
            BuiltinTool::Draggers => "builtin_draggers",
            BuiltinTool::ViewSelector => "builtin_view_selector",
            BuiltinTool::RigBuilder => "builtin_rig_builder",
            BuiltinTool::MaterialPicker => "builtin_material_picker",
            BuiltinTool::AnimationEditor => "builtin_animation_editor",
            BuiltinTool::UiEditor => "builtin_ui_editor",
        }
    }

    pub fn env(self) -> &'static str {
        match self {
            BuiltinTool::Toolbox => "RUSTUDIO_BUILTIN_TOOLBOX",
            BuiltinTool::TerrainEditor => "RUSTUDIO_BUILTIN_TERRAIN_EDITOR",
            BuiltinTool::Draggers => "RUSTUDIO_BUILTIN_DRAGGERS",
            BuiltinTool::ViewSelector => "RUSTUDIO_BUILTIN_VIEW_SELECTOR",
            BuiltinTool::RigBuilder => "RUSTUDIO_BUILTIN_RIG_BUILDER",
            BuiltinTool::MaterialPicker => "RUSTUDIO_BUILTIN_MATERIAL_PICKER",
            BuiltinTool::AnimationEditor => "RUSTUDIO_BUILTIN_ANIMATION_EDITOR",
            BuiltinTool::UiEditor => "RUSTUDIO_BUILTIN_UI_EDITOR",
        }
    }

    /// Maps a Studio built-in `.rbxm` file stem to the duplicated tool it
    /// implements, if any.
    pub fn for_plugin_stem(stem: &str) -> Option<Self> {
        if stem.eq_ignore_ascii_case("Toolbox") {
            Some(BuiltinTool::Toolbox)
        } else if stem.eq_ignore_ascii_case("TerrainEditor")
            || stem.eq_ignore_ascii_case("TerrainPaletteEditor")
        {
            Some(BuiltinTool::TerrainEditor)
        } else if stem.eq_ignore_ascii_case("SelectDragger")
            || stem.eq_ignore_ascii_case("MoveDragger")
            || stem.eq_ignore_ascii_case("RotateDragger")
            || stem.eq_ignore_ascii_case("ScaleDragger")
        {
            Some(BuiltinTool::Draggers)
        } else if stem.eq_ignore_ascii_case("ViewSelector") {
            Some(BuiltinTool::ViewSelector)
        } else if stem.eq_ignore_ascii_case("RigGenerator") {
            Some(BuiltinTool::RigBuilder)
        } else if stem.eq_ignore_ascii_case("MaterialPicker") {
            Some(BuiltinTool::MaterialPicker)
        } else if stem.eq_ignore_ascii_case("AnimationClipEditor") {
            Some(BuiltinTool::AnimationEditor)
        } else if stem.eq_ignore_ascii_case("UIEditor") {
            Some(BuiltinTool::UiEditor)
        } else {
            None
        }
    }
}

/// Snapshot of the built-in plugin toggle and per-tool choices latched for a
/// place session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuiltinToolChoices {
    pub plugins_enabled: bool,
    pub toolbox: ToolImpl,
    pub terrain_editor: ToolImpl,
    pub draggers: ToolImpl,
    pub view_selector: ToolImpl,
    pub rig_builder: ToolImpl,
    pub material_picker: ToolImpl,
    pub animation_editor: ToolImpl,
    pub ui_editor: ToolImpl,
}

impl BuiltinToolChoices {
    /// Reads the live settings (`env > saved > default`).
    pub fn from_settings() -> Self {
        Self {
            plugins_enabled: builtin_plugins(),
            toolbox: builtin_tool_impl(BuiltinTool::Toolbox),
            terrain_editor: builtin_tool_impl(BuiltinTool::TerrainEditor),
            draggers: builtin_tool_impl(BuiltinTool::Draggers),
            view_selector: builtin_tool_impl(BuiltinTool::ViewSelector),
            rig_builder: builtin_tool_impl(BuiltinTool::RigBuilder),
            material_picker: builtin_tool_impl(BuiltinTool::MaterialPicker),
            animation_editor: builtin_tool_impl(BuiltinTool::AnimationEditor),
            ui_editor: builtin_tool_impl(BuiltinTool::UiEditor),
        }
    }

    /// All duplicated tools set to Roblox's plugin (used by synthetic host
    /// tests and the eager 58-plugin survey).
    pub fn all_roblox() -> Self {
        Self {
            plugins_enabled: true,
            toolbox: ToolImpl::Roblox,
            terrain_editor: ToolImpl::Roblox,
            draggers: ToolImpl::Roblox,
            view_selector: ToolImpl::Roblox,
            rig_builder: ToolImpl::Roblox,
            material_picker: ToolImpl::Roblox,
            animation_editor: ToolImpl::Roblox,
            ui_editor: ToolImpl::Roblox,
        }
    }

    pub fn get(self, tool: BuiltinTool) -> ToolImpl {
        match tool {
            BuiltinTool::Toolbox => self.toolbox,
            BuiltinTool::TerrainEditor => self.terrain_editor,
            BuiltinTool::Draggers => self.draggers,
            BuiltinTool::ViewSelector => self.view_selector,
            BuiltinTool::RigBuilder => self.rig_builder,
            BuiltinTool::MaterialPicker => self.material_picker,
            BuiltinTool::AnimationEditor => self.animation_editor,
            BuiltinTool::UiEditor => self.ui_editor,
        }
    }

    /// True only when built-in plugins are enabled AND this tool is set to
    /// Roblox's plugin.
    pub fn use_roblox(self, tool: BuiltinTool) -> bool {
        self.plugins_enabled && self.get(tool) == ToolImpl::Roblox
    }

    pub fn use_native(self, tool: BuiltinTool) -> bool {
        !self.use_roblox(tool)
    }

    /// Whether a built-in `.rbxm` file stem should be registered/loaded under
    /// these choices. Non-duplicated built-in plugins always load when
    /// `plugins_enabled` is true.
    pub fn should_load_builtin_stem(self, stem: &str) -> bool {
        if !self.plugins_enabled {
            return false;
        }
        match BuiltinTool::for_plugin_stem(stem) {
            Some(tool) => self.use_roblox(tool),
            None => true,
        }
    }
}

pub const OPTS: &[Opt] = &[
    Opt { key: "quality", cat: "Performance", label: "Graphics quality", desc: "Automatic adjusts the viewport quality level using recent frame times. Manual uses the settings below.", env: "RUSTUDIO_PERF_QUALITY", kind: OptKind::Choice(&[("manual", "Manual"), ("automatic", "Automatic")]) },
    Opt { key: "resolution", cat: "Performance", label: "3D resolution", desc: "Scales the 3D scene while keeping editor text sharp. The biggest saving on a weak graphics chip: 50% draws a quarter of the pixels.", env: "RUSTUDIO_PERF_RESOLUTION", kind: OptKind::Choice(&[("100", "100%"), ("75", "75%"), ("50", "50%"), ("33", "33%"), ("25", "25%")]) },
    Opt { key: "detail", cat: "Performance", label: "Shading detail", desc: "Medium drops sky reflections and extra lighting work; Low also drops material maps, the light grid, local lights and multisample anti-aliasing (as Studio's lower quality levels do), keeping sun, shadow and ambient. The biggest saving on a weak graphics chip.", env: "RUSTUDIO_PERF_DETAIL", kind: OptKind::Choice(&[("high", "High"), ("medium", "Medium"), ("low", "Low")]) },
    Opt { key: "ssao", cat: "Performance", label: "Ambient occlusion", desc: "Darkens creases and corners. Off skips the screen-space pass, which costs several milliseconds a frame on a weak graphics chip.", env: "RUSTUDIO_PERF_SSAO", kind: OptKind::Choice(&[("on", "On"), ("off", "Off")]) },
    Opt { key: "shadows", cat: "Performance", label: "Shadow quality", desc: "Reduced draws smaller sun shadow tiles. Off also disables local light shadows.", env: "RUSTUDIO_PERF_SHADOWS", kind: OptKind::Choice(&[("full", "Full"), ("reduced", "Reduced"), ("off", "Off")]) },
    Opt { key: "grass", cat: "Performance", label: "Grass detail", desc: "Preview only. To change grass for players, set Decoration on Workspace.Terrain and publish.", env: "RUSTUDIO_PERF_GRASS", kind: OptKind::Choice(&[("full", "Full"), ("reduced", "Reduced"), ("off", "Off")]) },
    Opt { key: "bloom", cat: "Performance", label: "Glow effects", desc: "Controls the bloom glow around bright surfaces.", env: "RUSTUDIO_PERF_BLOOM", kind: OptKind::Choice(&[("on", "On"), ("off", "Off")]) },
    Opt { key: "fps", cat: "Performance", label: "Editor frame limit", desc: "Limits scheduled editor and playtest redraws. Display refresh matches your monitor; Unlimited runs uncapped with Low latency presentation. Input and window changes can redraw immediately.", env: "RUSTUDIO_PERF_FPS", kind: OptKind::Choice(FPS_PRESETS) },
    #[cfg(any(target_os = "android", target_os = "ios", test))]
    Opt { key: "fps_when_hot", cat: "Performance", label: "Frame limit when hot", desc: "30 FPS while the device reports that it is too hot, so it can cool down. Same as usual keeps the editor frame limit; the device may still slow down by itself.", env: "RUSTUDIO_PERF_FPS_WHEN_HOT", kind: OptKind::Choice(&[("30", "30 FPS"), ("usual", "Same as usual")]) },
    Opt { key: "present", cat: "Performance", label: "Presentation", desc: "Low latency shows each finished frame at the next screen refresh without waiting for one, like Studio, and paces redraws to the frame limit (the screen's refresh rate on Display refresh, or uncapped on Unlimited). Wait for vsync blocks each frame on the refresh. Applies after a restart.", env: "RUSTUDIO_PERF_PRESENT", kind: OptKind::Choice(&[("mailbox", "Low latency"), ("fifo", "Wait for vsync")]) },
    Opt { key: "idle", cat: "Performance", label: "Idle grass animation", desc: "Pauses grass animation redraws while the editor is idle.", env: "RUSTUDIO_PERF_IDLE", kind: OptKind::Choice(&[("animate", "Animate"), ("pause", "Pause when idle")]) },
    Opt { key: "background", cat: "Performance", label: "Hidden window", desc: "Keeps a running playtest and Team Create going while the window is on another workspace or minimized, without drawing (as Studio does behind other windows). Pause freezes them until the window shows again.", env: "RUSTUDIO_PERF_BACKGROUND", kind: OptKind::Choice(&[("run", "Keep running"), ("pause", "Pause")]) },
    Opt {
        key: "camera_sensitivity",
        cat: "Camera",
        label: "Camera sensitivity",
        desc: "Scales viewport camera mouse look speed (right-drag and Alt-drag orbit). Lower this if a high-DPI mouse feels too sensitive. 1.00 matches Studio.",
        env: "RUSTUDIO_CAMERA_SENSITIVITY",
        kind: OptKind::Float {
            default: CAMERA_SENSITIVITY_DEFAULT,
            min: CAMERA_SENSITIVITY_MIN,
            max: CAMERA_SENSITIVITY_MAX,
            slider_min: 0.05,
            slider_max: 4.0,
            log: true,
        },
    },
    Opt {
        key: "play_mouse_sensitivity",
        cat: "Camera",
        label: "Playtest mouse sensitivity",
        desc: "Scales raw mouse look input during Play (multiplies Roblox's in-game Camera Sensitivity). Lower this if a high-DPI mouse feels too fast in Play. 1.00 matches Studio.",
        env: "RUSTUDIO_PLAY_MOUSE_SENSITIVITY",
        kind: OptKind::Float {
            default: CAMERA_SENSITIVITY_DEFAULT,
            min: CAMERA_SENSITIVITY_MIN,
            max: CAMERA_SENSITIVITY_MAX,
            slider_min: 0.05,
            slider_max: 4.0,
            log: true,
        },
    },
    Opt {
        key: "camera_invert_y",
        cat: "Camera",
        label: "Invert camera Y",
        desc: "Inverts vertical mouse look when right-dragging or Alt-dragging in the editor viewport.",
        env: "RUSTUDIO_CAMERA_INVERT_Y",
        kind: OptKind::Bool,
    },
    Opt {
        key: "arrow_key_camera_rotate",
        cat: "Camera",
        label: "Arrow keys rotate camera",
        desc: "Rotates the editor viewport camera with the arrow keys in Edit mode (Left/Right yaw, Up/Down pitch; hold Shift for finer control). Yields to Explorer, text inputs, and selected ScreenGui nudging.",
        env: "RUSTUDIO_ARROW_KEY_CAMERA_ROTATE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "arrow_key_camera_rotate_playtest",
        cat: "Camera",
        label: "Playtest arrow keys rotate camera",
        desc: "Rotates the viewport camera with the arrow keys during Playtest (Run mode and Server view). Separate from Edit mode; Client gameplay keeps its own controls.",
        env: "RUSTUDIO_ARROW_KEY_CAMERA_ROTATE_PLAYTEST",
        kind: OptKind::Bool,
    },
    Opt {
        key: "arrow_key_camera_snap",
        cat: "Camera",
        label: "Snap arrow-key camera rotation",
        desc: "Snaps viewport camera rotation by a fixed angle per arrow-key press instead of rotating smoothly. A quick tap always snaps once.",
        env: "RUSTUDIO_ARROW_KEY_CAMERA_SNAP",
        kind: OptKind::Bool,
    },
    Opt {
        key: "arrow_key_camera_snap_degrees",
        cat: "Camera",
        label: "Arrow-key camera snap angle",
        desc: "Angle in degrees for each snapped arrow-key camera turn (1°–180°, default 15°).",
        env: "RUSTUDIO_ARROW_KEY_CAMERA_SNAP_DEGREES",
        kind: OptKind::Float {
            default: ARROW_CAMERA_SNAP_DEG_DEFAULT,
            min: ARROW_CAMERA_SNAP_DEG_MIN,
            max: ARROW_CAMERA_SNAP_DEG_MAX,
            slider_min: 1.0,
            slider_max: 90.0,
            log: false,
        },
    },
    Opt {
        key: "arrow_key_camera_snap_hold",
        cat: "Camera",
        label: "Hold arrow key for continuous snapping",
        desc: "When snapping is on, holding an arrow key repeats snapped turns after a short hold delay so a quick tap never snaps more than once.",
        env: "RUSTUDIO_ARROW_KEY_CAMERA_SNAP_HOLD",
        kind: OptKind::Bool,
    },
    Opt {
        key: "hide_ai_features",
        cat: "Interface",
        label: "Hide AI features",
        desc: "Hide the Assistant and AI generators and turn off Code Assist in both layouts. Luau autocomplete stays available.",
        env: "RUSTUDIO_HIDE_AI_FEATURES",
        kind: OptKind::Bool,
    },
    Opt {
        key: "rotation_lock",
        cat: "Interface",
        label: "Rotation lock",
        desc: "Controls screen orientation on mobile devices. Off (Auto) rotates freely; Locked (Current) freezes the current rotation; Landscape and Portrait lock to that orientation.",
        env: "RUSTUDIO_ROTATION_LOCK",
        kind: OptKind::Choice(ROTATION_LOCK_MODES),
    },
    #[cfg(target_os = "android")]
    Opt {
        key: "keep_mouse_in_app",
        cat: "Interface",
        label: "Keep mouse in app",
        desc: "Keep a connected mouse inside Rustudio while editing and playing. Touch the screen to release it. Move the mouse to resume.",
        env: "RUSTUDIO_KEEP_MOUSE_IN_APP",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse",
        cat: "Interface",
        label: "Virtual mouse pointer",
        desc: "Shows a draggable on-screen touchpad with LMB/RMB/MMB buttons and a virtual mouse cursor.",
        env: "RUSTUDIO_VIRTUAL_MOUSE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_sensitivity",
        cat: "Interface",
        label: "Virtual mouse sensitivity",
        desc: "Pointer movement speed multiplier for the on-screen virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_SENSITIVITY",
        kind: OptKind::Choice(&[
            ("0.5x", "0.5x"),
            ("0.75x", "0.75x"),
            ("1.0x", "1.0x"),
            ("1.25x", "1.25x"),
            ("1.5x", "1.5x"),
            ("2.0x", "2.0x"),
        ]),
    },
    Opt {
        key: "virtual_mouse_auto_hide",
        cat: "Interface",
        label: "Auto-hide virtual mouse",
        desc: "Automatically hides the on-screen virtual touchpad while a physical mouse or the soft keyboard is active.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_AUTO_HIDE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_tap_click",
        cat: "Interface",
        label: "Virtual mouse tap to click",
        desc: "Single-finger tap on the virtual touchpad emits a left click.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_TAP_CLICK",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_double_tap_drag",
        cat: "Interface",
        label: "Virtual mouse double-tap drag",
        desc: "Tap, then tap and hold on the virtual touchpad to drag with the left mouse button held.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_DOUBLE_TAP_DRAG",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_two_finger_rmb",
        cat: "Interface",
        label: "Virtual mouse two-finger right-click",
        desc: "Quickly tap the virtual touchpad with two fingers to emit a right click.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_TWO_FINGER_RMB",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_natural_scroll",
        cat: "Interface",
        label: "Virtual mouse natural scrolling",
        desc: "Reverses two-finger scroll direction on the virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_NATURAL_SCROLL",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_scroll_speed",
        cat: "Interface",
        label: "Virtual mouse scroll speed",
        desc: "Two-finger scroll speed multiplier for the on-screen virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_SCROLL_SPEED",
        kind: OptKind::Choice(&[
            ("0.5x", "0.5x"),
            ("0.75x", "0.75x"),
            ("1.0x", "1.0x"),
            ("1.5x", "1.5x"),
            ("2.0x", "2.0x"),
        ]),
    },
    Opt {
        key: "virtual_mouse_opacity",
        cat: "Interface",
        label: "Virtual mouse opacity",
        desc: "Transparency of the on-screen virtual touchpad overlay (25%–100%, default 90%).",
        env: "RUSTUDIO_VIRTUAL_MOUSE_OPACITY",
        kind: OptKind::IntRange { min: VIRTUAL_MOUSE_OPACITY_MIN, max: VIRTUAL_MOUSE_OPACITY_MAX, suffix: "%" },
    },
    Opt {
        key: "virtual_mouse_reset_layout",
        cat: "Interface",
        label: "Virtual mouse layout",
        desc: "Restores the on-screen virtual touchpad to its default position, size, and expanded state.",
        env: "",
        kind: OptKind::Action { button: "Reset Position & Size" },
    },
    #[cfg(not(target_arch = "wasm32"))]
    Opt {
        key: "luau_analysis",
        cat: "Script Editor",
        label: "Advanced Luau analysis",
        desc: "Use Luau for type checking, hover types and member suggestions. Turn off to reduce memory use. Basic diagnostics and autocomplete stay available.",
        env: "RUSTUDIO_LUAU_ANALYSIS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "solver",
        cat: "Physics",
        label: "Physics solver",
        desc: "Studio solver matches Roblox; Legacy (rapier) is the old physics, for places the Studio solver doesn't cover yet. Takes effect at the next Play.",
        env: "RUSTUDIO_SOLVER",
        kind: OptKind::Choice(SOLVERS),
    },
    Opt {
        key: "spin_guard",
        cat: "Physics",
        label: "Spin guard",
        desc: "Stops thin fast-spinning parts gaining speed without limit; off gives Studio's exact rotation step. Studio solver only. Next Play.",
        env: "RUSTUDIO_SOLVER_GYRO_GUARD",
        kind: OptKind::Bool,
    },
    Opt {
        key: "client_link",
        cat: "Physics",
        label: "Client loose parts react to the character",
        desc: "Parts simulated on the client get pushed by your character during Play. Next Play.",
        env: "RUSTUDIO_NO_CLIENT_LINK",
        kind: OptKind::Bool,
    },
    Opt {
        key: "classic_death_sound",
        cat: "Assets",
        label: "Classic death sound",
        desc: "Downloads the classic \"oof\" once from Roblox's CDN and plays it for the death sound; off plays Studio's replacement.",
        env: "RUSTUDIO_NO_STUDIO_FETCH",
        kind: OptKind::Bool,
    },
    Opt {
        key: "local_assets",
        cat: "Assets",
        label: "Local asset folder",
        desc: "A folder of <id> or <id>.<ext> files, used only when Roblox's copy of an asset can't be fetched. Empty = off.",
        env: "RUSTUDIO_LOCAL_ASSETS",
        kind: OptKind::Path,
    },
    Opt {
        key: "live_data",
        cat: "Data",
        label: "Use live DataStores",
        desc: "Off: in a published place, saves made while playing stay in memory and are thrown away when Play stops. On: Play reads and writes the place's real DataStores, MemoryStores and Messaging, like Studio with API access enabled. Next Play.",
        env: "RUSTUDIO_LIVE_DATA",
        kind: OptKind::Bool,
    },
    Opt {
        key: "team_create_read_only",
        cat: "Team Create",
        label: "Read-only safe mode",
        desc: "Joins Team Create sessions without sending any edits, script commits, comments, or cloud saves to the server. Local edits stay in this window and Ctrl+S saves a local file. Applies on the next Team Create join.",
        env: "RUSTUDIO_TEAM_CREATE_READ_ONLY",
        kind: OptKind::Bool,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Opt {
        key: "microphone",
        cat: "Privacy",
        label: "Microphone",
        desc: "Whether places you play may use your microphone, for voice chat and voice commands. It is only open during Play while a place has a voice for you that isn't muted, and a button over the game shows it and mutes it. Your voice goes to the other players in your rustudio session. It goes to Roblox only from a place you also allow to use speech-to-text (Roblox speech services, below).",
        env: "RUSTUDIO_MICROPHONE",
        kind: OptKind::Choice(&[("ask", "Ask the first time"), ("allow", "Allow"), ("deny", "Don't allow")]),
    },
    Opt {
        key: "playtest_disable_undo",
        cat: "Play",
        label: "Disable undo/redo shortcuts in playtests",
        desc: "While you play, the keys for Undo and Redo go only to the game, so crouching with Ctrl while walking doesn't undo anything (Ctrl+Z walks forward on an AZERTY keyboard). Off: they undo and redo changes in the playtest. The Edit menu and text fields always work. Applies immediately.",
        env: "RUSTUDIO_PLAYTEST_DISABLE_UNDO",
        kind: OptKind::Bool,
    },
    Opt {
        key: "core_scripts",
        cat: "Play",
        label: "Roblox's CoreScripts",
        desc: "Play runs Roblox's own CoreScripts and CorePackages from Studio's data model patch (in-game chat, top bar, player list and escape menu) when installed, falling back to rustudio's built-in UI when absent or turned off. Defaults off on 2 GB iOS devices to stay within Jetsam memory limits. Next Play.",
        env: "RUSTUDIO_CORE_SCRIPTS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "builtin_plugins",
        cat: "Plugins",
        label: "Roblox's built-in plugins (experimental)",
        desc: "Loads Roblox Studio's own built-in plugins from Studio's BuiltInPlugins folder in Edit mode when installed. Off by default. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_PLUGINS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "builtin_toolbox",
        cat: "Plugins",
        label: "Toolbox",
        desc: "Use rustudio's native Toolbox or Roblox's built-in Toolbox plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_TOOLBOX",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_terrain_editor",
        cat: "Plugins",
        label: "Terrain Editor",
        desc: "Use rustudio's native Terrain Editor or Roblox's built-in TerrainEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_TERRAIN_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_draggers",
        cat: "Plugins",
        label: "Select / Move / Scale / Rotate",
        desc: "Use rustudio's native viewport tools or Roblox's built-in Select, Move, Scale and Rotate dragger plugins. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_DRAGGERS",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_view_selector",
        cat: "Plugins",
        label: "View cube",
        desc: "Use rustudio's native viewport orientation cube or Roblox's built-in ViewSelector plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_VIEW_SELECTOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_rig_builder",
        cat: "Plugins",
        label: "Character / Rig Builder",
        desc: "Use rustudio's native Character builder or Roblox's built-in RigGenerator plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_RIG_BUILDER",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_material_picker",
        cat: "Plugins",
        label: "Material Picker",
        desc: "Use rustudio's native Material picker or Roblox's built-in MaterialPicker plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_MATERIAL_PICKER",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_animation_editor",
        cat: "Plugins",
        label: "Animation Editor",
        desc: "Use rustudio's native Animation Editor or Roblox's built-in AnimationClipEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_ANIMATION_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_ui_editor",
        cat: "Plugins",
        label: "UI Editor",
        desc: "Use rustudio's native 2D GUI gizmos or Roblox's built-in UIEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_UI_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "script_cursor",
        cat: "Script Editor",
        label: "Cursor style",
        desc: "Cursor for regular editing without Vim Mode.",
        env: "RUSTUDIO_SCRIPT_CURSOR",
        kind: OptKind::Choice(CURSOR_STYLES),
    },
    Opt {
        key: "vim_cursor",
        cat: "Script Editor",
        label: "Vim cursor style",
        desc: "Cursor for Normal and Visual modes when the Vim Mode addon is enabled.",
        env: "RUSTUDIO_VIM_CURSOR",
        kind: OptKind::Choice(CURSOR_STYLES),
    },
    Opt {
        key: "vim_insert_cursor",
        cat: "Script Editor",
        label: "Vim Insert cursor style",
        desc: "Cursor while typing in Vim Insert mode.",
        env: "RUSTUDIO_VIM_INSERT_CURSOR",
        kind: OptKind::Choice(CURSOR_STYLES),
    },
    Opt {
        key: "script_bottom_toolbar",
        cat: "Script Editor",
        label: "Touch bottom toolbar",
        desc: "Show the quick-action and Luau snippet bar (Undo/Redo, Tab, brackets, local/end, Copy/Cut/Paste, Hide Keyboard) at the bottom of the Script Editor on touch devices and Mobile UI.",
        env: "RUSTUDIO_SCRIPT_BOTTOM_TOOLBAR",
        kind: OptKind::Bool,
    },
    Opt {
        key: "addon_ui_theme",
        cat: "Addons",
        label: "UI theme",
        desc: "Color theme for rustudio's editor UI (built-in or from an installed addon). Applies immediately.",
        env: "RUSTUDIO_UI_THEME",
        kind: OptKind::UiTheme,
    },
    Opt {
        key: "addon_script_theme",
        cat: "Addons",
        label: "Script syntax theme",
        desc: "Syntax highlighting and chrome theme for the Script Editor ('Studio Settings' uses Roblox Studio Settings colors). Applies immediately.",
        env: "RUSTUDIO_SCRIPT_THEME",
        kind: OptKind::ScriptTheme,
    },
    Opt {
        key: "addon_icon_pack",
        cat: "Addons",
        label: "Icon pack",
        desc: "Optional addon icon pack overriding Explorer class and UI icons (falls back to Tabler). Applies immediately.",
        env: "RUSTUDIO_ICON_PACK",
        kind: OptKind::IconPack,
    },
    Opt {
        key: "addon_font_pack",
        cat: "Addons",
        label: "Font pack",
        desc: "Optional addon font pack overriding UI and Script Editor fonts (falls back to Builder Sans / Mono). Applies immediately.",
        env: "RUSTUDIO_FONT_PACK",
        kind: OptKind::FontPack,
    },
    Opt {
        key: "addon_keymap",
        cat: "Addons",
        label: "Keymap preset",
        desc: "Declarative shortcut preset applied beneath your personal Customize Shortcuts overrides. Applies immediately.",
        env: "RUSTUDIO_KEYMAP",
        kind: OptKind::KeymapPreset,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Opt {
        key: "text_to_speech",
        cat: "Roblox speech services",
        label: "Text-to-speech",
        desc: "AudioTextToSpeech objects send their text to Roblox, under your account, and play the speech it returns. Off: they stay silent.",
        env: "RUSTUDIO_TEXT_TO_SPEECH",
        kind: OptKind::Bool,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Opt {
        key: "speech_to_text",
        cat: "Roblox speech services",
        label: "Speech-to-text",
        desc: "AudioSpeechToText objects send sound from the place, which can include your voice, to Roblox under your account. Each place has to ask you first; your answers are listed below.",
        env: "RUSTUDIO_SPEECH_TO_TEXT",
        kind: OptKind::Choice(&[("ask", "Ask for each place"), ("off", "Off")]),
    },
    Opt {
        key: "project_any_path",
        cat: "Projects",
        label: "Let project files reach outside their repository",
        desc: "Off: a project file's $path, symlinks and write-back stay inside the git repository the project file is in (its folder when it isn't in one), so a downloaded project can't read or overwrite other files on your computer. On: any path the project names is used, as in Rojo. Applies the next time a project opens.",
        env: "RUSTUDIO_PROJECT_ANY_PATH",
        kind: OptKind::Bool,
    },
    Opt {
        key: "debug_logging",
        cat: "Diagnostics",
        label: "Debug logging",
        desc: "Records extra diagnostic lines for Help > Send Debug Report. Off by default; on Desktop nothing is sent until you click Send Report.",
        env: "RUSTUDIO_DEBUG_LOGGING",
        kind: OptKind::Bool,
    },
    Opt {
        key: "update_check",
        cat: "Updates",
        label: "Check for updates on start",
        desc: "Looks for a newer rustudio release on GitHub when rustudio starts. Takes effect at the next start.",
        env: "RUSTUDIO_NO_UPDATE_CHECK",
        kind: OptKind::Bool,
    },
];

pub fn opt(key: &str) -> &'static Opt {
    OPTS.iter().find(|o| o.key == key).expect("rustudio option")
}

// ------------------------------------------------------------------ store

struct Store {
    vals: Option<serde_json::Map<String, Value>>,
    file: Option<PathBuf>,
    dirty: Option<Instant>,
}

static STORE: RwLock<Store> = RwLock::new(Store { vals: None, file: None, dirty: None });

fn default_file() -> PathBuf {
    crate::paths::config().join("rustudio").join("rustudio-settings.json")
}

/// Which file a run reads, if any: `persist` (a run a person drives) gives
/// the user's file, `RUSTUDIO_SETTINGS_FILE` an explicit one; never under
/// `RUSTUDIO_DETERMINISTIC`.
fn file_for(persist: bool, deterministic: bool, explicit: Option<PathBuf>) -> Option<PathBuf> {
    if deterministic {
        return None;
    }
    explicit.or_else(|| persist.then(default_file))
}

/// Startup (main): loads the saved options for runs a person drives.
pub fn init(persist: bool) {
    #[cfg(target_arch = "wasm32")]
    {
        if !persist {
            return;
        }
        let vals = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|st| st.get_item("rustudio_settings_v1").ok().flatten())
            .and_then(|t| serde_json::from_str::<serde_json::Map<String, Value>>(&t).ok())
            .unwrap_or_default();
        let mut s = STORE.write().unwrap();
        sync_cached_ui_flags(&vals);
        s.vals = Some(vals);
        s.file = Some(PathBuf::from("rustudio_settings_v1"));
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    let file = file_for(
        persist,
        crate::deterministic(),
        std::env::var_os("RUSTUDIO_SETTINGS_FILE").map(PathBuf::from),
    );
    let Some(f) = file else { return };
    let vals = std::fs::read_to_string(&f)
        .ok()
        .and_then(|t| match serde_json::from_str::<serde_json::Map<String, Value>>(&t) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("rustudio: ignoring {}: {e}", f.display());
                None
            }
        })
        .unwrap_or_default();
    let mut s = STORE.write().unwrap();
    sync_cached_ui_flags(&vals);
    s.vals = Some(vals);
    s.file = Some(f);
    }
}

static HIDE_AI_FEATURES_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static ARROW_KEY_CAMERA_ROTATE_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static ARROW_KEY_CAMERA_ROTATE_PLAYTEST_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static ARROW_KEY_CAMERA_SNAP_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static ARROW_KEY_CAMERA_SNAP_HOLD_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
#[cfg(not(target_arch = "wasm32"))]
static LUAU_ANALYSIS_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static SCRIPT_BOTTOM_TOOLBAR_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
static PLAYTEST_DISABLE_UNDO_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true
#[cfg(target_os = "android")]
static KEEP_MOUSE_IN_APP_CACHE: AtomicU8 = AtomicU8::new(0); // 0=unset, 1=false, 2=true

fn store_cached_bool(cell: &AtomicU8, v: bool) {
    cell.store(if v { 2 } else { 1 }, Ordering::Relaxed);
}

fn cached_bool(cell: &AtomicU8, env_name: &str, key: &str, default: bool) -> bool {
    match cell.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let v = resolve_bool_opt(env(env_name).as_deref(), saved(key).as_ref(), default);
            store_cached_bool(cell, v);
            v
        }
    }
}

fn sync_cached_bool_flag(key: &str, saved: Option<&Value>) {
    match key {
        "hide_ai_features" => store_cached_bool(
            &HIDE_AI_FEATURES_CACHE,
            resolve_bool_off_default(env("RUSTUDIO_HIDE_AI_FEATURES").as_deref(), saved),
        ),
        "arrow_key_camera_rotate" => store_cached_bool(
            &ARROW_KEY_CAMERA_ROTATE_CACHE,
            resolve_bool_off_default(env("RUSTUDIO_ARROW_KEY_CAMERA_ROTATE").as_deref(), saved),
        ),
        "arrow_key_camera_rotate_playtest" => store_cached_bool(
            &ARROW_KEY_CAMERA_ROTATE_PLAYTEST_CACHE,
            resolve_bool_off_default(
                env("RUSTUDIO_ARROW_KEY_CAMERA_ROTATE_PLAYTEST").as_deref(),
                saved,
            ),
        ),
        "arrow_key_camera_snap" => store_cached_bool(
            &ARROW_KEY_CAMERA_SNAP_CACHE,
            resolve_bool_off_default(env("RUSTUDIO_ARROW_KEY_CAMERA_SNAP").as_deref(), saved),
        ),
        "arrow_key_camera_snap_hold" => store_cached_bool(
            &ARROW_KEY_CAMERA_SNAP_HOLD_CACHE,
            resolve_bool_on_default(env("RUSTUDIO_ARROW_KEY_CAMERA_SNAP_HOLD").as_deref(), saved),
        ),
        #[cfg(not(target_arch = "wasm32"))]
        "luau_analysis" => store_cached_bool(
            &LUAU_ANALYSIS_CACHE,
            resolve_bool_on_default(env("RUSTUDIO_LUAU_ANALYSIS").as_deref(), saved),
        ),
        "script_bottom_toolbar" => store_cached_bool(
            &SCRIPT_BOTTOM_TOOLBAR_CACHE,
            resolve_bool_on_default(env("RUSTUDIO_SCRIPT_BOTTOM_TOOLBAR").as_deref(), saved),
        ),
        "playtest_disable_undo" => store_cached_bool(
            &PLAYTEST_DISABLE_UNDO_CACHE,
            resolve_bool_on_default(env("RUSTUDIO_PLAYTEST_DISABLE_UNDO").as_deref(), saved),
        ),
        #[cfg(target_os = "android")]
        "keep_mouse_in_app" => store_cached_bool(
            &KEEP_MOUSE_IN_APP_CACHE,
            resolve_bool_opt(
                env("RUSTUDIO_KEEP_MOUSE_IN_APP").as_deref(),
                saved,
                bool_default("keep_mouse_in_app"),
            ),
        ),
        _ => {}
    }
}

fn sync_cached_ui_flags(vals: &serde_json::Map<String, Value>) {
    if let Some(b) = vals.get("mobile_ui").and_then(Value::as_bool) {
        MOBILE_UI_OVERRIDE.store(if b { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = vals.get("desktop_fly_pad").and_then(Value::as_bool) {
        DESKTOP_FLY_PAD_OVERRIDE.store(if b { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = vals.get("classic_thumbstick").and_then(Value::as_bool) {
        CLASSIC_THUMBSTICK_OVERRIDE.store(if b { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    }
    sync_cached_bool_flag("hide_ai_features", vals.get("hide_ai_features"));
    sync_cached_bool_flag("arrow_key_camera_rotate", vals.get("arrow_key_camera_rotate"));
    sync_cached_bool_flag(
        "arrow_key_camera_rotate_playtest",
        vals.get("arrow_key_camera_rotate_playtest"),
    );
    sync_cached_bool_flag("arrow_key_camera_snap", vals.get("arrow_key_camera_snap"));
    sync_cached_bool_flag(
        "arrow_key_camera_snap_hold",
        vals.get("arrow_key_camera_snap_hold"),
    );
    #[cfg(not(target_arch = "wasm32"))]
    sync_cached_bool_flag("luau_analysis", vals.get("luau_analysis"));
    sync_cached_bool_flag("script_bottom_toolbar", vals.get("script_bottom_toolbar"));
    sync_cached_bool_flag("playtest_disable_undo", vals.get("playtest_disable_undo"));
    #[cfg(target_os = "android")]
    sync_cached_bool_flag("keep_mouse_in_app", vals.get("keep_mouse_in_app"));
    if let Some(v) = vals.get("fly_gizmos") {
        if let Ok(parsed) = serde_json::from_value::<FlyGizmosSettings>(v.clone()) {
            if let Ok(mut guard) = fly_gizmos_lock().write() {
                *guard = parsed.sanitized();
            }
        }
    }
}

/// A file next to the settings file, for a run that has one.
pub fn beside(name: &str) -> Option<PathBuf> {
    Some(STORE.read().unwrap().file.as_ref()?.with_file_name(name))
}

fn saved(key: &str) -> Option<Value> {
    STORE.read().unwrap().vals.as_ref()?.get(key).cloned()
}

/// A saved value that isn't one of the dialog's options (the profiler's
/// settings and layout keep a JSON object each).
pub fn saved_value(key: &str) -> Option<Value> {
    saved(key)
}

/// The dialog: a new value (None = back to the default). Kept in memory for
/// any run; written only when a file was loaded.
pub fn set(key: &str, v: Option<Value>) {
    let mut s = STORE.write().unwrap();
    let vals = s.vals.get_or_insert_with(Default::default);
    let changed = match v {
        Some(v) => vals.insert(key.to_string(), v.clone()).as_ref() != Some(&v),
        None => vals.remove(key).is_some(),
    };
    sync_cached_bool_flag(key, vals.get(key));
    if changed {
        s.dirty = Some(Instant::now());
    }
}

pub fn flush() {
    let (file, text) = {
        let mut s = STORE.write().unwrap();
        if s.dirty.take().is_none() {
            return;
        }
        let Some(f) = s.file.clone() else { return };
        (f, serde_json::to_string_pretty(&Value::Object(s.vals.clone().unwrap_or_default())).unwrap_or_default())
    };
    #[cfg(target_arch = "wasm32")]
    {
        let _ = file;
        if let Some(st) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            let _ = st.set_item("rustudio_settings_v1", &text);
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
    }
}

pub fn tick() {
    let debounce = if cfg!(target_arch = "wasm32") { 0.15 } else { 0.5 };
    let due = STORE.read().unwrap().dirty.is_some_and(|t| t.elapsed().as_secs_f32() > debounce);
    if due {
        flush();
    }
}

// ------------------------------------------------------------------ resolution (env > saved > default)

fn env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
}

pub const CAMERA_SENSITIVITY_DEFAULT: f32 = 1.0;
pub const CAMERA_SENSITIVITY_MIN: f32 = 0.01;
pub const CAMERA_SENSITIVITY_MAX: f32 = 10.0;
pub const ARROW_CAMERA_SNAP_DEG_DEFAULT: f32 = 15.0;
pub const ARROW_CAMERA_SNAP_DEG_MIN: f32 = 1.0;
pub const ARROW_CAMERA_SNAP_DEG_MAX: f32 = 180.0;

/// Parses a positive angle in degrees ("15", "15°", "22.5 deg") clamped to `[min, max]`.
pub fn parse_degrees(raw: &str, min: f32, max: f32) -> Option<f32> {
    let t = raw
        .trim()
        .trim_end_matches("deg")
        .trim_end_matches("DEG")
        .trim_end_matches('°')
        .trim();
    if t.is_empty() {
        return None;
    }
    let val = t.parse::<f32>().ok()?;
    (val.is_finite() && val > 0.0).then(|| val.clamp(min, max))
}

pub fn format_degrees(v: f32) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < 1e-4 {
        format!("{}°", rounded.round() as i32)
    } else {
        format!("{rounded:.1}°")
    }
}

/// Parses a positive numeric multiplier ("0.25", "0.25x", "25%") clamped to `[min, max]`.
pub fn parse_float(raw: &str, min: f32, max: f32) -> Option<f32> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let val = if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f32>().ok()? / 100.0
    } else {
        t.trim_end_matches(|c: char| c == 'x' || c == 'X')
            .trim()
            .parse::<f32>()
            .ok()?
    };
    (val.is_finite() && val > 0.0).then(|| val.clamp(min, max))
}

pub fn format_float(v: f32) -> String {
    format!("{v:.2}")
}

pub fn resolve_float(env: Option<&str>, saved: Option<&Value>, default: f32, min: f32, max: f32) -> f32 {
    if let Some(raw) = env {
        return parse_float(raw, min, max).unwrap_or(default);
    }
    if let Some(v) = saved {
        if let Some(n) = v.as_f64() {
            let f = n as f32;
            if f.is_finite() && f > 0.0 {
                return f.clamp(min, max);
            }
        } else if let Some(s) = v.as_str() {
            if let Some(f) = parse_float(s, min, max) {
                return f;
            }
        }
    }
    default
}

pub fn resolve_bool_off_default(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        }
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn luau_analysis() -> bool {
    cached_bool(&LUAU_ANALYSIS_CACHE, "RUSTUDIO_LUAU_ANALYSIS", "luau_analysis", true)
}

#[cfg(target_arch = "wasm32")]
pub fn luau_analysis() -> bool {
    false
}

/// Show the quick-action and Luau snippet toolbar at the bottom of the Script
/// Editor on touch devices and Mobile UI (`RUSTUDIO_SCRIPT_BOTTOM_TOOLBAR`,
/// then saved, then `true`).
pub fn script_bottom_toolbar() -> bool {
    cached_bool(
        &SCRIPT_BOTTOM_TOOLBAR_CACHE,
        "RUSTUDIO_SCRIPT_BOTTOM_TOOLBAR",
        "script_bottom_toolbar",
        true,
    )
}

pub fn resolve_bool_on_default(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        None => saved.and_then(Value::as_bool).unwrap_or(true),
    }
}

/// Viewport camera look sensitivity multiplier (`RUSTUDIO_CAMERA_SENSITIVITY`,
/// then saved, then `1.0`).
pub fn camera_sensitivity() -> f32 {
    resolve_float(
        env("RUSTUDIO_CAMERA_SENSITIVITY").as_deref(),
        saved("camera_sensitivity").as_ref(),
        CAMERA_SENSITIVITY_DEFAULT,
        CAMERA_SENSITIVITY_MIN,
        CAMERA_SENSITIVITY_MAX,
    )
}

/// Playtest raw mouse look sensitivity multiplier (`RUSTUDIO_PLAY_MOUSE_SENSITIVITY`,
/// then saved, then `1.0`).
pub fn play_mouse_sensitivity() -> f32 {
    resolve_float(
        env("RUSTUDIO_PLAY_MOUSE_SENSITIVITY").as_deref(),
        saved("play_mouse_sensitivity").as_ref(),
        CAMERA_SENSITIVITY_DEFAULT,
        CAMERA_SENSITIVITY_MIN,
        CAMERA_SENSITIVITY_MAX,
    )
}

/// Hide built-in AI surfaces and stop their background workers in both layouts.
pub fn hide_ai_features() -> bool {
    cached_bool(&HIDE_AI_FEATURES_CACHE, "RUSTUDIO_HIDE_AI_FEATURES", "hide_ai_features", false)
}

/// Invert vertical camera look in the editor viewport (`RUSTUDIO_CAMERA_INVERT_Y`,
/// then saved, then `false`).
pub fn camera_invert_y() -> bool {
    resolve_bool_off_default(
        env("RUSTUDIO_CAMERA_INVERT_Y").as_deref(),
        saved("camera_invert_y").as_ref(),
    )
}

/// Rotate the editor viewport camera with arrow keys in Edit mode
/// (`RUSTUDIO_ARROW_KEY_CAMERA_ROTATE`, then saved, then `false`).
pub fn arrow_key_camera_rotate() -> bool {
    cached_bool(
        &ARROW_KEY_CAMERA_ROTATE_CACHE,
        "RUSTUDIO_ARROW_KEY_CAMERA_ROTATE",
        "arrow_key_camera_rotate",
        false,
    )
}

/// Undo and Redo have no shortcuts during a playtest
/// (`RUSTUDIO_PLAYTEST_DISABLE_UNDO`, then saved, then `true`).
pub fn playtest_disable_undo() -> bool {
    cached_bool(&PLAYTEST_DISABLE_UNDO_CACHE, "RUSTUDIO_PLAYTEST_DISABLE_UNDO", "playtest_disable_undo", true)
}

/// Rotate the viewport camera with arrow keys during Playtest (Run mode and
/// Server view; `RUSTUDIO_ARROW_KEY_CAMERA_ROTATE_PLAYTEST`, then saved, then `false`).
pub fn arrow_key_camera_rotate_playtest() -> bool {
    cached_bool(
        &ARROW_KEY_CAMERA_ROTATE_PLAYTEST_CACHE,
        "RUSTUDIO_ARROW_KEY_CAMERA_ROTATE_PLAYTEST",
        "arrow_key_camera_rotate_playtest",
        false,
    )
}

/// Snap arrow-key camera turns by a fixed angle instead of rotating smoothly
/// (`RUSTUDIO_ARROW_KEY_CAMERA_SNAP`, then saved, then `false`).
pub fn arrow_key_camera_snap() -> bool {
    cached_bool(
        &ARROW_KEY_CAMERA_SNAP_CACHE,
        "RUSTUDIO_ARROW_KEY_CAMERA_SNAP",
        "arrow_key_camera_snap",
        false,
    )
}

/// Angle in degrees for each snapped arrow-key camera turn
/// (`RUSTUDIO_ARROW_KEY_CAMERA_SNAP_DEGREES`, then saved, then `15.0`).
pub fn arrow_key_camera_snap_degrees() -> f32 {
    if let Some(raw) = env("RUSTUDIO_ARROW_KEY_CAMERA_SNAP_DEGREES") {
        return parse_degrees(&raw, ARROW_CAMERA_SNAP_DEG_MIN, ARROW_CAMERA_SNAP_DEG_MAX)
            .unwrap_or(ARROW_CAMERA_SNAP_DEG_DEFAULT);
    }
    if let Some(v) = saved("arrow_key_camera_snap_degrees") {
        if let Some(n) = v.as_f64() {
            let f = n as f32;
            if f.is_finite() && f > 0.0 {
                return f.clamp(ARROW_CAMERA_SNAP_DEG_MIN, ARROW_CAMERA_SNAP_DEG_MAX);
            }
        } else if let Some(s) = v.as_str() {
            if let Some(f) = parse_degrees(s, ARROW_CAMERA_SNAP_DEG_MIN, ARROW_CAMERA_SNAP_DEG_MAX) {
                return f;
            }
        }
    }
    ARROW_CAMERA_SNAP_DEG_DEFAULT
}

/// Repeat snapped arrow-key camera turns while held past the initial hold delay
/// (`RUSTUDIO_ARROW_KEY_CAMERA_SNAP_HOLD`, then saved, then `true`).
pub fn arrow_key_camera_snap_hold() -> bool {
    cached_bool(
        &ARROW_KEY_CAMERA_SNAP_HOLD_CACHE,
        "RUSTUDIO_ARROW_KEY_CAMERA_SNAP_HOLD",
        "arrow_key_camera_snap_hold",
        true,
    )
}

/// Opt-in verbose debug logging (`RUSTUDIO_DEBUG_LOGGING`, then saved, then `false`).
pub fn debug_logging() -> bool {
    resolve_bool_off_default(
        env("RUSTUDIO_DEBUG_LOGGING").as_deref(),
        saved("debug_logging").as_ref(),
    )
}

/// Early-release mobile (Android / iOS) auto-upload of scrubbed diagnostics &
/// perf heartbeats (`RUSTUDIO_AUTO_TELEMETRY`, then saved, defaulting to `true`
/// on Android and iOS).
pub fn android_auto_telemetry() -> bool {
    if !cfg!(any(target_os = "android", target_os = "ios")) {
        return false;
    }
    resolve_bool_on_default(
        env("RUSTUDIO_AUTO_TELEMETRY").as_deref(),
        saved("android_auto_telemetry").as_ref(),
    )
}

/// Explorer's insertion options are editor preferences shared across places.
pub fn explorer_increment_names() -> bool {
    resolve_bool_off_default(None, saved("explorer_increment_names").as_ref())
}

pub fn set_explorer_increment_names(enabled: bool) {
    set_bool("explorer_increment_names", enabled);
}

pub fn explorer_expand_selection() -> bool {
    resolve_bool_on_default(None, saved("explorer_expand_selection").as_ref())
}

pub fn set_explorer_expand_selection(enabled: bool) {
    set_bool("explorer_expand_selection", enabled);
}

/// Whether the user has completed or skipped the first-run Setup Screen.
pub fn setup_done() -> bool {
    if std::env::var_os("RUSTUDIO_SKIP_SETUP").is_some() {
        return true;
    }
    resolve_bool_off_default(None, saved("setup_done").as_ref())
}

pub fn set_setup_done(done: bool) {
    set_bool("setup_done", done);
    flush();
}

/// The solver: `RUSTUDIO_SOLVER` (as before: unset/empty/studio, rapier,
/// studio-nextgen; anything else studio with a note), then saved, then studio.
pub fn resolve_solver(env: Option<&str>, saved: Option<&Value>) -> SolverKind {
    match env {
        Some("studio") | Some("") => SolverKind::Studio,
        Some("studio-nextgen") => SolverKind::StudioNextGen,
        Some("rapier") => SolverKind::Rapier,
        Some(other) => {
            eprintln!("RUSTUDIO_SOLVER={other:?}: unknown (studio|rapier|studio-nextgen), using studio");
            SolverKind::Studio
        }
        None => match saved.and_then(Value::as_str) {
            Some("rapier") => SolverKind::Rapier,
            _ => SolverKind::Studio,
        },
    }
}

/// Spin guard: `RUSTUDIO_SOLVER_GYRO_GUARD=off|0` turns it off (any other
/// value leaves it on, as before), then saved, then on.
pub fn resolve_spin_guard(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => !(v == "off" || v == "0"),
        None => saved.and_then(Value::as_bool).unwrap_or(true),
    }
}

/// An on/off option whose env variable, when present at all, turns it off.
pub fn resolve_off_switch(env_present: bool, saved: Option<&Value>, default: bool) -> bool {
    if env_present {
        false
    } else {
        saved.and_then(Value::as_bool).unwrap_or(default)
    }
}

/// Local asset folder: `RUSTUDIO_LOCAL_ASSETS` when set (empty = off), then
/// saved, then off.
pub fn resolve_local_assets(env: Option<&str>, saved: Option<&Value>) -> Option<PathBuf> {
    let p = match env {
        Some(p) => p.to_string(),
        None => saved.and_then(Value::as_str).unwrap_or("").trim().to_string(),
    };
    (!p.is_empty()).then(|| PathBuf::from(p))
}

pub fn solver_now() -> SolverKind {
    resolve_solver(env("RUSTUDIO_SOLVER").as_deref(), saved("solver").as_ref())
}

pub fn spin_guard_now() -> bool {
    resolve_spin_guard(env("RUSTUDIO_SOLVER_GYRO_GUARD").as_deref(), saved("spin_guard").as_ref())
}

/// Live cloud data in a published place: `RUSTUDIO_LIVE_DATA` when set (only
/// "1" means live, as before), then saved, then on for web / off for native.
pub fn resolve_live_data(env: Option<&str>, saved: Option<&Value>) -> bool {
    let default = cfg!(target_arch = "wasm32");
    match env {
        Some(v) => v == "1",
        None => saved.and_then(Value::as_bool).unwrap_or(default),
    }
}

/// Project paths outside the project's repository: `RUSTUDIO_PROJECT_ANY_PATH=1`
/// when set, then saved, then off (project.rs `bound`).
pub fn project_any_path() -> bool {
    match env("RUSTUDIO_PROJECT_ANY_PATH") {
        Some(v) => v == "1",
        None => saved("project_any_path").and_then(|v| v.as_bool()).unwrap_or(false),
    }
}

/// Join Team Create sessions in Read-Only (Safe) mode by default:
/// `RUSTUDIO_TEAM_CREATE_READ_ONLY=1` when set, then saved, then off.
pub fn resolve_team_create_read_only(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => v == "1",
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn team_create_read_only() -> bool {
    resolve_team_create_read_only(
        env("RUSTUDIO_TEAM_CREATE_READ_ONLY").as_deref(),
        saved("team_create_read_only").as_ref(),
    )
}

pub fn live_data_now() -> bool {
    resolve_live_data(env("RUSTUDIO_LIVE_DATA").as_deref(), saved("live_data").as_ref())
}

pub fn client_link_now() -> bool {
    resolve_off_switch(env("RUSTUDIO_NO_CLIENT_LINK").is_some(), saved("client_link").as_ref(), true)
}

/// Fetch the classic death sound: off under `RUSTUDIO_NO_STUDIO_FETCH`.
pub fn classic_death_sound_fetch() -> bool {
    resolve_off_switch(env("RUSTUDIO_NO_STUDIO_FETCH").is_some(), saved("classic_death_sound").as_ref(), true)
}

/// Play the classic death sound once fetched. `RUSTUDIO_NO_STUDIO_FETCH`
/// only stops downloads (as before), so with it set a fetched file still plays.
pub fn classic_death_sound_use() -> bool {
    env("RUSTUDIO_NO_STUDIO_FETCH").is_some() || saved("classic_death_sound").and_then(|v| v.as_bool()).unwrap_or(true)
}

/// The GitHub release check at start (`RUSTUDIO_UI_SHOTS` keeps it off too).
pub fn update_check() -> bool {
    env("RUSTUDIO_UI_SHOTS").is_none()
        && resolve_off_switch(env("RUSTUDIO_NO_UPDATE_CHECK").is_some(), saved("update_check").as_ref(), true)
}

pub fn local_assets() -> Option<PathBuf> {
    resolve_local_assets(env("RUSTUDIO_LOCAL_ASSETS").as_deref(), saved("local_assets").as_ref())
}

/// Roblox's CoreScripts in Play (core_scripts.rs): `RUSTUDIO_CORE_SCRIPTS`
/// when set (`0` / `false` / `off` turns them off; any other value turns them
/// on), then saved, then `default_on` (off on 2 GB iOS devices to avoid Play
/// Jetsam OOM kills, on everywhere else, falling back silently to native UI
/// when Studio's DataModelPatch.rbxm is not installed).
pub fn resolve_core_scripts_for(env: Option<&str>, saved: Option<&Value>, default_on: bool) -> bool {
    match env {
        Some(v) => !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")),
        None => saved.and_then(Value::as_bool).unwrap_or(default_on),
    }
}

pub fn resolve_core_scripts(env: Option<&str>, saved: Option<&Value>) -> bool {
    resolve_core_scripts_for(env, saved, !crate::platform::ios_is_ultra_low_ram())
}

pub fn core_scripts() -> bool {
    resolve_core_scripts(env("RUSTUDIO_CORE_SCRIPTS").as_deref(), saved("core_scripts").as_ref())
}

/// True only when the user explicitly forced CoreScripts on via
/// `RUSTUDIO_CORE_SCRIPTS=1` (so missing `DataModelPatch.rbxm` reports an error
/// instead of silently falling back to the native UI).
pub fn core_scripts_forced() -> bool {
    matches!(env("RUSTUDIO_CORE_SCRIPTS").as_deref(), Some(v) if !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")))
}

/// Roblox Studio's built-in plugins (experimental): `RUSTUDIO_BUILTIN_PLUGINS`
/// when set (`""` / `0` / `false` / `off` turns them off; `1` / `true` / `on`
/// or a comma-separated list of plugin names turns them on), then saved, then
/// off by default.
pub fn resolve_builtin_plugins(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn builtin_plugins() -> bool {
    resolve_builtin_plugins(env("RUSTUDIO_BUILTIN_PLUGINS").as_deref(), saved("builtin_plugins").as_ref())
}

/// Implementation choice for a duplicated tool: env var (`rustudio`|`roblox`,
/// also `native`/`0`/`false` and `plugin`/`1`/`true`), then saved, then
/// `ToolImpl::Rustudio`.
pub fn resolve_tool_impl(env: Option<&str>, saved: Option<&Value>) -> ToolImpl {
    match env {
        Some(v) => {
            let v = v.trim();
            if v.eq_ignore_ascii_case("roblox")
                || v.eq_ignore_ascii_case("plugin")
                || v == "1"
                || v.eq_ignore_ascii_case("true")
            {
                ToolImpl::Roblox
            } else if v.is_empty()
                || v.eq_ignore_ascii_case("rustudio")
                || v.eq_ignore_ascii_case("native")
                || v == "0"
                || v.eq_ignore_ascii_case("false")
            {
                ToolImpl::Rustudio
            } else {
                eprintln!("rustudio: unknown tool choice {v:?} (rustudio|roblox), using rustudio");
                ToolImpl::Rustudio
            }
        }
        None => match saved.and_then(Value::as_str) {
            Some(v) if v.eq_ignore_ascii_case("roblox") => ToolImpl::Roblox,
            _ => ToolImpl::Rustudio,
        },
    }
}

/// Configured choice for one duplicated tool (ignoring whether `builtin_plugins`
/// is on; used by the settings UI and `BuiltinToolChoices::from_settings`).
pub fn builtin_tool_impl(tool: BuiltinTool) -> ToolImpl {
    resolve_tool_impl(env(tool.env()).as_deref(), saved(tool.key()).as_ref())
}

/// Effective choice: true only when built-in plugins are enabled and this tool
/// is configured to use Roblox's plugin.
pub fn use_roblox_tool(tool: BuiltinTool) -> bool {
    builtin_plugins() && builtin_tool_impl(tool) == ToolImpl::Roblox
}

/// Optional comma-separated filter from `RUSTUDIO_BUILTIN_PLUGINS` (e.g.
/// `AlignmentTool,TerrainEditor`). Returns `None` when all built-in plugins
/// should load (`1` / `true` / `on` / saved setting).
pub fn builtin_plugins_filter() -> Option<Vec<String>> {
    let raw = env("RUSTUDIO_BUILTIN_PLUGINS")?;
    let v = raw.trim();
    if v.is_empty()
        || v == "0"
        || v == "1"
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("all")
    {
        return None;
    }
    let list: Vec<String> = v
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

// ------------------------------------------------------------------ latched per Play

/// 0 = not latched yet; otherwise 1 + value.
static SOLVER: AtomicU8 = AtomicU8::new(0);
static SPIN_GUARD: AtomicU8 = AtomicU8::new(0);
static CLIENT_LINK: AtomicU8 = AtomicU8::new(0);
static LIVE_DATA: AtomicU8 = AtomicU8::new(0);

fn latched<T: Copy>(cell: &AtomicU8, now: impl Fn() -> T, enc: impl Fn(T) -> u8, dec: impl Fn(u8) -> T) -> T {
    match cell.load(Ordering::Relaxed) {
        0 => {
            let v = now();
            // (First reader wins; a latch_for_play racing it stores the same.)
            let _ = cell.compare_exchange(0, enc(v) + 1, Ordering::Relaxed, Ordering::Relaxed);
            dec(cell.load(Ordering::Relaxed) - 1)
        }
        n => dec(n - 1),
    }
}

fn enc_solver(k: SolverKind) -> u8 {
    match k {
        SolverKind::Studio => 0,
        SolverKind::Rapier => 1,
        SolverKind::StudioNextGen => 2,
    }
}

fn dec_solver(n: u8) -> SolverKind {
    match n {
        1 => SolverKind::Rapier,
        2 => SolverKind::StudioNextGen,
        _ => SolverKind::Studio,
    }
}

/// The solver of this Play session (crate::solver::kind()).
pub fn solver() -> SolverKind {
    latched(&SOLVER, solver_now, enc_solver, dec_solver)
}

pub fn spin_guard() -> bool {
    latched(&SPIN_GUARD, spin_guard_now, u8::from, |n| n != 0)
}

/// Live DataStores for this Play session (domains::data::local_mode_for).
pub fn live_data() -> bool {
    latched(&LIVE_DATA, live_data_now, u8::from, |n| n != 0)
}

pub fn client_link() -> bool {
    latched(&CLIENT_LINK, client_link_now, u8::from, |n| n != 0)
}

/// Studio Settings values read from below the studio crate: `physics` (solver
/// AllowSleep) and `play` (Clear Output On Start) ask here instead of
/// importing src/studio_settings.rs. The studio crate installs the reader at
/// start-up (`studio_settings::init`); with none installed, `or` stands.
static STUDIO_FLAG: std::sync::OnceLock<fn(&str, &str) -> Option<bool>> = std::sync::OnceLock::new();
static STUDIO_ENUM: std::sync::OnceLock<fn(&str, &str) -> Option<u32>> = std::sync::OnceLock::new();
static STUDIO_NUM: std::sync::OnceLock<fn(&str, &str) -> Option<f64>> = std::sync::OnceLock::new();

pub fn studio_flag(class: &str, prop: &str, or: bool) -> bool {
    match STUDIO_FLAG.get().and_then(|read| read(class, prop)) {
        Some(b) => b,
        None => or,
    }
}

/// Installs `studio_flag`'s reader, once (studio_settings::init).
pub fn install_studio_flag(read: fn(&str, &str) -> Option<bool>) {
    let _ = STUDIO_FLAG.set(read);
}

pub fn studio_enum(class: &str, prop: &str, or: u32) -> u32 {
    match STUDIO_ENUM.get().and_then(|read| read(class, prop)) {
        Some(v) => v,
        None => or,
    }
}

/// Installs `studio_enum`'s reader, once (studio_settings::init).
pub fn install_studio_enum(read: fn(&str, &str) -> Option<u32>) {
    let _ = STUDIO_ENUM.set(read);
}

pub fn studio_num(class: &str, prop: &str, or: f64) -> f64 {
    match STUDIO_NUM.get().and_then(|read| read(class, prop)) {
        Some(n) if n.is_finite() => n,
        _ => or,
    }
}

/// Installs `studio_num`'s reader, once (studio_settings::init).
pub fn install_studio_num(read: fn(&str, &str) -> Option<f64>) {
    let _ = STUDIO_NUM.set(read);
}


/// Play start, before the physics is built: re-reads the options the
/// physics keeps for a whole session. Returns the solver.
pub fn latch_for_play() -> SolverKind {
    let k = solver_now();
    SOLVER.store(enc_solver(k) + 1, Ordering::Relaxed);
    SPIN_GUARD.store(u8::from(spin_guard_now()) + 1, Ordering::Relaxed);
    CLIENT_LINK.store(u8::from(client_link_now()) + 1, Ordering::Relaxed);
    LIVE_DATA.store(u8::from(live_data_now()) + 1, Ordering::Relaxed);
    k
}

// ------------------------------------------------------------------ the dialog's view

/// The env variable overriding an option, if one is set.
pub fn overridden_by(o: &Opt) -> Option<&'static str> {
    if env(o.env).is_some() {
        return Some(o.env);
    }
    if o.key == "update_check" && env("RUSTUDIO_UI_SHOTS").is_some() {
        return Some("RUSTUDIO_UI_SHOTS");
    }
    None
}

/// Options read once at startup (or when a place opens): changing one shows
/// "Restart" beside its label until the app restarts.
const RESTART_KEYS: &[&str] = &["present", "builtin_plugins"];

static FIRST_SHOWN: std::sync::Mutex<Option<std::collections::HashMap<&'static str, String>>> =
    std::sync::Mutex::new(None);

/// The option was changed this run and only takes effect after a restart.
pub fn restart_pending(o: &Opt) -> bool {
    if !RESTART_KEYS.contains(&o.key) {
        return false;
    }
    let now = match shown(o) {
        Shown::Bool(b) => b.to_string(),
        Shown::Choice(n) => n.to_string(),
        Shown::Float(f) => format_float(f),
        Shown::Int(n) => n.to_string(),
        Shown::Action => String::new(),
        Shown::Path(p) => p,
        Shown::Text(t) => t,
    };
    let mut first = FIRST_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let first = first.get_or_insert_with(Default::default).entry(o.key).or_insert_with(|| now.clone());
    *first != now
}

/// What the row shows now (the effective value, env included).
pub enum Shown {
    Bool(bool),
    Choice(usize),
    Float(f32),
    Int(u64),
    Action,
    Path(String),
    Text(String),
}

static WEAK_GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Weak-GPU mode (rustudio-render gpu_caps.rs: software adapters, OpenGL,
/// integrated GPUs, low-VRAM discrete GPUs, RUSTUDIO_LOWEND=1): Graphics quality
/// defaults to Automatic, which then starts at its lowest level.
pub fn set_weak_gpu(on: bool) {
    WEAK_GPU.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn weak_gpu() -> bool {
    WEAK_GPU.load(std::sync::atomic::Ordering::Relaxed)
}

/// A Performance/Interface Choice row's default when nothing is saved or set.
fn choice_default(key: &str) -> Option<&'static str> {
    match key {
        "vim_cursor" => return Some("block"),
        "rotation_lock" => return Some("auto"),
        "virtual_mouse_sensitivity" | "virtual_mouse_scroll_speed" => return Some("1.0x"),
        _ => {}
    }
    if cfg!(target_os = "ios") {
        return match key {
            "resolution" => Some(if crate::platform::ios_is_ultra_low_ram() { "50" } else { "75" }),
            "ssao" => Some("off"),
            "shadows" => Some("reduced"),
            "grass" => Some("reduced"),
            "present" => Some("fifo"),
            _ => None,
        };
    }
    if cfg!(target_os = "android") {
        return match key {
            "quality" => Some("automatic"),
            // Mobile 3D targets are already DPR-capped (1.75x base, stepping
            // down under thermal load), so defaulting 3D resolution to 100%
            // avoids double-scaling high-DPI Android displays into chunky
            // quarter-res pixels while keeping fillrate bounded.
            "resolution" => Some("100"),
            "ssao" => Some("off"),
            "shadows" => Some("reduced"),
            "grass" => Some("reduced"),
            "present" => Some("mailbox"),
            _ => None,
        };
    }
    // Studio's frame-rate manager is on by default (RenderSettings.EnableFRM,
    // "Defaults to true"), so its editor viewport lowers quality to hold the
    // frame rate; manual full quality held a large place near 17 fps on an
    // integrated GPU.
    (key == "quality").then_some("automatic")
}

pub fn performance_choice(key: &str) -> usize {
    let o = opt(key);
    let OptKind::Choice(items) = o.kind else { return 0 };
    let value = env(o.env)
        .or_else(|| saved(key)?.as_str().map(str::to_owned))
        .or_else(|| choice_default(key).map(str::to_owned));
    items.iter().position(|(id, _)| Some(*id) == value.as_deref()).unwrap_or(0)
}

/// The selected choice's saved id for a Performance row ("50", "low", "off"),
/// so code reads the value it means rather than an index into the list.
pub fn performance_value(key: &str) -> &'static str {
    let o = opt(key);
    let OptKind::Choice(items) = o.kind else { return "" };
    items.get(performance_choice(key)).map_or("", |(id, _)| *id)
}

/// What the person answered about the microphone (microphone.rs in the engine).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Ask,
    Allowed,
    Denied,
}

#[cfg(not(target_arch = "wasm32"))]
pub fn microphone() -> Permission {
    match performance_value("microphone") {
        "allow" => Permission::Allowed,
        "deny" => Permission::Denied,
        _ => Permission::Ask,
    }
}

#[cfg(target_arch = "wasm32")]
pub fn microphone() -> Permission {
    Permission::Denied
}

/// The answer to the question asked in Play.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_microphone(is_allowed: bool) {
    set("microphone", Some(Value::from(if is_allowed { "allow" } else { "deny" })));
    flush();
}

#[cfg(target_arch = "wasm32")]
pub fn set_microphone(_is_allowed: bool) {}

pub fn shown(o: &Opt) -> Shown {
    match o.key {
        #[cfg(not(target_arch = "wasm32"))]
        "microphone" => Shown::Choice(performance_choice("microphone")),
        key if o.cat == "Performance" => Shown::Choice(performance_choice(key)),
        "script_cursor" | "vim_cursor" | "vim_insert_cursor" => Shown::Choice(performance_choice(o.key)),
        "camera_sensitivity" => Shown::Float(camera_sensitivity()),
        "play_mouse_sensitivity" => Shown::Float(play_mouse_sensitivity()),
        "camera_invert_y" => Shown::Bool(camera_invert_y()),
        "arrow_key_camera_rotate" => Shown::Bool(arrow_key_camera_rotate()),
        "arrow_key_camera_rotate_playtest" => Shown::Bool(arrow_key_camera_rotate_playtest()),
        "arrow_key_camera_snap" => Shown::Bool(arrow_key_camera_snap()),
        "arrow_key_camera_snap_degrees" => Shown::Float(arrow_key_camera_snap_degrees()),
        "arrow_key_camera_snap_hold" => Shown::Bool(arrow_key_camera_snap_hold()),
        "hide_ai_features" => Shown::Bool(hide_ai_features()),
        "rotation_lock" => Shown::Choice(performance_choice("rotation_lock")),
        #[cfg(target_os = "android")]
        "keep_mouse_in_app" => Shown::Bool(keep_mouse_in_app()),
        "virtual_mouse" => Shown::Bool(virtual_mouse_enabled()),
        "virtual_mouse_sensitivity" => Shown::Choice(performance_choice("virtual_mouse_sensitivity")),
        "virtual_mouse_auto_hide" => Shown::Bool(virtual_mouse_auto_hide()),
        "virtual_mouse_tap_click" => Shown::Bool(virtual_mouse_tap_click()),
        "virtual_mouse_double_tap_drag" => Shown::Bool(virtual_mouse_double_tap_drag()),
        "virtual_mouse_two_finger_rmb" => Shown::Bool(virtual_mouse_two_finger_rmb()),
        "virtual_mouse_natural_scroll" => Shown::Bool(virtual_mouse_natural_scroll()),
        "virtual_mouse_scroll_speed" => Shown::Choice(performance_choice("virtual_mouse_scroll_speed")),
        "virtual_mouse_opacity" => Shown::Int(virtual_mouse_opacity_pct()),
        "virtual_mouse_reset_layout" => Shown::Action,
        "solver" => Shown::Choice(if solver_now() == SolverKind::Rapier { 1 } else { 0 }),
        "spin_guard" => Shown::Bool(spin_guard_now()),
        "client_link" => Shown::Bool(client_link_now()),
        "live_data" => Shown::Bool(live_data_now()),
        "team_create_read_only" => Shown::Bool(team_create_read_only()),
        #[cfg(not(target_arch = "wasm32"))]
        "luau_analysis" => Shown::Bool(luau_analysis()),
        "script_bottom_toolbar" => Shown::Bool(script_bottom_toolbar()),
        "core_scripts" => Shown::Bool(core_scripts()),
        "playtest_disable_undo" => Shown::Bool(playtest_disable_undo()),
        "builtin_plugins" => Shown::Bool(builtin_plugins()),
        "builtin_toolbox" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::Toolbox) == ToolImpl::Roblox)),
        "builtin_terrain_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::TerrainEditor) == ToolImpl::Roblox)),
        "builtin_draggers" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::Draggers) == ToolImpl::Roblox)),
        "builtin_view_selector" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::ViewSelector) == ToolImpl::Roblox)),
        "builtin_rig_builder" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::RigBuilder) == ToolImpl::Roblox)),
        "builtin_material_picker" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::MaterialPicker) == ToolImpl::Roblox)),
        "builtin_animation_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::AnimationEditor) == ToolImpl::Roblox)),
        "builtin_ui_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::UiEditor) == ToolImpl::Roblox)),
        "addon_ui_theme" => Shown::Text(addon_ui_theme()),
        "addon_script_theme" => Shown::Text(addon_script_theme()),
        "addon_icon_pack" => Shown::Text(addon_icon_pack()),
        "addon_font_pack" => Shown::Text(addon_font_pack()),
        "addon_keymap" => Shown::Text(addon_keymap()),
        #[cfg(not(target_arch = "wasm32"))]
        "text_to_speech" => Shown::Bool(text_to_speech()),
        #[cfg(not(target_arch = "wasm32"))]
        "speech_to_text" => Shown::Choice(usize::from(!speech_to_text())),
        "project_any_path" => Shown::Bool(project_any_path()),
        "classic_death_sound" => Shown::Bool(classic_death_sound_fetch()),
        "debug_logging" => Shown::Bool(debug_logging()),
        "update_check" => Shown::Bool(update_check()),
        "local_assets" => Shown::Path(local_assets().map(|p| p.display().to_string()).unwrap_or_default()),
        _ => Shown::Bool(false),
    }
}

/// Greyed and disabled because another option makes it meaningless (spin guard
/// under Legacy solver; per-tool built-in choices when built-in plugins are off).
pub fn inactive(o: &Opt) -> Option<&'static str> {
    if o.key == "spin_guard" && solver_now() == SolverKind::Rapier {
        return Some("No effect with the Legacy solver.");
    }
    if BuiltinTool::ALL.iter().any(|t| t.key() == o.key) && !builtin_plugins() {
        return Some("Turn on Roblox's built-in plugins to choose.");
    }
    if o.key.starts_with("virtual_mouse_") && !virtual_mouse_enabled() {
        return Some("Turn on Virtual mouse pointer to adjust this setting.");
    }
    if o.key == "arrow_key_camera_snap"
        && !arrow_key_camera_rotate()
        && !arrow_key_camera_rotate_playtest()
    {
        return Some("Turn on Arrow keys rotate camera to adjust this setting.");
    }
    if matches!(o.key, "arrow_key_camera_snap_degrees" | "arrow_key_camera_snap_hold") {
        if !arrow_key_camera_rotate() && !arrow_key_camera_rotate_playtest() {
            return Some("Turn on Arrow keys rotate camera to adjust this setting.");
        }
        if !arrow_key_camera_snap() {
            return Some("Turn on Snap arrow-key camera rotation to adjust this setting.");
        }
    }
    None
}

/// The default of an on/off option (Use live DataStores, project paths
/// outside the repository, built-in plugins, invert camera Y, virtual mouse,
/// natural scrolling, and debug logging start off; Roblox's CoreScripts start on).
pub fn bool_default(key: &str) -> bool {
    if key == "live_data" {
        return cfg!(target_arch = "wasm32");
    }
    if key == "core_scripts" {
        return !crate::platform::ios_is_ultra_low_ram();
    }
    !matches!(
        key,
        "project_any_path"
            | "builtin_plugins"
            | "camera_invert_y"
            | "arrow_key_camera_rotate"
            | "arrow_key_camera_rotate_playtest"
            | "arrow_key_camera_snap"
            | "hide_ai_features"
            | "debug_logging"
            | "setup_done"
            | "explorer_increment_names"
            | "keep_mouse_in_app"
            | "virtual_mouse"
            | "virtual_mouse_natural_scroll"
            | "team_create_read_only"
    )
}

/// Text-to-speech may use Roblox's service (`off` / `0` in the variable: not).
#[cfg(not(target_arch = "wasm32"))]
pub fn text_to_speech() -> bool {
    resolve_bool_on_default(env("RUSTUDIO_TEXT_TO_SPEECH").as_deref(), saved("text_to_speech").as_ref())
}

#[cfg(target_arch = "wasm32")]
pub fn text_to_speech() -> bool {
    false
}

/// Places may ask for speech-to-text. The variable can only turn it off: a
/// yes comes from the person alone (speech.rs).
#[cfg(not(target_arch = "wasm32"))]
pub fn speech_to_text() -> bool {
    let off = |v: &str| {
        let s = v.trim();
        s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false")
    };
    !env("RUSTUDIO_SPEECH_TO_TEXT").is_some_and(|v| off(&v)) && !saved("speech_to_text").is_some_and(|v| v.as_str().is_some_and(off))
}

#[cfg(target_arch = "wasm32")]
pub fn speech_to_text() -> bool {
    false
}

/// The dialog writes a value: defaults are removed from the file.
pub fn set_bool(key: &str, b: bool) {
    if key == "virtual_mouse" {
        set_virtual_mouse_enabled(b);
        return;
    }
    set(key, (b != bool_default(key)).then_some(Value::Bool(b)));
}

pub fn set_float(key: &str, v: f32, default: f32, min: f32, max: f32) {
    if !v.is_finite() {
        return;
    }
    let clamped = v.clamp(min, max);
    let rounded = ((clamped as f64) * 10_000.0).round() / 10_000.0;
    let keep = (rounded - default as f64).abs() > 1e-4;
    set(key, keep.then(|| serde_json::json!(rounded)));
}

pub fn set_int(key: &str, v: u64) {
    if key == "virtual_mouse_opacity" {
        set_virtual_mouse_opacity_pct(v);
    } else {
        set(key, Some(Value::from(v)));
    }
}

pub fn resolve_bool_opt(env: Option<&str>, saved: Option<&Value>, default: bool) -> bool {
    if default {
        resolve_bool_on_default(env, saved)
    } else {
        resolve_bool_off_default(env, saved)
    }
}

#[cfg(target_os = "android")]
pub fn keep_mouse_in_app() -> bool {
    cached_bool(
        &KEEP_MOUSE_IN_APP_CACHE,
        "RUSTUDIO_KEEP_MOUSE_IN_APP",
        "keep_mouse_in_app",
        bool_default("keep_mouse_in_app"),
    )
}

fn virtual_mouse_enabled_key(mobile_ui_mode: bool) -> &'static str {
    if mobile_ui_mode { "virtual_mouse_mobile" } else { "virtual_mouse" }
}

pub fn virtual_mouse_enabled_for(mobile_ui_mode: bool) -> bool {
    let key = virtual_mouse_enabled_key(mobile_ui_mode);
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE").as_deref(),
        saved(key).as_ref(),
        bool_default("virtual_mouse"),
    )
}

pub fn set_virtual_mouse_enabled_for(mobile_ui_mode: bool, on: bool) {
    let key = virtual_mouse_enabled_key(mobile_ui_mode);
    set(key, (on != bool_default("virtual_mouse")).then_some(Value::Bool(on)));
    flush();
}

pub fn virtual_mouse_enabled() -> bool {
    virtual_mouse_enabled_for(mobile_ui())
}

pub fn set_virtual_mouse_enabled(on: bool) {
    set_virtual_mouse_enabled_for(mobile_ui(), on);
}

/// Maps a rotation lock setting id (`"auto"`, `"landscape"`, `"portrait"`, `"locked"`)
/// to the numeric orientation mode used by the Android/iOS bridges (`0..=3`).
pub fn rotation_lock_id_to_mode(id: &str) -> u8 {
    match id {
        "landscape" => 1,
        "portrait" => 2,
        "locked" => 3,
        _ => 0,
    }
}

/// Maps a numeric bridge orientation mode (`0..=3`) to its setting id.
pub fn rotation_lock_mode_to_id(mode: u8) -> &'static str {
    match mode {
        1 => "landscape",
        2 => "portrait",
        3 => "locked",
        _ => "auto",
    }
}

/// Active rotation lock setting id (`RUSTUDIO_ROTATION_LOCK` > saved > `"auto"`).
pub fn rotation_lock_id() -> &'static str {
    performance_value("rotation_lock")
}

/// Active orientation / rotation lock mode (`0` = Auto, `1` = Landscape, `2` = Portrait, `3` = Locked).
pub fn rotation_lock_mode() -> u8 {
    rotation_lock_id_to_mode(rotation_lock_id())
}

/// Whether the user has an explicit saved `"rotation_lock"` setting (or env override).
pub fn has_saved_rotation_lock() -> bool {
    env("RUSTUDIO_ROTATION_LOCK").is_some() || saved("rotation_lock").is_some()
}

/// Persists the orientation / rotation lock mode (`0..=3`) and flushes to disk.
pub fn set_rotation_lock_mode(mode: u8) {
    set_choice("rotation_lock", rotation_lock_mode_to_id(mode), "auto");
    flush();
}

pub fn virtual_mouse_sensitivity_id() -> &'static str {
    performance_value("virtual_mouse_sensitivity")
}

pub fn virtual_mouse_sensitivity() -> f32 {
    let raw = virtual_mouse_sensitivity_id()
        .trim()
        .trim_end_matches(|c: char| c == 'x' || c == 'X');
    raw.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0)
}

pub fn set_virtual_mouse_sensitivity(id: &str) {
    set_choice("virtual_mouse_sensitivity", id, "1.0x");
}

pub fn virtual_mouse_auto_hide() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_AUTO_HIDE").as_deref(),
        saved("virtual_mouse_auto_hide").as_ref(),
        bool_default("virtual_mouse_auto_hide"),
    )
}

pub fn set_virtual_mouse_auto_hide(on: bool) {
    set_bool("virtual_mouse_auto_hide", on);
}

pub fn virtual_mouse_tap_click() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_TAP_CLICK").as_deref(),
        saved("virtual_mouse_tap_click").as_ref(),
        bool_default("virtual_mouse_tap_click"),
    )
}

pub fn set_virtual_mouse_tap_click(on: bool) {
    set_bool("virtual_mouse_tap_click", on);
}

pub fn virtual_mouse_double_tap_drag() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_DOUBLE_TAP_DRAG").as_deref(),
        saved("virtual_mouse_double_tap_drag").as_ref(),
        bool_default("virtual_mouse_double_tap_drag"),
    )
}

pub fn set_virtual_mouse_double_tap_drag(on: bool) {
    set_bool("virtual_mouse_double_tap_drag", on);
}

pub fn virtual_mouse_two_finger_rmb() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_TWO_FINGER_RMB").as_deref(),
        saved("virtual_mouse_two_finger_rmb").as_ref(),
        bool_default("virtual_mouse_two_finger_rmb"),
    )
}

pub fn set_virtual_mouse_two_finger_rmb(on: bool) {
    set_bool("virtual_mouse_two_finger_rmb", on);
}

pub fn virtual_mouse_natural_scroll() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_NATURAL_SCROLL").as_deref(),
        saved("virtual_mouse_natural_scroll").as_ref(),
        bool_default("virtual_mouse_natural_scroll"),
    )
}

pub fn set_virtual_mouse_natural_scroll(on: bool) {
    set_bool("virtual_mouse_natural_scroll", on);
}

pub fn virtual_mouse_scroll_speed_id() -> &'static str {
    performance_value("virtual_mouse_scroll_speed")
}

pub fn virtual_mouse_scroll_speed() -> f32 {
    let raw = virtual_mouse_scroll_speed_id()
        .trim()
        .trim_end_matches(|c: char| c == 'x' || c == 'X');
    raw.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0)
}

pub fn set_virtual_mouse_scroll_speed(id: &str) {
    set_choice("virtual_mouse_scroll_speed", id, "1.0x");
}

pub const VIRTUAL_MOUSE_OPACITY_DEFAULT: u64 = 90;
pub const VIRTUAL_MOUSE_OPACITY_MIN: u64 = 25;
pub const VIRTUAL_MOUSE_OPACITY_MAX: u64 = 100;

pub fn parse_virtual_mouse_opacity_pct(raw: &str) -> Option<u64> {
    let t = raw.trim().trim_end_matches(|c: char| c == '%' || c.is_whitespace());
    if let Ok(n) = t.parse::<u64>() {
        return Some(n.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX));
    }
    let f: f64 = t.parse().ok()?;
    if f.is_finite() && f >= 0.0 {
        Some((f.round() as u64).clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX))
    } else {
        None
    }
}

pub fn virtual_mouse_opacity_pct() -> u64 {
    if let Some(raw) = env("RUSTUDIO_VIRTUAL_MOUSE_OPACITY") {
        if let Some(n) = parse_virtual_mouse_opacity_pct(&raw) {
            return n;
        }
    }
    if let Some(val) = saved("virtual_mouse_opacity") {
        if let Some(n) = val.as_u64() {
            return n.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
        }
        if let Some(f) = val.as_f64().filter(|f| f.is_finite() && *f >= 0.0) {
            return (f.round() as u64).clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
        }
        if let Some(s) = val.as_str() {
            if let Some(n) = parse_virtual_mouse_opacity_pct(s) {
                return n;
            }
        }
    }
    VIRTUAL_MOUSE_OPACITY_DEFAULT
}

pub fn virtual_mouse_opacity() -> f32 {
    (virtual_mouse_opacity_pct() as f32 / 100.0).clamp(0.25, 1.0)
}

pub fn set_virtual_mouse_opacity_pct(pct: u64) {
    let clamped = pct.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
    set(
        "virtual_mouse_opacity",
        (clamped != VIRTUAL_MOUSE_OPACITY_DEFAULT).then(|| Value::from(clamped)),
    );
}

static VIRTUAL_MOUSE_RESET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn request_virtual_mouse_reset() {
    VIRTUAL_MOUSE_RESET.store(true, Ordering::Relaxed);
}

pub fn take_virtual_mouse_reset() -> bool {
    VIRTUAL_MOUSE_RESET.swap(false, Ordering::Relaxed)
}

/// Persisted on-screen Virtual Mouse touchpad geometry and collapsed state.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct VirtualMouseLayout {
    pub pos: Option<[f32; 2]>,
    pub size: Option<[f32; 2]>,
    pub collapsed: bool,
}

impl VirtualMouseLayout {
    pub fn sanitized(self) -> Self {
        let pos = self.pos.filter(|p| p[0].is_finite() && p[1].is_finite());
        let size = self
            .size
            .filter(|s| s[0].is_finite() && s[1].is_finite() && s[0] > 0.0 && s[1] > 0.0);
        Self {
            pos,
            size,
            collapsed: self.collapsed,
        }
    }

    pub fn is_default(&self) -> bool {
        self.pos.is_none() && self.size.is_none() && !self.collapsed
    }
}

fn virtual_mouse_layout_key(mobile_ui_mode: bool) -> &'static str {
    if mobile_ui_mode { "virtual_mouse_layout_mobile" } else { "virtual_mouse_layout" }
}

pub fn virtual_mouse_layout_for(mobile_ui_mode: bool) -> VirtualMouseLayout {
    saved(virtual_mouse_layout_key(mobile_ui_mode))
        .and_then(|v| serde_json::from_value::<VirtualMouseLayout>(v).ok())
        .map(VirtualMouseLayout::sanitized)
        .unwrap_or_default()
}

pub fn set_virtual_mouse_layout_for(mobile_ui_mode: bool, layout: &VirtualMouseLayout) {
    let key = virtual_mouse_layout_key(mobile_ui_mode);
    let clean = layout.clone().sanitized();
    if clean.is_default() {
        set(key, None);
    } else {
        set(key, serde_json::to_value(&clean).ok());
    }
    flush();
}

pub fn virtual_mouse_layout() -> VirtualMouseLayout {
    virtual_mouse_layout_for(mobile_ui())
}

pub fn set_virtual_mouse_layout(layout: &VirtualMouseLayout) {
    set_virtual_mouse_layout_for(mobile_ui(), layout);
}

/// The Editor frame limit's presets (any other number can be typed in).
pub const FPS_PRESETS: &[(&str, &str)] = &[
    ("display", "Display refresh"),
    ("unlimited", "Unlimited"),
    ("30", "30 FPS"),
    ("60", "60 FPS"),
    ("75", "75 FPS"),
    ("90", "90 FPS"),
    ("120", "120 FPS"),
    ("144", "144 FPS"),
    ("165", "165 FPS"),
    ("240", "240 FPS"),
    ("360", "360 FPS"),
];

/// Resolved Editor frame limit mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FpsLimit {
    /// Pace redraws to the display's refresh rate (default).
    Display,
    /// Do not pace redraws (uncapped on Mailbox / Low latency presentation).
    Unlimited,
    /// Explicit redraw cap in frames per second.
    Cap(f32),
}

/// The Editor frame limit mode from `RUSTUDIO_PERF_FPS` or the saved setting
/// (defaults to `FpsLimit::Display`, matching the screen's refresh rate).
pub fn fps_limit_mode() -> FpsLimit {
    let Some(v) = env("RUSTUDIO_PERF_FPS").or_else(|| saved("fps")?.as_str().map(str::to_owned)) else {
        return FpsLimit::Display;
    };
    parse_fps_limit(&v).unwrap_or(FpsLimit::Display)
}

/// Whether a hot phone or tablet lowers the frame rate (on by default).
pub fn fps_lowered_when_hot() -> bool {
    #[cfg(any(target_os = "android", target_os = "ios", test))]
    {
        performance_value("fps_when_hot") != "usual"
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", test)))]
    {
        true
    }
}

/// The explicit numeric Editor frame limit in frames per second, if set.
pub fn fps_limit() -> Option<f32> {
    match fps_limit_mode() {
        FpsLimit::Cap(f) => Some(f),
        FpsLimit::Display | FpsLimit::Unlimited => None,
    }
}

/// Parses a frame limit string: `""` / `"display"` / `"auto"` / `"refresh"` →
/// `Display`, `"unlimited"` / `"uncapped"` / `"off"` / `"0"` → `Unlimited`,
/// `"144"` / `"97.5 fps"` → `Cap(f)`, invalid text → `None`.
pub fn parse_fps_limit(v: &str) -> Option<FpsLimit> {
    let t = v.trim();
    if t.is_empty()
        || t.eq_ignore_ascii_case("display")
        || t.eq_ignore_ascii_case("display refresh")
        || t.eq_ignore_ascii_case("auto")
        || t.eq_ignore_ascii_case("refresh")
    {
        return Some(FpsLimit::Display);
    }
    if t.eq_ignore_ascii_case("unlimited")
        || t.eq_ignore_ascii_case("uncapped")
        || t.eq_ignore_ascii_case("off")
        || t == "0"
    {
        return Some(FpsLimit::Unlimited);
    }
    parse_fps(t).map(FpsLimit::Cap)
}

/// "144", "144 FPS", "97.5" → frames per second; "unlimited", 0 or junk → None.
pub fn parse_fps(v: &str) -> Option<f32> {
    let t = v.trim().trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace());
    let f: f32 = t.trim().parse().ok()?;
    (f.is_finite() && f >= 1.0).then(|| f.min(1000.0))
}

pub fn set_choice(key: &str, v: &str, default: &str) {
    let default = choice_default(key).unwrap_or(default);
    set(key, (v != default).then(|| Value::String(v.to_string())));
}

pub fn set_path(key: &str, v: &str) {
    let t = v.trim();
    set(key, (!t.is_empty()).then(|| Value::String(t.to_string())));
}

/// Resolves a string addon selection (`env > saved > default`).
pub fn resolve_addon_choice(env: Option<&str>, saved: Option<&Value>, default: &str) -> String {
    if let Some(raw) = env.map(str::trim).filter(|s| !s.is_empty()) {
        return raw.to_string();
    }
    if let Some(s) = saved.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_string();
    }
    default.to_string()
}

/// Active UI theme addon id (`RUSTUDIO_UI_THEME` > saved `addon_ui_theme` > `"rustudio.studio-dark"`).
pub fn resolve_ui_theme(env: Option<&str>, saved: Option<&Value>) -> String {
    resolve_addon_choice(env, saved, DEFAULT_UI_THEME)
}

/// Active UI theme addon id (`RUSTUDIO_UI_THEME`, then saved, then `"rustudio.studio-dark"`).
pub fn addon_ui_theme() -> String {
    resolve_ui_theme(env("RUSTUDIO_UI_THEME").as_deref(), saved("addon_ui_theme").as_ref())
}

/// Persists the chosen UI theme id (removing the key when reset to `"rustudio.studio-dark"`).
pub fn set_addon_ui_theme(id: &str) {
    let t = id.trim();
    set(
        "addon_ui_theme",
        (!t.is_empty() && t != DEFAULT_UI_THEME).then(|| Value::String(t.to_string())),
    );
}

/// Active script syntax theme id (`RUSTUDIO_SCRIPT_THEME` > saved `addon_script_theme` > `"studio-settings"`).
pub fn addon_script_theme() -> String {
    resolve_addon_choice(
        env("RUSTUDIO_SCRIPT_THEME").as_deref(),
        saved("addon_script_theme").as_ref(),
        DEFAULT_SCRIPT_THEME,
    )
}

/// Persists the chosen script syntax theme id (removing the key when reset to `"studio-settings"`).
pub fn set_addon_script_theme(id: &str) {
    let t = id.trim();
    set(
        "addon_script_theme",
        (!t.is_empty() && t != DEFAULT_SCRIPT_THEME).then(|| Value::String(t.to_string())),
    );
}

/// Active icon pack id (`RUSTUDIO_ICON_PACK` > saved `addon_icon_pack` > `"default"`).
pub fn addon_icon_pack() -> String {
    resolve_addon_choice(
        env("RUSTUDIO_ICON_PACK").as_deref(),
        saved("addon_icon_pack").as_ref(),
        DEFAULT_ICON_PACK,
    )
}

/// Persists the chosen icon pack id (removing the key when reset to `"default"`).
pub fn set_addon_icon_pack(id: &str) {
    let t = id.trim();
    set(
        "addon_icon_pack",
        (!t.is_empty() && t != DEFAULT_ICON_PACK).then(|| Value::String(t.to_string())),
    );
}

/// Active font pack id (`RUSTUDIO_FONT_PACK` > saved `addon_font_pack` > `"default"`).
pub fn addon_font_pack() -> String {
    resolve_addon_choice(
        env("RUSTUDIO_FONT_PACK").as_deref(),
        saved("addon_font_pack").as_ref(),
        DEFAULT_FONT_PACK,
    )
}

/// Persists the chosen font pack id (removing the key when reset to `"default"`).
pub fn set_addon_font_pack(id: &str) {
    let t = id.trim();
    set(
        "addon_font_pack",
        (!t.is_empty() && t != DEFAULT_FONT_PACK).then(|| Value::String(t.to_string())),
    );
}

/// Active keymap preset id (`RUSTUDIO_KEYMAP` > saved `addon_keymap` > `"default"`).
pub fn addon_keymap() -> String {
    resolve_addon_choice(
        env("RUSTUDIO_KEYMAP").as_deref(),
        saved("addon_keymap").as_ref(),
        DEFAULT_KEYMAP,
    )
}

/// Persists the chosen keymap preset id (removing the key when reset to `"default"`).
pub fn set_addon_keymap(id: &str) {
    let t = id.trim();
    set(
        "addon_keymap",
        (!t.is_empty() && t != DEFAULT_KEYMAP).then(|| Value::String(t.to_string())),
    );
}

/// Saved per-addon enable/disable overrides (`addon_id -> bool`).
pub fn addons_enabled_overrides() -> std::collections::BTreeMap<String, bool> {
    let mut out = std::collections::BTreeMap::new();
    if let Some(Value::Object(map)) = saved("addons_enabled") {
        for (k, v) in map {
            if let Some(b) = v.as_bool() {
                out.insert(k, b);
            }
        }
    }
    out
}

/// Whether `addon_id` is enabled given its `default_enabled` flag.
pub fn addon_enabled(addon_id: &str, default_enabled: bool) -> bool {
    addons_enabled_overrides()
        .get(addon_id)
        .copied()
        .unwrap_or(default_enabled)
}

/// Persists a per-addon enable/disable toggle (omitting entries equal to `default_enabled`).
pub fn set_addon_enabled(addon_id: &str, enabled: bool, default_enabled: bool) {
    let mut map = addons_enabled_overrides();
    if enabled == default_enabled {
        map.remove(addon_id);
    } else {
        map.insert(addon_id.to_string(), enabled);
    }
    if map.is_empty() {
        set("addons_enabled", None);
    } else {
        let obj: serde_json::Map<String, Value> =
            map.into_iter().map(|(k, v)| (k, Value::Bool(v))).collect();
        set("addons_enabled", Some(Value::Object(obj)));
    }
}

static MOBILE_UI_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=unset, 1=false, 2=true
static MOBILE_UI_DEFAULT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=platform, 1=false, 2=true

/// Minimum Android `smallestScreenWidthDp` (`sw600dp` tablet breakpoint) that
/// defaults to Desktop Studio layout instead of Mobile Touch layout.
pub const ANDROID_DESKTOP_MIN_SW_DP: f32 = 600.0;

/// Returns `true` when an Android device's smallest screen width in dp should
/// default to Desktop Studio layout.
#[inline]
pub fn android_prefers_desktop_ui(smallest_width_dp: f32) -> bool {
    smallest_width_dp >= ANDROID_DESKTOP_MIN_SW_DP
}

/// Default UI layout for this host device before any user override:
/// - iPhones and Android phones (< 600dp smallest width): Mobile Touch (`true`)
/// - iPads, Android tablets (>= 600dp smallest width), and desktops: Desktop Studio (`false`)
/// - Web browsers: follows `set_default_mobile_ui(...)` when set during boot.
pub fn default_mobile_ui() -> bool {
    match MOBILE_UI_DEFAULT.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            #[cfg(target_os = "ios")]
            {
                !crate::ios_ffi::is_ipad()
            }
            #[cfg(target_os = "android")]
            {
                !android_prefers_desktop_ui(crate::android_ffi::smallest_screen_width_dp())
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                false
            }
        }
    }
}

/// Overrides the detected default Mobile vs Desktop layout for this session
/// (used on web after inspecting browser touch/tablet heuristics) without
/// overwriting any saved user preference.
pub fn set_default_mobile_ui(enabled: bool) {
    MOBILE_UI_DEFAULT.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

std::thread_local! {
    static THREAD_MOBILE_UI: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static THREAD_TOUCH_DEVICE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Restores thread-local `mobile_ui` / `touch_device` test overrides on drop.
pub struct UiModeThreadGuard {
    prev_mobile: u8,
    prev_touch: u8,
}

impl Drop for UiModeThreadGuard {
    fn drop(&mut self) {
        THREAD_MOBILE_UI.with(|c| c.set(self.prev_mobile));
        THREAD_TOUCH_DEVICE.with(|c| c.set(self.prev_touch));
    }
}

/// Overrides `mobile_ui()` and/or `touch_device()` for the current thread only,
/// preventing parallel tests from leaking global input-mode state to each other.
pub fn override_ui_mode_for_thread(
    mobile: Option<bool>,
    touch: Option<bool>,
) -> UiModeThreadGuard {
    let encode = |v: Option<bool>| match v {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    let prev_mobile = THREAD_MOBILE_UI.with(|c| c.replace(encode(mobile)));
    let prev_touch = THREAD_TOUCH_DEVICE.with(|c| c.replace(encode(touch)));
    UiModeThreadGuard {
        prev_mobile,
        prev_touch,
    }
}

/// Opt-in touch-first Mobile Studio UI (persisted in `settings.json`).
pub fn mobile_ui() -> bool {
    match THREAD_MOBILE_UI.with(|c| c.get()) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    match MOBILE_UI_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => default_mobile_ui(),
    }
}

/// True when the user has an explicitly saved/selected Mobile vs Desktop UI mode.
pub fn has_mobile_ui_override() -> bool {
    MOBILE_UI_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// Sets and persists the Mobile vs Desktop Studio UI mode.
pub fn set_mobile_ui(enabled: bool) {
    MOBILE_UI_OVERRIDE.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    set("mobile_ui", Some(Value::Bool(enabled)));
    flush();
}

/// Sets the Mobile UI mode for the current session only (without overwriting
/// the user's saved preference — used for automatic browser detection).
pub fn set_mobile_ui_session(enabled: bool) {
    MOBILE_UI_OVERRIDE.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

static TOUCH_DEVICE_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=unset, 1=false, 2=true

/// True when the host device is touch-primary / has no fine mouse pointer
/// (Android/iOS native or mobile/tablet web browser), independent of whether
/// the user chose Mobile UI or Desktop UI.
pub fn touch_device() -> bool {
    match THREAD_TOUCH_DEVICE.with(|c| c.get()) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    match TOUCH_DEVICE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => cfg!(any(target_os = "android", target_os = "ios")),
    }
}

pub fn set_touch_device(enabled: bool) {
    TOUCH_DEVICE_OVERRIDE.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

static DESKTOP_FLY_PAD_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=auto, 1=false, 2=true

/// Shows the Edit-mode on-screen movement gizmos (fly joystick + altitude rocker)
/// inside the Desktop UI 3D viewport. Defaults to on for touch-primary devices
/// and off for mouse+keyboard desktops until toggled (persisted in `settings.json`).
pub fn desktop_fly_pad() -> bool {
    match DESKTOP_FLY_PAD_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            #[cfg(target_os = "ios")]
            if crate::ios_ffi::has_hardware_keyboard() {
                return false;
            }
            #[cfg(target_os = "android")]
            if crate::android_ffi::has_hardware_keyboard() {
                return false;
            }
            touch_device()
        }
    }
}

pub fn set_desktop_fly_pad(enabled: bool) {
    DESKTOP_FLY_PAD_OVERRIDE.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    set("desktop_fly_pad", Some(Value::Bool(enabled)));
    flush();
}

static CLASSIC_THUMBSTICK_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=unset(false), 1=false, 2=true

/// Uses the static Roblox Classic Thumbstick style instead of the floating
/// DynamicThumbstick in both Edit mode (mobile / desktop fly pad) and Play
/// mode (`UserGameSettings.TouchMovementMode = Enum.TouchMovementMode.Thumbstick`).
pub fn classic_thumbstick() -> bool {
    CLASSIC_THUMBSTICK_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) == 2
}

pub fn set_classic_thumbstick(enabled: bool) {
    CLASSIC_THUMBSTICK_OVERRIDE.store(if enabled { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    set("classic_thumbstick", Some(Value::Bool(enabled)));
    flush();
}

/// Independent normalized `[0.0, 1.0]` rectangle inside the viewport/screen for a
/// Movement Gizmo activation zone (independent X, Y, Width, Height).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FlyZoneRect {
    /// Left edge as a fraction of viewport width (`0.0..=1.0`).
    pub x: f32,
    /// Top edge as a fraction of viewport height (`0.0..=1.0`).
    pub y: f32,
    /// Width as a fraction of viewport width (`0.02..=1.0`).
    pub w: f32,
    /// Height as a fraction of viewport height (`0.02..=1.0`).
    pub h: f32,
}

impl FlyZoneRect {
    /// Basic sanity guards only: prevents NaN/negative/0-size/off-screen rects
    /// while allowing any independent width & height from 2% up to 100% anywhere
    /// in the viewport.
    pub fn sanitized(self) -> Self {
        let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        let w = finite(self.w, 0.28).clamp(0.02, 1.0);
        let h = finite(self.h, 0.36).clamp(0.02, 1.0);
        let x = finite(self.x, 0.0).clamp(0.0, (1.0 - w).max(0.0));
        let y = finite(self.y, (1.0 - h).max(0.0)).clamp(0.0, (1.0 - h).max(0.0));
        Self { x, y, w, h }
    }

    /// Mirrors this zone horizontally across the viewport (`Swap Sides`).
    pub fn mirrored_x(self) -> Self {
        let s = self.sanitized();
        Self {
            x: (1.0 - s.x - s.w).clamp(0.0, (1.0 - s.w).max(0.0)),
            ..s
        }
    }
}

/// Unconstrained per-profile overrides for Movement Gizmos (Joystick + Altitude Pad),
/// persisted in `settings.json` with full backwards compatibility (every field is
/// `Option` so unset fields cleanly fall back to existing `MobileLayoutConfig`).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct FlyGizmoOverrides {
    /// Normalized Joystick center X (`0.0..=1.0` of viewport width).
    #[serde(default)]
    pub joy_pos_x: Option<f32>,
    /// Normalized Joystick center Y (`0.0..=1.0` of viewport height).
    #[serde(default)]
    pub joy_pos_y: Option<f32>,
    /// Unconstrained Joystick scale (`0.20..=8.0`).
    #[serde(default)]
    pub joy_scale: Option<f32>,
    /// Joystick opacity (`0.0..=1.0`).
    #[serde(default)]
    pub joy_opacity: Option<f32>,
    /// Independent Joystick activation zone (`x, y, w, h` in `0.0..=1.0`).
    #[serde(default)]
    pub joy_zone: Option<FlyZoneRect>,
    /// Normalized Altitude Pad center X (`0.0..=1.0` of viewport width).
    #[serde(default)]
    pub alt_pos_x: Option<f32>,
    /// Normalized Altitude Pad center Y (`0.0..=1.0` of viewport height).
    #[serde(default)]
    pub alt_pos_y: Option<f32>,
    /// Unconstrained Altitude Pad scale (`0.20..=8.0`).
    #[serde(default)]
    pub alt_scale: Option<f32>,
    /// Altitude Pad opacity (`0.0..=1.0`).
    #[serde(default)]
    pub alt_opacity: Option<f32>,
    /// Independent Altitude Pad activation zone (`x, y, w, h` in `0.0..=1.0`).
    #[serde(default)]
    pub alt_zone: Option<FlyZoneRect>,
}

impl FlyGizmoOverrides {
    pub fn sanitized(self) -> Self {
        let norm01 = |v: Option<f32>| v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 1.0));
        let scale = |v: Option<f32>| v.filter(|x| x.is_finite()).map(|x| x.clamp(0.20, 8.0));
        Self {
            joy_pos_x: norm01(self.joy_pos_x),
            joy_pos_y: norm01(self.joy_pos_y),
            joy_scale: scale(self.joy_scale),
            joy_opacity: norm01(self.joy_opacity),
            joy_zone: self.joy_zone.map(FlyZoneRect::sanitized),
            alt_pos_x: norm01(self.alt_pos_x),
            alt_pos_y: norm01(self.alt_pos_y),
            alt_scale: scale(self.alt_scale),
            alt_opacity: norm01(self.alt_opacity),
            alt_zone: self.alt_zone.map(FlyZoneRect::sanitized),
        }
    }

    pub fn mirror_x(&mut self) {
        if let Some(x) = &mut self.joy_pos_x {
            *x = (1.0 - *x).clamp(0.0, 1.0);
        }
        if let Some(z) = &mut self.joy_zone {
            *z = z.mirrored_x();
        }
        if let Some(x) = &mut self.alt_pos_x {
            *x = (1.0 - *x).clamp(0.0, 1.0);
        }
        if let Some(z) = &mut self.alt_zone {
            *z = z.mirrored_x();
        }
    }
}

/// Stored Movement Gizmos overrides across Desktop UI and Mobile UI orientations.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct FlyGizmosSettings {
    #[serde(default)]
    pub desktop: FlyGizmoOverrides,
    #[serde(default)]
    pub mobile_landscape: FlyGizmoOverrides,
    #[serde(default)]
    pub mobile_portrait: FlyGizmoOverrides,
}

impl FlyGizmosSettings {
    pub fn sanitized(self) -> Self {
        Self {
            desktop: self.desktop.sanitized(),
            mobile_landscape: self.mobile_landscape.sanitized(),
            mobile_portrait: self.mobile_portrait.sanitized(),
        }
    }

    pub fn profile(&self, mobile_on: bool, portrait: bool) -> &FlyGizmoOverrides {
        if !mobile_on {
            &self.desktop
        } else if portrait {
            &self.mobile_portrait
        } else {
            &self.mobile_landscape
        }
    }

    pub fn profile_mut(&mut self, mobile_on: bool, portrait: bool) -> &mut FlyGizmoOverrides {
        if !mobile_on {
            &mut self.desktop
        } else if portrait {
            &mut self.mobile_portrait
        } else {
            &mut self.mobile_landscape
        }
    }
}

static FLY_GIZMOS: std::sync::OnceLock<std::sync::RwLock<FlyGizmosSettings>> =
    std::sync::OnceLock::new();

fn fly_gizmos_lock() -> &'static std::sync::RwLock<FlyGizmosSettings> {
    FLY_GIZMOS.get_or_init(|| std::sync::RwLock::new(FlyGizmosSettings::default()))
}

pub fn fly_gizmos_settings() -> FlyGizmosSettings {
    fly_gizmos_lock()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn set_fly_gizmos_settings_unflushed(cfg: FlyGizmosSettings) {
    let clean = cfg.sanitized();
    if let Ok(mut g) = fly_gizmos_lock().write() {
        *g = clean.clone();
    }
    set("fly_gizmos", serde_json::to_value(&clean).ok());
}

pub fn set_fly_gizmos_settings(cfg: FlyGizmosSettings) {
    set_fly_gizmos_settings_unflushed(cfg);
    flush();
}

static POINTER_LOCK_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// HTML5 Pointer Lock for camera orbit, Shift Lock, and First Person on web (on by default).
pub fn pointer_lock() -> bool {
    POINTER_LOCK_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_pointer_lock(enabled: bool) {
    POINTER_LOCK_ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Number of simulated clients in Play (`--clients N` or `RUSTUDIO_CLIENTS`).
/// 0 = unset (defaults to 1).
static CLI_CLIENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set_clients(n: usize) {
    CLI_CLIENTS.store(n.max(1), std::sync::atomic::Ordering::Relaxed);
}

pub fn clients() -> usize {
    let n = CLI_CLIENTS.load(std::sync::atomic::Ordering::Relaxed);
    if n > 0 {
        return n;
    }
    if let Ok(v) = std::env::var("RUSTUDIO_CLIENTS") {
        if let Ok(parsed) = v.trim().parse::<usize>() {
            if parsed >= 1 {
                return parsed;
            }
        }
    }
    1
}

/// Simulated round-trip network latency in milliseconds (`--rtt MS` or
/// `RUSTUDIO_RTT_MS`). Unset = 0 ms (instant in-process delivery).
static CLI_RTT_MS: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn set_rtt_ms(ms: f64) {
    let clamped = if ms.is_finite() && ms > 0.0 { ms } else { 0.0 };
    CLI_RTT_MS.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn rtt_ms() -> f64 {
    let bits = CLI_RTT_MS.load(Ordering::Relaxed);
    if bits != u64::MAX {
        return f64::from_bits(bits);
    }
    if let Ok(v) = std::env::var("RUSTUDIO_RTT_MS") {
        if let Ok(ms) = v.trim().parse::<f64>() {
            if ms.is_finite() && ms > 0.0 {
                return ms;
            }
        }
    }
    0.0
}

/// One-way simulated replication & remote lag in seconds (`rtt_ms() / 2000.0`).
pub fn one_way_lag_s() -> f64 {
    rtt_ms() / 2000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn script_and_vim_cursors_can_be_changed_and_reset_independently() {
        assert_eq!(performance_value("script_cursor"), "beam");
        assert_eq!(performance_value("vim_cursor"), "block");
        assert_eq!(performance_value("vim_insert_cursor"), "beam");

        set_choice("script_cursor", "underline", "beam");
        set_choice("vim_cursor", "beam", "beam");
        assert_eq!(performance_value("script_cursor"), "underline");
        assert_eq!(performance_value("vim_cursor"), "beam");
        assert_eq!(saved("vim_cursor"), Some(Value::String("beam".into())));

        set_choice("script_cursor", "beam", "beam");
        assert_eq!(saved("script_cursor"), None);
        assert_eq!(performance_value("script_cursor"), "beam");
        assert_eq!(performance_value("vim_cursor"), "beam");

        set_choice("vim_cursor", "block", "beam");
        assert_eq!(saved("vim_cursor"), None);
        assert_eq!(performance_value("vim_cursor"), "block");
    }

    #[test]
    fn frame_limit_takes_presets_and_typed_numbers() {
        assert_eq!(parse_fps("unlimited"), None);
        assert_eq!(parse_fps("144"), Some(144.0));
        assert_eq!(parse_fps(" 97.5 fps"), Some(97.5));
        assert_eq!(parse_fps("0"), None);
        assert_eq!(parse_fps("-5"), None);
        assert_eq!(parse_fps("5000"), Some(1000.0));
        assert_eq!(parse_fps("abc"), None);

        assert_eq!(parse_fps_limit(""), Some(FpsLimit::Display));
        assert_eq!(parse_fps_limit("display"), Some(FpsLimit::Display));
        assert_eq!(parse_fps_limit("Display refresh"), Some(FpsLimit::Display));
        assert_eq!(parse_fps_limit("auto"), Some(FpsLimit::Display));
        assert_eq!(parse_fps_limit("unlimited"), Some(FpsLimit::Unlimited));
        assert_eq!(parse_fps_limit("Unlimited"), Some(FpsLimit::Unlimited));
        assert_eq!(parse_fps_limit("0"), Some(FpsLimit::Unlimited));
        assert_eq!(parse_fps_limit("144"), Some(FpsLimit::Cap(144.0)));
        assert_eq!(parse_fps_limit(" 97.5 fps"), Some(FpsLimit::Cap(97.5)));
        assert_eq!(parse_fps_limit("-5"), None);
        assert_eq!(parse_fps_limit("abc"), None);
    }

    #[test]
    fn restart_shows_only_while_a_restart_option_differs_from_startup() {
        let o = opt("present");
        let start = matches!(shown(o), Shown::Choice(1));
        assert!(!restart_pending(o));
        set_choice("present", if start { "mailbox" } else { "fifo" }, "mailbox");
        assert!(restart_pending(o));
        set_choice("present", if start { "fifo" } else { "mailbox" }, "mailbox");
        assert!(!restart_pending(o));
        assert!(!restart_pending(opt("core_scripts")));
    }

    #[test]
    fn env_beats_saved_beats_default() {
        // Solver.
        assert_eq!(resolve_solver(None, None), SolverKind::Studio);
        assert_eq!(resolve_solver(None, Some(&json!("rapier"))), SolverKind::Rapier);
        assert_eq!(resolve_solver(None, Some(&json!("studio-nextgen"))), SolverKind::Studio, "not offered in the UI");
        assert_eq!(resolve_solver(Some("studio"), Some(&json!("rapier"))), SolverKind::Studio);
        assert_eq!(resolve_solver(Some(""), Some(&json!("rapier"))), SolverKind::Studio);
        assert_eq!(resolve_solver(Some("rapier"), None), SolverKind::Rapier);
        assert_eq!(resolve_solver(Some("studio-nextgen"), Some(&json!("rapier"))), SolverKind::StudioNextGen);
        // Spin guard.
        assert!(resolve_spin_guard(None, None));
        assert!(!resolve_spin_guard(None, Some(&json!(false))));
        assert!(resolve_spin_guard(Some("on"), Some(&json!(false))));
        assert!(!resolve_spin_guard(Some("off"), Some(&json!(true))));
        assert!(!resolve_spin_guard(Some("0"), None));
        // Off switches (client link, update check, classic sound fetch).
        assert!(resolve_off_switch(false, None, true));
        assert!(!resolve_off_switch(false, Some(&json!(false)), true));
        assert!(!resolve_off_switch(true, Some(&json!(true)), true));
        assert!(resolve_off_switch(false, Some(&json!("junk")), true));
        // Live data: only "1" is live; any other env value is off.
        assert!(!resolve_live_data(None, None));
        assert!(resolve_live_data(None, Some(&json!(true))));
        assert!(!resolve_live_data(Some("0"), Some(&json!(true))));
        assert!(!resolve_live_data(Some(""), Some(&json!(true))));
        assert!(resolve_live_data(Some("1"), Some(&json!(false))));
        assert!(!resolve_team_create_read_only(None, None));
        assert!(resolve_team_create_read_only(None, Some(&json!(true))));
        assert!(!resolve_team_create_read_only(Some("0"), Some(&json!(true))));
        assert!(resolve_team_create_read_only(Some("1"), Some(&json!(false))));
        // CoreScripts: on by default (off on 2 GB iOS devices), off with "0" / "false" / "off" or saved false.
        assert!(resolve_core_scripts(None, None));
        assert!(!resolve_core_scripts(None, Some(&json!(false))));
        assert!(resolve_core_scripts(Some("1"), Some(&json!(false))));
        assert!(!resolve_core_scripts(Some("0"), Some(&json!(true))));
        assert!(!resolve_core_scripts(Some("false"), Some(&json!(true))));
        assert!(!resolve_core_scripts(Some("off"), None));
        assert!(!resolve_core_scripts_for(None, None, false));
        assert!(resolve_core_scripts_for(None, Some(&json!(true)), false));
        assert!(resolve_core_scripts_for(Some("1"), None, false));
        assert!(!resolve_core_scripts_for(Some("0"), Some(&json!(true)), false));
        assert!(bool_default("core_scripts"));
        // Built-in plugins: off by default, on with "1" / "true" / "AlignmentTool" or saved true.
        assert!(!resolve_builtin_plugins(None, None));
        assert!(resolve_builtin_plugins(None, Some(&json!(true))));
        assert!(resolve_builtin_plugins(Some("1"), Some(&json!(false))));
        assert!(resolve_builtin_plugins(Some("AlignmentTool,TerrainEditor"), Some(&json!(false))));
        assert!(!resolve_builtin_plugins(Some("0"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some("false"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some("off"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some(""), Some(&json!(true))));
        assert!(!bool_default("builtin_plugins"));
        // Local assets.
        assert_eq!(resolve_local_assets(None, None), None);
        assert_eq!(resolve_local_assets(None, Some(&json!("/a"))), Some(PathBuf::from("/a")));
        assert_eq!(resolve_local_assets(Some(""), Some(&json!("/a"))), None);
        assert_eq!(resolve_local_assets(Some("/b"), Some(&json!("/a"))), Some(PathBuf::from("/b")));
        // Built-in tool choices: default rustudio, env beats saved beats default.
        assert_eq!(resolve_tool_impl(None, None), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(None, Some(&json!("roblox"))), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(None, Some(&json!("rustudio"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("roblox"), Some(&json!("rustudio"))), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(Some("rustudio"), Some(&json!("roblox"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("1"), None), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(Some("0"), Some(&json!("roblox"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("bogus"), Some(&json!("roblox"))), ToolImpl::Rustudio);
    }

    #[test]
    fn builtin_tool_choices_gate_on_plugins_enabled_and_map_stems() {
        // Built-in plugins OFF: always native regardless of per-tool settings, no built-in loads.
        let off = BuiltinToolChoices {
            plugins_enabled: false,
            toolbox: ToolImpl::Roblox,
            terrain_editor: ToolImpl::Roblox,
            draggers: ToolImpl::Roblox,
            view_selector: ToolImpl::Roblox,
            rig_builder: ToolImpl::Roblox,
            material_picker: ToolImpl::Roblox,
            animation_editor: ToolImpl::Roblox,
            ui_editor: ToolImpl::Roblox,
        };
        for tool in BuiltinTool::ALL {
            assert!(!off.use_roblox(tool));
            assert!(off.use_native(tool));
        }
        assert!(!off.should_load_builtin_stem("Toolbox"));
        assert!(!off.should_load_builtin_stem("MaterialPicker"));
        assert!(!off.should_load_builtin_stem("TagEditor"));

        // Built-in plugins ON, default (all rustudio): duplicated plugins skipped, others load.
        let native = BuiltinToolChoices { plugins_enabled: true, ..Default::default() };
        for stem in [
            "Toolbox",
            "TerrainEditor",
            "TerrainPaletteEditor",
            "SelectDragger",
            "MoveDragger",
            "RotateDragger",
            "ScaleDragger",
            "ViewSelector",
            "RigGenerator",
            "MaterialPicker",
            "UIEditor",
        ] {
            assert!(!native.should_load_builtin_stem(stem), "{stem} should be skipped when native");
        }
        assert!(native.should_load_builtin_stem("TagEditor"));
        assert!(native.should_load_builtin_stem("AlignmentTool"));
        assert!(native.should_load_builtin_stem("AssetImporter"));

        // Switching one tool to Roblox loads only its plugin(s).
        let tb = BuiltinToolChoices { plugins_enabled: true, toolbox: ToolImpl::Roblox, ..Default::default() };
        assert!(tb.use_roblox(BuiltinTool::Toolbox));
        assert!(tb.should_load_builtin_stem("Toolbox"));
        assert!(!tb.should_load_builtin_stem("TerrainEditor"));
        assert!(!tb.should_load_builtin_stem("TerrainPaletteEditor"));
        assert!(!tb.should_load_builtin_stem("SelectDragger"));
        assert!(!tb.should_load_builtin_stem("ViewSelector"));
        assert!(!tb.should_load_builtin_stem("RigGenerator"));
        assert!(!tb.should_load_builtin_stem("MaterialPicker"));

        let mp = BuiltinToolChoices { plugins_enabled: true, material_picker: ToolImpl::Roblox, ..Default::default() };
        assert!(mp.use_roblox(BuiltinTool::MaterialPicker));
        assert!(mp.should_load_builtin_stem("MaterialPicker"));
        assert!(!mp.should_load_builtin_stem("Toolbox"));

        let terrain = BuiltinToolChoices { plugins_enabled: true, terrain_editor: ToolImpl::Roblox, ..Default::default() };
        assert!(terrain.should_load_builtin_stem("TerrainEditor"));
        assert!(terrain.should_load_builtin_stem("TerrainPaletteEditor"));
        assert!(!terrain.should_load_builtin_stem("Toolbox"));

        let draggers = BuiltinToolChoices { plugins_enabled: true, draggers: ToolImpl::Roblox, ..Default::default() };
        for stem in ["SelectDragger", "MoveDragger", "RotateDragger", "ScaleDragger"] {
            assert!(draggers.should_load_builtin_stem(stem));
        }
        assert!(!draggers.should_load_builtin_stem("Toolbox"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn advanced_luau_analysis_is_opt_out_and_live() {
        let o = opt("luau_analysis");
        assert!(bool_default(o.key));
        assert!(!restart_pending(o));
        set_bool(o.key, false);
        assert_eq!(saved(o.key), Some(json!(false)));
        if overridden_by(o).is_none() {
            assert!(matches!(shown(o), Shown::Bool(false)));
        }
        set_bool(o.key, true);
        assert_eq!(saved(o.key), None);
        if overridden_by(o).is_none() {
            assert!(matches!(shown(o), Shown::Bool(true)));
        }
    }

    #[test]
    fn script_bottom_toolbar_is_opt_out_and_live() {
        let o = opt("script_bottom_toolbar");
        assert!(bool_default(o.key));
        assert!(!restart_pending(o));
        set_bool(o.key, false);
        assert_eq!(saved(o.key), Some(json!(false)));
        if overridden_by(o).is_none() {
            assert!(!script_bottom_toolbar());
            assert!(matches!(shown(o), Shown::Bool(false)));
        }
        set_bool(o.key, true);
        assert_eq!(saved(o.key), None);
        if overridden_by(o).is_none() {
            assert!(script_bottom_toolbar());
            assert!(matches!(shown(o), Shown::Bool(true)));
        }
    }

    #[test]
    fn set_bool_saves_non_defaults() {
        set_bool("live_data", true);
        assert_eq!(saved("live_data"), Some(json!(true)));
        set_bool("live_data", false);
        assert_eq!(saved("live_data"), None);
        set_bool("update_check", false);
        assert_eq!(saved("update_check"), Some(json!(false)));
        set_bool("update_check", true);
        assert_eq!(saved("update_check"), None);
        assert!(!bool_default("hide_ai_features"));
        set_bool("hide_ai_features", true);
        assert_eq!(saved("hide_ai_features"), Some(json!(true)));
        set_bool("hide_ai_features", false);
        assert_eq!(saved("hide_ai_features"), None);
        assert!(!bool_default("debug_logging"));
        set_bool("debug_logging", true);
        assert_eq!(saved("debug_logging"), Some(json!(true)));
        set_bool("debug_logging", false);
        assert_eq!(saved("debug_logging"), None);
        assert!(!bool_default("setup_done"));
        set_bool("setup_done", true);
        assert_eq!(saved("setup_done"), Some(json!(true)));
        set_bool("setup_done", false);
        assert_eq!(saved("setup_done"), None);
        assert!(!bool_default("setup_done"));
        set_bool("setup_done", true);
        assert_eq!(saved("setup_done"), Some(json!(true)));
        set_bool("setup_done", false);
        assert_eq!(saved("setup_done"), None);
    }

    #[test]
    fn harness_runs_never_load_the_saved_file() {
        // Runs a person drives read the user's file; harness runs (persist
        // false) read nothing unless a file is named; RUSTUDIO_DETERMINISTIC
        // reads nothing at all.
        assert_eq!(file_for(true, false, None), Some(default_file()));
        assert_eq!(file_for(false, false, None), None);
        assert_eq!(file_for(true, true, None), None);
        assert_eq!(file_for(false, true, Some("/x.json".into())), None);
        assert_eq!(file_for(false, false, Some("/x.json".into())), Some(PathBuf::from("/x.json")));
    }

    #[test]
    fn camera_sensitivity_parses_resolves_and_saves() {
        // Parsing multipliers, x-suffix, percentages, clamping, and junk.
        assert_eq!(parse_float("0.25", 0.01, 10.0), Some(0.25));
        assert_eq!(parse_float(" 0.15x ", 0.01, 10.0), Some(0.15));
        assert_eq!(parse_float("25%", 0.01, 10.0), Some(0.25));
        assert_eq!(parse_float("0.001", 0.01, 10.0), Some(0.01));
        assert_eq!(parse_float("50", 0.01, 10.0), Some(10.0));
        assert_eq!(parse_float("0", 0.01, 10.0), None);
        assert_eq!(parse_float("-1", 0.01, 10.0), None);
        assert_eq!(parse_float("nope", 0.01, 10.0), None);

        // Resolution priority: env > saved > default.
        assert_eq!(resolve_float(None, None, 1.0, 0.01, 10.0), 1.0);
        assert_eq!(resolve_float(None, Some(&json!(0.2)), 1.0, 0.01, 10.0), 0.2);
        assert_eq!(resolve_float(None, Some(&json!("0.3")), 1.0, 0.01, 10.0), 0.3);
        assert_eq!(resolve_float(Some("0.15"), Some(&json!(0.2)), 1.0, 0.01, 10.0), 0.15);
        assert_eq!(resolve_float(Some("bad"), Some(&json!(0.2)), 1.0, 0.01, 10.0), 1.0);
        assert_eq!(resolve_float(None, Some(&json!(-5.0)), 1.0, 0.01, 10.0), 1.0);

        // Invert camera Y defaults off, env > saved > default.
        assert!(!bool_default("camera_invert_y"));
        assert!(!resolve_bool_off_default(None, None));
        assert!(resolve_bool_off_default(None, Some(&json!(true))));
        assert!(resolve_bool_off_default(Some("1"), Some(&json!(false))));
        assert!(!resolve_bool_off_default(Some("0"), Some(&json!(true))));
        assert!(resolve_bool_off_default(Some("true"), None));

        // Saving removes default and stores non-defaults cleanly.
        set_float("camera_sensitivity", 0.2, 1.0, 0.01, 10.0);
        assert_eq!(saved("camera_sensitivity"), Some(json!(0.2)));
        assert!((camera_sensitivity() - 0.2).abs() < 1e-6);
        set_float("camera_sensitivity", 1.0, 1.0, 0.01, 10.0);
        assert_eq!(saved("camera_sensitivity"), None);
        assert!((camera_sensitivity() - 1.0).abs() < 1e-6);

        set_float("play_mouse_sensitivity", 0.35, 1.0, 0.01, 10.0);
        assert_eq!(saved("play_mouse_sensitivity"), Some(json!(0.35)));
        set_float("play_mouse_sensitivity", 1.0, 1.0, 0.01, 10.0);
        assert_eq!(saved("play_mouse_sensitivity"), None);
    }

    #[test]
    fn addon_ui_theme_resolves_and_saves() {
        assert_eq!(resolve_ui_theme(None, None), DEFAULT_UI_THEME);
        assert_eq!(
            resolve_ui_theme(None, Some(&json!("rustudio.studio-light"))),
            "rustudio.studio-light"
        );
        assert_eq!(
            resolve_ui_theme(Some("rustudio.high-contrast"), Some(&json!("rustudio.studio-light"))),
            "rustudio.high-contrast"
        );
        assert_eq!(
            resolve_ui_theme(Some("  "), Some(&json!("rustudio.studio-light"))),
            "rustudio.studio-light"
        );
        set_addon_ui_theme("rustudio.studio-light");
        assert_eq!(saved("addon_ui_theme"), Some(json!("rustudio.studio-light")));
        set_addon_ui_theme(DEFAULT_UI_THEME);
        assert_eq!(saved("addon_ui_theme"), None);

        // Script theme, icon pack, font pack, keymap and per-addon toggles.
        assert_eq!(addon_script_theme(), DEFAULT_SCRIPT_THEME);
        set_addon_script_theme("rustudio.studio-light");
        assert_eq!(addon_script_theme(), "rustudio.studio-light");
        set_addon_script_theme(DEFAULT_SCRIPT_THEME);
        assert_eq!(saved("addon_script_theme"), None);

        set_addon_icon_pack("acme.icons");
        assert_eq!(addon_icon_pack(), "acme.icons");
        set_addon_icon_pack(DEFAULT_ICON_PACK);
        assert_eq!(saved("addon_icon_pack"), None);

        set_addon_font_pack("acme.fonts");
        assert_eq!(addon_font_pack(), "acme.fonts");
        set_addon_font_pack(DEFAULT_FONT_PACK);
        assert_eq!(saved("addon_font_pack"), None);

        set_addon_keymap("rustudio.vscode-keymap");
        assert_eq!(addon_keymap(), "rustudio.vscode-keymap");
        set_addon_keymap(DEFAULT_KEYMAP);
        assert_eq!(saved("addon_keymap"), None);

        assert!(!addon_enabled("rustudio.luau-snippets", false));
        set_addon_enabled("rustudio.luau-snippets", true, false);
        assert!(addon_enabled("rustudio.luau-snippets", false));
        set_addon_enabled("rustudio.luau-snippets", false, false);
        assert!(!addon_enabled("rustudio.luau-snippets", false));
        assert_eq!(saved("addons_enabled"), None);
    }

    #[test]
    fn mobile_ui_state_persists_and_restores() {
        let prev_mob = MOBILE_UI_OVERRIDE.load(Ordering::Relaxed);
        let prev_fly = DESKTOP_FLY_PAD_OVERRIDE.load(Ordering::Relaxed);
        let prev_classic = CLASSIC_THUMBSTICK_OVERRIDE.load(Ordering::Relaxed);
        set_mobile_ui(true);
        assert!(mobile_ui());
        assert_eq!(saved("mobile_ui"), Some(json!(true)));
        set_mobile_ui(false);
        assert!(!mobile_ui());
        assert_eq!(saved("mobile_ui"), Some(json!(false)));

        set_classic_thumbstick(true);
        assert!(classic_thumbstick());
        assert_eq!(saved("classic_thumbstick"), Some(json!(true)));
        set_classic_thumbstick(false);
        assert!(!classic_thumbstick());

        MOBILE_UI_OVERRIDE.store(0, Ordering::Relaxed);
        CLASSIC_THUMBSTICK_OVERRIDE.store(0, Ordering::Relaxed);
        let mut map = serde_json::Map::new();
        map.insert("mobile_ui".into(), json!(true));
        map.insert("desktop_fly_pad".into(), json!(false));
        map.insert("classic_thumbstick".into(), json!(true));
        sync_cached_ui_flags(&map);
        assert!(mobile_ui());
        assert!(!desktop_fly_pad());
        assert!(classic_thumbstick());

        // Restore process-global state for any concurrent tests.
        MOBILE_UI_OVERRIDE.store(prev_mob, Ordering::Relaxed);
        DESKTOP_FLY_PAD_OVERRIDE.store(prev_fly, Ordering::Relaxed);
        CLASSIC_THUMBSTICK_OVERRIDE.store(prev_classic, Ordering::Relaxed);
        set("mobile_ui", None);
        set("desktop_fly_pad", None);
        set("classic_thumbstick", None);
    }

    #[test]
    fn android_tablet_width_threshold_defaults_to_desktop() {
        assert!(!android_prefers_desktop_ui(0.0));
        assert!(!android_prefers_desktop_ui(412.0));
        assert!(!android_prefers_desktop_ui(599.0));
        assert!(android_prefers_desktop_ui(600.0));
        assert!(android_prefers_desktop_ui(768.0));
        assert!(android_prefers_desktop_ui(840.0));

        let prev_def = MOBILE_UI_DEFAULT.load(Ordering::Relaxed);
        let prev_ov = MOBILE_UI_OVERRIDE.load(Ordering::Relaxed);
        MOBILE_UI_OVERRIDE.store(0, Ordering::Relaxed);
        set_default_mobile_ui(true);
        assert!(default_mobile_ui());
        assert!(mobile_ui());
        set_default_mobile_ui(false);
        assert!(!default_mobile_ui());
        assert!(!mobile_ui());
        MOBILE_UI_DEFAULT.store(prev_def, Ordering::Relaxed);
        MOBILE_UI_OVERRIDE.store(prev_ov, Ordering::Relaxed);
    }

    #[test]
    fn fly_gizmos_settings_preserve_independent_zones_and_unconstrained_bounds() {
        let prev = fly_gizmos_settings();
        let mut cfg = FlyGizmosSettings::default();
        cfg.desktop = FlyGizmoOverrides {
            joy_pos_x: Some(0.18),
            joy_pos_y: Some(0.82),
            joy_scale: Some(3.25),
            joy_opacity: Some(0.12),
            joy_zone: Some(FlyZoneRect {
                x: 0.05,
                y: 0.20,
                w: 0.65,
                h: 0.25,
            }),
            alt_pos_x: Some(0.92),
            alt_pos_y: Some(0.45),
            alt_scale: Some(2.60),
            alt_opacity: Some(0.0),
            alt_zone: Some(FlyZoneRect {
                x: 0.72,
                y: 0.10,
                w: 0.28,
                h: 0.85,
            }),
        };
        set_fly_gizmos_settings(cfg.clone());
        let got = fly_gizmos_settings();
        assert_eq!(got, cfg);

        // Mirroring flips both center X and zone X while keeping independent W & H.
        let mut mirrored = got.desktop.clone();
        mirrored.mirror_x();
        assert!((mirrored.joy_pos_x.unwrap() - 0.82).abs() < 1e-5);
        let jz = mirrored.joy_zone.unwrap();
        assert!((jz.x - 0.30).abs() < 1e-5);
        assert!((jz.w - 0.65).abs() < 1e-5);
        assert!((jz.h - 0.25).abs() < 1e-5);

        // Sanity guards protect against NaN / negative / >100% without imposing tight caps.
        let wild = FlyZoneRect {
            x: -5.0,
            y: f32::NAN,
            w: 4.0,
            h: 0.001,
        }
        .sanitized();
        assert_eq!(wild.x, 0.0);
        assert_eq!(wild.w, 1.0);
        assert_eq!(wild.h, 0.02);
        assert!(wild.y.is_finite());

        // Restore global state.
        set_fly_gizmos_settings(prev);
        set("fly_gizmos", None);
    }

    #[test]
    fn virtual_mouse_settings_defaults_gating_reset_and_layout() {
        set_virtual_mouse_enabled(false);
        assert!(!virtual_mouse_enabled());
        assert_eq!(virtual_mouse_sensitivity_id(), "1.0x");
        assert!((virtual_mouse_sensitivity() - 1.0).abs() < 1e-6);
        assert!(virtual_mouse_auto_hide());
        assert!(virtual_mouse_tap_click());
        assert!(virtual_mouse_double_tap_drag());
        assert!(virtual_mouse_two_finger_rmb());
        assert!(!virtual_mouse_natural_scroll());
        assert_eq!(virtual_mouse_scroll_speed_id(), "1.0x");
        assert!((virtual_mouse_scroll_speed() - 1.0).abs() < 1e-6);
        assert_eq!(virtual_mouse_opacity_pct(), 90);
        assert!((virtual_mouse_opacity() - 0.9).abs() < 1e-6);

        // Sub-options are gated when virtual_mouse is off.
        assert!(inactive(opt("virtual_mouse")).is_none());
        for key in [
            "virtual_mouse_sensitivity",
            "virtual_mouse_auto_hide",
            "virtual_mouse_tap_click",
            "virtual_mouse_double_tap_drag",
            "virtual_mouse_two_finger_rmb",
            "virtual_mouse_natural_scroll",
            "virtual_mouse_scroll_speed",
            "virtual_mouse_opacity",
            "virtual_mouse_reset_layout",
        ] {
            assert!(inactive(opt(key)).is_some(), "{key} should be inactive when virtual_mouse is off");
        }

        set_virtual_mouse_enabled(true);
        for key in [
            "virtual_mouse_sensitivity",
            "virtual_mouse_auto_hide",
            "virtual_mouse_tap_click",
            "virtual_mouse_double_tap_drag",
            "virtual_mouse_two_finger_rmb",
            "virtual_mouse_natural_scroll",
            "virtual_mouse_scroll_speed",
            "virtual_mouse_opacity",
            "virtual_mouse_reset_layout",
        ] {
            assert!(inactive(opt(key)).is_none(), "{key} should be active when virtual_mouse is on");
        }

        // Opacity clamping & default removal.
        set_int("virtual_mouse_opacity", 10);
        assert_eq!(virtual_mouse_opacity_pct(), 25);
        set_int("virtual_mouse_opacity", 150);
        assert_eq!(virtual_mouse_opacity_pct(), 100);
        set_int("virtual_mouse_opacity", 90);
        assert_eq!(saved("virtual_mouse_opacity"), None);

        // Sensitivity & scroll speed choice persistence.
        set_virtual_mouse_sensitivity("1.5x");
        assert!((virtual_mouse_sensitivity() - 1.5).abs() < 1e-6);
        set_virtual_mouse_sensitivity("1.0x");
        assert_eq!(saved("virtual_mouse_sensitivity"), None);

        set_virtual_mouse_scroll_speed("2.0x");
        assert!((virtual_mouse_scroll_speed() - 2.0).abs() < 1e-6);
        set_virtual_mouse_scroll_speed("1.0x");
        assert_eq!(saved("virtual_mouse_scroll_speed"), None);

        // One-shot reset signal.
        assert!(!take_virtual_mouse_reset());
        request_virtual_mouse_reset();
        assert!(take_virtual_mouse_reset());
        assert!(!take_virtual_mouse_reset());

        // Persisted pad layout round-trip & sanitization (mode-independent).
        let desktop_layout = VirtualMouseLayout {
            pos: Some([120.0, 240.0]),
            size: Some([260.0, 190.0]),
            collapsed: true,
        };
        let mobile_layout = VirtualMouseLayout {
            pos: Some([40.0, 80.0]),
            size: Some([210.0, 150.0]),
            collapsed: false,
        };
        set_virtual_mouse_layout_for(false, &desktop_layout);
        set_virtual_mouse_layout_for(true, &mobile_layout);
        assert_eq!(virtual_mouse_layout_for(false), desktop_layout);
        assert_eq!(virtual_mouse_layout_for(true), mobile_layout);
        set_virtual_mouse_enabled_for(false, true);
        set_virtual_mouse_enabled_for(true, false);
        assert!(virtual_mouse_enabled_for(false));
        assert!(!virtual_mouse_enabled_for(true));

        set_virtual_mouse_layout_for(false, &VirtualMouseLayout::default());
        set_virtual_mouse_layout_for(true, &VirtualMouseLayout::default());
        assert_eq!(saved("virtual_mouse_layout"), None);
        assert_eq!(saved("virtual_mouse_layout_mobile"), None);

        // Restore default.
        set_virtual_mouse_enabled_for(false, false);
        set_virtual_mouse_enabled_for(true, false);
    }

    #[test]
    fn rotation_lock_setting_round_trip() {
        set_rotation_lock_mode(0);
        assert_eq!(rotation_lock_id(), "auto");
        assert_eq!(rotation_lock_mode(), 0);
        assert_eq!(saved("rotation_lock"), None);
        assert!(matches!(shown(opt("rotation_lock")), Shown::Choice(0)));

        set_rotation_lock_mode(3);
        assert_eq!(rotation_lock_id(), "locked");
        assert_eq!(rotation_lock_mode(), 3);
        assert!(has_saved_rotation_lock());
        assert!(matches!(shown(opt("rotation_lock")), Shown::Choice(1)));

        set_rotation_lock_mode(1);
        assert_eq!(rotation_lock_id(), "landscape");
        assert_eq!(rotation_lock_mode(), 1);
        assert!(matches!(shown(opt("rotation_lock")), Shown::Choice(2)));

        set_rotation_lock_mode(2);
        assert_eq!(rotation_lock_id(), "portrait");
        assert_eq!(rotation_lock_mode(), 2);
        assert!(matches!(shown(opt("rotation_lock")), Shown::Choice(3)));

        // Reset back to default removes the saved key.
        set_rotation_lock_mode(0);
        assert_eq!(rotation_lock_mode(), 0);
        assert_eq!(saved("rotation_lock"), None);
    }

    #[test]
    fn arrow_key_camera_settings_defaults_and_inactivity() {
        assert!(!bool_default("arrow_key_camera_rotate"));
        assert!(!bool_default("arrow_key_camera_rotate_playtest"));
        assert!(!bool_default("arrow_key_camera_snap"));
        assert!(bool_default("arrow_key_camera_snap_hold"));
        assert_eq!(parse_degrees("15°", 1.0, 180.0), Some(15.0));
        assert_eq!(parse_degrees("22.5 deg", 1.0, 180.0), Some(22.5));
        assert_eq!(parse_degrees("360", 1.0, 180.0), Some(180.0));
        assert_eq!(parse_degrees("0", 1.0, 180.0), None);
        assert_eq!(format_degrees(15.0), "15°");
        assert_eq!(format_degrees(22.5), "22.5°");

        set_bool("arrow_key_camera_rotate", false);
        set_bool("arrow_key_camera_rotate_playtest", false);
        set_bool("arrow_key_camera_snap", false);
        set_bool("arrow_key_camera_snap_hold", true);
        assert!(inactive(opt("arrow_key_camera_snap")).is_some());
        assert!(inactive(opt("arrow_key_camera_snap_degrees")).is_some());
        assert!(inactive(opt("arrow_key_camera_snap_hold")).is_some());

        // Enabling playtest-only toggle activates the snap toggle.
        set_bool("arrow_key_camera_rotate_playtest", true);
        assert!(inactive(opt("arrow_key_camera_snap")).is_none());
        assert!(inactive(opt("arrow_key_camera_snap_degrees")).is_some());
        assert!(inactive(opt("arrow_key_camera_snap_hold")).is_some());

        // Enabling snapping activates snap angle and hold toggle.
        set_bool("arrow_key_camera_snap", true);
        assert!(inactive(opt("arrow_key_camera_snap_degrees")).is_none());
        assert!(inactive(opt("arrow_key_camera_snap_hold")).is_none());

        set_float("arrow_key_camera_snap_degrees", 45.0, 15.0, 1.0, 180.0);
        assert!((arrow_key_camera_snap_degrees() - 45.0).abs() < 1e-4);

        // Restore defaults.
        set_bool("arrow_key_camera_rotate", false);
        set_bool("arrow_key_camera_rotate_playtest", false);
        set_bool("arrow_key_camera_snap", false);
        set_bool("arrow_key_camera_snap_hold", true);
        set_float("arrow_key_camera_snap_degrees", 15.0, 15.0, 1.0, 180.0);
    }
}
