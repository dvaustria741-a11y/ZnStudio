//! A server's playback of an AudioPlayer (and AudioTextToSpeech) on its
//! clients. Roblox: "Play" and "Stop" called on the server replicate.
//!
//! Each side renders and ends its own copy, so the two run a little apart.
//! What crosses is what the server's scripts did, not the state of the
//! copies:
//! - Play and Stop as an event ([`PLAY`], [`STOP`]) with the server's
//!   TimePosition. A Play right after the server's copy ended restarts a
//!   client's copy that is still on its last samples.
//! - TimePosition and Asset writes as property writes.
//! - AutoPlay crosses as nothing: every client starts it itself.
//! - IsPlaying, IsReady and TimeLength belong to each side. The document of
//!   the server (and of a network guest's replica on the host) keeps the
//!   playing ones' IsPlaying and TimePosition current, unmarked, so a client
//!   that joins or streams the instance in later starts where the server is.
//!
//! A client's own Play stays on that client.
use super::*;

/// The replicated events (`RepOp::Event`), and their names on the Play wire.
pub const PLAY: &str = "AudioPlay";
pub const STOP: &str = "AudioStop";

fn plays(class: &str) -> bool {
    matches!(class, "AudioPlayer" | "AudioTextToSpeech")
}

/// The properties of a playing class that every side works out itself.
pub fn is_local_prop(class: &str, name: &str) -> bool {
    match name {
        "IsPlaying" | "TimeLength" => plays(class),
        "IsReady" => class == "AudioPlayer",
        "IsLoaded" => class == "AudioTextToSpeech",
        _ => false,
    }
}

/// Whether others copy this side's playback: a server's clients, or the
/// guest a replica is for.
pub(super) fn is_copied(w: &World) -> bool {
    (w.side == Side::Server && w.has_peer) || w.play_peer.is_some()
}

/// A server script's Play or Stop of `r`, at `pos`, for the clients.
pub(super) fn note_playback(lua: &Lua, r: Ref, play: bool, pos: f64) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if w.side != Side::Server || !w.has_peer {
        return Ok(());
    }
    set_position(&mut w, r, pos);
    w.record(RepOp::Event(r, if play { PLAY } else { STOP }));
    Ok(())
}

/// The document's TimePosition, without a Changed or a mark.
pub(super) fn set_position(w: &mut World, r: Ref, pos: f64) {
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr("TimePosition"), Variant::Float64(pos));
    }
}

/// The server's Play or Stop reaches this copy, `pos` being where the
/// server's was.
pub fn arrived(lua: &Lua, r: Ref, name: &'static str, pos: f64) -> mlua::Result<()> {
    let play = name == PLAY;
    let class = class_of(world(lua)?.d(), r);
    match class.as_str() {
        "AudioPlayer" => {
            // An instance that came with this Play starts from its document.
            let is_new = !media(lua)?.players.contains_key(&r);
            ensure_player(lua, r)?;
            if !(is_new && play && media(lua)?.players.get(&r).is_some_and(|p| p.playing)) {
                if let Some(p) = media(lua)?.players.get_mut(&r) {
                    p.pos = pos;
                    p.reset_next = false;
                }
                set_playing(lua, r, play)?;
            }
        }
        "AudioTextToSpeech" => misc::speech::apply_playback(lua, r, play, pos)?,
        _ => return Ok(()),
    }
    let mut w = world(lua)?;
    if w.play_peer.is_some() {
        // (the guest behind this replica reads the position from it)
        set_position(&mut w, r, pos);
        w.dm().mark_prop(r, ustr("TimePosition"));
        w.record(RepOp::Event(r, name));
    }
    Ok(())
}

/// A property the server wrote reaches this copy. True when it is handled
/// here, false when it is stored as any other.
pub fn prop_arrived(lua: &Lua, r: Ref, name: &str, v: &Variant) -> mlua::Result<bool> {
    if !matches!(name, "IsPlaying" | "TimeLength" | "IsReady" | "IsLoaded" | "TimePosition" | "Asset" | "AssetId" | "AudioContent") {
        return Ok(false);
    }
    let class = class_of(world(lua)?.d(), r);
    if is_local_prop(&class, name) {
        return Ok(true);
    }
    if class == "AudioTextToSpeech" {
        if let ("TimePosition", Variant::Float64(t)) = (name, v) {
            misc::speech::seek(lua, r, *t)?;
        }
        return Ok(false);
    }
    if class != "AudioPlayer" {
        return Ok(false);
    }
    match (name, v) {
        ("TimePosition", Variant::Float64(t)) => {
            ensure_player(lua, r)?;
            seek(lua, r, *t)?;
            Ok(false)
        }
        ("Asset" | "AssetId" | "AudioContent", _) => {
            ensure_player(lua, r)?;
            set_asset(lua, r, name, uri_of(v))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Instances that streamed back in: what they played before is old, their
/// document is the server's of now.
pub fn copies_arrived(lua: &Lua, created: &[Ref]) {
    if let Some(mut m) = lua.app_data_mut::<Media>() {
        if !m.players.is_empty() {
            for r in created {
                m.players.remove(r);
            }
        }
        misc::speech::forget_copies(&mut m, created);
    }
}

/// Where a copy of `r` begins when this client first sees it: the server's
/// position while the server plays it.
pub(super) fn joined_at(lua: &Lua, r: Ref) -> mlua::Result<Option<f64>> {
    let w = world(lua)?;
    let on = w.side == Side::Client && pb(w.d(), r, "IsPlaying", false);
    Ok(on.then(|| pd(w.d(), r, "TimePosition", 0.0)))
}

/// Whether `inst` holds a playing state of its own.
pub fn is_playing(inst: &rbx_dom_weak::Instance) -> bool {
    plays(inst.class.as_str()) && inst.properties.contains_key(&ustr("IsPlaying"))
}

/// A Clone of a playing instance isn't playing.
pub fn reset_cloned(inst: &mut rbx_dom_weak::Instance) {
    if plays(inst.class.as_str()) {
        inst.properties.remove(&ustr("IsPlaying"));
    }
}
