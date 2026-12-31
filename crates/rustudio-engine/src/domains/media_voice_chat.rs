//! What Roblox's CoreScripts are told about voice in a rustudio session, and
//! what their controls do: the microphone button in the top bar, and the mute
//! buttons in the Esc menu (CoreScripts' Modules/VoiceChat, Chrome/
//! Integrations/ToggleMic and Settings/Pages/Players).
//!
//! - VoiceChatInternal and VoiceChatService join the session's own voice chat
//!   ([`call`]). The player is in it while they have a voice somebody can hear
//!   and haven't refused the microphone, and StateChanged follows that
//!   ([`step`]). Until the first time the CoreScripts' question whether the
//!   microphone may be used stays open (services_core.luau), and with it
//!   everything they would show.
//! - Unmuting there is the person's mute switch, no more: microphone.rs still
//!   asks, and still says no. Joining starts muted, as the CoreScripts ask.
//! - The button shows the microphone as it is: whatever else opens or closes
//!   it (the question, the window's own button, another client's window) has
//!   the CoreScripts toggle theirs, through the event they listen to for it.
//! - Their questions about the account's voice settings are answered here
//!   ([`answer`]): Roblox's voice chat isn't what is joined.
//!
//! - While their button is on the screen the window doesn't show its own
//!   (microphone_ui.rs).
//!
//! Game scripts get the answers they got before.

use super::*;
use super::super::misc::enum_item;

const AVAILABLE: mlua::Integer = 2;
/// The version of VoiceChatInternal the CoreScripts know all of.
const API_VERSION: mlua::Integer = 10;
/// CoreScripts told to toggle what they show do it at the next moment events
/// are delivered, in this time (seconds) at the latest.
const TOLD_WITHIN_S: f64 = 0.25;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    Joining,
    Joined,
    Ended,
}

#[derive(Default)]
pub(super) struct Chat {
    state: State,
    is_available: bool,
    /// Muted, as the CoreScripts show it.
    shown: Option<bool>,
    /// They were told to toggle what they show, and haven't yet: when.
    told_at: Option<f64>,
    /// The mouse button was last down at this time.
    pressed_at: Option<f64>,
    is_live: bool,
    spoke_at: Option<f64>,
    is_talking: bool,
    /// The UserIds this player doesn't want to hear.
    silenced: HashSet<i64>,
    others: Vec<Other>,
    /// Their microphone button in the top bar.
    button: Option<Ref>,
    looked_at: f64,
}

/// Another player, as ParticipantsStateChanged describes it.
#[derive(Clone, Debug, PartialEq)]
struct Other {
    user_id: i64,
    is_muted: bool,
    is_talking: bool,
    is_silenced: bool,
}

/// What a step found out about the local player's voice.
pub(super) struct Now {
    /// It has one, and somebody or something to hear it.
    pub has_voice: bool,
    /// The microphone is on, or about to be.
    pub is_live: bool,
    pub has_spoken: bool,
}

impl Chat {
    pub fn is_silenced(&self, user_id: i64) -> bool {
        self.silenced.contains(&user_id)
    }

    /// The CoreScripts show this mute state: whether the person changed it.
    /// The first change after they were told to toggle is only the answer to
    /// that, whatever it is: they may have learnt the right state on the way.
    fn show(&mut self, is_muted: bool, time: f64) -> bool {
        if self.shown.replace(is_muted) == Some(is_muted) {
            return false;
        }
        // If we asked CoreScripts to toggle to match `!is_live`, receiving that
        // target state is the reply to our toggle (even if an unfocused tab took
        // longer than TOLD_WITHIN_S to run), not a person clicking the button.
        if self.told_at.is_some() && is_muted == !self.is_live {
            self.told_at = None;
            return false;
        }
        self.told_at.take().is_none_or(|at| time - at > TOLD_WITHIN_S)
    }
}

/// Whether the CoreScripts of this client may offer voice chat at all: a
/// person plays, on a computer that can record.
pub fn is_supported(lua: &Lua) -> bool {
    !cfg!(target_arch = "wasm32")
        && voice(lua).is_ok_and(|v| v.microphone.is_armed())
        && world(lua).is_ok_and(|w| w.side == Side::Client && w.mode != RunMode::Edit)
}

/// AvatarChatService's features: this session's voice, no camera.
pub fn features(lua: &Lua) -> mlua::Integer {
    // Enum.AvatarChatServiceFeature: UniverseAudio, PlaceAudio,
    // UserAudioEligible, UserAudio, UserVerifiedForVoice.
    if is_supported(lua) { 1 | 4 | 16 | 32 | 512 } else { 0 }
}

/// Whether the player can be in the session's voice chat now.
pub fn is_available(lua: &Lua) -> bool {
    is_supported(lua) && voice(lua).is_ok_and(|v| v.chat.is_available)
}

fn internal(d: &Document) -> Option<Ref> {
    d.find_child(d.dom.root_ref(), "VoiceChatInternal")
}

fn state_item(lua: &Lua, state: State) -> mlua::Result<Value> {
    enum_item(lua, "VoiceChatState", match state {
        State::Idle => "Idle",
        State::Joining => "Joining",
        State::Joined => "Joined",
        State::Ended => "Ended",
    })
}

fn go(lua: &Lua, to: State) -> mlua::Result<()> {
    let from = std::mem::replace(&mut voice(lua)?.chat.state, to);
    if from != to {
        let args = vec![state_item(lua, from)?, state_item(lua, to)?];
        fire(lua, "StateChanged", args)?;
    }
    Ok(())
}

fn fire(lua: &Lua, event: &str, args: Vec<Value>) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if let Some(service) = internal(w.d()) {
        w.fire(service, event, args);
    }
    Ok(())
}

/// Once a frame of a client, after the microphone was asked for.
pub(super) fn step(lua: &Lua, me: Ref, now: Now) -> mlua::Result<()> {
    if !is_supported(lua) {
        return Ok(());
    }
    let (time, is_pressed) = {
        let w = world(lua)?;
        (w.time, w.input.mouse_buttons[0])
    };
    let next = {
        let mut v = voice(lua)?;
        let is_available = now.has_voice && !v.microphone.is_refused();
        let c = &mut v.chat;
        c.is_available = is_available;
        if std::mem::replace(&mut c.is_live, now.is_live) != now.is_live {
            c.told_at = None;
        }
        if now.has_spoken {
            c.spoke_at = Some(time);
        }
        if is_pressed {
            c.pressed_at = Some(time);
        }
        match c.state {
            State::Joining | State::Ended if is_available => Some(State::Joined),
            State::Joined if !is_available => Some(State::Ended),
            _ => None,
        }
    };
    if let Some(next) = next {
        go(lua, next)?;
    }
    if voice(lua)?.chat.state != State::Joined {
        return Ok(());
    }
    // Bring what they show in line with the microphone, but never under the
    // person's finger: a click on the button of a window without the focus
    // gives this client the microphone first, and then is a click on what it
    // showed before.
    let must_toggle = {
        let c = &mut voice(lua)?.chat;
        let is_wrong = c.shown.is_some_and(|muted| muted == c.is_live);
        // (they listen a moment after joining: told again if nothing happens)
        let is_recent = |at: Option<f64>, within: f64| at.is_some_and(|at| time - at < within);
        let must = is_wrong && !is_recent(c.told_at, 1.0) && !is_recent(c.pressed_at, TOLD_WITHIN_S);
        if must {
            c.told_at = Some(time);
        }
        must
    };
    if must_toggle {
        fire(lua, "TempSetMicMutedToggleMic", vec![])?;
    }
    let is_talking = {
        let c = &mut voice(lua)?.chat;
        let on = c.is_live && c.spoke_at.is_some_and(|at| time - at < mech::VOICE_TALKING_S);
        (std::mem::replace(&mut c.is_talking, on) != on).then_some(on)
    };
    if let Some(on) = is_talking {
        let t = lua.create_table()?;
        t.set("isActive", on)?;
        fire(lua, "PlayerMicActivitySignalChange", vec![Value::Table(t)])?;
    }
    if time - voice(lua)?.chat.looked_at < mech::VOICE_TALKING_S / 2.0 {
        return Ok(());
    }
    voice(lua)?.chat.looked_at = time;
    if is_button_shown(lua)? {
        voice(lua)?.microphone.show_button();
    }
    others(lua, me, time)
}

/// Whether the player can see the CoreScripts' microphone button, showing
/// what the microphone does.
fn is_button_shown(lua: &Lua) -> mlua::Result<bool> {
    let known = {
        let c = &voice(lua)?.chat;
        if c.shown != Some(!c.is_live) {
            return Ok(false);
        }
        c.button
    };
    let mut w = world(lua)?;
    let button = {
        let d = w.d();
        known.filter(|r| in_dm(d, *r)).or_else(|| {
            let core = d.dom.get_by_ref(d.find_child(d.dom.root_ref(), "CoreGui")?)?;
            // (RobloxGui holds every module of the CoreScripts, but not the top bar)
            let is_other = |r: &&Ref| d.dom.get_by_ref(**r).is_some_and(|i| i.name != "RobloxGui");
            core.children().iter().filter(is_other).find_map(|gui| d.find_named(*gui, "IconHitArea_toggle_mic_mute"))
        })
    };
    let Some(r) = button else { return Ok(false) };
    let is_shown = {
        let d = w.d();
        let mut at = d.dom.get_by_ref(r);
        let mut is_shown = true;
        while let Some(i) = at.filter(|i| i.class != "CoreGui") {
            is_shown &= pb(d, i.referent(), if i.class == "ScreenGui" { "Enabled" } else { "Visible" }, true);
            at = d.dom.get_by_ref(i.parent());
        }
        is_shown
    };
    let is_on_screen = is_shown && {
        let [width, height] = w.input.view_size;
        let b = ext::abs_now(&mut w, r);
        // (AbsolutePosition starts below the top bar)
        let (x, y) = (b.pos[0], b.pos[1] + w.gui_inset());
        b.size[0] > 0.0 && b.size[1] > 0.0 && x < width && y < height && x + b.size[0] > 0.0 && y + b.size[1] > 0.0
    };
    drop(w);
    voice(lua)?.chat.button = Some(r);
    Ok(is_on_screen)
}

/// Tells of the other players whose voice changed.
fn others(lua: &Lua, me: Ref, time: f64) -> mlua::Result<()> {
    let found: Vec<Other> = {
        let v = voice(lua)?;
        let w = world(lua)?;
        let d = w.d();
        players(d)
            .filter(|p| *p != me)
            .map(|p| {
                let mut own = v.inputs.iter().filter(|i| pref(d, **i, "Player") == Some(p)).peekable();
                let is_muted = match own.peek() {
                    Some(_) => !own.any(|i| pb(d, *i, "Active", false) && !pb(d, *i, "Muted", false)),
                    None => !v.speakers.contains_key(&p),
                };
                let user_id = user_id(d, p);
                Other {
                    user_id,
                    is_muted,
                    is_talking: v.heard_at.get(&p).is_some_and(|at| time - at < mech::VOICE_TALKING_S),
                    is_silenced: v.chat.is_silenced(user_id),
                }
            })
            .collect()
    };
    let before = {
        let c = &mut voice(lua)?.chat;
        if c.others == found {
            return Ok(());
        }
        std::mem::replace(&mut c.others, found.clone())
    };
    let ids = |of: &[Other], but: &[Other]| {
        lua.create_sequence_from(of.iter().map(|o| o.user_id).filter(|id| !but.iter().any(|o| o.user_id == *id)))
    };
    let states = lua.create_table()?;
    for o in found.iter().filter(|o| !before.contains(o)) {
        let t = lua.create_table()?;
        t.set("userId", o.user_id)?;
        t.set("isMuted", o.is_muted)?;
        t.set("isMutedLocally", o.is_silenced)?;
        t.set("isSignalActive", o.is_talking)?;
        t.set("subscriptionCompleted", true)?;
        t.set("subscriptionFailed", false)?;
        states.push(t)?;
    }
    let args = [ids(&before, &found)?, ids(&found, &before)?, states];
    fire(lua, "ParticipantsStateChanged", args.into_iter().map(Value::Table).collect())
}

/// The CoreScripts muted or unmuted the local player.
fn set_muted(lua: &Lua, is_muted: bool) -> mlua::Result<()> {
    let time = world(lua)?.time;
    let mut v = voice(lua)?;
    if v.chat.show(is_muted, time) {
        v.microphone.set_muted(is_muted);
    }
    Ok(())
}

/// VoiceChatInternal's methods, and VoiceChatService's for the same, for a
/// CoreScript. None: as for anybody else.
pub fn call(lua: &Lua, name: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if security::current(lua) != security::CORE || !is_supported(lua) {
        return None;
    }
    let is_true = |i: usize| matches!(arg(args, i), Value::Boolean(true));
    let id = crate::ltypes::num(&arg(args, 1)).unwrap_or(0.0) as i64;
    let r = (|| {
        let value = match name {
            "GetVoiceChatApiVersion" | "getInternalVoiceChatApiVersion" => Value::Integer(API_VERSION),
            "GetVoiceChatAvailable" => Value::Integer(AVAILABLE),
            "IsContextVoiceEnabled" => Value::Boolean(true),
            "GetGroupId" | "getInternalGroupId" => Value::String(lua.create_string("default")?),
            // (Roblox's names for a voice call of its own: there is none)
            "GetSessionId" | "GetChannelId" | "getInternalSessionId" | "getInternalChannelId" => {
                Value::String(lua.create_string("")?)
            }
            "getInternalSubscribePauseAll" => {
                let c = &voice(lua)?.chat;
                Value::Boolean(!c.others.is_empty() && c.others.iter().all(|o| c.is_silenced(o.user_id)))
            }
            "JoinByGroupId" | "JoinByGroupIdToken" | "joinVoice" | "rejoinVoice" => {
                // (joinVoice doesn't say: a player joins muted)
                if name == "joinVoice" || is_true(2) {
                    voice(lua)?.microphone.start_muted();
                }
                // (the CoreScripts join with both services, one after the other)
                let is_in = matches!(voice(lua)?.chat.state, State::Joining | State::Joined);
                if !is_in {
                    go(lua, State::Joining)?;
                }
                Value::Boolean(true)
            }
            "Leave" | "leaveVoice" => {
                voice(lua)?.microphone.set_muted(true);
                voice(lua)?.chat.shown = None;
                go(lua, State::Idle)?;
                Value::Nil
            }
            "IsPublishPaused" | "isInternalPublishPaused" | "getInternalPublishPause" => {
                // (a script before this one in the same frame may have muted it)
                let mut v = voice(lua)?;
                let is_muted = !(v.chat.is_live && v.microphone.is_live());
                v.chat.shown = Some(is_muted);
                Value::Boolean(is_muted)
            }
            "PublishPause" => {
                set_muted(lua, is_true(1))?;
                Value::Boolean(true)
            }
            "IsSubscribePaused" | "getInternalSubscribePause" => Value::Boolean(voice(lua)?.chat.is_silenced(id)),
            "SubscribePause" => {
                let c = &mut voice(lua)?.chat;
                if is_true(2) { c.silenced.insert(id) } else { c.silenced.remove(&id) };
                Value::Boolean(true)
            }
            "SubscribePauseAll" => {
                let c = &mut voice(lua)?.chat;
                c.silenced = if is_true(1) { c.others.iter().map(|o| o.user_id).collect() } else { HashSet::new() };
                Value::Boolean(true)
            }
            _ => return Ok(None),
        };
        Ok(Some(one(value)))
    })();
    r.transpose()
}

/// VoiceChatInternal.VoiceChatState for a CoreScript.
pub fn state(lua: &Lua) -> Option<mlua::Result<Value>> {
    if security::current(lua) != security::CORE || !is_supported(lua) {
        return None;
    }
    Some(voice(lua).map(|v| v.chat.state).and_then(|s| state_item(lua, s)))
}

/// A CoreScript sets Active of an AudioDeviceInput: that is how it mutes the
/// local player where voices are made of instances. Whether it was that.
pub fn set_active(lua: &Lua, input: Ref, on: bool) -> mlua::Result<bool> {
    if security::current(lua) != security::CORE || !is_supported(lua) {
        return Ok(false);
    }
    let is_mine = {
        let w = world(lua)?;
        let me = local_player(&w);
        me.is_some() && pref(w.d(), input, "Player") == me
    };
    // (before joining they only see to it that new ones start switched off)
    if is_mine && voice(lua)?.chat.state == State::Joined {
        set_muted(lua, !on)?;
    }
    Ok(is_mine)
}

/// The answer to a CoreScript's request to Roblox's voice service, which
/// isn't asked: a player with voice, in a place with voice.
pub fn answer(lua: &Lua, method: &str, url: &str) -> Option<(u16, String)> {
    let path = url.strip_prefix("https://voice.roblox.com/")?;
    if security::current(lua) != security::CORE || !is_supported(lua) {
        return None;
    }
    let path = path.trim_start_matches('/').split('?').next().unwrap_or_default();
    // (the fields the CoreScripts read, with the values of an account that
    // has used voice before: nothing to sign up for or to be told)
    let settings = serde_json::json!({
        "isVoiceEnabled": true,
        "isUserOptIn": true,
        "isUserEligible": true,
        "isBanned": false,
        "banReason": 0,
        "bannedUntil": null,
        "isVerifiedForVoice": true,
        "hasEverOpted": true,
        "isAvatarVideoEnabled": false,
        "isAvatarVideoEligible": false,
        "seamlessVoiceStatus": 1,
    });
    Some(match (method, path) {
        ("GET", "v1/settings") => (200, settings.to_string()),
        ("GET", p) if p.starts_with("v1/settings/verify/show-age-verification-overlay/") => {
            let body = serde_json::json!({
                "showAgeVerificationOverlay": false,
                "showVoiceOptInOverlay": false,
                "showVoiceInExperienceUpsell": false,
                "showAvatarVideoOptInOverlay": false,
                "showDataConsentToast": false,
                "universePlaceVoiceEnabledSettings": {
                    "isUniverseEnabledForVoice": true,
                    "isPlaceEnabledForVoice": true,
                    "isUniverseEnabledForAvatarVideo": false,
                    "isPlaceEnabledForAvatarVideo": false,
                },
                "voiceSettings": settings,
            });
            (200, body.to_string())
        }
        _ => (404, "{}".into()),
    })
}
