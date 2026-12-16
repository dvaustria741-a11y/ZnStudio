//! Workspace.AuthorityMode and the settings it needs.
//!
//! `AuthorityMode` is Server (0) or Automatic (1) (api-dump.json). With
//! Server, Roblox's docs ("Server authority model", Setup) require five
//! other Workspace settings: NextGenerationReplication Enabled,
//! PlayerScriptsUseInputActionSystem Enabled, SignalBehavior Deferred,
//! UseFixedSimulation Enabled and StreamingEnabled true. Studio's
//! Properties window sets them together (`server_twins`, doc.rs
//! `set_props`); Play runs a Server place with them whatever the file says
//! (`effective`; estimate: Studio was only measured on a consistent place,
//! in 0.749).
//!
//! A place saved without the property is Automatic: rbx-dom's reflection
//! database (Studio 0.741's defaults) and Studio 0.749's Properties window
//! (measured in Studio 0.749) agree.

use rbx_dom_weak::types::{Enum, Variant};

use crate::doc::{enum_u32, Document};
use crate::mech;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Enum.AuthorityMode.Server (0): the server is the only source of truth.
    Server,
    /// Enum.AuthorityMode.Automatic (1): the classic model.
    Automatic,
}

/// Enum.RolloutState values (Default 0, Disabled 1, Enabled 2).
const ROLLOUT_DISABLED: u32 = 1;
const ROLLOUT_ENABLED: u32 = 2;
/// Enum.SignalBehavior.Deferred.
const SIGNAL_DEFERRED: u32 = 2;

/// The place's Workspace.AuthorityMode.
pub fn mode(doc: &Document) -> Mode {
    let v = doc.workspace().and_then(|ws| match doc.dom.get_by_ref(ws)?.properties.get(&crate::ukey!("AuthorityMode")) {
        // (Read from the instance itself: a missing value is Automatic,
        // the reflection default, whatever a stub default says.)
        Some(v) => enum_u32(Some(v.clone())),
        None => None,
    });
    match v {
        Some(0) => Mode::Server,
        _ => Mode::Automatic,
    }
}

/// What Play runs with. Server forces the five on, whatever the file says.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Effective {
    pub server: bool,
    pub fixed_simulation: bool,
    pub next_gen_replication: bool,
    pub deferred_signals: bool,
    pub streaming: bool,
    pub input_action_scripts: bool,
}

/// A Workspace RolloutState setting: Enabled on, Disabled off, Default (or
/// missing) what Roblox's current phase makes of it.
fn rollout(doc: &Document, name: &str, default: bool) -> bool {
    let v = doc.workspace().and_then(|ws| enum_u32(doc.prop(ws, name))).unwrap_or(0);
    match v {
        ROLLOUT_ENABLED => true,
        ROLLOUT_DISABLED => false,
        _ => default,
    }
}

/// Workspace.SignalBehavior as runtime_signals.rs reads it: the saved
/// `SignalBehavior`, else `SignalBehavior2` (the name files keep it under).
fn signal_behavior(doc: &Document) -> u32 {
    let Some(inst) = doc.workspace().and_then(|ws| doc.dom.get_by_ref(ws)) else {
        return 0;
    };
    [crate::ukey!("SignalBehavior"), crate::ukey!("SignalBehavior2")]
        .iter()
        .find_map(|k| enum_u32(inst.properties.get(k).cloned()))
        .unwrap_or(0)
}

/// The settings Play runs this place with.
pub fn effective(doc: &Document) -> Effective {
    let server = mode(doc) == Mode::Server;
    let streaming = doc
        .workspace()
        .is_some_and(|ws| doc.prop(ws, "StreamingEnabled") == Some(Variant::Bool(true)));
    Effective {
        server,
        fixed_simulation: server || rollout(doc, "UseFixedSimulation", mech::USE_FIXED_SIMULATION_DEFAULT),
        next_gen_replication: server
            || rollout(doc, "NextGenerationReplication", mech::NEXT_GEN_REPLICATION_DEFAULT),
        deferred_signals: server || signal_behavior(doc) == SIGNAL_DEFERRED,
        streaming: server || streaming,
        input_action_scripts: server || crate::default_scripts::input_action_system_on(doc),
    }
}

/// The five edits that go with AuthorityMode = Server (name, value), in
/// the order Roblox's docs list them.
pub fn server_twins() -> [(&'static str, Variant); 5] {
    [
        ("NextGenerationReplication", Variant::Enum(Enum::from_u32(ROLLOUT_ENABLED))),
        ("PlayerScriptsUseInputActionSystem", Variant::Enum(Enum::from_u32(ROLLOUT_ENABLED))),
        ("SignalBehavior", Variant::Enum(Enum::from_u32(SIGNAL_DEFERRED))),
        ("UseFixedSimulation", Variant::Enum(Enum::from_u32(ROLLOUT_ENABLED))),
        ("StreamingEnabled", Variant::Bool(true)),
    ]
}

/// The other edits a Properties write makes on the Workspace: Server adds
/// its five settings; Automatic changes nothing else (estimate: not
/// measured what Studio does to the five then).
pub fn authority_twins(class: &str, name: &str, value: &Variant) -> Vec<(&'static str, Variant)> {
    if class != "Workspace" || name != "AuthorityMode" {
        return Vec::new();
    }
    match enum_u32(Some(value.clone())) {
        Some(0) => server_twins().to_vec(),
        _ => Vec::new(),
    }
}

/// Test helper: sets AuthorityMode Server and its twins on the Workspace.
pub fn set_server(doc: &mut Document) {
    let Some(ws) = doc.workspace() else { return };
    let Some(inst) = doc.dom.get_by_ref_mut(ws) else { return };
    inst.properties.insert(crate::ukey!("AuthorityMode"), Variant::Enum(Enum::from_u32(0)));
    for (name, value) in server_twins() {
        inst.properties.insert(rbx_dom_weak::ustr(name), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::ustr;

    #[test]
    fn a_place_without_authority_mode_is_automatic() {
        // rbx-dom's reflection default (Studio 0.741); Studio 0.749 confirms it.
        let doc = Document::new_place();
        assert_eq!(mode(&doc), Mode::Automatic);
        assert!(!effective(&doc).server);
        // What the Properties panel shows for it.
        let ws = doc.workspace().unwrap();
        assert_eq!(doc.prop(ws, "AuthorityMode"), Some(Variant::Enum(Enum::from_u32(1))));
    }

    #[test]
    fn server_twins_are_the_five_required_settings() {
        // Roblox's docs, Server authority model, Setup.
        let t = server_twins();
        let names: Vec<_> = t.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            ["NextGenerationReplication", "PlayerScriptsUseInputActionSystem", "SignalBehavior", "UseFixedSimulation", "StreamingEnabled"]
        );
        assert_eq!(t[0].1, Variant::Enum(Enum::from_u32(2)));
        assert_eq!(t[2].1, Variant::Enum(Enum::from_u32(2))); // Deferred
        assert_eq!(t[4].1, Variant::Bool(true));
    }

    #[test]
    fn server_forces_the_effective_settings() {
        let mut doc = Document::new_place();
        set_server(&mut doc);
        assert_eq!(mode(&doc), Mode::Server);
        let ws = doc.workspace().unwrap();
        let inst = doc.dom.get_by_ref_mut(ws).unwrap();
        inst.properties.insert(ustr("SignalBehavior"), Variant::Enum(Enum::from_u32(1)));
        inst.properties.insert(ustr("StreamingEnabled"), Variant::Bool(false));
        inst.properties.insert(ustr("UseFixedSimulation"), Variant::Enum(Enum::from_u32(1)));
        let e = effective(&doc);
        assert!(e.server && e.fixed_simulation && e.next_gen_replication && e.deferred_signals && e.streaming && e.input_action_scripts, "{e:?}");
    }

    #[test]
    fn automatic_reads_each_setting_on_its_own() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("UseFixedSimulation"), Variant::Enum(Enum::from_u32(2)));
        let e = effective(&doc);
        assert!(!e.server && e.fixed_simulation && !e.next_gen_replication, "{e:?}");
        // Saved under the file's name for it.
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(Enum::from_u32(2)));
        assert!(effective(&doc).deferred_signals);
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("AuthorityMode"), Variant::Enum(Enum::from_u32(1)));
        assert_eq!(mode(&doc), Mode::Automatic);
    }
}
