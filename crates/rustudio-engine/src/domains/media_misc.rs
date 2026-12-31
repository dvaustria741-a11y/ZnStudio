//! Media members without a real backend offline, done the way Studio does
//! them then (measured in an offline Studio, 2026-11-07), plus video timing.
//!
//! - AudioTextToSpeech and AudioSpeechToText: media_speech.rs. Without the
//!   service LoadAsync prints "Failed to load text to speech" and returns
//!   AssetFetchStatus.Failure, Play / Pause only flip IsPlaying, and no
//!   voice is heard (VoiceDetected false, Text "").
//! - AudioRecorder: Studio's RecordAsync / CanRecordAsync /
//!   GetUnrecordableInstancesAsync raise "AudioRecorder is not enabled yet".
//! - Voice: except for CoreScripts (media_voice_chat.rs) VoiceChatInternal
//!   answers as a client with no voice session
//!   (GetVoiceChatAvailable -1, JoinByGroupId true, …); eligibility for
//!   others raises Studio's error; GetChatGroupsAsync is disabled.
//! - Video: VideoPlayer / VideoFrame load the WebM (session download),
//!   read its duration and frame size from the container, and keep time
//!   (TimePosition, DidEnd / Ended, DidLoop) and their events. media_video
//!   decodes VP8/VP9 frames and Opus. VideoFrame plays directly to the
//!   local device while VideoPlayer routes its soundtrack through wires.
//! - VideoCaptureService mocks and VideoDeviceInput are InternalTest /
//!   RobloxScript only in Studio: the same capability errors.

use std::collections::HashMap;

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use rustudio_core::log::Level;
use crate::runtime::*;

use std::sync::Arc;

#[path = "media_speech.rs"]
pub mod speech;

use super::video::{self as vid, Decoder, Stream, Track};
use super::{one, pb, pd, pstr};

pub const METHODS: &[(&str, &str)] = &[
    ("play", "Sound"),
    ("stop", "Sound"),
    ("pause", "Sound"),
    ("resume", "Sound"),
    ("Play", "AudioTextToSpeech"),
    ("Pause", "AudioTextToSpeech"),
    ("Unload", "AudioTextToSpeech"),
    ("LoadAsync", "AudioTextToSpeech"),
    ("GetWaveformAsync", "AudioTextToSpeech"),
    ("Clear", "AudioRecorder"),
    ("Stop", "AudioRecorder"),
    ("GetTemporaryContent", "AudioRecorder"),
    ("CanRecordAsync", "AudioRecorder"),
    ("GetUnrecordableInstancesAsync", "AudioRecorder"),
    ("RecordAsync", "AudioRecorder"),
    ("Play", "VideoPlayer"),
    ("Pause", "VideoPlayer"),
    ("Unload", "VideoPlayer"),
    ("LoadAsync", "VideoPlayer"),
    ("Play", "VideoFrame"),
    ("Pause", "VideoFrame"),
    ("CreateVideoSamplerAsync", "VideoService"),
    ("GetSamplesAtTimesAsync", "VideoSampler"),
    ("ClearMockInput", "VideoCaptureService"),
    ("SetMockInputAsync", "VideoCaptureService"),
    ("GetAudioProcessingSettings", "VoiceChatInternal"),
    ("GetChannelId", "VoiceChatInternal"),
    ("GetGroupId", "VoiceChatInternal"),
    ("GetSessionId", "VoiceChatInternal"),
    ("GetMicDevices", "VoiceChatInternal"),
    ("IsContextVoiceEnabled", "VoiceChatInternal"),
    ("GetParticipants", "VoiceChatInternal"),
    ("GetVoiceChatApiVersion", "VoiceChatInternal"),
    ("GetVoiceChatAvailable", "VoiceChatInternal"),
    ("IsPublishPaused", "VoiceChatInternal"),
    ("IsSubscribePaused", "VoiceChatInternal"),
    ("JoinByGroupId", "VoiceChatInternal"),
    ("JoinByGroupIdToken", "VoiceChatInternal"),
    ("Leave", "VoiceChatInternal"),
    ("PublishPause", "VoiceChatInternal"),
    ("SetMicDevice", "VoiceChatInternal"),
    ("SubscribePause", "VoiceChatInternal"),
    ("SubscribePauseAll", "VoiceChatInternal"),
    ("IsVoiceEnabledForUserIdAsync", "VoiceChatInternal"),
    ("IsVoiceEnabledForUserIdAsync", "VoiceChatService"),
    ("GetChatGroupsAsync", "VoiceChatService"),
    ("getInternalChannelId", "VoiceChatService"),
    ("getInternalGroupId", "VoiceChatService"),
    ("getInternalPublishPause", "VoiceChatService"),
    ("getInternalSessionId", "VoiceChatService"),
    ("getInternalSubscribePause", "VoiceChatService"),
    ("getInternalSubscribePauseAll", "VoiceChatService"),
    ("getInternalVoiceChatApiVersion", "VoiceChatService"),
    ("isInternalPublishPaused", "VoiceChatService"),
    ("joinVoice", "VoiceChatService"),
    ("leaveVoice", "VoiceChatService"),
    ("rejoinVoice", "VoiceChatService"),
];

pub const EVENTS: &[(&str, &str)] = &[
    ("Ended", "AudioTextToSpeech"),
    ("Looped", "AudioTextToSpeech"),
    ("DidEnd", "VideoPlayer"),
    ("DidLoop", "VideoPlayer"),
    ("PlayFailed", "VideoPlayer"),
    ("DidLoop", "VideoFrame"),
    ("Ended", "VideoFrame"),
    ("Loaded", "VideoFrame"),
    ("Paused", "VideoFrame"),
    ("Played", "VideoFrame"),
    ("StateChanged", "VoiceChatInternal"),
    ("ParticipantsStateChanged", "VoiceChatInternal"),
    ("PlayerMicActivitySignalChange", "VoiceChatInternal"),
    ("TempSetMicMutedToggleMic", "VoiceChatInternal"),
];

#[derive(Clone, Copy, Default)]
struct VideoInfo {
    len: f64,
    w: f32,
    h: f32,
}

#[derive(Default)]
struct VideoState {
    content: String,
    info: Option<VideoInfo>,
    track: Option<Arc<Track>>,
    stream: Option<Stream>,
    pos: f64,
    /// Next sample to enqueue for a standalone VideoFrame. The device
    /// requests uneven blocks, often ahead of the picture's position.
    next_sample: Option<usize>,
    playing: bool,
    tried: bool,
}

struct Sampler {
    track: Arc<Track>,
    content: String,
    max: u32,
    dec: Option<Decoder>,
}

#[derive(Default)]
pub struct MiscState {
    videos: HashMap<Ref, VideoState>,
    samplers: HashMap<Ref, Sampler>,
    sample_seq: u64,
    speech: speech::State,
}

fn misc(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, super::Media>> {
    super::media(lua)
}

pub(super) fn enum_item(lua: &Lua, e: &str, name: &str) -> mlua::Result<Value> {
    match crate::ltypes::LEnumItem::from_name(e, name) {
        Some(i) => crate::ltypes::enum_value(lua, i),
        None => Ok(Value::Nil),
    }
}

fn set_bool(lua: &Lua, r: Ref, k: &str, v: bool) -> mlua::Result<()> {
    store_prop(lua, r, k, Variant::Bool(v))
}

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let none = || Ok(MultiValue::new());
    let r = match (class, name) {
        ("Sound", "play" | "stop" | "pause" | "resume") => {
            use crate::runtime::ext::{SoundCmd, sound};
            let command = match name {
                "play" => SoundCmd::Play,
                "stop" => SoundCmd::Stop,
                "pause" => SoundCmd::Pause,
                _ => SoundCmd::Resume,
            };
            sound(lua, this, command).and_then(|_| none())
        }
        // ------------------------------------------------ text to speech
        // (LoadAsync yields: speech::install)
        ("AudioTextToSpeech", "Play" | "Pause" | "Unload" | "GetWaveformAsync") => speech::call(lua, name, this, args),
        // ------------------------------------------------------ recorder
        ("AudioRecorder", "Clear" | "Stop") => none(),
        ("AudioRecorder", "GetTemporaryContent") => {
            variant_to_lua(lua, &Variant::Content(rbx_dom_weak::types::Content::none()), None).map(one)
        }
        ("AudioRecorder", "CanRecordAsync" | "GetUnrecordableInstancesAsync" | "RecordAsync") => {
            Err(rt_err("AudioRecorder is not enabled yet"))
        }
        // --------------------------------------------------------- video
        ("VideoPlayer" | "VideoFrame", "LoadAsync" | "Play" | "Pause" | "Unload") => video_call(lua, this, class, name),
        ("VideoService", "CreateVideoSamplerAsync") => (|| {
            let client = world(lua)?.side == Side::Client;
            if !client {
                return Err(rt_err("VideoSampler can only be created on the Client"));
            }
            let id = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                v => opt_ud::<crate::runtime::editable::LContent>(&v)
                    .and_then(|c| match c.variant() {
                        Variant::Content(c) => c.as_uri().map(|s| s.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default(),
            };
            let (info, track) = load_video(lua, &id).map_err(|e| rt_err(format!("Unable to create VideoSampler: {e}")))?;
            let _ = info;
            // Options.Size (Enum.VideoSampleSize): the sample's larger side.
            // Studio's exact sizes aren't documented (sampling crashes Studio
            // under Wine): Small 480, Medium 960, Large 1440, Full 1920.
            let max = match arg(args, 2) {
                Value::Table(t) => match t.get::<Value>("Size")? {
                    v @ Value::UserData(_) => match opt_ud::<crate::ltypes::LEnumItem>(&v) {
                        Some(e) if e.enum_type == "VideoSampleSize" => [480, 960, 1440, 1920][(e.value as usize).min(3)],
                        _ => return Err(rt_err("Unable to create VideoSampler: Size must be a VideoSampleSize")),
                    },
                    Value::Nil => 480,
                    _ => return Err(rt_err("Unable to create VideoSampler: Size must be a VideoSampleSize")),
                },
                _ => 480,
            };
            let r = crate::runtime::ext::create_any(lua, "VideoSampler")?;
            misc(lua)?.misc.samplers.insert(r, Sampler { track, content: id, max, dec: None });
            Ok(one(inst_value(lua, r)?))
        })(),
        ("VideoCaptureService", "ClearMockInput" | "SetMockInputAsync") => Err(rt_err(format!(
            "The current thread cannot call '{name}' (lacking capability InternalTest)"
        ))),
        // --------------------------------------------------------- voice
        ("VoiceChatInternal" | "VoiceChatService", _) if let Some(r) = super::voice::chat::call(lua, name, args) => r,
        ("VoiceChatInternal", "GetAudioProcessingSettings" | "GetMicDevices" | "Leave" | "SetMicDevice") => none(),
        ("VoiceChatInternal", "GetChannelId" | "GetGroupId" | "GetSessionId") => lua.create_string("").map(|s| one(Value::String(s))),
        ("VoiceChatInternal", "GetParticipants") => lua.create_table().map(|t| one(Value::Table(t))),
        ("VoiceChatInternal", "GetVoiceChatApiVersion") => Ok(one(Value::Integer(0))),
        ("VoiceChatInternal", "GetVoiceChatAvailable") => Ok(one(Value::Integer(-1))),
        ("VoiceChatInternal", "JoinByGroupId") => Ok(one(Value::Boolean(true))),
        (
            "VoiceChatInternal",
            "IsContextVoiceEnabled" | "IsPublishPaused" | "IsSubscribePaused" | "JoinByGroupIdToken" | "PublishPause" | "SubscribePause"
            | "SubscribePauseAll",
        ) => Ok(one(Value::Boolean(false))),
        ("VoiceChatInternal" | "VoiceChatService", "IsVoiceEnabledForUserIdAsync") => (|| {
            let uid = crate::ltypes::num(&arg(args, 1)).unwrap_or(0.0) as i64;
            let (server, me) = {
                let w = world(lua)?;
                let d = w.d();
                let me = d
                    .dom
                    .descendants()
                    .find(|i| i.class.as_str() == "Players")
                    .and_then(|p| match d.prop(p.referent(), "LocalPlayer") {
                        Some(Variant::Ref(r)) if !r.is_none() => match d.prop(r, "UserId") {
                            Some(Variant::Int64(u)) => Some(u),
                            _ => None,
                        },
                        _ => None,
                    });
                (w.side == Side::Server, me)
            };
            // The server may ask about any player connected to it (Studio,
            // signed in: the local player → its setting; anyone else → this
            // error). (players_chat, 2026-11-08.)
            if server {
                let connected = {
                    let w = world(lua)?;
                    let d = w.d();
                    d.dom
                        .descendants()
                        .find(|i| i.class.as_str() == "Players")
                        .map(|p| {
                            p.children().iter().any(|c| matches!(d.prop(*c, "UserId"), Some(Variant::Int64(u)) if u == uid))
                        })
                        .unwrap_or(false)
                };
                if !connected {
                    return Err(rt_err(
                        "VoiceChatService:IsVoiceEnabledForUserIdAsync() the player must be connected to the current server",
                    ));
                }
                return voice_enabled(lua, uid).map(|b| one(Value::Boolean(b))).map_err(rt_err);
            }
            if me != Some(uid) {
                return Err(rt_err(
                    "VoiceChatService:IsVoiceEnabledForUserIdAsync() cannot access eligibility info for other users",
                ));
            }
            voice_enabled(lua, uid).map(|b| one(Value::Boolean(b))).map_err(rt_err)
        })(),
        ("VideoSampler", "GetSamplesAtTimesAsync") => samples(lua, this, args),
        ("VoiceChatService", "getInternalChannelId" | "getInternalGroupId" | "getInternalSessionId") => lua.create_string("").map(|s| one(Value::String(s))),
        ("VoiceChatService", "getInternalVoiceChatApiVersion") => Ok(one(Value::Integer(0))),
        (
            "VoiceChatService",
            "getInternalPublishPause" | "getInternalSubscribePause" | "getInternalSubscribePauseAll" | "isInternalPublishPaused",
        ) => {
            Ok(one(Value::Boolean(false)))
        }
        ("VoiceChatService", "joinVoice" | "leaveVoice" | "rejoinVoice") => none(),
        ("VoiceChatService", "GetChatGroupsAsync") => Err(rt_err("VoiceChatService:GetChatGroupsAsync is disabled.")),
        _ => return None,
    };
    Some(r)
}

/// A playing VideoPlayer's soundtrack and position (the audio graph).
pub fn video_audio(m: &super::Media, r: Ref) -> Option<(Arc<crate::audio::Pcm>, f64)> {
    let v = m.misc.videos.get(&r)?;
    if !v.playing {
        return None;
    }
    Some((v.track.as_ref()?.audio.clone()?, v.pos))
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    Ok(match (class, key) {
        ("AudioTextToSpeech", "IsLoaded" | "IsPlaying" | "TimeLength" | "TimePosition") | ("AudioSpeechToText", "VoiceDetected") => {
            return speech::prop_get(lua, r, key);
        }
        ("AudioRecorder", "TimeLength") | ("VideoCapture", "TimeLength") => Some(Value::Number(0.0)),
        ("VideoDeviceInput", "IsReady") => Some(Value::Boolean(false)),
        ("VideoSampler", "TimeLength" | "VideoContent") => {
            let m = misc(lua)?;
            let s = m.misc.samplers.get(&r);
            let (len, content) = (s.map_or(0.0, |s| s.track.len), s.map(|s| s.content.clone()).unwrap_or_default());
            drop(m);
            Some(if key == "TimeLength" {
                Value::Number(len)
            } else {
                let c = if content.is_empty() { rbx_dom_weak::types::Content::none() } else { rbx_dom_weak::types::Content::from(content) };
                variant_to_lua(lua, &Variant::Content(c), None)?
            })
        }
        ("VoiceChatService", "UseNewAudioApi") => Some(Value::Boolean(super::voice::is_made_of_instances(world(lua)?.d()))),
        ("VoiceChatInternal", "VoiceChatState") => {
            if let Some(state) = super::voice::chat::state(lua) {
                return state.map(Some);
            }
            return Err(rt_err("VoiceChatInternal API security check failed"))
        }
        ("VideoPlayer" | "VideoFrame", "IsLoaded" | "IsPlaying" | "Playing" | "Resolution" | "TimeLength" | "TimePosition") => {
            if (class, key) == ("VideoPlayer", "Playing") || (class, key) == ("VideoFrame", "IsPlaying") {
                return Ok(None);
            }
            let m = misc(lua)?;
            let v = m.misc.videos.get(&r);
            let info = v.and_then(|v| v.info);
            Some(match key {
                "IsLoaded" => Value::Boolean(info.is_some()),
                "IsPlaying" | "Playing" => Value::Boolean(v.is_some_and(|v| v.playing)),
                "Resolution" => {
                    let i = info.unwrap_or_default();
                    drop(m);
                    return Ok(Some(vec2(lua, i.w, i.h)?));
                }
                "TimeLength" => Value::Number(info.map_or(0.0, |i| i.len)),
                _ => {
                    let pos = v.map(|v| v.pos);
                    drop(m);
                    Value::Number(pos.unwrap_or_else(|| world(lua).map(|w| pd(w.d(), r, "TimePosition", 0.0)).unwrap_or(0.0)))
                }
            })
        }
        _ => None,
    })
}

fn vec2(lua: &Lua, x: f32, y: f32) -> mlua::Result<Value> {
    variant_to_lua(lua, &Variant::Vector2(rbx_dom_weak::types::Vector2::new(x, y)), None)
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    match (class, key) {
        ("VideoFrame", "Playing") => {
            let on = matches!(value, Value::Boolean(true));
            video_call(lua, r, class, if on { "Play" } else { "Pause" })?;
            Ok(true)
        }
        ("AudioTextToSpeech", "TimePosition") => {
            if let Some(n) = crate::ltypes::num(value) {
                speech::seek(lua, r, n)?;
            }
            Ok(false)
        }
        ("VideoPlayer" | "VideoFrame", "TimePosition") => {
            if let Some(n) = crate::ltypes::num(value) {
                let id = content_of(lua, r, class)?;
                let mut m = misc(lua)?;
                let v = m.misc.videos.entry(r).or_default();
                if v.content != id {
                    *v = VideoState { content: id, ..Default::default() };
                }
                v.pos = n.max(0.0);
                v.next_sample = None;
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

pub fn write_acts(class: &str, key: &str) -> bool {
    matches!((class, key), ("VideoFrame", "Playing") | ("VideoPlayer" | "VideoFrame" | "AudioTextToSpeech", "TimePosition"))
}

fn content_of(lua: &Lua, r: Ref, class: &str) -> mlua::Result<String> {
    let w = world(lua)?;
    let d = w.d();
    let c = pstr(d, r, "VideoContent");
    Ok(if c.is_empty() && class == "VideoFrame" { pstr(d, r, "Video") } else { c })
}

/// The signed-in user's voice eligibility, as Studio asks for it: GET
/// voice.roblox.com/v1/settings with the login session (read-only),
/// `isVoiceEnabled` from the reply; cached per user for the session as
/// Studio's VoiceChatService does ("returning cached value").
fn voice_enabled(lua: &Lua, uid: i64) -> Result<bool, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (lua, uid);
        return Err("Voice chat is not available in the web version".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    static CACHE: std::sync::Mutex<Option<HashMap<i64, bool>>> = std::sync::Mutex::new(None);
    if let Some(v) = CACHE.lock().ok().and_then(|c| c.as_ref()?.get(&uid).copied()) {
        return Ok(v);
    }
    let reply = outside_budget(lua, || -> Result<(u16, String), String> {
        if !rustudio_core::assets::wait_for_session(std::time::Duration::from_secs(20)) {
            return Err("HTTP 401 (Unauthorized)".into());
        }
        let shared = rustudio_core::assets::session_client().ok_or("HTTP 401 (Unauthorized)")?;
        let guard = shared.lock().map_err(|_| "account busy".to_string())?;
        let c = guard.as_ref().ok_or("HTTP 401 (Unauthorized)")?;
        c.session.get("https://voice.roblox.com/v1/settings").map_err(|e| e.to_string())
    })?;
    let (status, body) = reply;
    if status != 200 {
        let reason = match status {
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Error",
        };
        return Err(format!("HTTP {status} ({reason})"));
    }
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| "VoiceChatExtension:IsVoiceEnabledForUserIdAsync() voice settings returned invalid response.".to_string())?;
    let on = v["isVoiceEnabled"]
        .as_bool()
        .ok_or("VoiceChatExtension:IsVoiceEnabledForUserIdAsync() voice settings returned invalid response.")?;
    if let Ok(mut c) = CACHE.lock() {
        c.get_or_insert_with(HashMap::new).insert(uid, on);
    }
    Ok(on)
    }
}

/// The video, demuxed (session download through the asset cache).
fn load_video(lua: &Lua, id: &str) -> Result<(VideoInfo, Arc<Track>), String> {
    if id.trim().is_empty() {
        return Err("Invalid Asset identifier or not found".into());
    }
    let bytes = outside_budget(lua, || rustudio_core::assets::script_content_blocking(id))?;
    let t = vid::demux(bytes).ok_or_else(|| "not a WebM video".to_string())?;
    Ok((VideoInfo { len: t.len, w: t.w as f32, h: t.h as f32 }, Arc::new(t)))
}

/// VideoSampler:GetSamplesAtTimesAsync: per time, {Time, Image} (an
/// Opaque Content) or nil when out of range or undecodable (Roblox docs).
fn samples(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let Value::Table(times) = arg(args, 1) else {
        return Err(rt_err("Unable to cast value to Array"));
    };
    let ts: Vec<Value> = times.sequence_values::<Value>().collect::<mlua::Result<_>>()?;
    let out = lua.create_table()?;
    for (i, v) in ts.into_iter().enumerate() {
        let Some(t) = (match v {
            Value::Number(n) => Some(n),
            Value::Integer(n) => Some(n as f64),
            _ => None,
        }) else {
            continue;
        };
        let frame = {
            let mut m = misc(lua)?;
            let Some(s) = m.misc.samplers.get_mut(&r) else { continue };
            if !(0.0..=s.track.len).contains(&t) {
                continue;
            }
            if s.dec.is_none() {
                s.dec = Decoder::new(s.track.clone());
            }
            let max = s.max;
            let f = s.dec.as_mut().and_then(|d| d.frame_at(t)).map(|f| (f.t, vid::fit(f, max)));
            m.misc.sample_seq += 1;
            f.map(|f| (f, m.misc.sample_seq))
        };
        let Some(((ft, (w, h, px)), n)) = frame else { continue };
        let Some(img) = image::RgbaImage::from_raw(w, h, px) else { continue };
        let mut png = Vec::new();
        if img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_err() {
            continue;
        }
        let id = format!("{}video/{n}.png", crate::runtime::editable::OPAQUE_PREFIX);
        rustudio_core::assets::register_generated(&id, png);
        let e = lua.create_table()?;
        e.set("Time", ft)?;
        e.set("Image", variant_to_lua(lua, &Variant::Content(rbx_dom_weak::types::Content::from(id)), None)?)?;
        out.raw_set(i + 1, e)?;
    }
    Ok(one(Value::Table(out)))
}

fn video_call(lua: &Lua, r: Ref, class: &str, name: &str) -> mlua::Result<MultiValue> {
    let id = content_of(lua, r, class)?;
    {
        let mut m = misc(lua)?;
        let v = m.misc.videos.entry(r).or_default();
        if v.content != id {
            *v = VideoState { content: id.clone(), ..Default::default() };
        }
    }
    let frame = class == "VideoFrame";
    let playing_key = if frame { "Playing" } else { "IsPlaying" };
    match name {
        "LoadAsync" => {
            let res = load_video(lua, &id);
            let status = match res {
                Ok((info, track)) => {
                    let mut m = misc(lua)?;
                    let v = m.misc.videos.entry(r).or_default();
                    v.info = Some(info);
                    v.track = Some(track);
                    v.tried = true;
                    "Success"
                }
                Err(e) => {
                    misc(lua)?.misc.videos.entry(r).or_default().tried = true;
                    world(lua)?.output.push((Level::Error, e));
                    "Failure"
                }
            };
            Ok(one(enum_item(lua, "AssetFetchStatus", status)?))
        }
        "Unload" => {
            {
                let mut m = misc(lua)?;
                let v = m.misc.videos.entry(r).or_default();
                v.info = None;
                v.track = None;
                v.stream = None;
                v.tried = false;
                v.playing = false;
            }
            set_bool(lua, r, playing_key, false)?;
            Ok(MultiValue::new())
        }
        "Play" | "Pause" => {
            let on = name == "Play";
            if !frame && on {
                let needs = misc(lua)?.misc.videos.get(&r).is_some_and(|v| v.info.is_none() && !v.tried);
                if needs && !id.trim().is_empty() {
                    if let Ok((info, track)) = load_video(lua, &id) {
                        let mut m = misc(lua)?;
                        let v = m.misc.videos.entry(r).or_default();
                        v.info = Some(info);
                        v.track = Some(track);
                    }
                    misc(lua)?.misc.videos.entry(r).or_default().tried = true;
                }
            }
            if frame && on {
                // VideoFrame loads its video on Play; no video: nothing happens
                // (Studio fires no Played and Playing stays false).
                let needs = misc(lua)?.misc.videos.get(&r).is_some_and(|v| v.info.is_none());
                if needs {
                    if id.trim().is_empty() {
                        return Ok(MultiValue::new());
                    }
                    match load_video(lua, &id) {
                        Ok((info, track)) => {
                            {
                                let mut m = misc(lua)?;
                                let v = m.misc.videos.entry(r).or_default();
                                v.info = Some(info);
                                v.track = Some(track);
                            }
                            let v = Value::String(lua.create_string(&id)?);
                            world(lua)?.fire(r, "Loaded", vec![v]);
                        }
                        Err(e) => {
                            let mut w = world(lua)?;
                            w.output.push((Level::Warn, format!("ContentId: {id} failed due to: {e}")));
                            w.output.push((Level::Error, format!("Failed to load video {id}: Request failed")));
                            return Ok(MultiValue::new());
                        }
                    }
                }
            }
            let changed = {
                let mut m = misc(lua)?;
                let v = m.misc.videos.entry(r).or_default();
                let c = v.playing != on;
                if c {
                    v.next_sample = None;
                    if on && v.info.is_some_and(|info| v.pos >= info.len) {
                        v.pos = 0.0;
                    }
                }
                v.playing = on;
                c
            };
            set_bool(lua, r, playing_key, on)?;
            if frame && changed {
                let v = Value::String(lua.create_string(&id)?);
                world(lua)?.fire(r, if on { "Played" } else { "Paused" }, vec![v]);
            }
            Ok(MultiValue::new())
        }
        _ => Ok(MultiValue::new()),
    }
}

/// Synchronize playback before asking the device for this block's length.
pub fn prepare_videos(lua: &Lua) -> mlua::Result<bool> {
    // VideoFrames playing from the file or by replication (no script call).
    let lists = misc(lua)?.lists.clone();
    for r in &lists.video_frames {
        let (want, have, failed) = {
            let w = world(lua)?;
            let d = w.d();
            let mut m = misc(lua)?;
            if !super::sounds_alone(&w, &m, *r) {
                continue;
            }
            let Some(i) = d.dom.get_by_ref(*r) else { continue };
            // Compare the borrowed URI so an unchanged frame never allocates
            // content strings on the mixer path.
            let uri = |key| match i.properties.get(&key) {
                Some(Variant::Content(c)) => c.as_uri().unwrap_or(""),
                Some(Variant::ContentId(c)) => c.as_str(),
                Some(Variant::String(s)) => s.as_str(),
                _ => "",
            };
            let mut id = uri(rustudio_core::ukey!("VideoContent"));
            if id.is_empty() {
                id = uri(rustudio_core::ukey!("Video"));
            }
            if m.misc.videos.get(r).is_some_and(|v| v.content != id) {
                m.misc.videos.remove(r);
                vid::set_surface(*r, None);
            }
            let v = m.misc.videos.get(r);
            (pb(d, *r, "Playing", false), v.is_some_and(|v| v.playing), v.is_some_and(|v| v.info.is_none() && v.tried))
        };
        if want != have && !(want && failed) {
            video_call(lua, *r, "VideoFrame", if want { "Play" } else { "Pause" })?;
            if want {
                misc(lua)?.misc.videos.entry(*r).or_default().tried = true;
            }
        }
    }
    let m = misc(lua)?;
    if m.misc.videos.is_empty() {
        return Ok(false);
    }
    let w = world(lua)?;
    Ok((w.side == Side::Client || !w.has_peer) && m.misc.videos.iter().any(|(&r, v)| {
        v.playing && v.track.as_ref().is_some_and(|t| t.audio.is_some())
            && super::sounds_alone(&w, &m, r)
            && w.d().class_of(r).as_deref() == Some("VideoFrame") && super::in_dm(w.d(), r)
    }))
}

/// Where sound outside the graph is heard from, and what is right of it: the
/// camera, or SoundService:SetListener's.
pub(super) fn listener(w: &World) -> (glam::Vec3, glam::Vec3) {
    use super::pref;
    use rustudio_core::doc::xform_of;
    let d = w.d();
    let camera = d.workspace().and_then(|ws| pref(d, ws, "CurrentCamera").or_else(|| d.find_child(ws, "Camera")))
        .and_then(|camera| xform_of(d, camera));
    let (mut pos, mut right) = camera.map_or((glam::Vec3::ZERO, glam::Vec3::X), |c| (c.pos, c.rot.x_axis));
    if let Some((mode, cf, target)) = w.input.sound_listener {
        if let Some(listener) = cf.or_else(|| target.and_then(|t| xform_of(d, t))) {
            pos = listener.pos;
            if mode != 2 {
                right = listener.rot.x_axis;
            }
        }
    }
    (pos, right)
}

/// Studio only spatializes a SurfaceGuiBase whose direct parent is a part
///. A ScreenGui or a SurfaceGui using only Adornee stays stereo.
fn frame_gains(w: &World, r: Ref) -> (f32, f32) {
    use rustudio_core::doc::{is_a, xform_of};
    use super::{pe, pf, pref};
    let d = w.d();
    let vol = pf(d, r, "Volume", 1.0).clamp(0.0, 10.0);
    if !vol.is_finite() || vol == 0.0 {
        return (0.0, 0.0);
    }
    let mut cur = r;
    while let Some(i) = d.dom.get_by_ref(cur) {
        cur = i.parent();
        if !is_a(&i.class, "SurfaceGuiBase") {
            continue;
        }
        if !d.class_of(cur).is_some_and(|c| is_a(&c, "BasePart")) {
            break;
        }
        let Some(part) = xform_of(d, cur) else { break };
        let (pos, right) = listener(w);
        let delta = part.pos - pos;
        let distance = delta.length();
        let scale = d.find_child(d.dom.root_ref(), "SoundService").map_or(1.0, |s| pf(d, s, "RolloffScale", 1.0));
        let gain = vol * crate::audio_dsp::rolloff(
            pe(d, r, "RollOffMode", 0), distance, pf(d, r, "RollOffMinDistance", 1.0),
            pf(d, r, "RollOffMaxDistance", 10000.0), scale,
        );
        let (left, right) = super::dsp::pan(delta.dot(right), distance);
        return (gain * left, gain * right);
    }
    (vol, vol)
}

/// Add what plays outside the graph, the default voice and (unless
/// `voices_only`) the standalone tracks, directly to the device block after graph routing.
/// Opus and the mixer both run at 48 kHz. No decoder, resampler, or temporary
/// per-video buffer is needed here, even across an in-block loop boundary.
pub fn mix_video_frames(lua: &Lua, drop: usize, stereo: &mut [f32], voices_only: bool) -> mlua::Result<()> {
    super::voice::mix_default(lua, drop, stereo, voices_only)?;
    let w = world(lua)?;
    if voices_only || w.side != Side::Client && w.has_peer {
        return Ok(());
    }
    let d = w.d();
    let mut m = misc(lua)?;
    let edit_ok: Vec<Ref> = m.misc.videos.keys().copied().filter(|&r| super::sounds_alone(&w, &m, r)).collect();
    for (&r, v) in &mut m.misc.videos {
        if !v.playing || !edit_ok.contains(&r) || d.class_of(r).as_deref() != Some("VideoFrame") || !super::in_dm(d, r) {
            continue;
        }
        let Some(track) = v.track.as_ref() else { continue };
        let Some(pcm) = &track.audio else { continue };
        let Some(left) = pcm.chans.first() else { continue };
        let right = pcm.chans.get(1).unwrap_or(left);
        let period = (track.len * pcm.rate as f64).round() as usize;
        if period == 0 {
            continue;
        }
        let looped = pb(d, r, "Looped", false);
        let now = (v.pos * pcm.rate as f64).round() as usize;
        // A newly started track owes no samples from a previous device
        // underrun. Otherwise skip exactly the silence already played.
        let mut at = v.next_sample.map_or(now, |s| s.saturating_add(drop));
        let mut skew = at.abs_diff(now);
        if looped {
            at %= period;
            skew %= period;
            skew = skew.min(period - skew);
        }
        // Keep contiguous reads across ordinary frame jitter. Recover from
        // a clock discontinuity larger than an entire mixer step.
        if skew > super::MAX_STEP_FRAMES {
            at = if looped { now % period } else { now };
        }
        let (l, r_gain) = frame_gains(&w, r);
        let mut dst = &mut *stereo;
        while dst.len() >= 2 && at < period {
            let n = (dst.len() / 2).min(period - at);
            let available = left.len().min(right.len()).saturating_sub(at).min(n);
            if l != 0.0 || r_gain != 0.0 {
                for (i, pair) in dst[..available * 2].chunks_exact_mut(2).enumerate() {
                    pair[0] += left[at + i] * l;
                    pair[1] += right[at + i] * r_gain;
                }
            }
            dst = &mut dst[n * 2..];
            at += n;
            if looped && at == period {
                at = 0;
            }
        }
        v.next_sample = Some(at);
    }
    Ok(())
}

pub fn advance_videos(lua: &Lua, dt: f64) -> mlua::Result<()> {
    let refs: Vec<Ref> = misc(lua)?.misc.videos.keys().copied().collect();
    for r in refs {
        let (class, looped, speed) = {
            let w = world(lua)?;
            let d = w.d();
            if !d.exists(r) {
                drop(w);
                misc(lua)?.misc.videos.remove(&r);
                continue;
            }
            let class = super::class_of(d, r);
            let looped = pb(d, r, if class == "VideoFrame" { "Looped" } else { "Looping" }, false);
            let speed = if class == "VideoPlayer" { pd(d, r, "PlaybackSpeed", 1.0) } else { 1.0 };
            (class, looped, speed)
        };
        let ev = {
            let mut m = misc(lua)?;
            let Some(v) = m.misc.videos.get_mut(&r) else { continue };
            let Some(info) = v.info else { continue };
            if !v.playing || info.len <= 0.0 {
                continue;
            }
            v.pos += dt * speed;
            if v.pos >= info.len {
                if looped {
                    v.pos %= info.len;
                    Some(true)
                } else {
                    v.pos = info.len;
                    v.playing = false;
                    Some(false)
                }
            } else {
                None
            }
        };
        let frame = class == "VideoFrame";
        match ev {
            Some(true) => {
                let id = Value::String(lua.create_string(content_of(lua, r, &class)?)?);
                world(lua)?.fire(r, "DidLoop", if frame { vec![id] } else { vec![] });
            }
            Some(false) => {
                set_bool(lua, r, if frame { "Playing" } else { "IsPlaying" }, false)?;
                let id = Value::String(lua.create_string(content_of(lua, r, &class)?)?);
                world(lua)?.fire(r, if frame { "Ended" } else { "DidEnd" }, if frame { vec![id] } else { vec![] });
            }
            None => {}
        }
    }
    show_frames(lua)
}

/// Keeps every loaded video's frame current and tells the GUI which
/// texture each VideoFrame / VideoDisplay shows. Only where GUIs are drawn
/// (the client, or a server-only Run).
fn show_frames(lua: &Lua) -> mlua::Result<()> {
    let local = {
        let w = world(lua)?;
        w.side == Side::Client || !w.has_peer
    };
    if !local {
        return Ok(());
    }
    let mut keys: HashMap<Ref, Ref> = HashMap::new();
    {
        let mut m = misc(lua)?;
        for (r, v) in m.misc.videos.iter_mut() {
            let Some(track) = v.track.clone() else {
                vid::set_surface(*r, None);
                continue;
            };
            if v.stream.is_none() {
                v.stream = Stream::new(track);
            }
            if let Some(s) = &v.stream {
                s.show(v.pos);
                keys.insert(*r, s.key);
                vid::set_surface(*r, Some(s.key));
            }
        }
    }
    // VideoDisplay: the VideoPlayer wired into its Input.
    let displays: Vec<Ref> = misc(lua)?.nodes.iter().filter(|(_, c)| c == "VideoDisplay").map(|(r, _)| *r).collect();
    for d in displays {
        let src = super::wired_source(lua, d, "Input")?;
        vid::set_surface(d, src.and_then(|s| keys.get(&s).copied()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Pcm;
    use rustudio_core::doc::Document;

    fn client() -> Runtime {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        w.has_peer = true;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt
    }

    // A four-sample clip with known channel values, independent of libopus,
    // audio hardware or the wall clock. Exercise the public playback methods.
    fn frame(lua: &Lua, name: &str, chans: Vec<Vec<f32>>) {
        let v: Value = lua.load(format!("{name} = Instance.new('VideoFrame', workspace) return {name}")).eval().unwrap();
        let r = opt_inst(&v).unwrap();
        let len = 4.0 / 48000.0;
        let track = Track {
            audio: Some(Arc::new(Pcm { rate: 48000, chans })),
            bytes: Arc::new(Vec::new()), codec: vid::Codec::Other, w: 1, h: 1, len, packets: Vec::new(),
        };
        misc(lua).unwrap().misc.videos.insert(r, VideoState {
            info: Some(VideoInfo { len, w: 1.0, h: 1.0 }), track: Some(Arc::new(track)), ..Default::default()
        });
        lua.load(format!("{name}:Play()")).exec().unwrap();
    }

    fn block(lua: &Lua, n: usize) -> Vec<f32> {
        let mut samples = vec![0.0; n * 2];
        mix_video_frames(lua, 0, &mut samples, false).unwrap();
        samples
    }

    #[test]
    fn video_frame_volume_pause_seek_loop_and_end() {
        let rt = client();
        let lua = &rt.lua;
        let run = |s: &str| lua.load(s).exec().unwrap();
        frame(lua, "v", vec![vec![1.0, 2.0, 3.0, 4.0], vec![-1.0, -2.0, -3.0, -4.0]]);
        assert!(prepare_videos(lua).unwrap());
        run(r#"
            assert(v.Volume == 1, v.Volume)
            v.Volume = -1 assert(v.Volume == 0)
            v.Volume = 20 assert(v.Volume == 10)
            v.Volume = 0/0 assert(v.Volume == 10)
            v.Volume = .5
            loops, ends = 0, 0
            v.DidLoop:Connect(function() loops += 1 end)
            v.Ended:Connect(function() ends += 1 end)
        "#);
        assert_eq!(block(lua, 1), [0.5, -0.5]);
        assert_eq!(block(lua, 1), [1.0, -1.0]);
        advance_videos(lua, 2.0 / 48000.0).unwrap();
        run("v:Pause()");
        assert!(!prepare_videos(lua).unwrap());
        assert_eq!(block(lua, 1), [0.0, 0.0]);
        advance_videos(lua, 1.0).unwrap();
        run("v.Playing = true v.Volume = 1");
        assert_eq!(block(lua, 1), [3.0, -3.0]);
        run("v.TimePosition = 1/48000 v.Looped = true");
        assert_eq!(block(lua, 5), [2.0,-2.0,3.0,-3.0,4.0,-4.0,1.0,-1.0,2.0,-2.0]);
        advance_videos(lua, 5.0 / 48000.0).unwrap();
        rt.dispatch();
        run("assert(loops == 1 and v.Playing) v.Looped = false");
        assert_eq!(block(lua, 3), [3.0, -3.0, 4.0, -4.0, 0.0, 0.0]);
        advance_videos(lua, 3.0 / 48000.0).unwrap();
        rt.dispatch();
        run("assert(ends == 1 and not v.Playing)");
        assert!(!prepare_videos(lua).unwrap());
    }

    #[test]
    fn video_frame_mix_is_additive_local_and_spatial_only_on_a_part() {
        let rt = client();
        let lua = &rt.lua;
        frame(lua, "v", vec![vec![0.25; 4]]);
        frame(lua, "other", vec![vec![0.5; 4]]);
        let mut mixed = [0.125; 2];
        mix_video_frames(lua, 0, &mut mixed, false).unwrap();
        assert_eq!(mixed, [0.875; 2]);
        lua.load(r#"
            other.Parent = nil
            part = Instance.new("Part", workspace)
            part.Position = Vector3.new(20, 0, 0)
            gui = Instance.new("SurfaceGui", part)
            v.Parent = Instance.new("Frame", gui)
            v.RollOffMaxDistance = 10
            game:GetService("SoundService"):SetListener(Enum.ListenerType.CFrame, CFrame.identity)
        "#).exec().unwrap();
        assert_eq!(block(lua, 1), [0.0; 2]);
        lua.load("part.Position = Vector3.new(8, 0, 0) v.RollOffMinDistance = 8").exec().unwrap();
        let pan = block(lua, 1);
        assert!(pan[0].abs() < 1e-6 && (pan[1] - 0.25).abs() < 1e-6, "{pan:?}");
        lua.load("gui.Parent = workspace gui.Adornee = part").exec().unwrap();
        assert_eq!(block(lua, 1), [0.25; 2]);
        world(lua).unwrap().side = Side::Server;
        lua.load("v.TimePosition = 0").exec().unwrap();
        assert!(!prepare_videos(lua).unwrap());
        assert_eq!(block(lua, 1), [0.0; 2]);
    }

    #[test]
    fn video_frame_opus_fixture_without_wires() {
        // Same optional local VP9/Opus test clip as media_video.rs.
        let path = rustudio_core::paths::data().join("rustudio/assets/8000000000099010.webm");
        let Ok(bytes) = std::fs::read(path) else { return rustudio_core::test_files::skip("the local test clips") };
        if vid::demux(Arc::new(bytes.clone())).is_none_or(|t| t.audio.is_none()) {
            return;
        }
        let rt = client();
        let id = "rbxtemp://rustudio/video-frame-opus-fixture";
        rustudio_core::assets::register_generated(id, bytes);
        let result = rt.lua.load(format!(r#"
            v = Instance.new("VideoFrame", workspace)
            v.Video = "{id}"
            v.TimePosition = 1
            v:Play()
            assert(v.IsLoaded and v.Playing and v.TimePosition == 1)
        "#)).exec();
        rustudio_core::assets::unregister_generated(id);
        result.unwrap();
        assert!(prepare_videos(&rt.lua).unwrap());
        let samples = block(&rt.lua, 4800);
        let rms = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
        assert!((0.08..0.10).contains(&rms), "{rms}");
    }
}

/// Whether anything of these classes still loads or plays (Edit mode steps
/// the audio only while something does).
pub fn busy(m: &super::Media) -> bool {
    speech::busy(m)
}
