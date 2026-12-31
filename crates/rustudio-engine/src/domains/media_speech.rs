//! AudioTextToSpeech and AudioSpeechToText (crate::speech asks Roblox).
//!
//! Text-to-speech plays as an AudioPlayer does, from the speech generated for
//! its Text, VoiceId, Pitch, Speed and AutoLocalize. Changing one of these
//! drops the audio; while it plays, the new one loads at the next step. Play
//! loads what isn't loaded.
//!
//! Speech-to-text hears whatever is wired to it, on the client. Speech is
//! found here ([`Ear`]), cut at a silence or after ten seconds, and each
//! recording is sent once the one before it was answered, so the texts come
//! in order. Nothing is heard before the person allowed it for the place.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use super::super::{Media, PlayerState, dsp, in_dm, pb, pd, pf, playback, pstr, render_player, waveform_table};
use crate::runtime::*;
use crate::speech::{self, Pending, Speech, Spoken};
use rustudio_core::doc::Document;
use rustudio_core::log::Level;
use rustudio_core::{mech, speech as gate};

#[derive(Default)]
pub struct State {
    voices: HashMap<Ref, Voice>,
    listeners: HashMap<Ref, Listener>,
}

/// One AudioTextToSpeech.
#[derive(Default)]
struct Voice {
    /// (`failed`: nothing loads until Play, LoadAsync or other text.)
    player: PlayerState,
    load: Option<Pending<Arc<Spoken>>>,
    /// What the audio, the load or its failure is of.
    of: Option<Speech>,
    /// Moves when the audio is dropped: a LoadAsync that waits gives up.
    turn: u64,
}

fn media(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Media>> {
    super::misc(lua)
}

fn with_voice<T>(lua: &Lua, r: Ref, f: impl FnOnce(&mut Voice) -> T) -> mlua::Result<T> {
    Ok(f(media(lua)?.misc.speech.voices.entry(r).or_default()))
}

fn universe(d: &Document) -> i64 {
    match d.prop(d.dom.root_ref(), "GameId") {
        Some(Variant::Int64(id)) => id,
        _ => 0,
    }
}

/// What an AudioTextToSpeech says now. A VoiceId that is no number is -1,
/// which no voice has.
pub fn wanted(d: &Document, r: Ref) -> Speech {
    let voice = pstr(d, r, "VoiceId");
    let voice = voice.trim();
    let pitch = pf(d, r, "Pitch", 0.0);
    let speed = pf(d, r, "Speed", 1.0);
    Speech {
        text: pstr(d, r, "Text"),
        voice_id: if voice.is_empty() { 1 } else { voice.parse().unwrap_or(-1) },
        pitch: if pitch.is_finite() { pitch.clamp(-12.0, 12.0) } else { 0.0 },
        speed: if speed.is_finite() { speed.clamp(0.5, 2.0) } else { 1.0 },
        auto_localize: pb(d, r, "AutoLocalize", true),
    }
}

/// What an AudioTextToSpeech says, and the experience it is in.
pub fn request_of(lua: &Lua, r: Ref) -> mlua::Result<(Speech, i64)> {
    let w = world(lua)?;
    Ok((wanted(w.d(), r), universe(w.d())))
}

/// Changes a property the engine keeps, for this side alone.
fn note(lua: &Lua, r: Ref, key: &str, v: Variant) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr(key), v);
    }
    w.dm().mark_prop(r, ustr(key));
    w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
    w.fire(r, &format!("Changed:{key}"), vec![]);
    Ok(())
}

fn loaded(lua: &Lua, r: Ref, len: Option<f64>) -> mlua::Result<()> {
    note(lua, r, "IsLoaded", Variant::Bool(len.is_some()))?;
    note(lua, r, "TimeLength", Variant::Float64(len.unwrap_or(0.0)))
}

fn drop_audio(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let had = with_voice(lua, r, |v| {
        v.turn += 1;
        v.load = None;
        v.of = None;
        v.player.failed = false;
        v.player.pcm.take().is_some()
    })?;
    if had { loaded(lua, r, None) } else { Ok(()) }
}

/// Drops what is of other text than the object's now, and takes in a load
/// that ended.
fn refresh(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let stale = {
        let w = world(lua)?;
        let m = media(lua)?;
        let Some(v) = m.misc.speech.voices.get(&r) else { return Ok(()) };
        v.of.as_ref().is_some_and(|of| *of != wanted(w.d(), r))
    };
    if stale {
        return drop_audio(lua, r);
    }
    let answer = with_voice(lua, r, |v| {
        let answer = v.load.as_ref()?.get()?;
        v.load = None;
        v.player.failed = answer.is_err();
        v.player.pcm = answer.as_ref().ok().map(|s| s.pcm.clone());
        Some(answer)
    })?;
    match answer {
        Some(Ok(spoken)) => loaded(lua, r, Some(spoken.pcm.len_secs())),
        Some(Err(why)) => {
            world(lua)?.output.push((Level::Error, format!("Failed to load text to speech: {why}")));
            Ok(())
        }
        None => Ok(()),
    }
}

/// Loads unless it is loaded or loading.
fn load(lua: &Lua, r: Ref) -> mlua::Result<()> {
    refresh(lua, r)?;
    if with_voice(lua, r, |v| v.player.pcm.is_some() || v.load.is_some())? {
        return Ok(());
    }
    let (speech, universe) = request_of(lua, r)?;
    let pending = speech::speak(speech.clone(), universe);
    with_voice(lua, r, |v| {
        v.of = Some(speech);
        v.load = Some(pending);
        v.player.failed = false;
    })?;
    refresh(lua, r)
}

fn has_text(lua: &Lua, r: Ref) -> mlua::Result<bool> {
    Ok(!pstr(world(lua)?.d(), r, "Text").trim().is_empty())
}

/// True when the state changed.
fn set_playing(lua: &Lua, r: Ref, on: bool) -> mlua::Result<bool> {
    let was = with_voice(lua, r, |v| std::mem::replace(&mut v.player.playing, on))?;
    if on {
        if has_text(lua, r)? {
            load(lua, r)?;
        }
        with_voice(lua, r, |v| {
            if v.player.pcm.as_ref().is_some_and(|p| v.player.pos >= p.len_secs()) {
                v.player.pos = 0.0;
            }
        })?;
    }
    if was != on {
        note(lua, r, "IsPlaying", Variant::Bool(on))?;
    }
    Ok(was != on)
}

/// A client that first sees `r` while the server plays it starts there.
fn join(lua: &Lua, r: Ref) -> mlua::Result<()> {
    if media(lua)?.misc.speech.voices.contains_key(&r) {
        return Ok(());
    }
    match playback::joined_at(lua, r)? {
        Some(pos) => apply_playback(lua, r, true, pos),
        None => Ok(()),
    }
}

/// The server's Play, Pause or TimePosition, on a client.
pub fn apply_playback(lua: &Lua, r: Ref, playing: bool, pos: f64) -> mlua::Result<()> {
    with_voice(lua, r, |v| v.player.pos = pos.max(0.0))?;
    set_playing(lua, r, playing).map(|_| ())
}

pub fn call(lua: &Lua, name: &str, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    match name {
        "Play" | "Pause" => {
            let on = name == "Play";
            if on && world(lua)?.mode == RunMode::Edit {
                media(lua)?.edit_made.insert(r);
            }
            if set_playing(lua, r, on)? {
                let pos = with_voice(lua, r, |v| v.player.pos)?;
                playback::note_playback(lua, r, on, pos)?;
            }
        }
        "Unload" => {
            drop_audio(lua, r)?;
            let of = wanted(world(lua)?.d(), r);
            with_voice(lua, r, |v| {
                v.of = Some(of);
                v.player.failed = true;
            })?;
        }
        "GetWaveformAsync" => {
            refresh(lua, r)?;
            let pcm = with_voice(lua, r, |v| v.player.pcm.clone())?;
            return waveform_table(lua, pcm, args);
        }
        _ => {}
    }
    Ok(MultiValue::new())
}

pub fn prop_get(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Option<Value>> {
    if key == "VoiceDetected" {
        return Ok(Some(Value::Boolean(media(lua)?.misc.speech.listeners.get(&r).is_some_and(|l| l.voice))));
    }
    join(lua, r)?;
    refresh(lua, r)?;
    let m = media(lua)?;
    let p = m.misc.speech.voices.get(&r).map(|v| &v.player);
    let len = p.and_then(|p| p.pcm.as_ref()).map(|p| p.len_secs());
    Ok(Some(match key {
        "IsLoaded" => Value::Boolean(len.is_some()),
        "TimeLength" => Value::Number(len.unwrap_or(0.0)),
        "IsPlaying" => Value::Boolean(p.is_some_and(|p| p.playing)),
        "TimePosition" => Value::Number(p.map_or(0.0, |p| p.pos)),
        _ => return Ok(None),
    }))
}

/// A script's TimePosition (the property is stored after this).
pub fn seek(lua: &Lua, r: Ref, pos: f64) -> mlua::Result<()> {
    if pos.is_nan() {
        return Ok(());
    }
    with_voice(lua, r, |v| v.player.pos = if v.player.playing { pos.max(0.0) } else { pos })
}

/// LoadAsync yields until the speech is there or failed.
pub fn install(lua: &Lua) -> mlua::Result<()> {
    let begin = lua.create_function(|lua, this: Value| {
        let Some(r) = opt_inst(&this) else { return Ok(None) };
        if super::super::class_of(world(lua)?.d(), r) != "AudioTextToSpeech" {
            return Ok(None);
        }
        load(lua, r)?;
        Ok(Some(with_voice(lua, r, |v| v.turn)?))
    })?;
    let poll = lua.create_function(|lua, (this, turn): (Value, u64)| {
        let Some(r) = opt_inst(&this) else { return Ok(Value::Nil) };
        let status = if world(lua)?.d().exists(r) {
            refresh(lua, r)?;
            with_voice(lua, r, |v| match () {
                _ if v.turn != turn => Some("Failure"),
                _ if v.player.pcm.is_some() => Some("Success"),
                _ if v.load.is_some() => None,
                _ => Some("Failure"),
            })?
        } else {
            Some("Failure")
        };
        status.map_or(Ok(Value::Nil), |s| super::enum_item(lua, "AssetFetchStatus", s))
    })?;
    let mut cache = lua.app_data_mut::<Cache>().ok_or_else(|| rt_err("the member cache is missing"))?;
    let other = cache.overrides.get("LoadAsync").cloned();
    let wait: mlua::Function = lua
        .load(
            "local begin, poll, other, wait = ...
            return function(self, ...)
                local turn = begin(self)
                if not turn then return other(self, ...) end
                while true do
                    local status = poll(self, turn)
                    wait()
                    if status then return status end
                end
            end",
        )
        .set_name("=rustudio.media.speech")
        .call((begin, poll, other, lua.load("return task.wait").eval::<Value>()?))?;
    cache.overrides.insert("LoadAsync", wait);
    Ok(())
}

/// Whether GetWaveformAsync should keep waiting for `r`'s speech to finish loading.
pub fn waveform_waits(lua: &Lua, r: Ref) -> mlua::Result<bool> {
    refresh(lua, r)?;
    Ok(media(lua)?.misc.speech.voices.get(&r).is_some_and(|v| v.load.is_some()))
}

/// Drops cached playback state for instances that streamed back in.
pub fn forget_copies(m: &mut Media, created: &[Ref]) {
    if !m.misc.speech.voices.is_empty() {
        for r in created {
            m.misc.speech.voices.remove(r);
        }
    }
}

/// An AudioTextToSpeech's next `n` frames in the graph.
pub fn render(lua: &Lua, r: Ref, n: usize) -> mlua::Result<Option<dsp::Buf>> {
    join(lua, r)?;
    let w = world(lua)?;
    let m = media(lua)?;
    Ok(m.misc.speech.voices.get(&r).and_then(|v| render_player(w.d(), r, &v.player, n)))
}

/// Whether a text-to-speech plays or loads (Edit mode steps the graph then).
pub fn busy(m: &Media) -> bool {
    m.misc.speech.voices.values().any(|v| v.player.playing || v.load.is_some())
}

/// After `dt` seconds of the graph were rendered.
pub fn advance(lua: &Lua, dt: f64) -> mlua::Result<()> {
    let (voices, listeners): (Vec<Ref>, Vec<Ref>) = {
        let m = media(lua)?;
        let s = &m.misc.speech;
        (s.voices.keys().copied().collect(), s.listeners.keys().copied().collect())
    };
    for r in voices {
        if !world(lua)?.d().exists(r) {
            media(lua)?.misc.speech.voices.remove(&r);
            continue;
        }
        advance_voice(lua, r, dt)?;
    }
    for r in listeners {
        if !in_dm(world(lua)?.d(), r) {
            stop_listening(lua, r)?;
            media(lua)?.misc.speech.listeners.remove(&r);
            continue;
        }
        send_and_receive(lua, r)?;
    }
    Ok(())
}

fn advance_voice(lua: &Lua, r: Ref, dt: f64) -> mlua::Result<()> {
    refresh(lua, r)?;
    let (playing, has, waits) =
        with_voice(lua, r, |v| (v.player.playing, v.player.pcm.is_some(), v.load.is_some() || v.player.failed))?;
    if !playing || !in_dm(world(lua)?.d(), r) {
        return Ok(());
    }
    if !has {
        return if !waits && has_text(lua, r)? { load(lua, r) } else { Ok(()) };
    }
    let (speed, looping) = {
        let w = world(lua)?;
        (pd(w.d(), r, "PlaybackSpeed", 1.0).max(0.0), pb(w.d(), r, "Looping", false))
    };
    let (pos, wraps, ended) = with_voice(lua, r, |v| {
        let len = v.player.pcm.as_ref().map_or(0.0, |p| p.len_secs()).max(1e-6);
        let p = &mut v.player;
        p.pos = p.pos.max(0.0) + dt * speed;
        let mut wraps = 0;
        let ended = p.pos >= len && !looping;
        if ended {
            p.pos = 0.0;
            p.playing = false;
        } else if p.pos >= len {
            wraps = ((p.pos / len) as usize).min(64);
            p.pos %= len;
        }
        (p.pos, wraps, ended)
    })?;
    // A client that joins starts from the server's document.
    if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr("TimePosition"), Variant::Float64(pos));
    }
    for _ in 0..wraps {
        world(lua)?.fire(r, "Looped", vec![]);
    }
    if ended {
        note(lua, r, "IsPlaying", Variant::Bool(false))?;
        world(lua)?.fire(r, "Ended", vec![]);
    }
    Ok(())
}

// --------------------------------------------------------- speech to text

/// One AudioSpeechToText.
#[derive(Default)]
struct Listener {
    ear: Ear,
    /// The yes (speech.rs in rustudio-core) this was heard under.
    epoch: u64,
    /// Recordings to send, oldest first.
    waiting: VecDeque<Vec<f32>>,
    sent: Option<Pending<String>>,
    voice: bool,
    /// Why it hears nothing, said once.
    told: Option<&'static str>,
}

/// Forgets what was heard and not answered yet.
fn stop_listening(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let mut m = media(lua)?;
    let Some(l) = m.misc.speech.listeners.get_mut(&r) else { return Ok(()) };
    *l = Listener { told: l.told, voice: l.voice, ..Default::default() };
    drop(m);
    set_voice(lua, r, false)
}

fn set_voice(lua: &Lua, r: Ref, on: bool) -> mlua::Result<()> {
    let changed = {
        let mut m = media(lua)?;
        m.misc.speech.listeners.get_mut(&r).is_some_and(|l| std::mem::replace(&mut l.voice, on) != on)
    };
    if changed { note(lua, r, "VoiceDetected", Variant::Bool(on)) } else { Ok(()) }
}

/// Whether an AudioSpeechToText hears its input this frame. Asks the person
/// when the place needs their yes first.
pub fn listens(lua: &Lua, r: Ref, wired: bool) -> mlua::Result<bool> {
    let on = {
        let w = world(lua)?;
        wired
            && w.mode != RunMode::Edit
            && (w.side == Side::Client || !w.has_peer)
            && w.play_peer.is_none()
            && pb(w.d(), r, "Enabled", false)
    };
    if !on {
        stop_listening(lua, r)?;
        if let Some(l) = media(lua)?.misc.speech.listeners.get_mut(&r) {
            l.told = None;
        }
        return Ok(false);
    }
    let refused = match (gate::speech_to_text(), speech::signed_in()) {
        (gate::Access::No(why), _) => Some(why),
        (_, Some(false)) => Some("sign in to Roblox to use it"),
        (_, None) => None,
        (gate::Access::Ask, _) => {
            gate::ask();
            None
        }
        (gate::Access::Yes(epoch), _) => {
            let new = media(lua)?.misc.speech.listeners.get(&r).is_none_or(|l| l.epoch != epoch);
            if new {
                stop_listening(lua, r)?;
                media(lua)?.misc.speech.listeners.entry(r).or_default().epoch = epoch;
            }
            return Ok(true);
        }
    };
    stop_listening(lua, r)?;
    if let Some(why) = refused {
        let told = media(lua)?.misc.speech.listeners.entry(r).or_default().told.replace(why);
        if told != Some(why) {
            world(lua)?.output.push((Level::Warn, format!("AudioSpeechToText hears nothing: {why}")));
        }
    }
    Ok(false)
}

/// This frame's `n` samples of what is wired in (None: silence).
pub fn hear(lua: &Lua, r: Ref, input: Option<dsp::Buf>, n: usize) -> mlua::Result<()> {
    let mut mono = input.map_or_else(|| dsp::silence(1, n), |b| dsp::convert(&b, 1));
    // (a stream writer's block may be shorter: the rest is silence)
    mono[0].resize(n, 0.0);
    let (voice, dropped) = {
        let mut m = media(lua)?;
        let Some(l) = m.misc.speech.listeners.get_mut(&r) else { return Ok(()) };
        l.ear.hear(&mono[0], &mut l.waiting);
        let over = l.waiting.len().saturating_sub(mech::TRANSCRIBE_QUEUE);
        l.waiting.drain(..over);
        (l.ear.recording(), over > 0)
    };
    if dropped {
        world(lua)?.output.push((Level::Warn, "Speech-to-text can't keep up: a recording was dropped".into()));
    }
    set_voice(lua, r, voice)
}

fn send_and_receive(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let universe = universe(world(lua)?.d());
    let answer = {
        let mut m = media(lua)?;
        let Some(l) = m.misc.speech.listeners.get_mut(&r) else { return Ok(()) };
        let answer = l.sent.as_ref().and_then(|s| s.get());
        if answer.is_some() {
            l.sent = None;
        }
        if l.sent.is_none() && !l.waiting.is_empty() && gate::still(l.epoch) && speech::can_transcribe() {
            l.sent = l.waiting.pop_front().map(|clip| speech::transcribe(clip, universe, l.epoch));
        }
        answer
    };
    match answer {
        Some(Ok(words)) if !words.is_empty() => {
            let text = joined(&pstr(world(lua)?.d(), r, "Text"), &words);
            store_prop(lua, r, "Text", Variant::String(text))
        }
        Some(Err(why)) => {
            world(lua)?.output.push((Level::Error, format!("SpeechToText : request failed {why}")));
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `words` after `text`, the last `TRANSCRIBE_TEXT_MAX_CHARS` of it.
fn joined(text: &str, words: &str) -> String {
    let all = if text.is_empty() { words.to_string() } else { format!("{text} {words}") };
    let over = all.chars().count().saturating_sub(mech::TRANSCRIBE_TEXT_MAX_CHARS);
    all.chars().skip(over).collect()
}

/// Finds speech in 48 kHz mono sound and cuts it into recordings.
struct Ear {
    /// Samples that don't fill a 20 ms frame yet.
    part: Vec<f32>,
    /// The sound just before the speech, or the recording once `on`.
    clip: Vec<f32>,
    on: bool,
    /// Goes on from a recording cut at its longest.
    goes_on: bool,
    /// Frames of speech, and of silence since the last of them.
    speech: usize,
    quiet: usize,
    /// The background's level (dB).
    noise: f32,
}

impl Default for Ear {
    fn default() -> Self {
        Ear { part: Vec::new(), clip: Vec::new(), on: false, goes_on: false, speech: 0, quiet: 0, noise: -90.0 }
    }
}

const FRAME: usize = dsp::RATE as usize / 50;
/// Frames of speech in a row that start a recording.
const START: usize = 3;

const fn frames(seconds: f32) -> usize {
    (seconds * 50.0) as usize
}

impl Ear {
    fn recording(&self) -> bool {
        self.on
    }

    fn hear(&mut self, mut sound: &[f32], out: &mut VecDeque<Vec<f32>>) {
        while !sound.is_empty() {
            let take = (FRAME - self.part.len()).min(sound.len());
            self.part.extend_from_slice(&sound[..take]);
            sound = &sound[take..];
            if self.part.len() == FRAME {
                let voiced = self.voiced();
                self.clip.append(&mut self.part);
                self.frame(voiced, out);
            }
        }
    }

    /// Louder than the background and not a hiss.
    fn voiced(&mut self) -> bool {
        let power = self.part.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
        let level = 10.0 * power.max(1e-10).log10();
        self.noise = level.min(self.noise + mech::TRANSCRIBE_NOISE_RISE_DB_S / 50.0);
        let crossings = self.part.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
        level > mech::TRANSCRIBE_LEVEL_DB
            && level > self.noise + mech::TRANSCRIBE_OVER_NOISE_DB
            && (crossings as f32) < mech::TRANSCRIBE_MAX_CROSSINGS * FRAME as f32
    }

    fn frame(&mut self, voiced: bool, out: &mut VecDeque<Vec<f32>>) {
        let lead = frames(mech::TRANSCRIBE_LEAD_S);
        if voiced {
            self.speech += 1;
            self.quiet = 0;
        } else {
            self.quiet += 1;
        }
        if !self.on {
            if !voiced {
                self.speech = 0;
            }
            let over = self.clip.len().saturating_sub((lead + START) * FRAME);
            self.clip.drain(..over);
            self.on = self.speech >= START;
        } else if self.quiet >= frames(mech::TRANSCRIBE_HOLD_S) {
            let end = self.clip.len().saturating_sub((self.quiet - lead) * FRAME);
            self.clip.truncate(end);
            self.finish(out);
            self.on = false;
            self.goes_on = false;
        } else if self.clip.len() >= frames(mech::TRANSCRIBE_MAX_CLIP_S) * FRAME {
            self.finish(out);
            self.goes_on = true;
        }
    }

    fn finish(&mut self, out: &mut VecDeque<Vec<f32>>) {
        let clip = std::mem::take(&mut self.clip);
        let speech = std::mem::take(&mut self.speech);
        // (the rest of a cut speech may be one short word)
        let is_enough = if self.goes_on { speech >= START } else { clip.len() >= frames(mech::TRANSCRIBE_MIN_CLIP_S) * FRAME };
        if is_enough {
            out.push_back(clip);
        }
    }
}

#[cfg(test)]
#[path = "media_speech_tests.rs"]
mod tests;
