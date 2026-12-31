//! GuiButton.Modal: while a Modal button is up, the game's mouse lock
//! (MouseBehavior LockCenter / LockCurrentPosition: first person, shift
//! lock) lets go of the cursor, unless the right mouse button is down
//! (Studio's API docs). UserInputService.MouseBehavior keeps the game's
//! value; only the effective lock changes (game_view.rs update_game_mouse).
//!
//! Which buttons count, measured in Studio 0.751 by moving the mouse in first
//! person with each GUI up:
//! - The button is Visible and its ScreenGui is Enabled.
//! - Every GuiObject above it is Visible. Folders in between are skipped, but
//!   a Configuration stops it from counting.
//! - Some of it is on the screen and inside the frames that clip it.
//!   A button with no size skips this one, so a 0x0 Modal button frees the
//!   mouse without drawing anything.
//! - Inside a ScrollingFrame only the first rule matters, even when the
//!   ScrollingFrame is hidden or the button is scrolled out of view.
//!
//! The GUI walk's layout (gui.rs `layout`, AbsolutePosition space) gives the
//! rects.

use rbx_dom_weak::types::{Ref, Variant};

use rustudio_core::doc::{self, Document};
#[allow(unused_imports)]
use crate::gui::{GuiBox, GuiLayoutMap};

fn flag(d: &Document, r: Ref, name: &str, default: bool) -> bool {
    match d.prop(r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

/// (min, max) corners of a laid-out object.
fn rect(layout: &GuiLayoutMap, r: Ref) -> Option<([f32; 2], [f32; 2])> {
    let b = layout.get(&r)?;
    Some((b.pos, [b.pos[0] + b.size[0], b.pos[1] + b.size[1]]))
}

/// The part of `a` inside `b`, if there is any. `a` can be a line with no width.
fn clip(a: ([f32; 2], [f32; 2]), b: ([f32; 2], [f32; 2])) -> Option<([f32; 2], [f32; 2])> {
    let lo = [a.0[0].max(b.0[0]), a.0[1].max(b.0[1])];
    let hi = [a.1[0].min(b.1[0]), a.1[1].min(b.1[1])];
    (0..2).all(|i| hi[i] >= lo[i] && hi[i] > b.0[i] && lo[i] < b.1[i]).then_some((lo, hi))
}

/// Whether a button has no size. The walk doesn't lay out what's inside a
/// clipping frame that is off the screen, so there its Size property decides.
fn no_size(d: &Document, layout: &GuiLayoutMap, button: Ref) -> bool {
    match layout.get(&button) {
        Some(b) => b.size == [0.0, 0.0],
        None => match d.prop(button, "Size") {
            Some(Variant::UDim2(s)) => [s.x, s.y].iter().all(|u| u.scale == 0.0 && u.offset == 0),
            None => true,
            _ => false,
        },
    }
}

/// Whether one Modal button under the enabled layer collector `lc` counts.
fn shown(d: &Document, layout: &GuiLayoutMap, lc: Ref, button: Ref) -> bool {
    if !flag(d, button, "Visible", true) {
        return false;
    }
    let mut area = rect(layout, button);
    let mut ancestors_visible = true;
    let mut p = d.dom.get_by_ref(button).map(|i| i.parent()).unwrap_or_else(Ref::none);
    while p != lc {
        let Some(inst) = d.dom.get_by_ref(p) else { return false };
        if doc::is_a(&inst.class, "ScrollingFrame") {
            return ancestors_visible;
        }
        if doc::is_a(&inst.class, "GuiObject") {
            ancestors_visible &= flag(d, p, "Visible", true);
            if flag(d, p, "ClipsDescendants", false) {
                area = area.zip(rect(layout, p)).and_then(|(a, r)| clip(a, r));
            }
        } else if inst.class != "Folder" {
            ancestors_visible = false;
        }
        p = inst.parent();
    }
    // The collector's own canvas is the screen it draws on.
    let on_screen = || area.zip(rect(layout, lc)).and_then(|(a, r)| clip(a, r)).is_some();
    ancestors_visible && (no_size(d, layout, button) || on_screen())
}

/// Whether the LocalPlayer's PlayerGui or CoreGui shows a Modal GuiButton now.
pub fn modal_shown(d: &Document, layout: &GuiLayoutMap) -> bool {
    let root = d.dom.root_ref();
    let pg = d.find_child(root, "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
        Some(Variant::Ref(lp)) if d.exists(lp) => d.find_child(lp, "PlayerGui"),
        _ => None,
    });
    let cg = d.find_child(root, "CoreGui");
    for container in [pg, cg].into_iter().flatten() {
        let Some(ci) = d.dom.get_by_ref(container) else { continue };
        for &lc in ci.children() {
            let Some(li) = d.dom.get_by_ref(lc) else { continue };
            if !doc::is_a(&li.class, "LayerCollector") || !flag(d, lc, "Enabled", true) {
                continue;
            }
            for x in d.dom.descendants_of(lc) {
                if doc::is_a(&x.class, "GuiButton")
                    && matches!(x.properties.get(&rbx_dom_weak::ustr("Modal")), Some(Variant::Bool(true)))
                    && shown(d, layout, lc, x.referent())
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{UDim, UDim2};
    use rbx_dom_weak::InstanceBuilder;

    fn gb(pos: [f32; 2], size: [f32; 2]) -> GuiBox {
        GuiBox { pos, size, ..Default::default() }
    }

    /// The rules above on a hand-made layout. The player crate's
    /// `modal_buttons_free_the_mouse_as_in_studio` checks them on real GUIs.
    #[test]
    fn modal_button_counts_as_in_studio() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players")));
        let lp = d.insert(players, InstanceBuilder::new("Player").with_name("P"));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert(rbx_dom_weak::ustr("LocalPlayer"), Variant::Ref(lp));
        let pg = d.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = d.insert(pg, InstanceBuilder::new("ScreenGui").with_name("G"));
        let frame = d.insert(sg, InstanceBuilder::new("Frame").with_name("F"));
        let b = d.insert(frame, InstanceBuilder::new("TextButton").with_name("B").with_property("Modal", true));
        let mut layout = GuiLayoutMap::default();
        layout.insert(sg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(frame, gb([100.0, 100.0], [200.0, 200.0]));
        layout.insert(b, gb([120.0, 120.0], [50.0, 20.0]));
        let set = |d: &mut Document, r: Ref, k: &str, v: Variant| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(rbx_dom_weak::ustr(k), v);
        };
        assert!(modal_shown(&d, &layout), "a visible Modal button");
        set(&mut d, b, "Modal", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "Modal off");
        set(&mut d, b, "Modal", Variant::Bool(true));
        set(&mut d, frame, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "an invisible ancestor");
        set(&mut d, frame, "Visible", Variant::Bool(true));
        set(&mut d, sg, "Enabled", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "a disabled ScreenGui");
        set(&mut d, sg, "Enabled", Variant::Bool(true));
        // Clipped away by a ClipsDescendants frame it lies outside of.
        layout.insert(b, gb([400.0, 120.0], [50.0, 20.0]));
        assert!(modal_shown(&d, &layout), "outside a frame that doesn't clip");
        set(&mut d, frame, "ClipsDescendants", Variant::Bool(true));
        assert!(!modal_shown(&d, &layout), "clipped by its frame");
        set(&mut d, frame, "ClipsDescendants", Variant::Bool(false));
        // Off the screen, or with no width or size.
        layout.insert(b, gb([900.0, 120.0], [50.0, 20.0]));
        assert!(!modal_shown(&d, &layout), "off screen");
        layout.insert(b, gb([120.0, 120.0], [0.0, 20.0]));
        assert!(modal_shown(&d, &layout), "no width");
        layout.insert(b, gb([900.0, 120.0], [0.0, 0.0]));
        assert!(modal_shown(&d, &layout), "no size, off screen");
        set(&mut d, frame, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "no size, an invisible ancestor");
        set(&mut d, frame, "Visible", Variant::Bool(true));
        // Not laid out: only a button with no size counts.
        layout.remove(&b);
        set(&mut d, b, "Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 20))));
        assert!(!modal_shown(&d, &layout), "not laid out");
        set(&mut d, b, "Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))));
        assert!(modal_shown(&d, &layout), "no size, not laid out");
        set(&mut d, b, "Modal", Variant::Bool(false));

        // CoreGui Modal button (e.g. SettingsHub's SettingsShield).
        let cg = d.find_child(root, "CoreGui").unwrap_or_else(|| d.insert(root, InstanceBuilder::new("CoreGui")));
        let csg = d.insert(cg, InstanceBuilder::new("ScreenGui").with_name("RobloxGui"));
        let cb = d.insert(csg, InstanceBuilder::new("TextButton").with_name("SettingsShield").with_property("Modal", true));
        layout.insert(csg, gb([0.0, 0.0], [800.0, 600.0]));
        layout.insert(cb, gb([0.0, 0.0], [800.0, 600.0]));
        assert!(modal_shown(&d, &layout), "CoreGui Modal button");
        set(&mut d, cb, "Visible", Variant::Bool(false));
        assert!(!modal_shown(&d, &layout), "CoreGui Modal button hidden");
    }
}
