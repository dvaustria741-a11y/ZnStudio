//! Animator track replication, as Studio does it: each Animator has 16
//! replicated hidden slots, `AnimationId{i}`, `AnimTrackMetadata{i}`,
//! `AnimTrackPlayState{i}` and `AnimTrackWeight{i}` (API dump; reflected
//! get/set pairs, e.g. slot 0's PlayState get Studio / set Studio,
//! registered). The server writes a slot when one of its
//! tracks starts, stops, changes speed / weight / looping / priority or
//! ends, not every frame; the slot replicates like any property and the
//! client runs its own track from it (the setter re-syncs the
//! client Animator's tracks). Transform never replicates: each side poses
//! its own Motor6Ds.
//!
//! Slot layouts, from the getters / setters (16 / 16 / 4 bytes, int64):
//! - AnimTrackPlayState: f64 time position, f32 speed, u8 playing
//! - AnimTrackWeight: f64 (written: the server time of the change), f32
//!   target weight, f32 fade time
//! - AnimTrackMetadata: u16 priority, u8 looped
//! - AnimationId: Studio's is the asset number (int64); rustudio keeps the
//!   whole content id string (local and rbxtemp ids have no number).
//!
//! Here the structs are stored as BinaryString values in those layouts.

use std::collections::HashMap;

use mlua::{Function, Lua, Value};
use rbx_dom_weak::types::{BinaryString, Ref, Variant};
use rbx_dom_weak::ustr;

use crate::runtime::domains::anim::anim_tracks;
use crate::runtime::{RepOp, Side};

#[path = "anim_parameters.rs"]
mod parameters;
pub use parameters::GraphParams;
pub(crate) use parameters::{GraphUpdates, Parameter};

/// Animator slots (AnimationId0..15 in the API dump).
pub const SLOTS: usize = 16;

/// What a slot says, minus the time position (which moves every frame and
/// is only sent with a change).
#[derive(Clone, PartialEq, Debug, Default)]
struct Snap {
    graph: GraphParams,
    id: String,
    playing: bool,
    speed: f32,
    target: f32,
    fade: f32,
    looped: bool,
    priority: u16,
    /// Play restart counter (24-bit) so calling Play() on an already-playing
    /// track restarts the mirrored track and fires AnimationPlayed again.
    /// A TimePosition write bumps it too.
    play_gen: u32,
    /// Plays alone (8-bit, in the metadata's spare byte): a play_gen change
    /// with the same count is a TimePosition write, which moves the copy's
    /// time and fires no AnimationPlayed.
    plays: u8,
}

/// Server side: the tracks in each Animator's slots, what was sent, and which
/// Player originated a client-mirrored slot (None for server-started tracks).
#[derive(Default)]
struct Published {
    slots: HashMap<Ref, Vec<Option<(Ref, Snap, Option<Ref>)>>>,
}

/// Client side: the local track running each replicated slot, and the one
/// copy of each (Animator, asset) the slots of that asset drive.
#[derive(Default)]
struct Mirrored {
    slots: HashMap<(Ref, usize), (Value, Snap)>,
    copies: HashMap<(Ref, String), Value>,
    helper: Option<Function>,
}

/// Server side: local tracks mirrored from the owning client's character Animator.
#[derive(Default)]
struct ClientMirrored {
    by_animator: HashMap<Ref, ClientTracks>,
    helper: Option<Function>,
}

#[derive(Default)]
struct ClientTracks {
    slots: HashMap<Ref, (Value, Snap)>,
    /// The one copy of each asset (key) the client's tracks of it drive.
    copies: HashMap<String, Value>,
    rate: parameters::GraphRate,
}

/// One client-played track snapshot carried from Client -> Server for the local
/// player's character Animator.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClientTrackSnap {
    pub track: Ref,
    pub id: String,
    pub playing: bool,
    pub speed: f32,
    pub target: f32,
    pub fade: f32,
    pub time: f64,
    pub looped: bool,
    pub priority: u16,
    pub play_gen: u32,
    /// Plays alone (`Snap::plays`).
    #[serde(default)]
    pub plays: u8,
    #[serde(default, skip_serializing_if = "GraphParams::is_empty")]
    pub graph: GraphParams,
}

pub fn is_slot_prop(name: &str) -> Option<usize> {
    for p in ["AnimationId", "AnimTrackMetadata", "AnimTrackPlayState", "AnimTrackWeight", "AnimTrackGraph"] {
        if let Some(n) = name.strip_prefix(p) {
            return n.parse::<usize>().ok().filter(|i| *i < SLOTS);
        }
    }
    None
}

/// Server-only hidden property recording which Player originated a replicated
/// Animator slot (never replicated to clients).
pub fn is_slot_origin_prop(name: &str) -> Option<usize> {
    name.strip_prefix("AnimTrackOrigin")
        .and_then(|n| n.parse::<usize>().ok().filter(|i| *i < SLOTS))
}

/// Returns the server `Player` ref that originated `slot` on `animator`, or
/// `None` if the slot was started on the server.
pub fn slot_origin(dom: &rbx_dom_weak::WeakDom, animator: Ref, slot: usize) -> Option<Ref> {
    match dom.get_by_ref(animator)?.properties.get(&ustr(&format!("AnimTrackOrigin{slot}"))) {
        Some(Variant::Ref(r)) if r.is_some() => Some(*r),
        _ => None,
    }
}

fn play_state(time: f64, speed: f32, playing: bool, play_gen: u32) -> Variant {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&time.to_le_bytes());
    b.extend_from_slice(&speed.to_le_bytes());
    b.push(playing as u8);
    let g = play_gen & 0x00FF_FFFF;
    b.push((g & 0xFF) as u8);
    b.push(((g >> 8) & 0xFF) as u8);
    b.push(((g >> 16) & 0xFF) as u8);
    Variant::BinaryString(BinaryString::from(b))
}

fn gen_from_ps(b: &[u8]) -> u32 {
    let b0 = b.get(13).copied().unwrap_or(0) as u32;
    let b1 = b.get(14).copied().unwrap_or(0) as u32;
    let b2 = b.get(15).copied().unwrap_or(0) as u32;
    b0 | (b1 << 8) | (b2 << 16)
}

fn weight(at: f64, target: f32, fade: f32) -> Variant {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&at.to_le_bytes());
    b.extend_from_slice(&target.to_le_bytes());
    b.extend_from_slice(&fade.to_le_bytes());
    Variant::BinaryString(BinaryString::from(b))
}

fn metadata(priority: u16, looped: bool, plays: u8) -> Variant {
    let mut b = priority.to_le_bytes().to_vec();
    b.push(looped as u8);
    b.push(plays);
    Variant::BinaryString(BinaryString::from(b))
}

fn bytes(v: Option<&Variant>) -> Vec<u8> {
    match v {
        Some(Variant::BinaryString(b)) => AsRef::<[u8]>::as_ref(b).to_vec(),
        _ => Vec::new(),
    }
}

fn f64_at(b: &[u8], i: usize) -> f64 {
    b.get(i..i + 8).map(|s| f64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0)
}

fn f32_at(b: &[u8], i: usize) -> f32 {
    b.get(i..i + 4).map(|s| f32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0)
}

/// Server: writes the slots of every Animator whose tracks changed. Run
/// once a frame after the Animator step, before replication.
pub fn publish(lua: &Lua) {
    let Ok(w) = crate::runtime::world(lua) else { return };
    if w.side != Side::Server || !w.has_peer {
        return;
    }
    let now = w.time;
    let classic = !w.authority.server;
    drop(w);
    let reps = anim_tracks::replicated_state(lua);
    if reps.is_empty() && lua.app_data_ref::<Published>().is_none_or(|p| p.slots.is_empty()) {
        return;
    }
    if lua.app_data_ref::<Published>().is_none() {
        lua.set_app_data(Published::default());
    }
    let Ok(mut w) = crate::runtime::world(lua) else { return };
    let mut p = lua.app_data_mut::<Published>().expect("published slots");
    let mut by_owner: HashMap<Ref, Vec<&anim_tracks::TrackRep>> = HashMap::new();
    for r in &reps {
        if r.mirrored && r.origin_player.is_none() {
            continue;
        }
        if w.d().class_of(r.owner).is_some_and(|c| c == "Animator") {
            by_owner.entry(r.owner).or_default().push(r);
        }
    }
    let mut owners: Vec<Ref> = p.slots.keys().copied().collect();
    owners.extend(by_owner.keys().copied().filter(|o| !p.slots.contains_key(o)));
    let mut origin_writes: Vec<(Ref, String, Variant)> = Vec::new();
    let mut writes: Vec<(Ref, String, Variant)> = Vec::new();
    for owner in owners {
        let tracks = by_owner.remove(&owner).unwrap_or_default();
        let slots = p.slots.entry(owner).or_insert_with(|| vec![None; SLOTS]);
        // Tracks keep their slot; ended ones free it; new ones take the
        // lowest free one (more than 16 at once: the rest aren't sent).
        let mut fresh: Vec<Option<(Ref, Snap, f64, Option<Ref>)>> = vec![None; SLOTS];
        let mut unplaced = Vec::new();
        for t in &tracks {
            let id = t
                .anim
                .and_then(|a| rustudio_render::scene::content_string(w.d().prop(a, "AnimationId")))
                .unwrap_or_default();
            let snap = Snap {
                graph: if classic && t.playable_graph {
                    anim_tracks::graph_snapshot(lua, t.track, &id, now)
                } else {
                    GraphParams::default()
                },
                id,
                playing: t.playing,
                speed: t.speed as f32,
                target: t.target as f32,
                fade: t.fade as f32,
                looped: t.looped,
                priority: t.priority as u16,
                play_gen: (t.play_gen & 0x00FF_FFFF) as u32,
                plays: t.plays as u8,
            };
            match slots.iter().position(|s| s.as_ref().is_some_and(|s| s.0 == t.track)) {
                Some(i) => fresh[i] = Some((t.track, snap, t.time, t.origin_player)),
                None => unplaced.push((t.track, snap, t.time, t.origin_player)),
            }
        }
        for u in unplaced {
            if let Some(i) = fresh.iter().position(|s| s.is_none()) {
                fresh[i] = Some(u);
            }
        }
        for i in 0..SLOTS {
            let old = slots[i].as_ref().map(|s| (s.0, &s.1, s.2));
            let new = fresh[i].as_ref().map(|s| (s.0, &s.1, s.3));
            if old == new {
                continue;
            }
            let before = old.map(|(_, s, _)| &s.graph);
            let after = new.map(|(_, s, _)| &s.graph);
            if (before.is_some_and(|p| !p.is_empty()) || after.is_some_and(|p| !p.is_empty()))
                && (before != after || old.map(|s| s.0) != new.map(|s| s.0))
            {
                // A separate property never updates an observer's clock.
                // Include the content ID to reject a stale slot on reuse.
                let payload = new.filter(|(_, s, _)| !s.graph.is_empty())
                    .and_then(|(_, s, _)| serde_json::to_vec(&(&s.id, &s.graph)).ok())
                    .unwrap_or_default();
                writes.push((owner, format!("AnimTrackGraph{i}"), Variant::BinaryString(payload.into())));
                if let (Some((t, a, origin)), Some((u, b, other))) = (old, new) {
                    if t == u && origin == other && a.id == b.id && a.playing == b.playing
                        && a.speed == b.speed && a.target == b.target && a.fade == b.fade
                        && a.looped == b.looped && a.priority == b.priority && a.play_gen == b.play_gen
                    {
                        slots[i] = Some((u, b.clone(), other));
                        continue;
                    }
                }
            }
            match &fresh[i] {
                Some((track, snap, time, origin)) => {
                    origin_writes.push((
                        owner,
                        format!("AnimTrackOrigin{i}"),
                        Variant::Ref(origin.unwrap_or_else(Ref::none)),
                    ));
                    writes.push((owner, format!("AnimationId{i}"), Variant::String(snap.id.clone())));
                    writes.push((owner, format!("AnimTrackMetadata{i}"), metadata(snap.priority, snap.looped, snap.plays)));
                    writes.push((owner, format!("AnimTrackWeight{i}"), weight(now, snap.target, snap.fade)));
                    writes.push((owner, format!("AnimTrackPlayState{i}"), play_state(*time, snap.speed, snap.playing, snap.play_gen)));
                    slots[i] = Some((*track, snap.clone(), *origin));
                }
                None => {
                    origin_writes.push((
                        owner,
                        format!("AnimTrackOrigin{i}"),
                        Variant::Ref(Ref::none()),
                    ));
                    writes.push((owner, format!("AnimationId{i}"), Variant::String(String::new())));
                    writes.push((owner, format!("AnimTrackPlayState{i}"), play_state(0.0, 0.0, false, 0)));
                    slots[i] = None;
                }
            }
        }
        if slots.iter().all(|s| s.is_none()) {
            p.slots.remove(&owner);
        }
    }
    drop(p);
    for (owner, name, v) in origin_writes {
        let d = w.dm();
        if let Some(i) = d.dom.get_by_ref_mut(owner) {
            i.properties.insert(ustr(&name), v);
        }
    }
    for (owner, name, v) in writes {
        let d = w.dm();
        let Some(i) = d.dom.get_by_ref_mut(owner) else { continue };
        i.properties.insert(ustr(&name), v);
        d.mark_prop(owner, ustr(&name));
        w.record(RepOp::Prop(owner, name));
    }
}

/// The client side of a slot: a local AnimationTrack loaded, played,
/// stopped and adjusted through the same API a LocalScript uses, so the
/// client poses the rig and fires AnimationPlayed / Stopped itself.
const HELPER: &str = r#"
return function(op, animator, track, id, looped, priority, fade, weight, speed, time)
    if op == "find" then
        -- A track of this animation playing here already (same asset
        -- number: the http / https / rbxassetid forms are one animation).
        local want = string.match(id, "%d+$") or id
        for _, t in animator:GetPlayingAnimationTracks() do
            local a = t.Animation
            local have = a and (string.match(a.AnimationId, "%d+$") or a.AnimationId)
            if have == want then return t end
        end
        return nil
    elseif op == "loadplain" then
        local a = Instance.new("Animation")
        a.AnimationId = id
        return animator:LoadAnimation(a)
    elseif op == "load" then
        local a = Instance.new("Animation")
        a.AnimationId = id
        local t = animator:LoadAnimation(a)
        t.Looped = looped
        for _, e in Enum.AnimationPriority:GetEnumItems() do
            if e.Value == priority then t.Priority = e end
        end
        return t
    elseif op == "meta" then
        track.Looped = looped
        for _, e in Enum.AnimationPriority:GetEnumItems() do
            if e.Value == priority then track.Priority = e end
        end
    elseif op == "play" then
        track:Play(fade, weight, speed)
        track.TimePosition = time
    elseif op == "stop" then
        track:Stop(fade)
    elseif op == "speed" then
        track:AdjustSpeed(speed)
    elseif op == "weight" then
        track:AdjustWeight(weight, fade)
    elseif op == "time" then
        track.TimePosition = time
    elseif op == "priority" then
        for _, e in Enum.AnimationPriority:GetEnumItems() do
            if e.Value == priority then track.Priority = e end
        end
    elseif op == "looped" then
        track.Looped = looped
    end
end
"#;

/// The track helper, compiled once per runtime.
fn helper(lua: &Lua) -> Option<Function> {
    if lua.app_data_ref::<Mirrored>().is_none() {
        lua.set_app_data(Mirrored::default());
    }
    let mut m = lua.app_data_mut::<Mirrored>().expect("mirrored slots");
    if m.helper.is_none() {
        m.helper = lua.load(HELPER).set_name("=rustudio.anim_replicate").eval::<Function>().ok();
    }
    m.helper.clone()
}

/// Client: brings the local tracks of these (Animator, slot)s in line with
/// what the server sent.
pub fn sync(lua: &Lua, dirty: Vec<(Ref, usize)>) {
    if dirty.is_empty() {
        return;
    }
    let Some(helper) = helper(lua) else { return };
    let mut seen = std::collections::HashSet::new();
    for (animator, slot) in dirty {
        if !seen.insert((animator, slot)) {
            continue;
        }
        if let Err(e) = sync_slot(lua, &helper, animator, slot) {
            if let Ok(mut w) = crate::runtime::world(lua) {
                w.output.push((rustudio_core::log::Level::Warn, format!("Animator replication: {e}")));
            }
        }
    }
}

fn sync_slot(lua: &Lua, helper: &Function, animator: Ref, slot: usize) -> mlua::Result<()> {
    let (snap, time) = {
        let w = crate::runtime::world(lua)?;
        let Some(i) = w.d().dom.get_by_ref(animator) else { return Ok(()) };
        let prop = |n: &str| i.properties.get(&ustr(&format!("{n}{slot}")));
        let id = match prop("AnimationId") {
            Some(Variant::String(s)) => s.clone(),
            _ => String::new(),
        };
        let ps = bytes(prop("AnimTrackPlayState"));
        let wt = bytes(prop("AnimTrackWeight"));
        let md = bytes(prop("AnimTrackMetadata"));
        let graph = match prop("AnimTrackGraph") {
            Some(Variant::BinaryString(blob)) if !w.authority.server => {
                serde_json::from_slice::<(String, GraphParams)>(blob.as_ref()).ok()
                    .filter(|(asset, _)| asset == &id).map(|(_, graph)| graph).unwrap_or_default()
            }
            _ => GraphParams::default(),
        };
        (
            Snap {
                graph,
                id,
                playing: ps.get(12).is_some_and(|b| *b != 0),
                speed: f32_at(&ps, 8),
                target: f32_at(&wt, 8),
                fade: f32_at(&wt, 12),
                looped: md.get(2).is_some_and(|b| *b != 0),
                priority: md.get(0..2).map(|b| u16::from_le_bytes([b[0], b[1]])).unwrap_or(0),
                play_gen: gen_from_ps(&ps),
                plays: md.get(3).copied().unwrap_or(0),
            },
            f64_at(&ps, 0),
        )
    };
    let me = crate::runtime::inst_value(lua, animator)?;
    let old = lua.app_data_mut::<Mirrored>().and_then(|mut m| m.slots.remove(&(animator, slot)));
    let call = |op: &str, track: &Value, s: &Snap| -> mlua::Result<Value> {
        helper.call((op, me.clone(), track.clone(), s.id.clone(), s.looped, s.priority, s.fade, s.target, s.speed, time))
    };
    // Server Authority: an Animator this client predicts (the
    // server-authority Animate sets it On) plays its own locomotion tracks,
    // so server slots matching an animation already loaded locally aren't
    // mirrored onto it too (Studio 0.749: the same 9 tracks on each side,
    // not 18). Server-only tracks that the client never loaded (e.g. a
    // server-played carry or emote animation) still mirror onto the client.
    let predicted = crate::runtime::world(lua).is_ok_and(|w| w.authority.server && w.predicted.on.contains(&animator));
    let skip_predicted = predicted && !snap.id.is_empty() && anim_tracks::has_local_track(lua, animator, &snap.id);
    // Every slot of one asset drives the one copy of it here, made by the
    // first Play and kept while the Animator is: AnimationPlayed fires at each
    // Play, a stop of either stops it, the copy takes each change as a
    // script's call (REE src/animation/mod.rs receive; tools/parity/expected/
    // loopback/animation_replication.txt "A RigM ... tracks 1", "played 2
    // again 1", "C RigM ... stopped 2 ended 1").
    let driven_elsewhere = |id: &str| {
        let key = anim_tracks::anim_id_key(id);
        lua.app_data_ref::<Mirrored>().is_some_and(|m| {
            m.slots.iter().any(|((a, i), (_, s))| *a == animator && *i != slot && s.playing && anim_tracks::anim_id_key(&s.id) == key)
        })
    };
    if snap.id.is_empty() || skip_predicted {
        // The track ended on the server (faded out) or is played locally: end
        // ours, unless another slot of its asset still plays it.
        if let Some((track, s)) = old {
            if s.playing && !driven_elsewhere(&s.id) && anim_tracks::is_playing(lua, &track) {
                anim_tracks::copy_stop(lua, &track, 0.0)?;
            }
        }
        return Ok(());
    }
    let (track, prev) = match old {
        Some((track, s)) if s.id == snap.id => (track, Some(s)),
        other => {
            if let Some((track, s)) = other {
                if s.playing && !driven_elsewhere(&s.id) && anim_tracks::is_playing(lua, &track) {
                    anim_tracks::copy_stop(lua, &track, 0.0)?;
                }
            }
            let key = (animator, anim_tracks::anim_id_key(&snap.id).to_string());
            let kept = lua.app_data_ref::<Mirrored>().and_then(|m| m.copies.get(&key).cloned());
            let t = match kept {
                Some(t) => t,
                None => {
                    let t = call("load", &Value::Nil, &snap)?;
                    anim_tracks::mark_mirrored(lua, &t);
                    if let Some(mut m) = lua.app_data_mut::<Mirrored>() {
                        m.copies.insert(key, t.clone());
                    }
                    t
                }
            };
            (t, None)
        }
    };
    apply_parameters(lua, &track, &snap, prev.as_ref())?;
    let prev_playing = prev.as_ref().is_some_and(|p| p.playing);
    match &prev {
        Some(p) => {
            if p.looped != snap.looped {
                call("looped", &track, &snap)?;
            }
            if p.priority != snap.priority {
                call("priority", &track, &snap)?;
            }
        }
        // (a Play carries the Looped and Priority, which the copy takes first)
        None if snap.playing => {
            call("meta", &track, &snap)?;
        }
        None => {}
    }
    match (prev_playing, snap.playing) {
        (false, true) => {
            call("play", &track, &snap)?;
        }
        (true, false) => {
            anim_tracks::copy_stop(lua, &track, f64::from(snap.fade))?;
        }
        (true, true) => {
            let p = prev.as_ref().expect("prev");
            if p.plays != snap.plays {
                call("play", &track, &snap)?;
            } else {
                if p.speed != snap.speed {
                    call("speed", &track, &snap)?;
                }
                if p.target != snap.target || p.fade != snap.fade {
                    call("weight", &track, &snap)?;
                }
                // (a TimePosition write: the copy's time moves, no Play)
                if p.play_gen != snap.play_gen {
                    call("time", &track, &snap)?;
                }
            }
        }
        (false, false) => {}
    }
    if let Some(mut m) = lua.app_data_mut::<Mirrored>() {
        m.slots.insert((animator, slot), (track, snap));
    }
    Ok(())
}

/// Stops and removes any server-mirrored slot on `animator` whose animation
/// matches `asset_id` (called when a predicted client Animator loads its own
/// local track for that animation, avoiding duplicates if the server slot
/// arrived a frame earlier).
pub fn drop_mirrored_for(lua: &Lua, animator: Ref, asset_id: &str) {
    let want = anim_tracks::anim_id_key(asset_id);
    if want.is_empty() {
        return;
    }
    let matches: Vec<(usize, Value, Snap)> = {
        let Some(mut m) = lua.app_data_mut::<Mirrored>() else { return };
        let keys: Vec<(Ref, usize)> = m
            .slots
            .iter()
            .filter(|((a, _), (_, s))| *a == animator && anim_tracks::anim_id_key(&s.id) == want)
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| m.slots.remove(&k).map(|(t, s)| (k.1, t, s)))
            .collect()
    };
    if matches.is_empty() {
        return;
    }
    let Some(helper) = helper(lua) else { return };
    let Ok(me) = crate::runtime::inst_value(lua, animator) else { return };
    for (_, track, s) in matches {
        if s.playing {
            let _ = helper.call::<Value>((
                "stop",
                me.clone(),
                track,
                s.id,
                s.looped,
                s.priority,
                0.0f32,
                s.target,
                s.speed,
                0.0f64,
            ));
        }
    }
}

// ------------------------------------------------------ combined updates
//
// A game server doesn't use the slots: the character's owner fires
// `Animator.OnCombinedUpdate` for each change to one of its tracks; the
// server plays its own copy and forwards the update to the other clients.

/// `OnCombinedUpdate`'s last argument: which of the others to apply.
pub mod mask {
    /// Play (bool true) or Stop (bool false).
    pub const PLAY: i64 = 0x01;
    pub const WEIGHT: i64 = 0x02;
    pub const SPEED: i64 = 0x04;
    pub const TIME: i64 = 0x08;
    pub const PRIORITY: i64 = 0x10;
    pub const LOOPED: i64 = 0x40;
}

/// One `Animator.OnCombinedUpdate(animation, playing, fadeTime, weight,
/// speed, timePosition, priority, looped, mask)`.
#[derive(Clone, Debug, PartialEq)]
pub struct CombinedUpdate {
    pub id: String,
    pub playing: bool,
    pub fade: f32,
    pub weight: f32,
    pub speed: f32,
    pub time: f32,
    /// AnimationPriority enum value; Core (1000) when the PRIORITY bit is clear.
    pub priority: u32,
    pub looped: bool,
    pub mask: i64,
}

/// AnimationPriority.Core, which senders write when the priority bit is clear.
const CORE: u32 = 1000;

/// What the owner last sent for each (Animator, animation id).
#[derive(Default)]
pub struct OwnerSent(HashMap<(Ref, String), Snap>);

/// The owner's side: an update for every change to the tracks of
/// `animators` since the last call. A Play carries the priority and looped
/// bits too (what `AnimationTrack::play` sends once its clip has loaded);
/// ending a track sends its Stop. Tracks [`apply_remote`] made for the
/// server's own updates aren't the owner's and aren't sent back.
pub fn owner_updates(lua: &Lua, animators: &std::collections::HashSet<Ref>, sent: &mut OwnerSent) -> Vec<(Ref, CombinedUpdate)> {
    let reps = anim_tracks::replicated_state(lua);
    let made: std::collections::HashSet<Ref> = lua
        .app_data_ref::<RemoteTracks>()
        .map(|r| r.0.values().filter_map(|(t, _)| <crate::runtime::LInst as mlua::FromLua>::from_lua(t.clone(), lua).ok().map(|l| l.0)).collect())
        .unwrap_or_default();
    let Ok(w) = crate::runtime::world(lua) else { return Vec::new() };
    // One state per (Animator, id): a playing track wins over a fading one.
    let mut now: HashMap<(Ref, String), (Snap, f64)> = HashMap::new();
    for t in reps.iter().filter(|t| animators.contains(&t.owner) && !made.contains(&t.track)) {
        let Some(id) = t.anim.and_then(|a| rustudio_core::doc::content_string(w.d().prop(a, "AnimationId"))) else { continue };
        let snap = Snap {
            graph: GraphParams::default(),
            id: id.clone(),
            playing: t.playing,
            speed: t.speed as f32,
            target: t.target as f32,
            fade: t.fade as f32,
            looped: t.looped,
            priority: t.priority.min(u32::from(u16::MAX)) as u16,
            play_gen: (t.play_gen & 0x00FF_FFFF) as u32,
            plays: t.plays as u8,
        };
        let key = (t.owner, id);
        if now.get(&key).is_none_or(|(s, _)| !s.playing) {
            now.insert(key, (snap, t.time));
        }
    }
    drop(w);
    let update = |animator: Ref, s: &Snap, time: f64, mask: i64| {
        (
            animator,
            CombinedUpdate {
                id: s.id.clone(),
                playing: s.playing,
                fade: s.fade,
                weight: s.target,
                speed: s.speed,
                time: if mask & mask::TIME != 0 { time as f32 } else { 0.0 },
                priority: if mask & mask::PRIORITY != 0 { u32::from(s.priority) } else { CORE },
                looped: s.looped,
                mask,
            },
        )
    };
    let mut out = Vec::new();
    for (key, (snap, time)) in &now {
        let changed = match sent.0.get(key) {
            None if snap.playing => mask::PLAY | mask::PRIORITY | mask::LOOPED,
            None => 0,
            Some(old) if old.playing != snap.playing => {
                if snap.playing {
                    mask::PLAY | mask::PRIORITY | mask::LOOPED
                } else {
                    mask::PLAY
                }
            }
            Some(old) if snap.playing => {
                let mut m = 0;
                if (old.speed - snap.speed).abs() > 1e-3 {
                    m |= mask::SPEED;
                }
                if (old.target - snap.target).abs() > 1e-3 || old.fade != snap.fade {
                    m |= mask::WEIGHT;
                }
                if old.priority != snap.priority {
                    m |= mask::PRIORITY;
                }
                if old.looped != snap.looped {
                    m |= mask::LOOPED;
                }
                m
            }
            Some(_) => 0,
        };
        if changed != 0 {
            out.push(update(key.0, snap, *time, changed));
            sent.0.insert(key.clone(), snap.clone());
        }
    }
    let ended: Vec<(Ref, String)> = sent.0.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
    for key in ended {
        let old = sent.0.remove(&key).expect("sent key");
        if old.playing {
            out.push(update(key.0, &Snap { playing: false, ..old }, 0.0, mask::PLAY));
        }
    }
    out
}

/// The tracks the server's updates run on this client.
#[derive(Default)]
struct RemoteTracks(HashMap<(Ref, String), (Value, bool)>);

/// A server update, applied to its Animator's copy here (a client side
/// ref) as Studio's handler does: speed, weight, then play / stop (a Stop
/// for a track that isn't playing plays it first with a 0.1 s fade, so
/// there is something to fade out), then time position, priority and
/// looped. The track is the one this handler made for the animation, else
/// one of it already playing on the Animator (on this client's own
/// character: its Animate script's, which the server's updates then
/// adjust, as a server script playing on the character does); only Play
/// creates one.
pub fn apply_remote(lua: &Lua, animator: Ref, u: &CombinedUpdate) -> mlua::Result<()> {
    let Some(helper) = helper(lua) else { return Ok(()) };
    if lua.app_data_ref::<RemoteTracks>().is_none() {
        lua.set_app_data(RemoteTracks::default());
    }
    let key = (animator, u.id.clone());
    // (track, playing, made here)
    let mut entry = lua.app_data_ref::<RemoteTracks>().and_then(|r| r.0.get(&key).cloned()).map(|(t, p)| (t, p, true));
    let me = crate::runtime::inst_value(lua, animator)?;
    if entry.is_none() {
        let found: Value = helper.call(("find", me.clone(), Value::Nil, u.id.clone(), u.looped, u.priority, u.fade, u.weight, u.speed, u.time))?;
        if !found.is_nil() {
            entry = Some((found, true, false));
        }
    }
    let call = |op: &str, track: &Value, fade: f32| -> mlua::Result<Value> {
        helper.call((op, me.clone(), track.clone(), u.id.clone(), u.looped, u.priority, fade, u.weight, u.speed, u.time))
    };
    let finite = |v: f32| v.is_finite();
    if let Some((track, ..)) = &entry {
        if u.mask & mask::SPEED != 0 && finite(u.speed) {
            call("speed", track, u.fade)?;
        }
        if u.mask & mask::WEIGHT != 0 && finite(u.weight) && finite(u.fade) {
            call("weight", track, u.fade)?;
        }
    }
    if u.mask & mask::PLAY != 0 && finite(u.fade) && finite(u.weight) && finite(u.speed) {
        let (track, made) = match &entry {
            Some((track, _, made)) => (track.clone(), *made),
            None => (call("loadplain", &Value::Nil, u.fade)?, true),
        };
        if u.playing {
            call("play", &track, u.fade)?;
        } else {
            if !entry.as_ref().is_some_and(|(_, playing, _)| *playing) {
                call("play", &track, 0.1)?;
            }
            call("stop", &track, u.fade)?;
        }
        entry = Some((track, u.playing, made));
    }
    if let Some((track, ..)) = &entry {
        if u.mask & mask::TIME != 0 && finite(u.time) {
            call("time", track, u.fade)?;
        }
        if u.mask & mask::PRIORITY != 0 {
            call("priority", track, u.fade)?;
        }
        if u.mask & mask::LOOPED != 0 {
            call("looped", track, u.fade)?;
        }
    }
    if let (Some((track, playing, true)), Some(mut r)) = (entry, lua.app_data_mut::<RemoteTracks>()) {
        r.0.insert(key, (track, playing));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::doc::Document;
    use crate::runtime::{LInst, RunMode, Runtime, World};
    use mlua::{FromLua, Table};

    #[test]
    fn late_graph_overrides_are_checked_before_the_first_pose() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Edit));
        rt.bind_globals().unwrap();
        let apply = rt.lua.create_function(|lua, (me, id): (Value, String)| {
            anim_tracks::mark_mirrored(lua, &me);
            let mut p = GraphParams::default();
            p.set("Rate", Parameter::Number(2.0));
            p.set("Reverse", Parameter::Number(2.0));
            p.set("Unknown", Parameter::Bool(true));
            anim_tracks::receive_graph(lua, &me, &id, &p, None)
        }).unwrap();
        let f = rt.lua.load(r#"
            local defer, apply = ...
            local m = Instance.new("Model", workspace)
            local animator = Instance.new("Animator", Instance.new("AnimationController", m))
            local root, limb = Instance.new("Part", m), Instance.new("Part", m)
            root.Name = "Root"; limb.Name = "Limb"
            local motor = Instance.new("Motor6D", root)
            motor.Part0 = root; motor.Part1 = limb
            local provider = game:GetService("AnimationClipProvider")
            local seq = Instance.new("KeyframeSequence")
            for i = 0, 1 do
                local k = Instance.new("Keyframe", seq); k.Time = i
                local p = Instance.new("Pose", k); p.Name = "Root"
                local q = Instance.new("Pose", p); q.Name = "Limb"
                q.CFrame = CFrame.new(4 * i, 0, 0)
            end
            local a = Instance.new("Animation")
            a.AnimationId = provider:RegisterAnimationClip(seq)
            local plain = animator:LoadAnimation(a)
            apply(plain, a.AnimationId)
            assert(plain:GetParameter("Rate") == nil)
            local g = Instance.new("AnimationGraphDefinition")
            g:SetAttribute("Rate", 1); g:SetAttribute("Reverse", false)
            local output = Instance.new("AnimationNodeDefinition", g)
            output.NodeType = Enum.AnimationNodeType.GraphOutput
            local source = Instance.new("AnimationNodeDefinition", g)
            source.NodeType = Enum.AnimationNodeType.ClipNode
            source:SetAttribute("AnimationId", a.AnimationId)
            source:SetAttribute("Speed", "param::Rate")
            local wire = Instance.new("ObjectValue", output); wire.Name = "Pose"; wire.Value = source
            a.AnimationId = provider:RegisterAnimationClip(g)
            local t = animator:LoadAnimation(a)
            -- (on a busy computer the first clip can use up the load budget
            -- of this step: the graph then loads in the next one)
            animator:StepAnimations(0)
            apply(t, "rbxtemp://clip/999")
            assert(t:GetParameter("Rate") == 1)
            defer(t, a.AnimationId)
            apply(t, a.AnimationId)
            t:Play(0)
            animator:StepAnimations(0.25)
            assert(t:GetParameter("Rate") == 2)
            assert(t:GetParameter("Reverse") == false and t:GetParameter("Unknown") == nil)
            assert(math.abs(motor.Transform.X - 2) < 0.0001, tostring(motor.Transform.X))
        "#).into_function().unwrap();
        let thread = rt.lua.create_thread(f).unwrap();
        crate::runtime::security::set(&thread, crate::runtime::security::PLUGIN_IDENT);
        let defer = rt.lua.create_function(anim_tracks::defer_registered_clip).unwrap();
        thread.resume::<()>((defer, apply)).unwrap();
    }

    /// The owner's Play goes out with its priority and looped bits, its
    /// Stop as a Stop; another client's Animator runs the same animation
    /// from those updates and stops it again.
    #[test]
    fn owner_updates_play_and_stop_on_another_animator() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let rigs: Table = lua
            .load(
                r#"
local function animator(name)
    local m = Instance.new("Model", workspace); m.Name = name
    return Instance.new("Animator", Instance.new("AnimationController", m))
end
local owner, other = animator("Owner"), animator("Other")
local clip = Instance.new("CurveAnimation"); clip.Loop = true
local a = Instance.new("Animation")
a.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local t = owner:LoadAnimation(a)
t.Priority = Enum.AnimationPriority.Action
t.Looped = true
t:Play(0.2, 1, 1)
return {owner = owner, other = other, track = t, id = a.AnimationId}
"#,
            )
            .eval()
            .unwrap();
        let inst = |k: &str| LInst::from_lua(rigs.get::<Value>(k).unwrap(), lua).unwrap().0;
        let (owner, other) = (inst("owner"), inst("other"));
        let id: String = rigs.get("id").unwrap();
        let mut sent = OwnerSent::default();
        let animators = std::collections::HashSet::from([owner]);

        let play = owner_updates(lua, &animators, &mut sent);
        assert_eq!(play.len(), 1, "{play:?}");
        let (from, u) = &play[0];
        assert_eq!(*from, owner);
        assert_eq!((u.id.as_str(), u.playing, u.mask), (id.as_str(), true, mask::PLAY | mask::PRIORITY | mask::LOOPED));
        assert_eq!((u.priority, u.looped, u.fade, u.weight, u.speed), (2, true, 0.2, 1.0, 1.0));
        assert!(owner_updates(lua, &animators, &mut sent).is_empty(), "nothing changed");

        apply_remote(lua, other, u).unwrap();
        let playing: Vec<String> = lua
            .load("local o = ... local r = {} for _, t in o:GetPlayingAnimationTracks() do if t.IsPlaying then table.insert(r, t.Animation.AnimationId) end end return r")
            .call::<Vec<String>>(rigs.get::<Value>("other").unwrap())
            .unwrap();
        assert_eq!(playing, vec![id.clone()]);

        lua.load("local t = ... t:Stop(0.3)").call::<()>(rigs.get::<Value>("track").unwrap()).unwrap();
        let stop = owner_updates(lua, &animators, &mut sent);
        assert_eq!(stop.len(), 1, "{stop:?}");
        assert_eq!((stop[0].1.playing, stop[0].1.mask, stop[0].1.fade), (false, mask::PLAY, 0.3));
        apply_remote(lua, other, &stop[0].1).unwrap();
        let still: usize = lua
            .load("local o = ... local n = 0 for _, t in o:GetPlayingAnimationTracks() do if t.IsPlaying then n += 1 end end return n")
            .call(rigs.get::<Value>("other").unwrap())
            .unwrap();
        assert_eq!(still, 0);
        rt.leave();
    }
}

/// Client: collects non-mirrored active tracks playing on the local player's
/// character Animator so they replicate back to the server Animator (Studio
/// lets the client own its character's Animator and replicates tracks to server).
pub fn collect_client_tracks(lua: &Lua, animator: Ref) -> Vec<ClientTrackSnap> {
    let Ok(w) = crate::runtime::world(lua) else { return Vec::new() };
    if w.side != Side::Client {
        return Vec::new();
    }
    drop(w);
    let reps = anim_tracks::replicated_state(lua);
    let Ok(w) = crate::runtime::world(lua) else { return Vec::new() };
    let mut out = Vec::new();
    for t in reps {
        if t.owner != animator || t.mirrored {
            continue;
        }
        let id = t
            .anim
            .and_then(|a| rustudio_render::scene::content_string(w.d().prop(a, "AnimationId")))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        out.push(ClientTrackSnap {
            graph: if t.playable_graph && !w.authority.server {
                anim_tracks::graph_snapshot(lua, t.track, &id, w.time)
            } else {
                GraphParams::default()
            },
            track: t.track,
            id,
            playing: t.playing,
            speed: t.speed as f32,
            target: t.target as f32,
            fade: t.fade as f32,
            time: t.time,
            looped: t.looped,
            priority: t.priority as u16,
            play_gen: (t.play_gen & 0x00FF_FFFF) as u32,
            plays: t.plays as u8,
        });
        if out.len() >= SLOTS {
            break;
        }
    }
    out
}

/// Server: mirrors the owning client's character tracks onto `server_animator`,
/// tagging them with `from_player` so `publish` forwards them to every other
/// client without echoing them back to the originating player.
pub fn sync_from_client(lua: &Lua, server_animator: Ref, from_player: Ref, tracks: &[ClientTrackSnap]) {
    let exists = crate::runtime::world(lua)
        .is_ok_and(|w| w.side == Side::Server && w.d().class_of(server_animator).is_some_and(|c| c == "Animator"));
    if !exists {
        return;
    }
    if tracks.is_empty()
        && lua
            .app_data_ref::<ClientMirrored>()
            .is_none_or(|m| !m.by_animator.contains_key(&server_animator))
    {
        return;
    }
    if lua.app_data_ref::<ClientMirrored>().is_none() {
        lua.set_app_data(ClientMirrored::default());
    }
    let helper = {
        let mut m = lua.app_data_mut::<ClientMirrored>().expect("client mirrored");
        if m.helper.is_none() {
            m.helper = lua.load(HELPER).set_name("=rustudio.anim_replicate_c2s").eval::<Function>().ok();
        }
        m.helper.clone()
    };
    let Some(helper) = helper else { return };
    if let Err(e) = sync_from_client_inner(lua, &helper, server_animator, from_player, tracks) {
        if let Ok(mut w) = crate::runtime::world(lua) {
            w.output.push((rustudio_core::log::Level::Warn, format!("Animator C->S replication: {e}")));
        }
    }
}

fn apply_parameters(lua: &Lua, track: &Value, snap: &Snap, prev: Option<&Snap>) -> mlua::Result<()> {
    if !snap.graph.is_empty() && prev.is_none_or(|p| p.graph != snap.graph) {
        anim_tracks::receive_graph(lua, track, &snap.id, &snap.graph, prev.map(|p| &p.graph))?;
    }
    Ok(())
}

fn sync_from_client_inner(
    lua: &Lua,
    helper: &Function,
    server_animator: Ref,
    from_player: Ref,
    tracks: &[ClientTrackSnap],
) -> mlua::Result<()> {
    let me = crate::runtime::inst_value(lua, server_animator)?;
    let ClientTracks { slots: mut existing, mut copies, mut rate } = lua
        .app_data_mut::<ClientMirrored>()
        .and_then(|mut m| m.by_animator.remove(&server_animator))
        .unwrap_or_default();
    let mut next: HashMap<Ref, (Value, Snap)> = HashMap::with_capacity(tracks.len());
    let call = |op: &str, track: &Value, s: &Snap, time: f64| -> mlua::Result<Value> {
        helper.call((op, me.clone(), track.clone(), s.id.clone(), s.looped, s.priority, s.fade, s.target, s.speed, time))
    };
    for ct in tracks {
        let mut snap = Snap {
            graph: ct.graph.clone(),
            id: ct.id.clone(),
            playing: ct.playing,
            speed: ct.speed,
            target: ct.target,
            fade: ct.fade,
            looped: ct.looped,
            priority: ct.priority,
            play_gen: ct.play_gen,
            plays: ct.plays,
        };
        // (the client's tracks of one asset drive one copy, as a server's
        // drive one on its clients: sync_slot)
        let (track, prev) = match existing.remove(&ct.track) {
            Some((track, s)) if s.id == snap.id => (track, Some(s)),
            other => {
                if let Some((track, s)) = other {
                    if s.playing && anim_tracks::is_playing(lua, &track) {
                        anim_tracks::copy_stop(lua, &track, 0.0)?;
                    }
                }
                let key = anim_tracks::anim_id_key(&snap.id).to_string();
                let t = match copies.get(&key) {
                    Some(t) => t.clone(),
                    None => {
                        let t = call("load", &Value::Nil, &snap, ct.time)?;
                        anim_tracks::mark_mirrored_from_client(lua, &t, from_player);
                        copies.insert(key, t.clone());
                        t
                    }
                };
                (t, None)
            }
        };
        if !snap.graph.is_empty() && prev.as_ref().is_none_or(|p| p.graph != snap.graph) {
            let w = crate::runtime::world(lua)?;
            if w.authority.server || !rate.allow(w.time) {
                snap.graph = prev.as_ref().map(|p| p.graph.clone()).unwrap_or_default();
            }
        }
        apply_parameters(lua, &track, &snap, prev.as_ref())?;
        let prev_playing = prev.as_ref().is_some_and(|p| p.playing);
        match &prev {
            Some(p) => {
                if p.looped != snap.looped {
                    call("looped", &track, &snap, ct.time)?;
                }
                if p.priority != snap.priority {
                    call("priority", &track, &snap, ct.time)?;
                }
            }
            None if snap.playing => {
                call("meta", &track, &snap, ct.time)?;
            }
            None => {}
        }
        match (prev_playing, snap.playing) {
            (false, true) => {
                call("play", &track, &snap, ct.time)?;
            }
            (true, false) => {
                anim_tracks::copy_stop(lua, &track, f64::from(snap.fade))?;
            }
            (true, true) => {
                let p = prev.as_ref().expect("prev");
                if p.plays != snap.plays {
                    call("play", &track, &snap, ct.time)?;
                } else {
                    if p.speed != snap.speed {
                        call("speed", &track, &snap, ct.time)?;
                    }
                    if p.target != snap.target || p.fade != snap.fade {
                        call("weight", &track, &snap, ct.time)?;
                    }
                    if p.play_gen != snap.play_gen {
                        call("time", &track, &snap, ct.time)?;
                    }
                }
            }
            (false, false) => {}
        }
        next.insert(ct.track, (track, snap));
    }
    // End tracks that are no longer active on the client (unless another of
    // the client's tracks of its asset still plays the copy).
    for (_, (track, s)) in existing {
        let key = anim_tracks::anim_id_key(&s.id);
        let driven = next.values().any(|(_, n)| n.playing && anim_tracks::anim_id_key(&n.id) == key);
        if s.playing && !driven && anim_tracks::is_playing(lua, &track) {
            anim_tracks::copy_stop(lua, &track, 0.0)?;
        }
    }
    if !next.is_empty() || !copies.is_empty() {
        if let Some(mut m) = lua.app_data_mut::<ClientMirrored>() {
            m.by_animator.insert(server_animator, ClientTracks { slots: next, copies, rate });
        }
    }
    Ok(())
}
