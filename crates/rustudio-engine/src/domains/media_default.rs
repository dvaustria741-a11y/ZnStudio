//! The client's default AudioListener (SoundService.DefaultListenerLocation).
//!
//! Roblox's CoreScripts make it (`CoreScripts/DefaultListenerLocation`). Where
//! that script is there it runs. Without CoreScripts
//! (turned off, no Studio install, or they failed to start) the client runs
//! `default_listener.luau` instead, which makes the same listener. Only one of
//! the two ever runs, so there is never a second default listener.
use super::*;

/// The CoreScript that makes the listener.
pub const CORE_SCRIPT: &str = "CoreScripts/DefaultListenerLocation";

/// Whether the CoreScripts make the listener.
pub fn is_core_scripts_job(lua: &Lua) -> bool {
    world(lua).is_ok_and(|w| w.core_scripts.scripts.contains_key(CORE_SCRIPT))
}

/// Runs the fallback once, when the client has joined and its CoreScripts
/// won't make the listener.
pub(super) fn step(lua: &Lua) -> mlua::Result<()> {
    if media(lua)?.default_listener {
        return Ok(());
    }
    {
        let w = world(lua)?;
        if w.side != Side::Client || w.mode != RunMode::Play || !w.client_joined || w.core_starting {
            return Ok(());
        }
    }
    media(lua)?.default_listener = true;
    if is_core_scripts_job(lua) {
        return Ok(());
    }
    security::with_main_identity(lua, security::CORE, || {
        lua.load(include_str!("default_listener.luau")).set_name("=rustudio.default_listener").exec()
    })
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::{types::Variant, InstanceBuilder};
    use rustudio_core::core_scripts::Installed;
    use rustudio_core::doc::Document;

    use crate::runtime::{security, RunMode, Runtime, Side, World};

    /// Runs `code` as a plugin: games can't write DefaultListenerLocation.
    fn plugin(rt: &Runtime, code: &str) {
        security::with_main_identity(&rt.lua, security::CORE, || rt.lua.load(code).set_name("=setup").exec()).unwrap();
    }

    /// A joined client that ran `setup`, three frames later.
    fn client(setup: &str, core: Option<Installed>) -> Runtime {
        let rt = Runtime::new().unwrap();
        let mut doc = Document::new_place();
        let players = doc.find_child(doc.dom.root_ref(), "Players").unwrap();
        let me = doc.dom.insert(players, InstanceBuilder::new("Player").with_name("Me"));
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(me));
        let mut w = World::new(doc, RunMode::Play);
        w.side = Side::Client;
        w.core_scripts = core.unwrap_or_default();
        rt.enter(w);
        rt.bind_globals().unwrap();
        plugin(&rt, setup);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        rt
    }

    /// "listeners outputs, the listener's parent class, wired".
    fn heard(rt: &Runtime) -> String {
        rt.lua
            .load(
                r#"
                local listeners, outs = {}, 0
                for _, v in game:GetDescendants() do
                    if v:IsA("AudioListener") then table.insert(listeners, v) end
                    if v:IsA("AudioDeviceOutput") then outs += 1 end
                end
                local first = listeners[1]
                local wires = first and first:GetConnectedWires("Output") or {}
                local to = wires[1] and wires[1].TargetInstance.ClassName
                return `{#listeners} {outs} {first and first.Parent.ClassName} {to}`
                "#,
            )
            .eval()
            .unwrap()
    }

    fn at(location: &str) -> String {
        format!("game:GetService('SoundService').DefaultListenerLocation = Enum.ListenerLocation.{location}")
    }

    #[test]
    fn a_client_without_core_scripts_makes_the_default_listener() {
        assert_eq!(heard(&client(&at("Camera"), None)), "1 1 Camera AudioDeviceOutput");
        for quiet in ["Default", "None"] {
            assert_eq!(heard(&client(&at(quiet), None)), "0 0 nil nil", "{quiet}");
        }
        // Default follows the default voice chat, turned on later too.
        let rt = client(&at("Default"), None);
        plugin(
            &rt,
            r#"
            local voice = game:GetService("VoiceChatService")
            voice.UseAudioApi = Enum.AudioApiRollout.Enabled
            voice.EnableDefaultVoice = false
            voice.EnableDefaultVoice = true
            "#,
        );
        rt.step(1.0 / 60.0);
        assert_eq!(heard(&rt), "1 1 Camera AudioDeviceOutput");
        // A changed setting makes no second one.
        plugin(&rt, &at("Camera"));
        rt.step(1.0 / 60.0);
        assert_eq!(heard(&rt), "1 1 Camera AudioDeviceOutput");
    }

    #[test]
    fn the_character_listener_sits_in_its_primary_part() {
        let rt = client(
            &format!(
                r#"{}
                local player = game:GetService("Players").LocalPlayer
                local model = Instance.new("Model")
                local root = Instance.new("Part")
                root.Parent = model
                model.PrimaryPart = root
                model.Parent = workspace
                player.Character = model
                "#,
                at("Character")
            ),
            None,
        );
        assert_eq!(heard(&rt), "1 1 Attachment AudioDeviceOutput");
    }

    /// The CoreScripts' own script makes it: the engine says it has the
    /// feature and keeps out of its way.
    #[test]
    fn core_scripts_that_make_the_listener_are_left_to_it() {
        let mut core = Installed::default();
        core.scripts.insert(super::CORE_SCRIPT.into(), Default::default());
        let ask = "return game:GetEngineFeature('SoundServiceControlsDefaultListenerLocation')";
        let rt = client(&at("Camera"), Some(core));
        assert_eq!(heard(&rt), "0 0 nil nil");
        let has = |rt: &Runtime| security::with_main_identity(&rt.lua, security::CORE, || rt.lua.load(ask).eval::<bool>()).unwrap();
        assert!(has(&rt));
        assert!(!has(&client(&at("Camera"), None)));
    }
}
