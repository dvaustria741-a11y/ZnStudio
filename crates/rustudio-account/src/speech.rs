//! Roblox's speech services: text to audio (AudioTextToSpeech) and recorded
//! audio to text (AudioSpeechToText), one POST each with the signed-in
//! session. What a request holds is all here: no device names, session
//! diagnostics or other audio go with it. Whether one may be sent at all
//! (the person's settings, consent, unattended runs) is decided before, in
//! rustudio-core's speech.rs.

/// What the generated audio depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct Speech {
    pub text: String,
    pub voice_id: i64,
    /// Semitones.
    pub pitch: f32,
    pub speed: f32,
    /// Translate the text into the player's language.
    pub auto_localize: bool,
}

/// Why a request gave nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The service refused what was sent (its text, its voice, its audio).
    /// Sending the same again gives the same answer.
    Refused(String),
    /// Too many requests; the seconds the service asks to wait, if it says.
    Limited(Option<u64>),
    /// No answer, or a failure of the service.
    Unavailable(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(m) | Failure::Unavailable(m) => f.write_str(m),
            Failure::Limited(_) => f.write_str("Roblox is limiting requests"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use requests::{generate, transcribe};

#[cfg(not(target_arch = "wasm32"))]
mod requests {
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};

    use super::{Failure, Speech};
    use crate::{Endpoints, Session};

    /// Names for each service's number codes. Roblox doesn't document them;
    /// only number 2 of speech-to-text was compared with Studio's Output
    /// (InvalidUser).
    const GENERATE: &[&str] = &[
        "NoError",
        "NullInput",
        "InvalidText",
        "InvalidVoiceId",
        "InvalidUser",
        "InvalidCodec",
        "TooLong",
        "PitchTooLow",
        "PitchTooHigh",
        "SpeedTooSlow",
        "SpeedTooHigh",
        "FilteredText",
        "FilteredAudio",
        "ModelServerError",
        "TextFilterServerError",
        "RequestContextError",
        "AssetPublishError",
        "NotEnoughQuota",
        "AlreadyGenerating",
        "InternalServerError",
        "TooManyDigits",
    ];
    const TRANSCRIBE: &[&str] = &[
        "NoError",
        "NullInput",
        "InvalidUser",
        "InvalidCodec",
        "TooLong",
        "FilteredText",
        "ModelServerError",
        "TextFilterServerError",
        "RequestContextError",
        "NotEnoughQuota",
        "InvalidUniverse",
        "Illegible",
        "InvalidToken",
        "FeatureNotAvailable",
    ];

    /// A number as short as its f32 is written (0.1, not 0.10000000149).
    fn short(n: f32) -> Value {
        n.to_string().parse::<f64>().map_or(Value::Null, |n| json!(n))
    }

    /// An unpublished place has no universe: sent as -1. Text-to-speech worked
    /// in a local place; Roblox doesn't document it.
    fn universe(id: i64) -> i64 {
        if id < 1 { -1 } else { id }
    }

    /// The audio file of `speech` spoken.
    pub fn generate(session: &Session, ep: &Endpoints, speech: &Speech, universe_id: i64, timeout: Duration) -> Result<Vec<u8>, Failure> {
        let body = json!({
            "text": speech.text,
            "voiceId": speech.voice_id,
            "pitch": short(speech.pitch),
            "speed": short(speech.speed),
            "autoLocalize": speech.auto_localize,
            "universeId": universe(universe_id),
        });
        let reply = post(session, &format!("{}/text-to-speech-service/v1/generate-audio", ep.apis), GENERATE, &body, timeout)?;
        let audio = reply["audio"].as_str().filter(|a| !a.is_empty()).ok_or_else(|| Failure::Unavailable("the answer has no audio".into()))?;
        STANDARD.decode(audio).map_err(|_| Failure::Unavailable("the answer's audio can't be read".into()))
    }

    /// The words in `clip`, an Ogg file. Empty when there are none.
    pub fn transcribe(session: &Session, ep: &Endpoints, clip: &[u8], universe_id: i64, timeout: Duration) -> Result<String, Failure> {
        let body = json!({
            "audio": STANDARD.encode(clip),
            "universeId": universe(universe_id),
            "userId": session.profile.id,
        });
        let reply = post(session, &format!("{}/speech-to-text-service/v1/transcribe-audio", ep.apis), TRANSCRIBE, &body, timeout)?;
        Ok(reply["text"].as_str().unwrap_or_default().trim().to_string())
    }

    fn post(session: &Session, url: &str, names: &[&str], body: &Value, timeout: Duration) -> Result<Value, Failure> {
        if !session.may_reach(url) {
            return Err(Failure::Refused("not a Roblox address".into()));
        }
        let (status, retry_after, text) = session
            .send_csrf_with_retry_after("POST", url, "application/json", body.to_string().as_bytes(), Some(timeout))
            .map_err(|e| Failure::Unavailable(e.0))?;
        let reply: Option<Value> = serde_json::from_str(&text).ok();
        if status == 429 {
            return Err(Failure::Limited(retry_after));
        }
        let code = reply.as_ref().and_then(|r| error_code(&r["errorCode"]));
        match (status, code, reply) {
            (200..=299, None, Some(reply)) => Ok(reply),
            (200..=299, None, None) => Err(Failure::Unavailable("the answer can't be read".into())),
            (_, Some(code), _) => Err(by_code(&code, names)),
            (401, ..) => Err(Failure::Refused("Roblox did not accept the session (HTTP 401)".into())),
            (400..=499, ..) => Err(Failure::Refused(format!("Roblox refused the request (HTTP {status})"))),
            _ => Err(Failure::Unavailable(format!("HTTP {status}"))),
        }
    }

    /// The answer's error, by its name or number; None for no error.
    fn error_code(v: &Value) -> Option<String> {
        let code = match v {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        (!matches!(code.as_str(), "" | "0" | "NoError")).then_some(code)
    }

    /// What the answer's error means, its number looked up in `names`.
    fn by_code(code: &str, names: &[&str]) -> Failure {
        let known = code.parse::<usize>().ok().and_then(|n| names.get(n).copied());
        let name = known.unwrap_or(code);
        if name == "NotEnoughQuota" {
            return Failure::Limited(None);
        }
        // (for speech-to-text Studio's Output has the bare name)
        let is_heard = names == TRANSCRIBE;
        let error = match known {
            Some(name) if !is_heard => format!("error {code} ({name})"),
            Some(name) => name.into(),
            None if is_heard => code.into(),
            None => format!("error {code}"),
        };
        // (the service's own trouble may pass; the rest is about what was sent)
        if name.contains("ServerError") || name == "RequestContextError" {
            return Failure::Unavailable(error);
        }
        let why = match name {
            _ if is_heard => return Failure::Refused(error),
            "FilteredText" | "FilteredAudio" => "the text filter refused it",
            "TooLong" => "it is too long",
            "InvalidVoiceId" => "there is no such VoiceId",
            "InvalidUser" => "Roblox refused it for this account or place",
            _ => return Failure::Refused(error),
        };
        Failure::Refused(format!("{why}: {error}"))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::{Endpoints, Session};
    use serde_json::{Value, json};
    use std::time::Duration;
    use crate::mock::{MockReply, MockServer};
    use crate::{Cookie, Profile};
    use std::sync::Arc;

    fn session() -> Session {
        Session::unchecked(Cookie::new("mock-session").unwrap(), Profile { id: 42, name: "tester".into(), display_name: "tester".into() })
    }

    fn hello() -> Speech {
        Speech { text: "Hello".into(), voice_id: 1, pitch: 0.1, speed: 1.0, auto_localize: true }
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn requests_hold_only_what_the_service_needs() {
        let server = MockServer::start(Arc::new(|r| {
            if r.header("x-csrf-token") != Some("t") {
                return MockReply::json(403, "{}").with_header("x-csrf-token", "t");
            }
            MockReply::json(200, if r.path.contains("generate") { r#"{"audio":"T2dnUw=="}"# } else { r#"{"text":" hi "}"# })
        }))
        .unwrap();
        let (s, ep) = (session(), Endpoints::mock(&server.base));
        assert_eq!(generate(&s, &ep, &hello(), 0, WAIT).unwrap(), b"OggS");
        assert_eq!(transcribe(&s, &ep, b"OggS", 7, WAIT).unwrap(), "hi");
        let sent = server.requests();
        let body = |i: usize| serde_json::from_slice::<Value>(&sent[i].body).unwrap();
        assert_eq!(sent[1].path, "/apis/text-to-speech-service/v1/generate-audio");
        assert_eq!(body(1), json!({"text": "Hello", "voiceId": 1, "pitch": 0.1, "speed": 1.0, "autoLocalize": true, "universeId": -1}));
        assert_eq!(sent[2].path, "/apis/speech-to-text-service/v1/transcribe-audio");
        assert_eq!(body(2), json!({"audio": "T2dnUw==", "universeId": 7, "userId": 42}));
    }

    #[test]
    fn failures_are_told_apart() {
        let cases = [
            (200, r#"{"errorCode":"FilteredText"}"#, Failure::Refused("the text filter refused it: error FilteredText".into())),
            (200, r#"{"errorCode":"ModelServerError"}"#, Failure::Unavailable("error ModelServerError".into())),
            (429, "", Failure::Limited(Some(9))),
            (500, "oops", Failure::Unavailable("HTTP 500".into())),
            (400, "{}", Failure::Refused("Roblox refused the request (HTTP 400)".into())),
        ];
        for (status, body, want) in cases {
            let server = MockServer::start(Arc::new(move |_| MockReply::json(status, body).with_header("retry-after", "9"))).unwrap();
            assert_eq!(generate(&session(), &Endpoints::mock(&server.base), &hello(), 1, WAIT), Err(want));
            assert_eq!(server.requests().len(), 1, "{status}: sent again");
        }
    }

    #[test]
    fn number_codes_are_read_per_service() {
        let answer = |code: u32| {
            let server = MockServer::start(Arc::new(move |_| MockReply::json(200, &format!(r#"{{"errorCode":{code}}}"#)))).unwrap();
            let (s, ep) = (session(), Endpoints::mock(&server.base));
            (generate(&s, &ep, &hello(), 1, WAIT).unwrap_err(), transcribe(&s, &ep, b"OggS", 1, WAIT).unwrap_err())
        };
        let refused = |f: &Failure, name: &str| matches!(f, Failure::Refused(m) if m.contains(name));
        let (spoken, heard) = answer(2);
        assert!(refused(&spoken, "error 2 (InvalidText)") && heard == Failure::Refused("InvalidUser".into()), "{spoken} / {heard}");
        let (spoken, heard) = answer(9);
        assert!(refused(&spoken, "error 9 (SpeedTooSlow)") && heard == Failure::Limited(None), "{spoken} / {heard}");
        assert_eq!(answer(17), (Failure::Limited(None), Failure::Refused("17".into())));
        assert_eq!(answer(13).0, Failure::Unavailable("error 13 (ModelServerError)".into()));
        assert_eq!(answer(6).1, Failure::Unavailable("ModelServerError".into()));
        assert!(refused(&answer(20).0, "error 20 (TooManyDigits)"));
    }

    #[test]
    fn the_cookie_goes_to_roblox_only() {
        let ep = Endpoints { apis: "https://example.com".into(), ..Endpoints::default() };
        assert!(matches!(generate(&session(), &ep, &hello(), 1, WAIT), Err(Failure::Refused(_))));
    }
}
