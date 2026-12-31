//! Where dock panels open, and panels popped out into their own OS windows.
//!
//! Placement: a table (`PLACEMENTS`), one row per panel, of where Studio
//! docks it by default. Only the 3D view and script tabs share the centre
//! tab group; everything else docks around it (Output at the bottom,
//! Explorer / Properties at the right, Toolbox / Terrain Editor at the
//! left) or goes back where it was last (`Home`, kept with the layout).
//! The rows follow app/STUDIO-PANELS.md (a survey of Studio 0.744: shipped
//! plugins' DockWidgetPluginGuiInfo InitialDockState plus what the live
//! Studio showed); update them from there.
//!
//! Pop-out: each tab has a button next to its close × (vendor/egui_dock,
//! `TabViewer::show_pop_out_button`) that moves it into its own OS window
//! (an egui immediate viewport: its own surface on the wgpu renderer, so it
//! can sit on another monitor). Inside such a window the same button docks
//! the tab back, and closing the window docks all of its tabs back. A
//! popped window holds its own `DockState`, so several tabs can share one
//! (tab menu > Move to window) and be split / rearranged inside it; a tab
//! dragged out of a dock (egui_dock's floating window) becomes a popped
//! window too. Each window has a stable app id, `rustudio-panel-<key>`
//! (Wayland app_id / X11 WM_CLASS), so a window manager rule can pin it to
//! a monitor where the window can't place itself (Wayland).

use std::collections::HashMap;

use egui_dock::{DockState, Node, NodeIndex, SurfaceIndex, TabPath};
use serde::{Deserialize, Serialize};

use crate::app::Tab;

/// Which side of the 3D view a panel docks on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// The centre tab group, with the 3D view (scripts only).
    Center,
    /// A column left of everything, full height.
    Left,
    /// A column right of everything, full height.
    Right,
    /// Under the 3D view (between the side columns).
    Bottom,
    /// A narrow strip under everything, full width (the Command Bar).
    BottomFull,
    /// Across the centre column, above the 3D view's tab group (a plugin
    /// widget docked Top: ).
    Top,
}

/// A spot relative to another panel (by key), tried before the side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Near {
    /// A tab in the same group as this panel.
    TabWith(&'static str),
    /// A new group under this panel's group, taking `1 - f` of it.
    Below(&'static str, f32),
    /// A new group above this panel's group, taking `f` of it.
    Above(&'static str, f32),
    /// A new group to the right of this panel's group, keeping `f` for it.
    RightOf(&'static str, f32),
}

/// One panel's row: where it opens.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    /// `Tab::key` (also the popped window's app id: `rustudio-panel-<key>`).
    pub key: &'static str,
    pub title: &'static str,
    pub spot: Spot,
    /// Tried in order before falling back to `spot`.
    pub near: &'static [Near],
    /// Share of the window a new side group takes (Left / Right / Bottom).
    pub size: f32,
    /// Studio opens it floating rather than docked: rustudio opens it as a
    /// popped-out window.
    pub floats: bool,
}

const fn row(key: &'static str, title: &'static str, spot: Spot, near: &'static [Near], size: f32) -> Placement {
    Placement { key, title, spot, near, size, floats: false }
}

const fn float(key: &'static str, title: &'static str) -> Placement {
    Placement { key, title, spot: Spot::Bottom, near: &[], size: 0.3, floats: true }
}

use Near::{Above, Below, RightOf, TabWith};
use Spot::{Bottom, BottomFull, Center, Left, Right};

/// Studio's default dock spots, from app/STUDIO-PANELS.md. A panel with no
/// `near` match joins a group already on its side (bottom tools tab
/// together with Output, left tools with the Toolbox, …), else splits a
/// new one off. Rows for panels rustudio doesn't have yet are here so they
/// open in the right place when they're added.
pub const PLACEMENTS: &[Placement] = &[
    // Documents: the centre group.
    row("viewport", "Viewport", Center, &[], 0.0),
    row("script", "Script", Center, &[], 0.0),
    row("play_client", "Play Client", Center, &[], 0.0),
    row("object_browser", "Object Browser", Center, &[], 0.0),
    // Right: Explorer above Properties, two groups (not tabbed together).
    row("explorer", "Explorer", Right, &[Above("properties", 0.54)], 0.24),
    row("properties", "Properties", Right, &[Below("explorer", 0.46)], 0.24),
    row("file_sync", "File Sync", Right, &[TabWith("properties")], 0.24),
    row("bytecode", "Bytecode", Right, &[RightOf("viewport", 0.56), TabWith("properties")], 0.30),
    row("reshade", "ReShade Effects", Right, &[TabWith("properties")], 0.28),
    row("assistant", "AI Assistant", Right, &[], 0.28),
    row("tag_editor", "Tag Editor", Right, &[], 0.2),
    row("collision_groups", "Collision Groups", Right, &[], 0.24),
    row("live_collaborators", "Live Collaborators", Right, &[], 0.2),
    row("controller_emulator", "Controller Emulator", Right, &[], 0.2),
    row("style_editor", "Style Editor", Right, &[], 0.24),
    row("path_editor", "Path2D Editor", Right, &[], 0.24),
    row("event_emulator", "Event Emulator", Right, &[], 0.24),
    // Left.
    row("toolbox", "Toolbox", Left, &[TabWith("terrain_editor")], 0.2),
    row("terrain_editor", "Terrain Editor", Left, &[TabWith("toolbox")], 0.29),
    row("find_in_place", "Find in Place", Left, &[], 0.2),
    row("align", "Align", Left, &[], 0.18),
    row("insert_object", "Insert Object", Left, &[], 0.18),
    row("perf_diagnostics", "Performance Diagnostics", Left, &[], 0.2),
    row("script_activity", "Script Activity", Left, &[], 0.22),
    row("task_scheduler", "Task Scheduler", Left, &[], 0.22),
    row("localization_tools", "Localization Tools", Left, &[], 0.2),
    row("activity_history", "Activity History", Left, &[], 0.2),
    row("material_generator", "Material Generator", Left, &[], 0.22),
    row("player_emulator", "Player Emulator", Left, &[], 0.2),
    row("accessory_editor", "Accessory", Left, &[], 0.2),
    row("avatar_setup", "Setup", Left, &[], 0.22),
    // Bottom, under the 3D view (tool groups; Output first).
    row("output", "Output", Bottom, &[], 0.24),
    row("drafts", "Drafts", Bottom, &[TabWith("output")], 0.24),
    // Shipped default Bottom (the survey's own Studio had moved it left).
    row("asset_manager", "Asset Manager", Bottom, &[TabWith("output")], 0.24),
    row("script_analysis", "Script Analysis", Bottom, &[TabWith("output")], 0.22),
    row("breakpoints", "Breakpoints", Bottom, &[TabWith("watch"), TabWith("call_stack")], 0.22),
    row("watch", "Watch", Bottom, &[TabWith("breakpoints"), TabWith("call_stack")], 0.22),
    row("call_stack", "Call Stack", Bottom, &[TabWith("breakpoints"), TabWith("watch")], 0.22),
    row("material_manager", "Material Manager", Bottom, &[], 0.22),
    row("audio_discovery", "Audio Discovery", Bottom, &[TabWith("output")], 0.24),
    row("texture_viewer", "Texture Viewer", Bottom, &[TabWith("output")], 0.24),
    row("clip_editor", "Animation Editor", Bottom, &[], 0.3),
    row("bee_animate", "Clip Editor+", Bottom, &[], 0.38),
    row("scene_analysis", "Scene Analysis", Bottom, &[], 0.22),
    // A narrow full-width strip under all the panes.
    row("command_bar", "Command Bar", BottomFull, &[], 0.05),
    // Studio opens these floating.
    float("avatar_settings", "Avatar Settings"),
    float("manage_plugins", "Manage Plugins"),
    float("version_history", "Version History"),
    float("microprofiler", "MicroProfiler"),
];

/// Where Studio docks a plugin's DockWidgetPluginGui for its
/// InitialDockState (measured in Studio, screen ui-docks-toolbars-main.jpg):
/// Left in a group of its own at the bottom of the left column (under the
/// Toolbox / Terrain Editor), Right under Properties, Top across the centre
/// column above the 3D view, Bottom across the whole window under the
/// panes, Float in its own window. Further widgets with the same state tab
/// with the first (`place`).
pub fn plugin_placement(key: &'static str, state: &str) -> Placement {
    const LEFT: &[Near] = &[Below("terrain_editor", 0.62), Below("toolbox", 0.62)];
    const RIGHT: &[Near] = &[Below("properties", 0.55)];
    match state {
        "Left" => row(key, "Plugin", Left, LEFT, 0.15),
        "Right" => row(key, "Plugin", Right, RIGHT, 0.1),
        "Top" => row(key, "Plugin", Spot::Top, &[], 0.16),
        "Bottom" => row(key, "Plugin", BottomFull, &[], 0.16),
        _ => float(key, "Plugin"),
    }
}

/// The row for `key` (unknown keys dock at the bottom).
pub fn placement(key: &str) -> Placement {
    if let Some(full_panel_id) = key.strip_prefix("addon:") {
        const ADDON_RIGHT: &[Near] = &[TabWith("properties")];
        const ADDON_BOTTOM: &[Near] = &[TabWith("output")];
        let static_key = crate::addons::intern_panel_id(key);
        let dock = crate::addons::panel_dock_for_id(full_panel_id);
        return match dock.as_deref() {
            Some("center") => row(static_key, "Addon Panel", Center, &[], 0.0),
            Some("bottom") => row(static_key, "Addon Panel", Bottom, ADDON_BOTTOM, 0.28),
            Some("left") => row(static_key, "Addon Panel", Left, &[], 0.24),
            Some("float") => float(static_key, "Addon Panel"),
            _ => row(static_key, "Addon Panel", Right, ADDON_RIGHT, 0.24),
        };
    }
    if let Some((k, state, override_key)) = crate::plugin_host::widgets_ui::slot_placement(key) {
        if let Some(pk) = override_key {
            if let Some(mut p) = PLACEMENTS.iter().copied().find(|p| p.key == pk) {
                p.key = k;
                return p;
            }
        }
        return plugin_placement(k, &state);
    }
    PLACEMENTS
        .iter()
        .copied()
        .find(|p| p.key == key)
        .unwrap_or(row("other", "Panel", Spot::Bottom, &[], 0.24))
}

impl Tab {
    /// A stable name for the panel (placement row, saved homes, app ids).
    pub fn key(&self) -> &'static str {
        match self {
            Tab::Viewport => "viewport",
            Tab::Explorer => "explorer",
            Tab::Properties => "properties",
            Tab::Output => "output",
            Tab::Drafts => "drafts",
            Tab::Bytecode => "bytecode",
            Tab::ReShade => "reshade",
            Tab::AvatarSettings => "avatar_settings",
            Tab::TerrainEditor => "terrain_editor",
            Tab::Toolbox => "toolbox",
            Tab::AssetManager => "asset_manager",
            Tab::FileSync => "file_sync",
            Tab::Assistant => "assistant",
            Tab::Generator => "material_generator",
            Tab::ControllerEmulator => "controller_emulator",
            Tab::Profiler => "microprofiler",
            Tab::Script(_) => "script",
            Tab::PlayClient(_) => "play_client",
            Tab::Plugin(n) => crate::plugin_host::widgets_ui::slot_key(*n),
            Tab::Addon(id) => crate::addons::intern_panel_tab_key(id),
        }
    }
}

/// Where a panel sat last in the main window (so it goes back there).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Home {
    /// Complete last topology, including temporarily hidden groups (reserved map entry).
    Topology(String),
    Window(String),
    /// In a tab group with these panels.
    With(Vec<String>),
    /// Alone in a group split off next to these panels' group: `first`
    /// is whether it was the left / top half, `fraction` the split's.
    Split { next_to: Vec<String>, vertical: bool, first: bool, fraction: f32 },
}

fn node_of(tree: &egui_dock::Tree<Tab>, key: &str) -> Option<NodeIndex> {
    tree.find_tab_from(|t| t.key() == key).map(|(n, _)| n)
}

fn fraction_ok(f: f32) -> f32 {
    if f.is_finite() { f.clamp(0.05, 0.95) } else { 0.5 }
}

/// Docks `tab` in the main window: scripts in the centre group, everything
/// else where it was last (`homes`) or where its `PLACEMENTS` row says;
/// never in the 3D view's group.
pub fn place(dock: &mut DockState<Tab>, tab: Tab, homes: &HashMap<String, Home>) {
    if let Some(Home::Topology(json)) = homes.get("__topology") {
        if let Ok(saved) = serde_json::from_str::<DockState<crate::layout_store::SavedTab>>(json) {
            let mut full = saved.filter_map_tabs(|t| t.to_tab());
            let visible: Vec<Tab> = dock.iter_all_tabs().map(|(_, t)| *t).collect();
            let mut projected = full.clone();
            retain_visible(&mut projected, |t| visible.contains(t));
            // Only replace the tree when it still represents the live layout.
            // A user move while another panel is hidden must never be undone.
            if full.find_tab(&tab).is_some() && topology(&projected) == topology(dock) {
                sync_fractions(&mut full, dock);
                let mut restored = full;
                retain_visible(&mut restored, |t| *t == tab || visible.contains(t));
                *dock = restored;
                if let Some(at) = dock.find_tab(&tab) {
                    let _ = dock.set_active_tab(at);
                }
                return;
            }
        }
    }
    let key = tab.key();
    let p = placement(key);
    let tree = dock.main_surface_mut();
    if tree.root_node().is_none_or(|n| n.is_empty()) {
        tree.push_to_first_leaf(tab);
        return;
    }
    let vp = node_of(tree, "viewport");
    if p.spot == Spot::Center {
        match vp {
            Some(n) => {
                tree.set_focused_node(n);
                tree.push_to_focused_leaf(tab);
            }
            None => tree.push_to_first_leaf(tab),
        }
        return;
    }
    // Where it was last.
    match homes.get(key) {
        Some(Home::With(with)) => {
            for k in with.iter().filter(|k| *k != "viewport" && *k != "script" && *k != "play_client") {
                if let Some(n) = node_of(tree, k) {
                    tree.set_focused_node(n);
                    tree.push_to_focused_leaf(tab);
                    return;
                }
            }
        }
        Some(Home::Split { next_to, vertical, first, fraction }) => {
            // Avoid splitting a second parallel side column when a same-side
            // non-pair panel (e.g., Toolbox alongside Terrain Editor) already
            // occupies this spot.
            let same_side_occupied = !vertical
                && p.spot != Spot::BottomFull
                && p.spot != Spot::Top
                && !matches!(tab, Tab::Plugin(_))
                && tree.iter().any(|n| {
                    n.get_leaf().is_some_and(|l| {
                        let tabs = l.tabs();
                        let pair = |k: &str| k == "explorer" || k == "properties";
                        !tabs.iter().any(|t| placement(t.key()).spot == Spot::Center)
                            && tabs.iter().any(|t| {
                                let q = placement(t.key());
                                q.spot == p.spot && !q.floats && !(pair(key) && pair(t.key()))
                            })
                    })
                });
            if !same_side_occupied {
                if let Some(n) = next_to.iter().find_map(|k| node_of(tree, k)) {
                    let f = fraction_ok(*fraction);
                    let new = match (vertical, first) {
                        (true, true) => tree.split_above(n, f, vec![tab]),
                        (true, false) => tree.split_below(n, f, vec![tab]),
                        (false, true) => tree.split_left(n, f, vec![tab]),
                        (false, false) => tree.split_right(n, f, vec![tab]),
                    };
                    tree.set_focused_node(new[1]);
                    return;
                }
            }
        }
        _ => {}
    }
    let generic_plugin = matches!(tab, Tab::Plugin(_))
        && !crate::plugin_host::widgets_ui::is_studio_placed_plugin_tab(&tab);
    // A generic plugin widget joins another of the same InitialDockState.
    if generic_plugin {
        let mate = tree.iter().enumerate().find_map(|(i, n)| {
            let tabs = n.get_leaf()?.tabs();
            tabs.iter()
                .any(|t| {
                    matches!(t, Tab::Plugin(_))
                        && !crate::plugin_host::widgets_ui::is_studio_placed_plugin_tab(t)
                        && *t != tab
                        && placement(t.key()).spot == p.spot
                        && !placement(t.key()).floats
                })
                .then_some(NodeIndex(i))
        });
        if let Some(n) = mate {
            tree.set_focused_node(n);
            tree.push_to_focused_leaf(tab);
            return;
        }
    }
    // Next to the panels its row names.
    for near in p.near {
        match *near {
            Near::TabWith(k) => {
                if let Some(n) = node_of(tree, k) {
                    tree.set_focused_node(n);
                    tree.push_to_focused_leaf(tab);
                    return;
                }
            }
            Near::Below(k, f) => {
                if let Some(n) = node_of(tree, k) {
                    tree.split_below(n, fraction_ok(f), vec![tab]);
                    return;
                }
            }
            Near::Above(k, f) => {
                if let Some(n) = node_of(tree, k) {
                    tree.split_above(n, fraction_ok(f), vec![tab]);
                    return;
                }
            }
            Near::RightOf(k, f) => {
                if let Some(n) = node_of(tree, k) {
                    tree.split_right(n, fraction_ok(f), vec![tab]);
                    return;
                }
            }
        }
    }
    // A group already on its side (not the 3D view's, not the Command Bar's).
    if p.spot != Spot::BottomFull && p.spot != Spot::Top && !generic_plugin {
        let side = tree.iter().enumerate().find_map(|(i, n)| {
            let tabs = n.get_leaf()?.tabs();
            let same = tabs.iter().any(|t| {
                let q = placement(t.key());
                // (Explorer and Properties stay two groups.)
                let pair = |k: &str| k == "explorer" || k == "properties";
                q.spot == p.spot && !q.floats && !(pair(key) && pair(t.key()))
            });
            let center = tabs.iter().any(|t| placement(t.key()).spot == Spot::Center);
            (same && !center).then_some(NodeIndex(i))
        });
        if let Some(n) = side {
            tree.set_focused_node(n);
            tree.push_to_focused_leaf(tab);
            return;
        }
    }
    // Its side of the 3D view. (split's fraction is the left / top child's.)
    let size = fraction_ok(p.size);
    match p.spot {
        Spot::BottomFull => {
            tree.split_below(NodeIndex::root(), 1.0 - size, vec![tab]);
        }
        Spot::Left => {
            tree.split_left(NodeIndex::root(), size, vec![tab]);
        }
        Spot::Right => {
            tree.split_right(NodeIndex::root(), 1.0 - size, vec![tab]);
        }
        Spot::Bottom | Spot::Center => {
            tree.split_below(vp.unwrap_or(NodeIndex::root()), 1.0 - size, vec![tab]);
        }
        Spot::Top => {
            tree.split_above(vp.unwrap_or(NodeIndex::root()), size, vec![tab]);
        }
    }
}

// Remove through the same collapse path as interactive closes. Batch retain
// can rebalance an empty sibling subtree differently from sequential closes.
fn retain_visible(dock: &mut DockState<Tab>, keep: impl Fn(&Tab) -> bool) {
    let removed: Vec<_> = dock.iter_all_tabs().filter(|(_, t)| !keep(t)).map(|(_, t)| *t).collect();
    for tab in removed {
        if let Some(at) = dock.find_tab(&tab) { dock.remove_tab(at); }
    }
}

/// Carry resized surviving splits into the remembered tree.
fn sync_fractions(full: &mut DockState<Tab>, live: &DockState<Tab>) {
    let visible = subtree_keys(live.main_surface(), NodeIndex::root());
    let t = full.main_surface_mut();
    for i in 0..t.len() {
        let n = NodeIndex(i);
        if !matches!(t[n], Node::Vertical(_) | Node::Horizontal(_)) { continue; }
        let keys = |tree: &egui_dock::Tree<Tab>, at| {
            let mut k = subtree_keys(tree, at);
            k.retain(|k| visible.contains(k));
            k.sort(); k
        };
        let left = keys(t, n.left());
        let right = keys(t, n.right());
        if left.is_empty() || right.is_empty() { continue; }
        for (j, node) in live.main_surface().iter().enumerate() {
            let fraction = match node { Node::Vertical(s) | Node::Horizontal(s) => s.fraction, _ => continue };
            let at = NodeIndex(j);
            if keys(live.main_surface(), at.left()) == left && keys(live.main_surface(), at.right()) == right {
                match &mut t[n] { Node::Vertical(s) | Node::Horizontal(s) => s.fraction = fraction, _ => {} }
                break;
            }
        }
    }
}

/// Stable topology for checking a projected tree against the live dock.
pub(crate) fn topology(dock: &DockState<Tab>) -> String {
    fn node(tree: &egui_dock::Tree<Tab>, n: NodeIndex) -> String {
        if n.0 >= tree.len() { return String::new(); }
        match &tree[n] {
            Node::Leaf(l) => format!("{:?}", l.tabs()),
            Node::Vertical(_) => format!("v({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Horizontal(_) => format!("h({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Empty => String::new(),
        }
    }
    node(dock.main_surface(), NodeIndex::root())
}

/// Notes where each panel in the main window sits (call every frame).
pub fn record_homes(dock: &DockState<Tab>, homes: &mut HashMap<String, Home>) {
    let keep = match homes.get("__topology") {
        Some(Home::Topology(json)) => serde_json::from_str::<DockState<crate::layout_store::SavedTab>>(json)
            .ok().is_some_and(|d| {
                d.iter_all_tabs()
                    .any(|(_, t)| t.to_tab().is_some_and(|tab| dock.find_tab(&tab).is_none()))
            }),
        _ => false,
    };
    if !keep {
        if let Ok(json) = serde_json::to_string(&crate::layout_store::saved_dock(dock)) {
            homes.insert("__topology".into(), Home::Topology(json));
        }
    }

    let tree = dock.main_surface();
    for (n, node) in tree.iter().enumerate().map(|(i, n)| (NodeIndex(i), n)) {
        let Some(leaf) = node.get_leaf() else { continue };
        let keys: Vec<&'static str> = leaf.tabs().iter().map(|t| t.key()).collect();
        for &k in &keys {
            if k == "viewport" || k == "script" || k == "play_client" {
                continue;
            }
            let others: Vec<String> = keys
                .iter()
                .filter(|o| **o != k && **o != "script" && **o != "play_client")
                .map(|o| o.to_string())
                .collect();
            let home = if !others.is_empty() {
                Home::With(others)
            } else if let Some(parent) = n.parent() {
                let sibling = if n.is_left() { parent.right() } else { parent.left() };
                let (vertical, fraction) = match &tree[parent] {
                    Node::Vertical(s) => (true, s.fraction),
                    Node::Horizontal(s) => (false, s.fraction),
                    _ => continue,
                };
                let next_to = subtree_keys(tree, sibling);
                if next_to.is_empty() {
                    continue;
                }
                Home::Split { next_to, vertical, first: n.is_left(), fraction }
            } else {
                continue;
            };
            homes.insert(k.to_string(), home);
        }
    }
}

/// The panels in a subtree, nearest the split first.
fn subtree_keys(tree: &egui_dock::Tree<Tab>, at: NodeIndex) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![at];
    while let Some(n) = stack.pop() {
        if n.0 >= tree.len() {
            continue;
        }
        match &tree[n] {
            Node::Leaf(l) => {
                for t in l.tabs() {
                    let k = t.key();
                    if k != "script" && k != "play_client" && !out.iter().any(|o| o == k) {
                        out.push(k.to_string());
                    }
                }
            }
            Node::Vertical(_) | Node::Horizontal(_) => {
                stack.push(n.right());
                stack.push(n.left());
            }
            Node::Empty => {}
        }
    }
    out
}

/// A panel window: one or more tabs out of the main window.
pub struct Popped {
    /// `output`, `output-2`, …: the app id is `rustudio-panel-<key>`.
    pub key: String,
    pub dock: DockState<Tab>,
    /// Inner size and outer position in logical pixels, as last seen
    /// (the position is None where the platform won't say: Wayland).
    pub size: [f32; 2],
    pub pos: Option<[f32; 2]>,
    /// What the window was opened with (kept fixed so egui doesn't keep
    /// moving the window to where it already is).
    open_size: [f32; 2],
    open_pos: Option<[f32; 2]>,
    /// Raise / focus it next frame.
    pub focus: bool,
    /// Hyprland: where the compositor had it (floating, monitor
    /// position, size, workspace), and the saved one still to apply once
    /// the window shows up (src/hypr.rs).
    pub wm: Option<crate::hypr::Placement>,
    pub wm_restore: Option<crate::hypr::Placement>,
    /// Frames in a row the window couldn't be shown (app.rs panel_windows
    /// docks its tabs back after mech::PANEL_WINDOW_MAX_FAILS).
    pub fails: u32,
    /// Hyprland was told this window's size and place before it opened.
    pub preplaced: bool,
    /// Optional explicit window title (used for `Tab::PlayClient` OS windows).
    pub title_override: Option<String>,
}

impl Popped {
    pub fn new(key: String, dock: DockState<Tab>, size: [f32; 2], pos: Option<[f32; 2]>) -> Self {
        let size = sane_size(size);
        let pos = pos.filter(|p| p.iter().all(|v| v.is_finite()));
        Popped { key, dock, size, pos, open_size: size, open_pos: pos, focus: false, wm: None, wm_restore: None, fails: 0, preplaced: false, title_override: None }
    }
    /// The size and place the window asks for when it opens.
    pub(crate) fn reopen_at_last_geometry(&mut self) {
        self.open_size = sane_size(self.size);
        self.open_pos = self.pos;
        self.wm_restore = self.wm.clone();
        self.preplaced = false;
        self.fails = 0;
    }

    pub fn open_size(&self) -> [f32; 2] {
        self.open_size
    }
    pub fn open_pos(&self) -> Option<[f32; 2]> {
        self.open_pos
    }
    pub fn viewport_id(&self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(("rustudio-panel", &self.key))
    }
    pub fn app_id(&self) -> String {
        format!("rustudio-panel-{}", self.key)
    }
    /// The window title: the panel it was opened for.
    pub fn title(&self) -> String {
        if let Some(t) = &self.title_override {
            return t.clone();
        }
        if let Some(t) = crate::addons::panel_title_for_tab_key(&self.key) {
            return format!("{t} — rustudio");
        }
        if let Some(t) = crate::plugin_host::widgets_ui::window_title(&self.key) {
            return t;
        }
        let base = self.key.split('-').next().unwrap_or(&self.key);
        format!("{} — rustudio", placement(base).title)
    }
    pub fn builder(&self) -> egui::ViewportBuilder {
        let mut b = egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_app_id(self.app_id())
            .with_inner_size(self.open_size)
            .with_min_inner_size([160.0, 100.0]);
        if let Some(p) = self.open_pos {
            b = b.with_position(p);
        }
        b
    }
    pub fn tabs(&self) -> Vec<Tab> {
        self.dock.iter_all_tabs().map(|(_, t)| *t).collect()
    }
    /// Notes the window's size and position (inside its viewport).
    pub fn track(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        let (inner, outer, minimized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.outer_rect, v.minimized.unwrap_or(false) || v.fullscreen.unwrap_or(false))
        });
        if minimized {
            return;
        }
        // Hyprland: put a reopened window back where it was, then keep up
        // with where the user moves it.
        let class = self.app_id();
        match self.wm_restore.take() {
            Some(p) => {
                if !crate::hypr::restore(&class, &p) {
                    self.wm_restore = Some(p);
                    ctx.request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
            None => {
                if let Some(p) = crate::hypr::seen(&class) {
                    self.wm = Some(p);
                }
            }
        }
        if let Some(r) = inner {
            let s = r.size() * zoom;
            if s.x >= 50.0 && s.y >= 50.0 {
                self.size = [s.x.round(), s.y.round()];
            }
        }
        if let Some(o) = outer {
            self.pos = Some([(o.min.x * zoom).round(), (o.min.y * zoom).round()]);
        }
    }
}

fn sane_size(s: [f32; 2]) -> [f32; 2] {
    if s.iter().all(|v| v.is_finite() && *v >= 50.0) {
        [s[0].min(8000.0), s[1].min(8000.0)]
    } else {
        [420.0, 320.0]
    }
}

/// A move between the main window and the panel windows (the tab
/// buttons and menus ask; RustudioApp does it at the end of the frame).
#[derive(Debug, Clone, PartialEq)]
pub enum DockMove {
    /// Into a new window of its own.
    PopOut(Tab),
    /// Back into the main window.
    DockBack(Tab),
    /// Into the panel window with this key.
    MoveTo(Tab, String),
    /// Every panel window's tabs back into the main window.
    DockAll,
    /// Into a floating window inside the main window (the tab's pop-out
    /// button, a rustudio choice: Studio floats it as its own OS window).
    Float(Tab),
    /// A floating window's tab back into the main dock.
    Unfloat(Tab),
}

/// Dock fractions stored in the layout's size map. Older layouts use panel keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelSize {
    /// Width fraction of the main dock area when docked on `Spot::Left` or `Spot::Right`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    /// Height fraction of the main dock area when docked on `Spot::Top` or `Spot::Bottom`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
}

impl PanelSize {
    pub fn get(&self, spot: Spot) -> Option<f32> {
        match spot {
            Spot::Left | Spot::Right => self.width,
            Spot::Top | Spot::Bottom | Spot::BottomFull => self.height,
            Spot::Center => None,
        }
    }

    pub fn set(&mut self, spot: Spot, fraction: f32) {
        let f = fraction_ok(fraction);
        match spot {
            Spot::Left | Spot::Right => self.width = Some(f),
            Spot::Top | Spot::Bottom | Spot::BottomFull => self.height = Some(f),
            Spot::Center => {}
        }
    }
}

/// Returns `(split_node, panel_branch, spot)` for the split separating `panel`
/// from the document leaf `doc` in `tree`, or `None` when `panel == doc`.
pub fn edge_split(
    tree: &egui_dock::Tree<Tab>,
    mut panel: NodeIndex,
    mut doc: NodeIndex,
) -> Option<(NodeIndex, NodeIndex, Spot)> {
    if panel == doc {
        return None;
    }
    while panel.level() > doc.level() {
        panel = panel.parent()?;
    }
    while doc.level() > panel.level() {
        doc = doc.parent()?;
    }
    while panel.parent() != doc.parent() {
        panel = panel.parent()?;
        doc = doc.parent()?;
    }
    let lca = panel.parent()?;
    let spot = match &tree[lca] {
        Node::Horizontal(_) if panel.is_left() => Spot::Left,
        Node::Horizontal(_) => Spot::Right,
        Node::Vertical(_) if panel.is_left() => Spot::Top,
        Node::Vertical(_) => Spot::Bottom,
        _ => return None,
    };
    Some((lca, panel, spot))
}

fn ancestor_axis_scale(
    tree: &egui_dock::Tree<Tab>,
    mut node: NodeIndex,
    is_horizontal: bool,
) -> f32 {
    let mut scale = 1.0_f32;
    while let Some(parent) = node.parent() {
        match &tree[parent] {
            Node::Horizontal(s) if is_horizontal => {
                scale *= if node.is_left() { s.fraction } else { 1.0 - s.fraction };
            }
            Node::Vertical(s) if !is_horizontal => {
                scale *= if node.is_left() { s.fraction } else { 1.0 - s.fraction };
            }
            _ => {}
        }
        node = parent;
    }
    scale
}

/// Measures a docked non-document panel's current edge and fraction of the main
/// dock area along that edge's axis.
pub fn measure_panel_edge_size(dock: &DockState<Tab>, tab: Tab) -> Option<(Spot, f32)> {
    if matches!(tab, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_)) {
        return None;
    }
    let (doc, _) = dock.find_main_surface_tab(&Tab::Viewport)?;
    let (panel, _) = dock.find_main_surface_tab(&tab)?;
    let tree = dock.main_surface();
    let (lca, branch, spot) = edge_split(tree, panel, doc)?;
    let is_horizontal = matches!(spot, Spot::Left | Spot::Right);
    let (lca_rect, lca_frac) = match &tree[lca] {
        Node::Horizontal(s) if is_horizontal => (s.rect, s.fraction),
        Node::Vertical(s) if !is_horizontal => (s.rect, s.fraction),
        _ => return None,
    };
    let branch_share = if branch.is_left() {
        lca_frac
    } else {
        1.0 - lca_frac
    };
    let root_rect = tree[NodeIndex::root()].rect().unwrap_or(egui::Rect::NOTHING);
    let root_extent = if is_horizontal {
        root_rect.width()
    } else {
        root_rect.height()
    };
    let lca_extent = if is_horizontal {
        lca_rect.width()
    } else {
        lca_rect.height()
    };
    let frac = if root_rect.is_positive()
        && lca_rect.is_positive()
        && root_extent > 1.0
        && lca_extent > 1.0
    {
        (lca_extent * branch_share) / root_extent
    } else {
        ancestor_axis_scale(tree, lca, is_horizontal) * branch_share
    };
    Some((spot, fraction_ok(frac)))
}

/// Resizes `tab`'s docked edge split so `tab` occupies `desired_frac` of the
/// main dock area along its edge axis, preserving opposite-side sibling widths
/// whenever layout rects are available.
pub fn apply_panel_edge_size(
    dock: &mut DockState<Tab>,
    tab: Tab,
    desired_frac: f32,
    sep_w: f32,
    extra: f32,
    pixels_per_point: f32,
) -> bool {
    if matches!(tab, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_))
        || !desired_frac.is_finite()
    {
        return false;
    }
    let Some((doc, _)) = dock.find_main_surface_tab(&Tab::Viewport) else {
        return false;
    };
    let Some((panel, _)) = dock.find_main_surface_tab(&tab) else {
        return false;
    };
    let desired_frac = fraction_ok(desired_frac);
    let tree = dock.main_surface_mut();
    let Some((lca, branch, spot)) = edge_split(tree, panel, doc) else {
        return false;
    };
    let is_horizontal = matches!(spot, Spot::Left | Spot::Right);
    let lca_rect = match &tree[lca] {
        Node::Horizontal(s) if is_horizontal => s.rect,
        Node::Vertical(s) if !is_horizontal => s.rect,
        _ => return false,
    };
    let root_rect = tree[NodeIndex::root()].rect().unwrap_or(egui::Rect::NOTHING);
    let (root_extent, lca_min, lca_max) = if is_horizontal {
        (root_rect.width(), lca_rect.min.x, lca_rect.max.x)
    } else {
        (root_rect.height(), lca_rect.min.y, lca_rect.max.y)
    };
    if root_rect.is_positive()
        && lca_rect.is_positive()
        && root_extent > 1.0
        && (lca_max - lca_min) > 1.0
    {
        let desired_extent = desired_frac * root_extent;
        let target_mid = if branch.is_left() {
            lca_min + desired_extent
        } else {
            lca_max - desired_extent
        };
        egui_dock::resize_split_preserving_siblings(
            tree,
            lca,
            is_horizontal,
            target_mid,
            sep_w,
            extra,
            pixels_per_point,
        );
        return true;
    }
    let lca_scale = ancestor_axis_scale(tree, lca, is_horizontal).max(0.05);
    let share = (desired_frac / lca_scale).clamp(0.05, 0.95);
    let new_fraction = if branch.is_left() { share } else { 1.0 - share };
    match &mut tree[lca] {
        Node::Horizontal(s) if is_horizontal => {
            s.fraction = new_fraction;
            true
        }
        Node::Vertical(s) if !is_horizontal => {
            s.fraction = new_fraction;
            true
        }
        _ => false,
    }
}

/// Returns which dock edges (`[Left, Right, Bottom, Top]`) currently contain
/// at least one non-document panel on the main surface.
pub fn occupied_edges(dock: &DockState<Tab>) -> [bool; 4] {
    let mut out = [false; 4];
    let Some((doc, _)) = dock.find_main_surface_tab(&Tab::Viewport) else {
        return out;
    };
    let tree = dock.main_surface();
    for (i, node) in tree.iter().enumerate() {
        let Some(leaf) = node.get_leaf() else { continue };
        if !leaf
            .tabs()
            .iter()
            .any(|t| !matches!(t, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_)))
        {
            continue;
        }
        if let Some((_, _, spot)) = edge_split(tree, NodeIndex(i), doc) {
            match spot {
                Spot::Left => out[0] = true,
                Spot::Right => out[1] = true,
                Spot::Bottom | Spot::BottomFull => out[2] = true,
                Spot::Top => out[3] = true,
                Spot::Center => {}
            }
        }
    }
    out
}

pub fn edge_occupied(edges: [bool; 4], spot: Spot) -> bool {
    match spot {
        Spot::Left => edges[0],
        Spot::Right => edges[1],
        Spot::Bottom | Spot::BottomFull => edges[2],
        Spot::Top => edges[3],
        Spot::Center => true,
    }
}

/// Track separator changes without treating tab switches or window resizes as drags.
#[derive(Default)]
pub struct DockSizeTracker {
    topology: String,
    leaves: Vec<(NodeIndex, Spot, f32)>,
    was_dragging_separator: bool,
}

impl DockSizeTracker {
    fn snapshot(dock: &DockState<Tab>) -> Vec<(NodeIndex, Spot, f32)> {
        let mut out = Vec::new();
        let tree = dock.main_surface();
        for (i, node) in tree.iter().enumerate() {
            let Some(leaf) = node.get_leaf() else { continue };
            let Some(&tab) = leaf.tabs().get(leaf.active.0) else { continue };
            if matches!(tab, Tab::Viewport | Tab::Script(_) | Tab::PlayClient(_)) {
                continue;
            }
            if let Some((spot, frac)) = measure_panel_edge_size(dock, tab) {
                out.push((NodeIndex(i), spot, frac));
            }
        }
        out
    }

    /// Refreshes the cached dock snapshot after programmatic layout mutations
    /// so the next frame does not mistake them for interactive user resizes.
    pub fn refresh(&mut self, dock: &DockState<Tab>) {
        self.topology = topology(dock);
        self.leaves = Self::snapshot(dock);
    }

    /// Save only user-resized edge fractions, including the final drag frame.
    pub fn sync_after_dock_ui(
        &mut self,
        dock: &DockState<Tab>,
        panels: &mut Panels,
        dragging_separator: bool,
    ) -> bool {
        let mut sizes_changed = false;
        let allow_persist = dragging_separator || self.was_dragging_separator;

        if self.leaves.is_empty() {
            for (_, spot, frac) in Self::snapshot(dock) {
                panels.seed_size(spot, frac);
            }
        } else if allow_persist && self.topology == topology(dock) {
            for (&(pn, ps, pf), (cn, cs, cf)) in self.leaves.iter().zip(Self::snapshot(dock)) {
                if pn == cn && ps == cs && (cf - pf).abs() > 1e-4 {
                    panels.set_size(cs, cf);
                    sizes_changed = true;
                }
            }
        }

        self.was_dragging_separator = dragging_separator;
        sizes_changed
    }
}

/// The popped windows and where each panel lives in the main window.
#[derive(Default)]
pub struct Panels {
    pub popped: Vec<Popped>,
    pub homes: HashMap<String, Home>,
    /// Shared edge sizes, plus panel keys from older layouts.
    pub sizes: HashMap<String, PanelSize>,
}

/// Where a tab is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Location {
    Main(TabPath),
    /// Window index, path in its dock.
    Popped(usize, TabPath),
}

impl Panels {
    fn edge_key(spot: Spot) -> &'static str {
        match spot {
            Spot::Left => "__edge:left",
            Spot::Right => "__edge:right",
            Spot::Top => "__edge:top",
            Spot::Bottom | Spot::BottomFull => "__edge:bottom",
            Spot::Center => unreachable!("documents have no edge size"),
        }
    }

    /// A saved panel width/height from an older layout is a fallback only
    /// until the user has established a shared size for that edge.
    pub fn saved_size(&self, tab: Tab, spot: Spot) -> Option<f32> {
        if spot == Spot::Center {
            return None;
        }
        self.sizes
            .get(Self::edge_key(spot))
            .or_else(|| self.sizes.get(tab.key()))
            .and_then(|s| s.get(spot))
            .filter(|f| f.is_finite())
            .map(fraction_ok)
    }

    /// Used only when opening an empty edge, never when activating a tab.
    pub fn desired_size(&self, tab: Tab, spot: Spot) -> f32 {
        self.saved_size(tab, spot)
            .unwrap_or_else(|| fraction_ok(placement(tab.key()).size))
    }

    pub fn set_size(&mut self, spot: Spot, fraction: f32) {
        if spot == Spot::Center || !fraction.is_finite() {
            return;
        }
        self.sizes
            .entry(Self::edge_key(spot).into())
            .or_default()
            .set(spot, fraction);
    }

    pub fn seed_size(&mut self, spot: Spot, fraction: f32) {
        if spot != Spot::Center && !self.sizes.contains_key(Self::edge_key(spot)) {
            self.set_size(spot, fraction);
        }
    }

    pub fn remember_windows(&mut self) {
        for saved in crate::layout_store::saved_popped(self) {
            let key = format!("__window:{}", saved.key);
            let keep = match self.homes.get(&key) {
                Some(Home::Window(json)) => serde_json::from_str::<crate::layout_store::SavedPopped>(json).ok()
                    .is_some_and(|old| old.dock.iter_all_tabs().any(|(_, t)| saved.dock.find_tab(t).is_none())),
                _ => false,
            };
            if !keep {
                if let Ok(json) = serde_json::to_string(&saved) { self.homes.insert(key, Home::Window(json)); }
            }
        }
    }

    pub fn restore_window(&mut self, main: &DockState<Tab>, tab: Tab) -> bool {
        // Single-viewport platforms (Web / iOS / Android) use native in-dock
        // floating surfaces instead of secondary OS windows.
        if cfg!(any(target_arch = "wasm32", target_os = "ios", target_os = "android")) {
            return false;
        }
        let saved = self.homes.values().find_map(|h| {
            let Home::Window(json) = h else { return None };
            let w = serde_json::from_str::<crate::layout_store::SavedPopped>(json).ok()?;
            w.dock.find_tab(&crate::layout_store::SavedTab::from_tab(&tab)?).map(|_| w)
        });
        let Some(saved) = saved else { return false };
        let mut full = saved.dock.filter_map_tabs(|t| t.to_tab());
        if let Some(w) = self.popped.iter_mut().find(|w| w.key == saved.key) {
            let visible = w.tabs();
            let mut projection = full.clone();
            retain_visible(&mut projection, |t| visible.contains(t));
            if topology(&projection) != topology(&w.dock) { return false; }
            sync_fractions(&mut full, &w.dock);
            retain_visible(&mut full, |t| *t == tab || visible.contains(t));
            w.dock = full;
            w.focus = true;
        } else {
            retain_visible(&mut full, |t| *t == tab && main.find_tab(t).is_none());
            let mut w = Popped::new(saved.key, full, saved.size, saved.pos);
            w.wm_restore = saved.wm;
            self.popped.push(w);
        }
        true
    }

    pub fn locate(&self, main: &DockState<Tab>, tab: &Tab) -> Option<Location> {
        if let Some(p) = main.find_tab(tab) {
            return Some(Location::Main(p));
        }
        self.popped
            .iter()
            .enumerate()
            .find_map(|(i, w)| w.dock.find_tab(tab).map(|p| Location::Popped(i, p)))
    }

    /// A key not used by another window: `output`, `output-2`, ….
    pub fn free_key(&self, base: &str) -> String {
        let used = |k: &str| self.popped.iter().any(|w| w.key == k);
        if !used(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base}-{n}")).find(|k| !used(k)).unwrap()
    }

    /// Takes a tab out of wherever it is (dropping a window left empty).
    pub fn take(&mut self, main: &mut DockState<Tab>, tab: &Tab) -> Option<Tab> {
        self.remember_windows();
        match self.locate(main, tab)? {
            Location::Main(p) => main.remove_tab(p),
            Location::Popped(i, p) => {
                let t = self.popped[i].dock.remove_tab(p);
                if self.popped[i].dock.iter_all_tabs().next().is_none() {
                    self.popped.remove(i);
                }
                t
            }
        }
    }

    /// Opens `tab` in a new panel window.
    pub fn pop_out(&mut self, tab: Tab, size: [f32; 2], pos: Option<[f32; 2]>) -> usize {
        let key = self.free_key(tab.key());
        self.popped.push(Popped::new(key, DockState::new(vec![tab]), size, pos));
        self.popped.len() - 1
    }

    /// Docks every tab of window `i` back into the main window.
    pub fn dock_back_window(&mut self, main: &mut DockState<Tab>, i: usize) {
        if i >= self.popped.len() {
            return;
        }
        let w = self.popped.remove(i);
        self.homes.remove(&format!("__window:{}", w.key));
        for t in w.tabs() {
            if main.find_tab(&t).is_none() {
                place(main, t, &self.homes);
            }
        }
    }

    /// Does one move. `size` / `pos`: a new window's (logical pixels).
    pub fn apply(&mut self, main: &mut DockState<Tab>, mv: DockMove, size: [f32; 2], pos: Option<[f32; 2]>) {
        // Explicit docking/moving supersedes remembered hidden-window placement.
        self.homes.retain(|_, h| !matches!(h, Home::Window(_)));
        match mv {
            DockMove::DockAll => {
                while !self.popped.is_empty() {
                    self.dock_back_window(main, 0);
                }
            }
            DockMove::PopOut(tab) => {
                if tab == Tab::Viewport {
                    return;
                }
                // Already alone in a window: just raise it.
                if let Some(Location::Popped(i, _)) = self.locate(main, &tab) {
                    if self.popped[i].dock.iter_all_tabs().count() == 1 {
                        self.popped[i].focus = true;
                        return;
                    }
                }
                if let Some(t) = self.take(main, &tab) {
                    self.pop_out(t, size, pos);
                }
            }
            DockMove::DockBack(tab) => {
                if let Some(Location::Popped(..)) = self.locate(main, &tab) {
                    if let Some(t) = self.take(main, &tab) {
                        place(main, t, &self.homes);
                    }
                }
            }
            // (RustudioApp floats and unfloats with the tab's on-screen rect.)
            DockMove::Float(_) | DockMove::Unfloat(_) => {}
            DockMove::MoveTo(tab, key) => {
                let Some(dest) = self.popped.iter().position(|w| w.key == key) else { return };
                if let Some(Location::Popped(i, _)) = self.locate(main, &tab) {
                    if i == dest {
                        return;
                    }
                }
                if tab == Tab::Viewport {
                    return;
                }
                let dest_key = self.popped[dest].key.clone();
                if let Some(t) = self.take(main, &tab) {
                    // `take` may have dropped an emptied window before it.
                    if let Some(w) = self.popped.iter_mut().find(|w| w.key == dest_key) {
                        w.dock.push_to_first_leaf(t);
                        w.focus = true;
                    }
                }
            }
        }
        self.homes.retain(|_, h| !matches!(h, Home::Window(_)));
    }

    /// Turns egui_dock's floating windows (a tab dragged out of a dock) in
    /// `dock` into panel windows. `origin`: the dock window's top-left on
    /// the screen, when known, to open each where it was dropped.
    pub fn adopt_floating(&mut self, dock: &mut DockState<Tab>, origin: Option<egui::Pos2>, zoom: f32) {
        let floating: Vec<SurfaceIndex> = dock
            .iter_surfaces_indexed()
            .filter(|(i, s)| !i.is_main() && !s.is_empty())
            .map(|(i, _)| i)
            .collect();
        for idx in floating.into_iter().rev() {
            let rect = dock.get_window_state(idx).and_then(|w| w.rect_or_next());
            let only_plugins = {
                let v: Vec<Tab> = dock[idx].tabs().copied().collect();
                !v.is_empty() && v.iter().all(|t| matches!(t, Tab::Plugin(_)))
            };
            if only_plugins {
                continue;
            }
            let Some(surface) = dock.remove_surface(idx) else { continue };
            let Some(tree) = surface.node_tree() else { continue };
            let mut tabs: Vec<Tab> = tree.tabs().copied().collect();

            // The 3D view never leaves the main window.
            if let Some(i) = tabs.iter().position(|t| *t == Tab::Viewport) {
                tabs.remove(i);
                place(dock, Tab::Viewport, &self.homes);
            }
            let Some(first) = tabs.first().copied() else { continue };
            let mut new = DockState::new(vec![]);
            *new.main_surface_mut() = tree.clone();
            new.retain_tabs(|t| *t != Tab::Viewport);
            let size = rect
                .filter(|r| r.is_finite() && r.width() > 50.0)
                .map(|r| [r.width() * zoom, r.height() * zoom])
                .unwrap_or([420.0, 320.0]);
            let pos = match (origin, rect) {
                (Some(o), Some(r)) if r.is_finite() => Some([(o.x + r.min.x) * zoom, (o.y + r.min.y) * zoom]),
                _ => None,
            };
            let key = self.free_key(first.key());
            self.popped.push(Popped::new(key, new, size, pos));
        }
    }

    /// Every tab in a panel window.
    pub fn popped_tabs(&self) -> impl Iterator<Item = Tab> + '_ {
        self.popped.iter().flat_map(|w| w.dock.iter_all_tabs().map(|(_, t)| *t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::default_dock;

    fn leaf_with_viewport(dock: &DockState<Tab>) -> Vec<Tab> {
        let (n, _) = dock.main_surface().find_tab(&Tab::Viewport).unwrap();
        dock.main_surface()[n].tabs().unwrap().to_vec()
    }

    fn remove(dock: &mut DockState<Tab>, t: Tab) {
        let p = dock.find_tab(&t).unwrap();
        dock.remove_tab(p);
    }

    #[test]
    fn hidden_floating_tabs_restore_window_and_order() {
        let mut p = Panels::default();
        let mut main = default_dock();
        p.apply(&mut main, DockMove::PopOut(Tab::Explorer), [510.0, 420.0], Some([60.0, 80.0]));
        p.apply(&mut main, DockMove::MoveTo(Tab::Properties, "explorer".into()), [1.0, 1.0], None);
        p.remember_windows();
        p.take(&mut main, &Tab::Explorer);
        p.take(&mut main, &Tab::Properties);
        assert!(p.popped.is_empty());
        assert!(p.restore_window(&main, Tab::Properties));
        assert!(p.restore_window(&main, Tab::Explorer));
        assert_eq!(p.popped[0].tabs(), vec![Tab::Explorer, Tab::Properties]);
        assert_eq!(p.popped[0].size, [510.0, 420.0]);
        assert_eq!(p.popped[0].pos, Some([60.0, 80.0]));
    }

    #[test]
    fn hidden_topology_survives_both_orders_and_persistence() {
        for custom in 0..3 {
            for reverse in [false, true] {
                let mut dock = default_dock();
                if custom == 1 {
                    remove(&mut dock, Tab::Explorer);
                    remove(&mut dock, Tab::Properties);
                    let children = dock.main_surface_mut().split_left(NodeIndex::root(), 0.31, vec![Tab::Properties]);
                    dock.main_surface_mut().split_below(children[1], 0.72, vec![Tab::Explorer]);
                } else if custom == 2 {
                    remove(&mut dock, Tab::Properties);
                    let (n, _) = dock.main_surface().find_tab(&Tab::Explorer).unwrap();
                    dock.main_surface_mut()[n].append_tab(Tab::Properties);
                }
                let fractions = |d: &DockState<Tab>| d.main_surface().iter().filter_map(|n| match n {
                    Node::Vertical(s) | Node::Horizontal(s) => Some(s.fraction), _ => None
                }).collect::<Vec<_>>();
                let expected_fractions = fractions(&dock);
                let expected = topology(&dock);
                let mut homes = HashMap::new();
                record_homes(&dock, &mut homes);
                remove(&mut dock, Tab::Explorer);
                record_homes(&dock, &mut homes);
                remove(&mut dock, Tab::Properties);
                record_homes(&dock, &mut homes);
                homes = serde_json::from_str(&serde_json::to_string(&homes).unwrap()).unwrap();
                let order = if reverse { [Tab::Properties, Tab::Explorer] } else { [Tab::Explorer, Tab::Properties] };
                for tab in order {
                    place(&mut dock, tab, &homes);
                    record_homes(&dock, &mut homes);
                }
                assert_eq!(topology(&dock), expected, "custom={custom}, reverse={reverse}");
                assert_eq!(fractions(&dock), expected_fractions);
                remove(&mut dock, Tab::Explorer);
                record_homes(&dock, &mut homes);
                place(&mut dock, Tab::Explorer, &homes);
                assert_eq!(topology(&dock), expected);
            }
        }
    }

    /// The default layout: Explorer right, Properties under it, Output under the 3D view.
    #[test]
    fn default_dock_from_table() {
        let dock = default_dock();
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
        let t = dock.main_surface();
        let (vp, _) = t.find_tab(&Tab::Viewport).unwrap();
        let (ex, _) = t.find_tab(&Tab::Explorer).unwrap();
        let (pr, _) = t.find_tab(&Tab::Properties).unwrap();
        let (out, _) = t.find_tab(&Tab::Output).unwrap();
        // Explorer above Properties, same column.
        assert_eq!(ex.parent(), pr.parent());
        assert!(ex.is_left());
        // Output under the 3D view.
        assert_eq!(vp.parent(), out.parent());
        assert!(matches!(t[vp.parent().unwrap()], Node::Vertical(_)));
        // The right column is right of everything.
        assert!(matches!(t[NodeIndex::root()], Node::Horizontal(_)));
    }

    /// Panels never open in the 3D view's tab group; scripts do.
    #[test]
    fn new_panels_avoid_the_game_view() {
        let homes = HashMap::new();
        let mut dock = DockState::new(vec![Tab::Viewport]);
        for t in [Tab::Output, Tab::Explorer, Tab::Properties, Tab::TerrainEditor, Tab::AvatarSettings] {
            place(&mut dock, t, &homes);
            assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport], "{t:?} opened over the 3D view");
        }
        place(&mut dock, Tab::Script(rbx_dom_weak::types::Ref::new()), &homes);
        assert_eq!(leaf_with_viewport(&dock).len(), 2, "scripts open next to the 3D view");
        // Avatar Settings joins Output's group; the Terrain Editor is left of everything.
        let t = dock.main_surface();
        assert_eq!(t.find_tab(&Tab::AvatarSettings).unwrap().0, t.find_tab(&Tab::Output).unwrap().0);
        let (te, _) = t.find_tab(&Tab::TerrainEditor).unwrap();
        assert_eq!(te, NodeIndex::root().left());
    }

    /// Closing a panel and opening it again puts it back where it was.
    #[test]
    fn reopen_goes_home() {
        let mut homes = HashMap::new();
        let mut dock = default_dock();
        // Output dragged into Explorer's group.
        remove(&mut dock, Tab::Output);
        let (ex, _) = dock.main_surface().find_tab(&Tab::Explorer).unwrap();
        dock.main_surface_mut()[ex].append_tab(Tab::Output);
        record_homes(&dock, &mut homes);
        remove(&mut dock, Tab::Output);
        place(&mut dock, Tab::Output, &homes);
        let t = dock.main_surface();
        assert_eq!(t.find_tab(&Tab::Output).unwrap().0, t.find_tab(&Tab::Explorer).unwrap().0);

        // Alone under the 3D view at 70 %: back at the same split.
        let mut homes = HashMap::new();
        let mut dock = DockState::new(vec![Tab::Viewport]);
        dock.main_surface_mut().split_below(NodeIndex::root(), 0.7, vec![Tab::Output]);
        record_homes(&dock, &mut homes);
        assert_eq!(
            homes.get("output"),
            Some(&Home::Split { next_to: vec!["viewport".into()], vertical: true, first: false, fraction: 0.7 })
        );
        remove(&mut dock, Tab::Output);
        place(&mut dock, Tab::Output, &homes);
        let t = dock.main_surface();
        let (out, _) = t.find_tab(&Tab::Output).unwrap();
        let parent = out.parent().unwrap();
        match &t[parent] {
            Node::Vertical(s) => assert!((s.fraction - 0.7).abs() < 1e-6),
            n => panic!("not a vertical split: {n:?}"),
        }
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// A home "with the 3D view" is never used (that's how panels ended
    /// up over the game).
    #[test]
    fn home_with_viewport_ignored() {
        let mut homes = HashMap::new();
        homes.insert("output".to_string(), Home::With(vec!["viewport".into()]));
        let mut dock = DockState::new(vec![Tab::Viewport]);
        place(&mut dock, Tab::Output, &homes);
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// Pop out, move another tab into the same window, dock back, close.
    #[test]
    fn pop_out_and_back() {
        let mut p = Panels::default();
        let mut dock = default_dock();
        record_homes(&dock, &mut p.homes);
        p.apply(&mut dock, DockMove::PopOut(Tab::Output), [500.0, 300.0], Some([1920.0, 40.0]));
        assert!(dock.find_tab(&Tab::Output).is_none());
        assert_eq!(p.popped.len(), 1);
        assert_eq!(p.popped[0].key, "output");
        assert_eq!(p.popped[0].app_id(), "rustudio-panel-output");
        assert_eq!(p.popped[0].pos, Some([1920.0, 40.0]));
        // The 3D view stays.
        p.apply(&mut dock, DockMove::PopOut(Tab::Viewport), [500.0, 300.0], None);
        assert!(dock.find_tab(&Tab::Viewport).is_some());
        assert_eq!(p.popped.len(), 1);
        // Properties joins Output's window.
        p.apply(&mut dock, DockMove::MoveTo(Tab::Properties, "output".into()), [1.0, 1.0], None);
        assert_eq!(p.popped[0].tabs(), vec![Tab::Output, Tab::Properties]);
        // Properties back in: under the Explorer again.
        p.apply(&mut dock, DockMove::DockBack(Tab::Properties), [1.0, 1.0], None);
        let t = dock.main_surface();
        let (ex, _) = t.find_tab(&Tab::Explorer).unwrap();
        let (pr, _) = t.find_tab(&Tab::Properties).unwrap();
        assert_eq!(ex.parent(), pr.parent());
        // Closing the window docks Output back under the 3D view.
        p.dock_back_window(&mut dock, 0);
        assert!(p.popped.is_empty());
        let t = dock.main_surface();
        let (vp, _) = t.find_tab(&Tab::Viewport).unwrap();
        let (out, _) = t.find_tab(&Tab::Output).unwrap();
        assert_eq!(vp.parent(), out.parent());
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// A tab dragged out of the dock (egui_dock's floating window) becomes a panel window.
    #[test]
    fn dragged_out_becomes_window() {
        let mut p = Panels::default();
        let mut dock = default_dock();
        let at = dock.find_tab(&Tab::Output).unwrap();
        dock.detach_tab(at, egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(400.0, 200.0)));
        p.adopt_floating(&mut dock, Some(egui::pos2(10.0, 20.0)), 1.0);
        assert_eq!(dock.iter_surfaces_indexed().filter(|(i, s)| !i.is_main() && !s.is_empty()).count(), 0);
        assert_eq!(p.popped.len(), 1);
        assert_eq!(p.popped[0].tabs(), vec![Tab::Output]);
        assert_eq!(p.popped[0].pos, Some([110.0, 70.0]));
        // egui_dock opens a tab dragged off the main dock at 80 % of its group.
        assert_eq!(p.popped[0].size, [320.0, 160.0]);
    }

    #[test]
    fn keys_unique() {
        let mut p = Panels::default();
        p.pop_out(Tab::Script(rbx_dom_weak::types::Ref::new()), [400.0, 300.0], None);
        p.pop_out(Tab::Script(rbx_dom_weak::types::Ref::new()), [400.0, 300.0], None);
        assert_eq!(p.popped[0].key, "script");
        assert_eq!(p.popped[1].key, "script-2");
        assert_eq!(p.popped[1].title(), "Script — rustudio");
    }
}

/// Script and PlayClient tabs belong to the replaced document; preserve all tool topology.
pub fn close_document_tabs(dock: &mut DockState<Tab>, panels: &mut Panels) {
    retain_visible(dock, |t| !matches!(t, Tab::Script(_) | Tab::PlayClient(_)));
    for window in &mut panels.popped {
        retain_visible(&mut window.dock, |t| !matches!(t, Tab::Script(_) | Tab::PlayClient(_)));
    }
    panels.popped.retain(|w| w.dock.iter_all_tabs().next().is_some());
}

#[test]
fn document_close_removes_scripts_preserving_tools() {
    let script = Tab::Script(rbx_dom_weak::types::Ref::new());
    let mut dock = DockState::new(vec![Tab::Viewport, script, Tab::Output]);
    let mut panels = Panels::default();
    panels.pop_out(script, [420.0, 520.0], None);
    close_document_tabs(&mut dock, &mut panels);
    assert!(dock.find_tab(&script).is_none());
    assert!(panels.popped.is_empty());
    assert!(dock.find_tab(&Tab::Viewport).is_some());
    assert!(dock.find_tab(&Tab::Output).is_some());
    place(&mut dock, script, &panels.homes);
    assert!(dock.find_tab(&script).is_some());
}

#[test]
fn detached_floating_panel_drags_only_from_top_bar_not_blank_body() {
    use egui::{Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, pos2, vec2};
    use egui_dock::{DockArea, SurfaceIndex, TabViewer};

    struct DummyViewer;
    impl TabViewer for DummyViewer {
        type Tab = Tab;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(format!("{tab:?}"))
        }
        fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
            format!("{tab:?}").into()
        }
        fn ui(&mut self, ui: &mut egui::Ui, _tab: &mut Self::Tab) {
            ui.allocate_space(ui.available_size());
        }
    }

    let mut dock = DockState::new(vec![Tab::Viewport]);
    let surf: SurfaceIndex = dock.add_window(vec![Tab::TerrainEditor, Tab::Toolbox]);
    dock.get_window_state_mut(surf)
        .unwrap()
        .set_position(pos2(120.0, 120.0));
    dock.get_window_state_mut(surf)
        .unwrap()
        .set_size(vec2(340.0, 260.0));

    let ctx = egui::Context::default();
    let run = |dock: &mut DockState<Tab>, events: Vec<Event>| {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                DockArea::new(dock).show_inside(ui, &mut DummyViewer);
            });
        });
        out.textures_delta.clear();
    };
    let win_rect = |ctx: &egui::Context| -> Rect {
        ctx.memory(|mem| mem.area_rect(Id::from(format!("window {surf:?}"))))
            .expect("floating window area rect")
    };

    run(&mut dock, vec![]);
    run(&mut dock, vec![]);
    let before = win_rect(&ctx);

    // Dragging blank space in the panel body must NOT move the floating window.
    let body_start = pos2(before.center().x, before.center().y + 30.0);
    let body_end = body_start + vec2(90.0, 70.0);
    run(
        &mut dock,
        vec![
            Event::PointerMoved(body_start),
            Event::PointerButton {
                pos: body_start,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, vec![Event::PointerMoved(body_end)]);
    run(
        &mut dock,
        vec![
            Event::PointerMoved(body_end),
            Event::PointerButton {
                pos: body_end,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, vec![]);
    let after_body = win_rect(&ctx);
    assert!(
        (after_body.min - before.min).length() < 1.0,
        "dragging blank panel body must not move window: before={before:?} after={after_body:?}"
    );

    // Dragging the empty top tab bar strip MUST move the floating window.
    let bar_start = pos2(before.right() - 50.0, before.top() + 14.0);
    let bar_end = bar_start + vec2(80.0, 50.0);
    run(
        &mut dock,
        vec![
            Event::PointerMoved(bar_start),
            Event::PointerButton {
                pos: bar_start,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, vec![Event::PointerMoved(bar_end)]);
    run(
        &mut dock,
        vec![
            Event::PointerMoved(bar_end),
            Event::PointerButton {
                pos: bar_end,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, vec![]);
    let after_bar = win_rect(&ctx);
    let delta = after_bar.min - before.min;
    assert!(
        (delta.x - 80.0).abs() < 4.0 && (delta.y - 50.0).abs() < 4.0,
        "dragging top bar must move floating window by ~(80, 50): delta={delta:?} before={before:?} after={after_bar:?}"
    );
}

#[test]
fn dragging_toolbox_divider_does_not_resize_right_sidebar_and_publishes_notch_hits() {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, pos2};
    use egui_dock::{DockArea, TabViewer};

    struct InspectViewer {
        vp_rect: Option<Rect>,
        notch_hit_in_leaf: bool,
        center_hit_in_leaf: bool,
        dragging_seen_in_leaf: bool,
    }
    impl TabViewer for InspectViewer {
        type Tab = Tab;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(format!("{tab:?}"))
        }
        fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
            format!("{tab:?}").into()
        }
        fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Self::Tab) {
            if *tab == Tab::Viewport {
                let r = ui.max_rect();
                self.vp_rect = Some(r);
                // The full-height Toolbox|Center separator is centered vertically at y = 360.0
                // (inside Viewport); its 32×52dp touch grab notch overhangs +16dp from the
                // separator center into Viewport.
                self.notch_hit_in_leaf =
                    egui_dock::point_hits_separator(ui.ctx(), pos2(r.min.x + 6.0, 360.0));
                self.center_hit_in_leaf = egui_dock::point_hits_separator(ui.ctx(), r.center());
                self.dragging_seen_in_leaf |= egui_dock::is_dragging_separator(ui.ctx());
            }
            ui.allocate_space(ui.available_size());
        }
    }

    let mut dock = crate::app::default_dock();
    let ctx = egui::Context::default();
    let mut viewer = InspectViewer {
        vp_rect: None,
        notch_hit_in_leaf: false,
        center_hit_in_leaf: false,
        dragging_seen_in_leaf: false,
    };

    let run = |dock: &mut DockState<Tab>, viewer: &mut InspectViewer, events: Vec<Event>| {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let mut style = egui_dock::Style::from_egui(ui.style().as_ref());
                style.separator.width = 4.0;
                style.separator.extra_interact_width = 5.0;
                DockArea::new(dock).style(style).show_inside(ui, viewer);
            });
        });
        out.textures_delta.clear();
    };

    run(&mut dock, &mut viewer, vec![]);
    run(&mut dock, &mut viewer, vec![]);

    let tab_rect = |dock: &DockState<Tab>, tab: Tab| -> Rect {
        let loc = dock.find_tab(&tab).expect("tab present");
        dock[loc.node_path()].rect().expect("tab leaf has rect")
    };
    let tb_before = tab_rect(&dock, Tab::Toolbox);
    let vp_before = tab_rect(&dock, Tab::Viewport);
    let exp_before = tab_rect(&dock, Tab::Explorer);

    assert!(
        viewer.notch_hit_in_leaf,
        "separator notch overhanging into Viewport must be detectable during Viewport leaf render"
    );
    assert!(
        !viewer.center_hit_in_leaf,
        "Viewport center must not hit a dock separator"
    );

    // Grab the left separator via its overhanging notch (+6dp inside Viewport) and drag +120px right.
    let grab = pos2(vp_before.min.x + 6.0, tb_before.center().y);
    let mid = pos2(grab.x + 60.0, grab.y);
    let end = pos2(grab.x + 120.0, grab.y);
    run(
        &mut dock,
        &mut viewer,
        vec![
            Event::PointerMoved(grab),
            Event::PointerButton {
                pos: grab,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, &mut viewer, vec![Event::PointerMoved(mid)]);
    run(&mut dock, &mut viewer, vec![Event::PointerMoved(end)]);
    run(
        &mut dock,
        &mut viewer,
        vec![
            Event::PointerMoved(end),
            Event::PointerButton {
                pos: end,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, &mut viewer, vec![]);

    let tb_after = tab_rect(&dock, Tab::Toolbox);
    let vp_after = tab_rect(&dock, Tab::Viewport);
    let exp_after = tab_rect(&dock, Tab::Explorer);

    assert!(
        viewer.dragging_seen_in_leaf,
        "dragging a dock separator must report is_dragging_separator(ctx) to leaf views"
    );
    assert!(
        (tb_after.width() - (tb_before.width() + 120.0)).abs() <= 4.0,
        "Toolbox should grow by ~120px: before={} after={}",
        tb_before.width(),
        tb_after.width()
    );
    assert!(
        (vp_after.width() - (vp_before.width() - 120.0)).abs() <= 4.0,
        "Viewport should shrink by ~120px: before={} after={}",
        vp_before.width(),
        vp_after.width()
    );
    assert!(
        (exp_after.width() - exp_before.width()).abs() <= 2.0,
        "Explorer/Properties right sidebar must stay fixed when resizing Toolbox: before={} after={}",
        exp_before.width(),
        exp_after.width()
    );

    // Drag Toolbox back left by -100px: Explorer must STILL stay fixed.
    let grab2 = pos2(vp_after.min.x + 6.0, tb_after.center().y);
    let end2 = pos2(grab2.x - 100.0, grab2.y);
    run(
        &mut dock,
        &mut viewer,
        vec![
            Event::PointerMoved(grab2),
            Event::PointerButton {
                pos: grab2,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, &mut viewer, vec![Event::PointerMoved(end2)]);
    run(
        &mut dock,
        &mut viewer,
        vec![
            Event::PointerMoved(end2),
            Event::PointerButton {
                pos: end2,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut dock, &mut viewer, vec![]);

    let exp_after_back = tab_rect(&dock, Tab::Explorer);
    assert!(
        (exp_after_back.width() - exp_before.width()).abs() <= 2.0,
        "Explorer/Properties right sidebar must stay fixed on reverse drag: before={} after={}",
        exp_before.width(),
        exp_after_back.width()
    );
}

#[test]
fn nested_left_and_vertical_splits_preserve_non_adjacent_panes() {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, pos2};
    use egui_dock::{DockArea, NodeIndex, TabViewer};

    struct SimpleViewer;
    impl TabViewer for SimpleViewer {
        type Tab = Tab;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(format!("{tab:?}"))
        }
        fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
            format!("{tab:?}").into()
        }
        fn ui(&mut self, ui: &mut egui::Ui, _tab: &mut Self::Tab) {
            ui.allocate_space(ui.available_size());
        }
    }

    let drag_divider = |dock: &mut DockState<Tab>, start: Pos2, end: Pos2| {
        let ctx = egui::Context::default();
        let run = |dock: &mut DockState<Tab>, events: Vec<Event>| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut style = egui_dock::Style::from_egui(ui.style().as_ref());
                    style.separator.width = 4.0;
                    style.separator.extra_interact_width = 5.0;
                    DockArea::new(dock).style(style).show_inside(ui, &mut SimpleViewer);
                });
            });
            out.textures_delta.clear();
        };
        run(dock, vec![]);
        run(dock, vec![]);
        run(
            dock,
            vec![
                Event::PointerMoved(start),
                Event::PointerButton {
                    pos: start,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run(dock, vec![Event::PointerMoved(end)]);
        run(
            dock,
            vec![
                Event::PointerMoved(end),
                Event::PointerButton {
                    pos: end,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        run(dock, vec![]);
    };
    let tab_rect = |dock: &DockState<Tab>, tab: Tab| -> Rect {
        let loc = dock.find_tab(&tab).expect("tab present");
        dock[loc.node_path()].rect().expect("tab leaf has rect")
    };

    // 1. Horizontal(Horizontal(Toolbox, Viewport), Explorer): dragging Viewport|Explorer keeps Toolbox fixed.
    let mut h_dock = DockState::new(vec![Tab::Viewport]);
    let _ = h_dock.main_surface_mut().split_left(NodeIndex::root(), 0.35, vec![Tab::Toolbox]);
    let _ = h_dock.main_surface_mut().split_right(NodeIndex::root(), 0.72, vec![Tab::Explorer]);
    drag_divider(&mut h_dock, pos2(0.0, 0.0), pos2(0.0, 0.0)); // layout once
    let tb_before = tab_rect(&h_dock, Tab::Toolbox);
    let exp_before = tab_rect(&h_dock, Tab::Explorer);
    let h_grab = pos2(exp_before.min.x - 2.0, exp_before.center().y);
    drag_divider(&mut h_dock, h_grab, pos2(h_grab.x - 100.0, h_grab.y));
    let tb_after = tab_rect(&h_dock, Tab::Toolbox);
    let exp_after = tab_rect(&h_dock, Tab::Explorer);
    assert!(
        (exp_after.width() - (exp_before.width() + 100.0)).abs() <= 4.0,
        "Explorer should grow by ~100px: before={} after={}",
        exp_before.width(),
        exp_after.width()
    );
    assert!(
        (tb_after.width() - tb_before.width()).abs() <= 2.0,
        "Toolbox must stay fixed when dragging right divider: before={} after={}",
        tb_before.width(),
        tb_after.width()
    );

    // 2. Vertical(Toolbox, Vertical(Viewport, Output)): dragging Toolbox|Viewport keeps Output fixed.
    let mut v_dock = DockState::new(vec![Tab::Viewport]);
    let _ = v_dock.main_surface_mut().split_below(NodeIndex::root(), 0.65, vec![Tab::Output]);
    let _ = v_dock.main_surface_mut().split_above(NodeIndex::root(), 0.30, vec![Tab::Toolbox]);
    drag_divider(&mut v_dock, pos2(0.0, 0.0), pos2(0.0, 0.0));
    let tb_v_before = tab_rect(&v_dock, Tab::Toolbox);
    let out_before = tab_rect(&v_dock, Tab::Output);
    let v_grab = pos2(tb_v_before.center().x, tb_v_before.max.y + 2.0);
    drag_divider(&mut v_dock, v_grab, pos2(v_grab.x, v_grab.y + 80.0));
    let tb_v_after = tab_rect(&v_dock, Tab::Toolbox);
    let out_after = tab_rect(&v_dock, Tab::Output);
    assert!(
        (tb_v_after.height() - (tb_v_before.height() + 80.0)).abs() <= 4.0,
        "Top pane should grow by ~80px: before={} after={}",
        tb_v_before.height(),
        tb_v_after.height()
    );
    assert!(
        (out_after.height() - out_before.height()).abs() <= 2.0,
        "Bottom Output pane must stay fixed when dragging top divider: before={} after={}",
        out_before.height(),
        out_after.height()
    );
}

#[test]
fn dock_size_follows_the_edge_not_the_active_tab() {
    let mut panels = Panels::default();
    for (spot, size) in [
        (Spot::Left, 0.18), (Spot::Right, 0.31), (Spot::Top, 0.23), (Spot::Bottom, 0.35),
    ] {
        let mut dock = DockState::new(vec![Tab::Viewport]);
        let tabs = vec![Tab::Explorer, Tab::Assistant, Tab::FileSync];
        let tree = dock.main_surface_mut();
        let root = NodeIndex::root();
        let [_, side] = match spot {
            Spot::Left => tree.split_left(root, 0.20, tabs),
            Spot::Right => tree.split_right(root, 0.80, tabs),
            Spot::Top => tree.split_above(root, 0.20, tabs),
            Spot::Bottom => tree.split_below(root, 0.80, tabs),
            _ => unreachable!(),
        };
        let mut tracker = DockSizeTracker::default();
        assert!(!tracker.sync_after_dock_ui(&dock, &mut panels, false));
        let resize = |dock: &mut DockState<Tab>, fraction| {
            let split = match &mut dock.main_surface_mut()[root] {
                Node::Horizontal(s) | Node::Vertical(s) => s,
                _ => unreachable!(),
            };
            split.fraction = if side.is_left() { fraction } else { 1.0 - fraction };
        };
        tracker.refresh(&dock);
        resize(&mut dock, 0.25);
        assert!(!tracker.sync_after_dock_ui(&dock, &mut panels, false));
        assert!((panels.saved_size(Tab::Explorer, spot).unwrap() - 0.20).abs() < 1e-4);
        tracker.refresh(&dock);
        resize(&mut dock, size);
        assert!(tracker.sync_after_dock_ui(&dock, &mut panels, true));
        for tab in [Tab::Assistant, Tab::FileSync, Tab::Explorer] {
            tracker.refresh(&dock);
            let at = dock.find_tab(&tab).unwrap();
            let _ = dock.set_active_tab(at);
            assert!(!tracker.sync_after_dock_ui(&dock, &mut panels, false));
            let (_, current) = measure_panel_edge_size(&dock, tab).unwrap();
            assert!((current - size).abs() < 1e-4);
            assert!((panels.desired_size(tab, spot) - size).abs() < 1e-4);
        }
    }
    assert!((panels.desired_size(Tab::Assistant, Spot::Left) - 0.18).abs() < 1e-4);
    assert!((panels.desired_size(Tab::Assistant, Spot::Top) - 0.23).abs() < 1e-4);
}

#[test]
fn desktop_separator_hits_only_the_line_and_touch_drag_does_not_jump() {
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, TouchDeviceId, TouchId, TouchPhase};
    use egui_dock::{DockArea, TabViewer};

    struct SimpleViewer;
    impl TabViewer for SimpleViewer {
        type Tab = Tab;
        fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
            egui::Id::new(tab.key())
        }
        fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
            tab.key().into()
        }
        fn ui(&mut self, _ui: &mut egui::Ui, _tab: &mut Self::Tab) {}
    }

    let mut dock = DockState::new(vec![Tab::Viewport]);
    let _ = dock
        .main_surface_mut()
        .split_right(NodeIndex::root(), 0.65, vec![Tab::Properties]);
    let ctx = egui::Context::default();

    let run = |dock: &mut DockState<Tab>, events: Vec<Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 500.0))),
            events,
            ..Default::default()
        };
        let mut hit = false;
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let mut style = rustudio_engine::theme::dock_style(ui.style());
                    style.separator.extra = 175.0;
                    DockArea::new(dock)
                        .style(style)
                        .show_inside(ui, &mut SimpleViewer);
                    if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                        hit = egui_dock::point_hits_separator(&ctx, pos);
                    }
                });
        });
        out.textures_delta.clear();
        (hit, out.platform_output.cursor_icon)
    };

    let sep_mid = |dock: &DockState<Tab>| -> f32 {
        match &dock.main_surface()[NodeIndex::root()] {
            Node::Horizontal(s) => s.rect.min.x + s.rect.width() * s.fraction,
            other => panic!("expected horizontal root, got {other:?}"),
        }
    };

    let desktop = rustudio_core::rustudio_settings::override_ui_mode_for_thread(None, Some(false));
    run(&mut dock, vec![]);
    for x in [638.0, 662.0, 650.0] {
        let pos = Pos2::new(x, 250.0);
        let (hit, cursor) = run(&mut dock, vec![Event::PointerMoved(pos)]);
        assert_eq!(hit, x == 650.0);
        assert_eq!(cursor == egui::CursorIcon::ResizeHorizontal, x == 650.0);
    }
    drop(desktop);

    let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(None, Some(true));
    run(&mut dock, vec![]);
    assert!((sep_mid(&dock) - 650.0).abs() <= 1.0);

    // Tap the far-right dock rail at x=980 WITHOUT PointerGone (iOS/Android strips PointerGone).
    let rail_pos = Pos2::new(980.0, 250.0);
    run(
        &mut dock,
        vec![
            Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(1),
                phase: TouchPhase::Start,
                pos: rail_pos,
                force: None,
            },
            Event::PointerMoved(rail_pos),
            Event::PointerButton {
                pos: rail_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(
        &mut dock,
        vec![
            Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(1),
                phase: TouchPhase::End,
                pos: rail_pos,
                force: None,
            },
            Event::PointerButton {
                pos: rail_pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );

    // Touch down on the separator notch (6px right of center). Must NOT jump left!
    let grab_pos = Pos2::new(656.0, 250.0);
    run(
        &mut dock,
        vec![
            Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(2),
                phase: TouchPhase::Start,
                pos: grab_pos,
                force: None,
            },
            Event::PointerMoved(grab_pos),
            Event::PointerButton {
                pos: grab_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    let mid_after_press = sep_mid(&dock);
    assert!(
        (mid_after_press - 650.0).abs() <= 1.0,
        "touch-down on separator must not jump left after tapping right rail: mid={mid_after_press}"
    );

    // Drag 100px left -> separator tracks 1:1 to 550px.
    let drag_left = Pos2::new(556.0, 250.0);
    run(
        &mut dock,
        vec![
            Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(2),
                phase: TouchPhase::Move,
                pos: drag_left,
                force: None,
            },
            Event::PointerMoved(drag_left),
        ],
    );
    assert!(
        (sep_mid(&dock) - 550.0).abs() <= 1.0,
        "separator should move 1:1 to 550, got {}",
        sep_mid(&dock)
    );

    // Drag far right past the 175px clamp (825), then reverse slightly to 920 (still past clamp):
    // separator must stay at 825 instead of detaching/offsetting left.
    run(&mut dock, vec![Event::PointerMoved(Pos2::new(980.0, 250.0))]);
    assert!((sep_mid(&dock) - 825.0).abs() <= 1.0);
    run(&mut dock, vec![Event::PointerMoved(Pos2::new(920.0, 250.0))]);
    assert!(
        (sep_mid(&dock) - 825.0).abs() <= 1.0,
        "reversing while past clamp must not drift left, got {}",
        sep_mid(&dock)
    );
    // Drag back inside range to x=706 -> aligns cleanly to 700.
    run(&mut dock, vec![Event::PointerMoved(Pos2::new(706.0, 250.0))]);
    assert!(
        (sep_mid(&dock) - 700.0).abs() <= 1.0,
        "separator should align cleanly to 700, got {}",
        sep_mid(&dock)
    );
}
