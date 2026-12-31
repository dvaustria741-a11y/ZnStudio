//! Voice: AudioDeviceInput, the voice chat between the players of a rustudio
//! session, and VoiceChatService's default voice. (Roblox's own voice
//! servers are closed to other clients, so rustudio's players only ever hear
//! each other.)
//!
//! - A client whose player has an unmuted voice that can be heard asks for
//!   the microphone (microphone.rs decides). It plays into the graph and goes
//!   to the server as [`Packet`]s; AudioDeviceInput.Active says it is on.
//! - The server passes a player's packets on to those who may hear them
//!   ([`hearers`]: Muted, AccessType and the access list of the player's
//!   AudioDeviceInputs). A client's AudioDeviceInput plays the voice of its
//!   Player, checking the same again for its own copy.
//! - Default voice with UseAudioApi Enabled is voice_default.luau. Otherwise
//!   it has no instances: each voice is played from its character
//!   ([`mix_default`]).
//! - A client without the focus is silent but for the voice of the player at
//!   this computer (media.rs `render`): whoever tests with several clients
//!   speaks in one and is heard in the others.
//! - Players don't hear themselves out of their own character
//!   ([`is_own_voice`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

#[path = "media_voice_chat.rs"]
pub mod chat;

use super::{arg, in_dm, local_player, media, one, pb, pe, pf, pref};
use crate::microphone::{self, Microphone};
use crate::runtime::*;
use crate::voice_stream::{Packet, Speaker};
use rustudio_core::doc::Document;
use rustudio_core::mech;

pub struct Voice {
    microphone: microphone::User,
    /// Whether this client's voice was on at its last step.
    is_live: bool,
    /// Every AudioDeviceInput in the DataModel, from `nodes`.
    inputs: Vec<Ref>,
    nodes: Arc<[(Ref, String)]>,
    /// The other players, by Player, as their packets come in.
    speakers: HashMap<Ref, Speaker>,
    /// When each of them was last heard (World::time).
    heard_at: HashMap<Ref, f64>,
    /// This block of each player's voice: their AudioDeviceInputs share it.
    blocks: HashMap<Ref, Option<Vec<f32>>>,
    /// The left and right gain each default voice ended its last block on.
    gains: HashMap<Ref, (f32, f32)>,
    outgoing: Outgoing,
    /// On the server: the players whose microphone is on.
    speaking: HashSet<Ref>,
    is_default_begun: bool,
    chat: chat::Chat,
    /// The browser version said that it has no microphone.
    is_web_told: bool,
}

/// What a client has for the server.
#[derive(Default)]
pub struct Outgoing {
    pub packets: Vec<Packet>,
    /// The player's microphone went on or off.
    pub active: Option<bool>,
}

impl Voice {
    fn new(microphone: &Arc<Microphone>) -> Self {
        Self {
            microphone: microphone.user(),
            is_live: false,
            inputs: Vec::new(),
            nodes: Arc::from(Vec::new()),
            speakers: HashMap::new(),
            heard_at: HashMap::new(),
            chat: chat::Chat::default(),
            blocks: HashMap::new(),
            gains: HashMap::new(),
            outgoing: Outgoing::default(),
            speaking: HashSet::new(),
            is_default_begun: false,
            is_web_told: false,
        }
    }
}

pub fn install(lua: &Lua) {
    use_microphone(lua, microphone::shared());
}

fn voice(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Voice>> {
    lua.app_data_mut::<Voice>().ok_or_else(|| rt_err("voice state missing"))
}

/// Gives this VM another microphone than the computer's (tests).
pub fn use_microphone(lua: &Lua, microphone: &Arc<Microphone>) {
    lua.set_app_data(Voice::new(microphone));
}

// ---------------------------------------------------------- who hears whom

const DENY: u32 = 1; // Enum.AccessModifierType.Deny

fn access_list(d: &Document, input: Ref) -> Vec<i64> {
    match d.prop(input, "AccessList") {
        Some(Variant::BinaryString(b)) => {
            let bytes: &[u8] = b.as_ref();
            bytes.as_chunks::<8>().0.iter().map(|id| i64::from_le_bytes(*id)).collect()
        }
        _ => Vec::new(),
    }
}

/// Whether the player with `user_id` may hear this AudioDeviceInput.
fn may_hear(d: &Document, input: Ref, user_id: i64) -> bool {
    let is_listed = access_list(d, input).contains(&user_id);
    // (everyone may by default: Deny with an empty list)
    is_listed != (pe(d, input, "AccessType", DENY) == DENY)
}

fn user_id(d: &Document, player: Ref) -> i64 {
    match d.prop(player, "UserId") {
        Some(Variant::Int64(id)) => id,
        _ => 0,
    }
}

fn players(d: &Document) -> impl Iterator<Item = Ref> + '_ {
    let service = d.find_child(d.dom.root_ref(), "Players").and_then(|r| d.dom.get_by_ref(r));
    let children = service.map_or(&[][..], |s| s.children());
    children.iter().copied().filter(|r| d.class_of(*r).as_deref() == Some("Player"))
}

/// (default voice is on, and is made of instances)
fn default_voice(d: &Document) -> (bool, bool) {
    let Some(service) = d.find_child(d.dom.root_ref(), "VoiceChatService") else { return (true, false) };
    const ENABLED: u32 = 2; // Enum.AudioApiRollout.Enabled
    (pb(d, service, "EnableDefaultVoice", true), pe(d, service, "UseAudioApi", 0) == ENABLED)
}

/// Whether voices are AudioDeviceInputs (UseAudioApi, and its older spelling
/// UseNewAudioApi).
pub fn is_made_of_instances(d: &Document) -> bool {
    default_voice(d).1
}

/// Whether `player` has the default voice that has no instances.
fn has_hidden_voice(d: &Document, inputs: &[Ref], player: Ref) -> bool {
    default_voice(d) == (true, false) && !inputs.iter().any(|i| pref(d, *i, "Player") == Some(player))
}

/// On the server: the other players who may hear `speaker` now.
pub fn hearers(lua: &Lua, speaker: Ref) -> mlua::Result<Vec<Ref>> {
    let v = voice(lua)?;
    let w = world(lua)?;
    let d = w.d();
    let own: Vec<Ref> = v.inputs.iter().copied().filter(|i| pref(d, *i, "Player") == Some(speaker)).collect();
    let is_hidden = has_hidden_voice(d, &own, speaker);
    Ok(players(d)
        .filter(|p| *p != speaker)
        .filter(|p| {
            let id = user_id(d, *p);
            is_hidden || own.iter().any(|i| in_dm(d, *i) && !pb(d, *i, "Muted", false) && may_hear(d, *i, id))
        })
        .collect())
}

/// Whether a wire from `source` to `target` is the local player speaking out
/// of its own character, which it doesn't hear.
pub fn is_own_voice(lua: &Lua, source: Ref, target: Ref) -> mlua::Result<bool> {
    if !voice(lua)?.inputs.contains(&source) {
        return Ok(false);
    }
    let w = world(lua)?;
    Ok(local_player(&w).is_some_and(|me| is_own_mouth(w.d(), me, source, target)))
}

fn is_own_mouth(d: &Document, me: Ref, source: Ref, target: Ref) -> bool {
    pref(d, source, "Player") == Some(me)
        && d.dom.get_by_ref(target).is_some_and(|t| {
            t.class == "AudioEmitter" && pref(d, me, "Character").is_some_and(|c| c == t.parent())
        })
}

// -------------------------------------------------------------------- step

/// Once a frame of a running place, before the graph renders.
pub fn step(lua: &Lua) -> mlua::Result<()> {
    debug_assert!(world(lua)?.mode != RunMode::Edit, "Edit mode has no voice");
    let nodes = media(lua)?.nodes.clone();
    let (is_client, is_server, has_peer) = {
        let mut v = voice(lua)?;
        v.blocks.clear();
        let w = world(lua)?;
        let is_client = (w.side == Side::Client || !w.has_peer) && w.play_peer.is_none();
        (is_client, w.side == Side::Server || !w.has_peer, w.has_peer)
    };
    if !Arc::ptr_eq(&nodes, &voice(lua)?.nodes) {
        note_nodes(lua, nodes)?;
    }
    // Prune departed Players even when `media.nodes` did not change (e.g.
    // default voice mode where players have no AudioDeviceInput nodes).
    {
        let mut v = voice(lua)?;
        if !v.speakers.is_empty() || !v.heard_at.is_empty() || !v.gains.is_empty() || !v.speaking.is_empty() {
            let w = world(lua)?;
            let d = w.d();
            v.speakers.retain(|p, _| d.exists(*p));
            v.heard_at.retain(|p, _| d.exists(*p));
            v.gains.retain(|p, _| d.exists(*p));
            v.speaking.retain(|p| d.exists(*p));
        }
    }
    if is_server {
        begin_default(lua)?;
    }
    if is_client {
        step_client(lua, has_peer)?;
    }
    if is_server {
        let speaking = voice(lua)?.speaking.clone();
        let inputs = voice(lua)?.inputs.clone();
        set_active(lua, &inputs, |p| Some(speaking.contains(&p)))?;
    }
    Ok(())
}

/// The scan found other nodes than before.
fn note_nodes(lua: &Lua, nodes: Arc<[(Ref, String)]>) -> mlua::Result<()> {
    let added: Vec<(Ref, bool)> = {
        let mut v = voice(lua)?;
        let old: HashSet<Ref> = v.nodes.iter().map(|(r, _)| *r).collect();
        let is_input = |class: &str| class == "AudioDeviceInput";
        v.inputs = nodes.iter().filter(|(_, c)| is_input(c)).map(|(r, _)| *r).collect();
        v.nodes = Arc::clone(&nodes);
        let w = world(lua)?;
        let d = w.d();
        v.speakers.retain(|p, _| d.exists(*p));
        v.heard_at.retain(|p, _| d.exists(*p));
        v.gains.retain(|p, _| d.exists(*p));
        v.speaking.retain(|p| d.exists(*p));
        nodes
            .iter()
            .filter(|(r, c)| c.starts_with("Audio") && !old.contains(r))
            .map(|(r, c)| (*r, is_input(c)))
            .collect()
    };
    let service = {
        let w = world(lua)?;
        w.d().find_child(w.d().dom.root_ref(), "SoundService")
    };
    let Some(service) = service else { return Ok(()) };
    for (r, is_input) in added {
        let node = inst_value(lua, r)?;
        let mut w = world(lua)?;
        w.fire(service, "AudioInstanceAdded", vec![node.clone()]);
        if is_input {
            w.fire(service, "AudioDeviceInputAdded", vec![node]);
        }
    }
    Ok(())
}

fn begin_default(lua: &Lua) -> mlua::Result<()> {
    if std::mem::replace(&mut voice(lua)?.is_default_begun, true) || default_voice(world(lua)?.d()) != (true, true) {
        return Ok(());
    }
    let f = lua.load(include_str!("voice_default.luau")).set_name("=VoiceChatService").into_function()?;
    let thread = lua.create_thread(f)?;
    security::set(&thread, security::CORE);
    let (min, max) = mech::VOICE_LEGACY_BOUNDS;
    resume(lua, &thread, vec![Value::Number(min.into()), Value::Number(max.into())]);
    Ok(())
}

fn step_client(lua: &Lua, has_peer: bool) -> mlua::Result<()> {
    let Some(me) = local_player(&*world(lua)?) else {
        voice(lua)?.microphone.release();
        return Ok(());
    };
    let (own, my_id, has_voice, is_needed, has_company) = {
        let v = voice(lua)?;
        let w = world(lua)?;
        let m = media(lua)?;
        let d = w.d();
        let own: Vec<Ref> = v.inputs.iter().copied().filter(|i| pref(d, *i, "Player") == Some(me)).collect();
        let has_company = players(d).any(|p| p != me);
        let goes_somewhere = |i: &Ref| reaches_sink(d, &m, me, *i);
        let is_hidden = has_company && has_hidden_voice(d, &own, me);
        let heard: Vec<Ref> = own.iter().copied().filter(|i| in_dm(d, *i) && (has_company || goes_somewhere(i))).collect();
        let has_voice = is_hidden || !heard.is_empty();
        // (the client that has the speakers has the microphone: the focused one)
        let is_needed = !w.input.audio_muted && (is_hidden || heard.iter().any(|i| !pb(d, *i, "Muted", false)));
        (own, user_id(d, me), has_voice, is_needed, has_company)
    };
    if cfg!(target_arch = "wasm32") && is_needed && !std::mem::replace(&mut voice(lua)?.is_web_told, true) {
        let why = "AudioDeviceInput and voice chat are not available in the web version";
        world(lua)?.output.push((rustudio_core::log::Level::Warn, why.into()));
    }
    let (is_live, has_spoken) = {
        let mut v = voice(lua)?;
        if is_needed {
            v.microphone.claim(my_id, has_peer && has_company);
        } else {
            v.microphone.release();
        }
        let packets = v.microphone.take_packets();
        let has_spoken = !packets.is_empty();
        v.outgoing.packets.extend(packets);
        let is_live = is_needed && v.microphone.is_live();
        if is_live != v.is_live {
            v.is_live = is_live;
            v.outgoing.active = Some(is_live);
            if is_live {
                v.speaking.insert(me);
            } else {
                v.speaking.remove(&me);
            }
        }
        (is_live, has_spoken)
    };
    set_active(lua, &own, |p| (p == me).then_some(is_live))?;
    chat::step(lua, me, chat::Now { has_voice, is_live, has_spoken })
}

/// Whether `input` is wired to something that is actually listening (skipping
/// the player's own mouth and any AudioSpeechToText that is disabled or not
/// yet allowed, so neither opens the microphone).
fn reaches_sink(d: &Document, m: &super::Media, me: Ref, input: Ref) -> bool {
    let mut stack = vec![input];
    let mut seen = HashSet::new();
    seen.insert(input);
    while let Some(cur) = stack.pop() {
        let outgoing = m.endpoint_wires.get(&cur).into_iter().flatten().filter_map(|wire| {
            let ends = m.wires.get(wire).filter(|w| w.connected).and_then(|w| w.ends.as_ref())?;
            (ends.0 == cur).then_some(ends.2)
        });
        for target in outgoing {
            if is_own_mouth(d, me, input, target) || is_core_meter(d, target) {
                continue;
            }
            if d.class_of(target).as_deref() == Some("AudioSpeechToText") {
                let allowed = matches!(
                    rustudio_core::speech::speech_to_text(),
                    rustudio_core::speech::Access::Yes(_)
                );
                if pb(d, target, "Enabled", false) && allowed && crate::speech::signed_in() != Some(false) {
                    return true;
                }
                continue;
            }
            let has_more = m.endpoint_wires.get(&target).into_iter().flatten().any(|wire| {
                m.wires.get(wire).filter(|w| w.connected).and_then(|w| w.ends.as_ref()).is_some_and(|e| e.0 == target)
            });
            if !has_more {
                return true;
            }
            if seen.insert(target) {
                stack.push(target);
            }
        }
    }
    false
}

/// Whether `target` is where Roblox's CoreScripts measure a voice for its
/// icon. Their meters listen as long as the player is there.
fn is_core_meter(d: &Document, target: Ref) -> bool {
    let service = d.find_child(d.dom.root_ref(), "RobloxReplicatedStorage");
    d.class_of(target).as_deref() == Some("AudioAnalyzer") && service.is_some_and(|s| d.is_ancestor(s, target))
}

/// AudioDeviceInput.Active, which only the engine writes.
fn set_active(lua: &Lua, inputs: &[Ref], active: impl Fn(Ref) -> Option<bool>) -> mlua::Result<()> {
    for &i in inputs {
        let change = {
            let w = world(lua)?;
            let d = w.d();
            let want = pref(d, i, "Player")
                .and_then(&active)
                .map(|on| on && in_dm(d, i) && !pb(d, i, "Muted", false));
            want.filter(|on| d.exists(i) && *on != pb(d, i, "Active", false))
        };
        if let Some(on) = change {
            store_prop(lua, i, "Active", Variant::Bool(on))?;
        }
    }
    Ok(())
}

/// What the client's player said since the last call.
pub fn take_outgoing(lua: &Lua) -> Outgoing {
    voice(lua).map(|mut v| std::mem::take(&mut v.outgoing)).unwrap_or_default()
}

/// A client receives what `speaker` (a Player) says.
pub fn receive(lua: &Lua, speaker: Ref, packet: Packet) {
    let now = world(lua).map_or(0.0, |w| w.time);
    if let Ok(mut v) = voice(lua) {
        v.heard_at.insert(speaker, now);
        v.speakers.entry(speaker).or_default().receive(packet);
    }
}

/// The server learns that `player`'s microphone went on or off.
pub fn set_speaking(lua: &Lua, player: Ref, is_on: bool) {
    let Ok(mut v) = voice(lua) else { return };
    if is_on {
        v.speaking.insert(player);
    } else {
        v.speaking.remove(&player);
    }
}

// --------------------------------------------------------------- the graph

/// `player`'s voice for this block of `n` frames.
fn block(v: &mut Voice, me: Option<Ref>, player: Ref, n: usize) -> Option<&Vec<f32>> {
    let Voice { blocks, speakers, microphone, .. } = v;
    let block = blocks.entry(player).or_insert_with(|| {
        if Some(player) == me {
            microphone.read(n)
        } else {
            speakers.get_mut(&player)?.read(n)
        }
    });
    block.as_ref()
}

/// What comes out of an AudioDeviceInput: its Player's voice, for a listener
/// who may hear it. Nothing on the server. `voices_only`: just the voice of
/// the player at this computer (the focused client plays the others).
pub fn output(lua: &Lua, node: Ref, n: usize, voices_only: bool) -> mlua::Result<Option<super::dsp::Buf>> {
    let w = world(lua)?;
    let d = w.d();
    let me = local_player(&w);
    let (Some(player), Some(me)) = (pref(d, node, "Player"), me) else { return Ok(None) };
    if pb(d, node, "Muted", false) || pb(d, node, "MutedByLocalUser", false) || !may_hear(d, node, user_id(d, me)) {
        return Ok(None);
    }
    let volume = pf(d, node, "Volume", 1.0);
    let mut v = voice(lua)?;
    if voices_only && !is_at_this_computer(d, &v, player) || v.chat.is_silenced(user_id(d, player)) {
        return Ok(None);
    }
    Ok(block(&mut v, Some(me), player, n).map(|b| vec![b.iter().map(|s| s * volume).collect()]))
}

/// Whether `player`, another one, speaks (or spoke last) into this
/// computer's microphone: in the client that has the focus.
fn is_at_this_computer(d: &Document, v: &Voice, player: Ref) -> bool {
    v.speakers.contains_key(&player) && v.microphone.speaker() == Some(user_id(d, player))
}

/// Whether this client has heard the player at this computer.
pub fn hears_this_computer(lua: &Lua) -> mlua::Result<bool> {
    let (v, w) = (voice(lua)?, world(lua)?);
    Ok(v.speakers.keys().any(|p| is_at_this_computer(w.d(), &v, *p)))
}

/// Whether [`mix_default`] has something to play.
pub fn is_default_heard(lua: &Lua) -> mlua::Result<bool> {
    let v = voice(lua)?;
    Ok(!v.speakers.is_empty() && default_voice(world(lua)?.d()) == (true, false))
}

/// The default voice without instances: adds the other players, each from
/// its character, to the device's block, whose first `drop` frames are
/// skipped. `voices_only`: as in [`output`].
pub fn mix_default(lua: &Lua, drop: usize, stereo: &mut [f32], voices_only: bool) -> mlua::Result<()> {
    if !is_default_heard(lua)? {
        return Ok(());
    }
    let w = world(lua)?;
    let d = w.d();
    let mut v = voice(lua)?;
    let (ears, right) = super::misc::listener(&w);
    let speakers: Vec<Ref> = v.speakers.keys().copied().collect();
    for player in speakers {
        if !has_hidden_voice(d, &v.inputs, player)
            || voices_only && !is_at_this_computer(d, &v, player)
            || v.chat.is_silenced(user_id(d, player))
        {
            continue;
        }
        let mouth = pref(d, player, "Character")
            .and_then(|c| d.find_named(c, "Head").or_else(|| pref(d, c, "PrimaryPart")))
            .and_then(|part| rustudio_core::doc::xform_of(d, part));
        let target = mouth.map_or((0.0, 0.0), |mouth| {
            let to = mouth.pos - ears;
            const LINEAR_SQUARED: u32 = 3; // Enum.DistanceAttenuationMode
            let gain = super::dsp::distance_gain(LINEAR_SQUARED, &[], mech::VOICE_LEGACY_BOUNDS, to.length());
            let (left, right) = super::dsp::pan(to.dot(right), to.length());
            (gain * left, gain * right)
        });
        // Glides from the last block's gain, so a moving voice doesn't click.
        let from = v.gains.insert(player, target).unwrap_or(target);
        let n = drop + stereo.len() / 2;
        let Some(b) = block(&mut v, None, player, n) else { continue };
        for (i, (out, s)) in stereo.as_chunks_mut::<2>().0.iter_mut().zip(&b[drop..]).enumerate() {
            let k = (drop + i + 1) as f32 / n as f32;
            out[0] += s * (from.0 + (target.0 - from.0) * k);
            out[1] += s * (from.1 + (target.1 - from.1) * k);
        }
    }
    Ok(())
}

// ------------------------------------------------------------- the methods

pub fn get_access(lua: &Lua, r: Ref) -> mlua::Result<MultiValue> {
    let ids = access_list(world(lua)?.d(), r);
    Ok(one(Value::Table(lua.create_sequence_from(ids.into_iter().map(crate::lua_int))?)))
}

pub fn set_access(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let t = match arg(args, 1) {
        Value::Table(t) => t,
        v => {
            let ty = match v {
                Value::Number(_) | Value::Integer(_) => "double",
                Value::String(_) => "string",
                Value::Boolean(_) => "bool",
                Value::Nil => "nil",
                _ => v.type_name(),
            };
            return Err(rt_err(format!("Unable to cast {ty} to Array")));
        }
    };
    // Studio keeps the numbers (rounded), drops anything else.
    let mut ids: Vec<i64> = Vec::new();
    for v in t.sequence_values::<Value>() {
        if let Some(n) = match v? {
            Value::Number(n) => Some(n.round() as i64),
            Value::Integer(i) => Some(i as i64),
            _ => None,
        } {
            if !ids.contains(&n) {
                ids.push(n);
            }
        }
    }
    // Into the instance, so that it replicates. No Changed signal: scripts
    // can't see the property.
    let list: Vec<u8> = ids.iter().flat_map(|id| id.to_le_bytes()).collect();
    let mut w = world(lua)?;
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr("AccessList"), Variant::BinaryString(list.into()));
    }
    w.dm().mark_prop(r, ustr("AccessList"));
    w.record(RepOp::Prop(r, "AccessList".to_string()));
    Ok(MultiValue::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::microphone::{Device, Ring};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::rustudio_settings::Permission;
    use rustudio_core::time::{Duration, Instant};

    /// A person's microphone with a steady sound.
    fn humming(permission: Permission) -> Arc<Microphone> {
        let open = |ring: Arc<Ring>| {
            let (start, mut made) = (Instant::now(), 0);
            Ok(Device {
                rate: 48_000,
                is_lost: Box::new(move || {
                    let due = (start.elapsed().as_secs_f64() * 48_000.0) as usize;
                    ring.push((made..due).map(|i| if i / 100 % 2 == 0 { 0.25 } else { -0.25 }));
                    made = due;
                    false
                }),
                stream: Box::new(()),
            })
        };
        let microphone = Microphone::new(open, move || permission);
        microphone.arm();
        microphone
    }

    /// A client's VM whose player is "Me", and `lua` run in it.
    fn client(lua: &str) -> (Runtime, Arc<Microphone>) {
        let rt = Runtime::new().unwrap();
        let mut d = Document::new_place();
        d.ensure_services();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let me = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Me").with_property("UserId", 7i64));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert(ustr("LocalPlayer"), Variant::Ref(me));
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let microphone = humming(Permission::Allowed);
        use_microphone(&rt.lua, &microphone);
        rt.lua.load(lua).set_name("=t").exec().unwrap();
        (rt, microphone)
    }

    fn run(rt: &Runtime, seconds: f64) {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < seconds {
            rt.step(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    const WIRED: &str = r#"
        me = game:GetService("Players").LocalPlayer
        input = Instance.new("AudioDeviceInput")
        input.Player = me
        input.Parent = me
        meter = Instance.new("AudioAnalyzer")
        meter.Parent = me
        wire = Instance.new("Wire")
        wire.SourceInstance, wire.TargetInstance, wire.Parent = input, meter, me
        function level() return math.floor(meter.RmsLevel * 100 + 0.5) / 100 end
    "#;

    #[test]
    fn the_microphone_plays_into_the_graph() {
        let (rt, microphone) = client(WIRED);
        let check = |code: &str| rt.lua.load(code).exec().unwrap_or_else(|e| panic!("{code}: {e}"));
        run(&rt, 0.5);
        check("assert(input.Active and level() == 0.25, level())");
        check("input.Volume = 2");
        run(&rt, 0.15);
        check("assert(level() == 0.5, level())");
        // Not on the access list: not even the speaker hears it.
        check("input.AccessType = Enum.AccessModifierType.Allow");
        run(&rt, 0.15);
        check("assert(level() == 0, level())");
        check("input:SetUserIdAccessList({ 7, 'x', 8.6, 7 })");
        check("local l = input:GetUserIdAccessList() assert(#l == 2 and l[1] == 7 and l[2] == 9)");
        run(&rt, 0.15);
        check("assert(level() == 0.5, level())");
        // Muted: closed, not just silent.
        check("input.Muted = true");
        run(&rt, 0.15);
        assert!(!microphone.status().is_open);
        check("assert(not input.Active and level() == 0)");
    }

    /// Without UseAudioApi: no instances, the other player heard from where
    /// its character is.
    #[test]
    fn the_hidden_default_voice_comes_from_the_character() {
        let (rt, microphone) = client(
            r#"
            local other = Instance.new("Model")
            head = Instance.new("Part")
            head.Name = "Head"
            head.Anchored = true
            head.Parent = other
            other.Parent = workspace
            workspace.CurrentCamera.CFrame = CFrame.identity
            function put(x) head.CFrame = CFrame.new(x, 0, 0) end
        "#,
        );
        let other = {
            let mut w = world(&rt.lua).unwrap();
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            let head = d.find_named(d.workspace().unwrap(), "Model").unwrap();
            d.dom.insert(players, InstanceBuilder::new("Player").with_name("Other").with_property("Character", head))
        };
        // There is somebody to speak to now.
        run(&rt, 0.4);
        assert!(microphone.status().is_open);
        let mut encoder = crate::opus::Encoder::new();
        let mut seq = 0;
        let mut heard = |x: f32| {
            rt.lua.load(format!("put({x})")).exec().unwrap();
            let mut level = (0.0f32, 0.0f32);
            for _ in 0..12 {
                let frame = std::array::from_fn(|i| (i as f32 * 0.0524).sin() * 0.5);
                let opus = encoder.encode(&frame).unwrap().to_vec();
                receive(&rt.lua, other, Packet { seq, opus });
                seq += 1;
                voice(&rt.lua).unwrap().blocks.clear();
                let mut stereo = [0.0; crate::opus::FRAME * 2];
                mix_default(&rt.lua, 0, &mut stereo, false).unwrap();
                level = stereo.as_chunks::<2>().0.iter().fold((0.0, 0.0), |m, s| (m.0.max(s[0].abs()), m.1.max(s[1].abs())));
            }
            level
        };
        let (left, right) = heard(6.0);
        assert!(right > 0.2 && right > left, "to the right: {left} {right}");
        let (_, far) = heard(43.5);
        assert!((0.15..0.35).contains(&(far / right)), "half way a quarter: {far} of {right}");
        assert_eq!(heard(90.0), (0.0, 0.0));
        // Without the focus only the voice spoken on this computer.
        let _ = heard(0.0);
        for (speaker, is_heard) in [(9, false), (0, true)] {
            microphone.user().claim(speaker, true);
            let mut stereo = [0.0; 64];
            mix_default(&rt.lua, 0, &mut stereo, true).unwrap();
            assert_eq!(stereo.iter().any(|s| *s != 0.0), is_heard);
        }
    }

    /// Several clients of one test on one computer: the person speaks in the
    /// focused one, and the others play the voice, but not the game's sounds.
    #[test]
    fn a_client_without_the_focus_plays_only_the_voice_spoken_here() {
        use super::super::{render_tests::listen, tests_store_tone};
        tests_store_tone("rbxassetid://9900015001", 5.0);
        let (rt, microphone) = client(
            r#"
            function wire(from, to)
                local wire = Instance.new("Wire")
                wire.SourceInstance, wire.TargetInstance, wire.Parent = from, to, to
            end
            out = Instance.new("AudioDeviceOutput")
            out.Parent = workspace
            game_sound = Instance.new("AudioPlayer")
            game_sound.Asset = "rbxassetid://9900015001"
            game_sound.Parent = workspace
            wire(game_sound, out)
        "#,
        );
        let other = {
            let mut w = world(&rt.lua).unwrap();
            w.input.audio_muted = true;
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            d.dom.insert(players, InstanceBuilder::new("Player").with_name("Other").with_property("UserId", 8i64))
        };
        let voice = r#"
            local input = Instance.new("AudioDeviceInput")
            input.Player = game:GetService("Players").Other
            input.Parent = input.Player
            local fader = Instance.new("AudioFader")
            fader.Volume = 0.5
            fader.Parent = workspace
            wire(input, fader)
            wire(fader, out)
            game_sound:Play()"#;
        rt.lua.load(voice).exec().unwrap();
        let focused = microphone.user();
        let mut encoder = crate::opus::Encoder::new();
        let mut sent = 0;
        // How loud the sound (440 Hz) and the voice (200 Hz) are.
        let mut heard = |is_speaking: bool, speaker: i64| {
            focused.claim(speaker, true);
            let (before, mut all) = (sent, Vec::new());
            for step in 1..=60 {
                while is_speaking && (sent - before) * crate::opus::FRAME < step * 800 {
                    let at = sent * crate::opus::FRAME;
                    let tone = |i| ((at + i) as f32 / 48000.0 * std::f32::consts::TAU * 200.0).sin() * 0.5;
                    let opus = encoder.encode(&std::array::from_fn(tone)).unwrap().to_vec();
                    receive(&rt.lua, other, Packet { seq: sent as u32, opus });
                    sent += 1;
                }
                all.extend(listen(&rt, 1).into_iter().next().unwrap_or_default());
            }
            let rest = &all[all.len() / 2..];
            let level = |hz: f32| {
                let turn = |i: usize| i as f32 / 48000.0 * std::f32::consts::TAU * hz;
                let sum = rest.iter().enumerate().fold((0.0, 0.0), |(a, b), (i, s)| (a + s * turn(i).sin(), b + s * turn(i).cos()));
                2.0 * f32::hypot(sum.0, sum.1) / rest.len().max(1) as f32
            };
            (level(440.0), level(200.0))
        };
        assert_eq!(heard(false, 8), (0.0, 0.0), "nobody speaks");
        assert_eq!(heard(true, 9), (0.0, 0.0), "somebody elsewhere: the focused client plays that");
        let (sound, voice) = heard(true, 8);
        assert!(sound < 0.02 && (0.1..0.3).contains(&voice), "the voice, as the place wired it: {sound} {voice}");
        world(&rt.lua).unwrap().input.audio_muted = false;
        assert!(heard(false, 8).0 > 0.3, "the game's sounds come back with the focus");
    }

    /// What the CoreScripts' microphone button needs: they are told there is
    /// voice, and their mute is the person's, both ways.
    #[test]
    fn the_core_scripts_button_mutes_the_microphone() {
        let (rt, microphone) = client("");
        {
            let mut w = world(&rt.lua).unwrap();
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            d.dom.insert(players, InstanceBuilder::new("Player").with_name("Other").with_property("UserId", 8i64));
        }
        let core = |code: &str| {
            security::with_main_identity(&rt.lua, security::CORE, || rt.lua.load(code).exec())
                .unwrap_or_else(|e| panic!("{code}: {e}"))
        };
        run(&rt, 0.3);
        core(
            r#"
            assert(game:GetEngineFeature("VoiceChatSupported") and game:GetEngineFeature("UseNewVoiceChatService"))
            V = game:GetService("VoiceChatInternal")
            assert(V:GetVoiceChatApiVersion() >= 3 and V:GetVoiceChatAvailable() == 2)
            game:GetService("VoiceChatService"):joinVoice()
            assert(V:JoinByGroupIdToken("default", true) and V:IsPublishPaused(), "joins muted")
            shown, is_late = true, false
            V.TempSetMicMutedToggleMic:Connect(function()
                -- (they may have asked for the right state in between)
                shown = not (if is_late then V:IsPublishPaused() else shown)
                is_late = false
                V:PublishPause(shown)
            end)
        "#,
        );
        run(&rt, 0.3);
        assert!(!microphone.status().is_open, "nobody pressed the button yet");
        core("assert(V.VoiceChatState == Enum.VoiceChatState.Joined) shown = false V:PublishPause(false)");
        run(&rt, 0.3);
        assert!(microphone.status().is_open, "unmuted there");
        // Muted in the window: their button follows, and doesn't unmute.
        core("is_late = true");
        microphone.set_muted(true);
        run(&rt, 0.3);
        assert!(!microphone.status().is_open, "their answer isn't a click");
        run(&rt, 1.2);
        core("assert(shown and V:IsPublishPaused())");
        microphone.set_muted(false);
        run(&rt, 0.3);
        core("assert(not shown and not V:IsPublishPaused())");
        assert!(microphone.status().is_open);
        core("shown = true V:PublishPause(true)");
        run(&rt, 0.1);
        assert!(!microphone.status().is_open, "muted there");
        // A script of the place learns and changes nothing.
        let place = r#"
            local V = game:GetService("VoiceChatInternal")
            assert(V:GetVoiceChatAvailable() == -1)
            pcall(function() V:PublishPause(false) end)"#;
        rt.lua.load(place).exec().unwrap();
        run(&rt, 0.1);
        assert!(!microphone.status().is_open);
        // Refused: no voice to show a button for, and nothing opens it.
        let refused = humming(Permission::Denied);
        use_microphone(&rt.lua, &refused);
        core("V:JoinByGroupIdToken('default', true)");
        run(&rt, 0.1);
        core("assert(V.VoiceChatState ~= Enum.VoiceChatState.Joined) V:PublishPause(false)");
        run(&rt, 0.1);
        assert!(!refused.status().is_open);
    }

    #[test]
    fn a_voice_nobody_hears_leaves_the_microphone_closed() {
        // Alone, and only wired to the player's own character.
        let (rt, microphone) = client(
            r#"
            local me = game:GetService("Players").LocalPlayer
            local input = Instance.new("AudioDeviceInput")
            input.Player = me
            input.Parent = me
            local character = Instance.new("Model")
            character.Parent = workspace
            me.Character = character
            local emitter = Instance.new("AudioEmitter")
            emitter.Parent = character
            local wire = Instance.new("Wire")
            wire.SourceInstance, wire.TargetInstance, wire.Parent = input, emitter, emitter
        "#,
        );
        run(&rt, 0.4);
        assert!(!microphone.status().is_wanted && !microphone.status().is_open);
    }
}
