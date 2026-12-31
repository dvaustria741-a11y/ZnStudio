//! Whether text or sound may go to Roblox's speech services: every request
//! of AudioTextToSpeech and AudioSpeechToText asks here first.
//!
//! - Nothing is sent unless the app said that a person drives this run
//!   ([`allow_run`]). Tests, headless runs, screenshots, benchmarks and tool
//!   commands never say so.
//! - A program that runs code or plays (an MCP client, the assistant, the
//!   control socket) switches both off until the person presses Play
//!   ([`agent_ran`], [`person_plays`]). The microphone follows the same rule.
//!   A session that starts by itself (a teleport, a plugin's playtest)
//!   doesn't end it.
//! - Text-to-speech is on, with a setting to turn it off.
//! - Speech-to-text is off until the person says yes to the place that wants
//!   it. The answer is kept in the settings, by place. Scripts reach none of
//!   this.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::rustudio_settings as settings;
use crate::time::Instant;

/// The settings key of the answers: `{place key: {"name", "allow"}}`.
const PLACES: &str = "speech_to_text_places";
/// How long after a program's call a press of Play may still be its doing.
const AGENT_START_S: f32 = 5.0;

static PERSON: AtomicBool = AtomicBool::new(false);
/// Moves whenever an earlier yes may no longer hold ([`still`]).
static EPOCH: AtomicU64 = AtomicU64::new(1);
static STATE: Mutex<State> = Mutex::new(State { place: None, answer: None, asking: false, agent: None });

struct State {
    place: Option<Place>,
    /// This session's answer, for a place the settings can't name.
    answer: Option<bool>,
    asking: bool,
    /// When a program last ran something, until the person plays.
    agent: Option<Instant>,
}

/// The place a session plays.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// `place:ID` or `file:PATH`; None for one that was never saved.
    pub key: Option<String>,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    /// Allowed; the epoch goes to [`still`] before each request.
    Yes(u64),
    /// The person has to answer first ([`ask`]).
    Ask,
    No(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Allow,
    Never,
    /// Closed without an answer: no for this session.
    NotNow,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app, at start: a person drives this run.
pub fn allow_run() {
    PERSON.store(true, Ordering::SeqCst);
}

/// Why this run sends nothing at all, if so.
fn run_refused() -> Option<&'static str> {
    if cfg!(target_arch = "wasm32") {
        // (its requests go through a proxy; the cookie goes to Roblox alone)
        return Some("not available in the web version");
    }
    if !PERSON.load(Ordering::SeqCst) || crate::deterministic() || crate::sim_clock::on() || crate::assets::offline() {
        return Some("not available in an automated or offline run");
    }
    agent_controls().then_some("not available while a program (an MCP client, the assistant) controls rustudio: press Play yourself")
}

/// Whether a program, not the person, may be behind what the place does.
pub fn agent_controls() -> bool {
    state().agent.is_some()
}

/// A program ran code, a plugin, the UI or Play.
pub fn agent_ran() {
    state().agent = Some(Instant::now());
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// The person pressed Play, with no program's call under way.
pub fn person_plays() {
    let mut s = state();
    if s.agent.is_some_and(|t| t.elapsed().as_secs_f32() > AGENT_START_S) {
        s.agent = None;
    }
}

/// A session on `place` begins: what was allowed before was for another one.
pub fn set_place(place: Place) {
    let mut s = state();
    s.place = Some(place);
    s.answer = None;
    s.asking = false;
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// The playing session ended: nothing more may be asked or sent for it.
pub fn end_session() {
    let mut s = state();
    s.place = None;
    s.answer = None;
    s.asking = false;
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// A place's name on one short line: it comes from the place, and must not
/// push a prompt or settings row away or reorder it.
pub fn shown_name(name: &str) -> String {
    const MOST: usize = 60;
    let is_shown = |c: &char| {
        !c.is_control()
            && !matches!(
                *c,
                '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
            )
    };
    let mut chars = name.chars().filter(is_shown);
    let mut short: String = chars.by_ref().take(MOST).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

pub fn text_to_speech() -> Result<(), &'static str> {
    if let Some(why) = run_refused() {
        return Err(why);
    }
    if settings::text_to_speech() { Ok(()) } else { Err("turned off in Studio Settings > rustudio > Roblox speech services") }
}

pub fn speech_to_text() -> Access {
    if let Some(why) = run_refused() {
        return Access::No(why);
    }
    if !settings::speech_to_text() {
        return Access::No("turned off in Studio Settings > rustudio > Roblox speech services");
    }
    let s = state();
    let Some(place) = &s.place else { return Access::No("no place is playing") };
    let saved = place.key.as_deref().and_then(saved_answer);
    match s.answer.or(saved) {
        Some(true) => Access::Yes(EPOCH.load(Ordering::SeqCst)),
        Some(false) => Access::No("you did not allow it for this place (Studio Settings > rustudio > Roblox speech services)"),
        None => Access::Ask,
    }
}

/// Whether the yes of `epoch` still holds.
pub fn still(epoch: u64) -> bool {
    speech_to_text() == Access::Yes(epoch)
}

/// Has the app ask the person about the place that plays.
pub fn ask() {
    state().asking = true;
}

/// The place to ask the person about, while the question is open.
pub fn question() -> Option<Place> {
    let place = {
        let s = state();
        s.asking.then(|| s.place.clone())?
    };
    if speech_to_text() == Access::Ask { place } else { None }
}

/// The person's answer about `place`; without effect once another one plays.
pub fn answer(place: &Place, answer: Answer) {
    let mut s = state();
    if s.place.as_ref() != Some(place) {
        return;
    }
    s.asking = false;
    s.answer = Some(answer == Answer::Allow);
    drop(s);
    if let (Some(key), true) = (&place.key, answer != Answer::NotNow) {
        set_place_answer(key, &place.name, Some(answer == Answer::Allow));
    }
}

fn saved_answers() -> Map<String, Value> {
    match settings::saved_value(PLACES) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn saved_answer(key: &str) -> Option<bool> {
    settings::saved_value(PLACES)?.get(key)?.get("allow")?.as_bool()
}

/// The remembered answers: (key, the place's name, allowed).
pub fn place_answers() -> Vec<(String, String, bool)> {
    saved_answers()
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), shown_name(v.get("name")?.as_str()?), v.get("allow")?.as_bool()?)))
        .collect()
}

/// Changes a remembered answer; None forgets it, so the place asks again.
pub fn set_place_answer(key: &str, name: &str, allow: Option<bool>) {
    let mut all = saved_answers();
    let clean = shown_name(name);
    match allow {
        Some(allow) => all.insert(key.to_string(), json!({"name": clean, "allow": allow})),
        None => all.remove(key),
    };
    settings::set(PLACES, (!all.is_empty()).then_some(Value::Object(all)));
    let mut s = state();
    if s.place.as_ref().is_some_and(|p| p.key.as_deref() == Some(key)) {
        s.answer = None;
    }
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(key: Option<&str>) -> Place {
        Place { key: key.map(str::to_string), name: "Castle".into() }
    }

    // (one test: the state is the process's)
    #[test]
    fn nothing_is_allowed_before_a_person_says_so() {
        set_place(place(Some("place:1")));
        assert!(text_to_speech().is_err(), "a test run");
        assert!(matches!(speech_to_text(), Access::No(_)), "a test run");
        allow_run();
        assert!(text_to_speech().is_ok());

        assert_eq!(speech_to_text(), Access::Ask);
        assert_eq!(question(), None, "nothing asked yet");
        ask();
        let asked = question().unwrap();
        answer(&asked, Answer::NotNow);
        assert!(matches!(speech_to_text(), Access::No(_)));
        assert!(place_answers().is_empty());

        // The next session asks again; a yes is kept for this place alone.
        set_place(place(Some("place:1")));
        answer(&asked, Answer::Allow);
        let Access::Yes(epoch) = speech_to_text() else { panic!("allowed") };
        assert!(still(epoch));
        set_place(place(Some("place:2")));
        assert_eq!(speech_to_text(), Access::Ask);
        assert!(!still(epoch));
        ask();
        answer(&asked, Answer::Allow);
        assert_eq!(speech_to_text(), Access::Ask, "the answer was for another place");
        set_place(place(Some("place:1")));
        assert!(matches!(speech_to_text(), Access::Yes(_)));

        // Changed in the settings.
        set_place_answer("place:1", "Castle", Some(false));
        assert!(matches!(speech_to_text(), Access::No(_)));
        set_place_answer("place:1", "Castle", None);
        assert_eq!(speech_to_text(), Access::Ask);

        // A place that was never saved: for this session only.
        set_place(place(None));
        answer(&place(None), Answer::Allow);
        assert!(matches!(speech_to_text(), Access::Yes(_)));
        set_place(place(None));
        assert_eq!(speech_to_text(), Access::Ask);

        agent_ran();
        assert!(text_to_speech().is_err());
        ask();
        assert_eq!(question(), None, "a program could answer it");
        person_plays();
        assert!(text_to_speech().is_err(), "the call may have pressed Play");
        state().agent = Instant::now().checked_sub(std::time::Duration::from_secs(60));
        set_place(place(None));
        assert!(agent_controls() && text_to_speech().is_err(), "a new session alone changes nothing");
        person_plays();
        assert!(!agent_controls() && text_to_speech().is_ok());

        // Ending the session invalidates earlier epochs and clears pending prompts.
        set_place(place(Some("place:3")));
        ask();
        let asked = question().unwrap();
        answer(&asked, Answer::Allow);
        let Access::Yes(epoch) = speech_to_text() else { panic!("allowed") };
        assert!(still(epoch));
        end_session();
        assert!(!still(epoch), "stop ends in-flight STT");
        assert!(matches!(speech_to_text(), Access::No(_)));
        assert_eq!(question(), None);

        // Remembered place names are sanitized against control and BiDi characters.
        set_place_answer("place:3", "Evil\n\u{202e}Name", Some(true));
        assert!(place_answers().iter().any(|(k, n, _)| k == "place:3" && n == "EvilName"));
        set_place_answer("place:3", "EvilName", None);
    }
}
