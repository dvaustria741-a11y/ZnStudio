//! Roblox Studio Code Assist (inline AI code completion) backend client.
//!
//! Wire protocol matching Roblox Studio (verified against Studio 0.744 / 0.748):
//! - `POST https://apis.roblox.com/assistant/code-completion`
//!   JSON body: `{ request_id, name, full_name, class_name, leading_source, trailing_source, meta }`
//!   JSON response (HTTP 200): `{ id, created, test_group, quota_usage, choices: [{ text, index, finish_reason }], meta }`
//!   Special HTTP statuses: `204` (No Content), `402` (Usage Exceeded), `406` (Filtered), `429` (Too Many Requests).
//! - Realtime streaming over `wss://realtime-signalr.roblox.com/userhub` (ASP.NET Core SignalR JSON,
//!   `target == "notification"`, `arguments[0] == "CodeAssistNotification"`,
//!   `arguments[1]` = JSON `{ requestId, isFinal, SequenceNumber, responseType, content, streamId, streamSequenceNumber }`).
//!
//! Credentials never leave [`Session`].

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::assistant::STUDIO_USER_AGENT;
use crate::{Error, Result, Session};

pub const CODE_COMPLETION_URL: &str = "https://apis.roblox.com/assistant/code-completion";
pub const CODE_ASSIST_SIGNALR_NAMESPACE: &str = "CodeAssistNotification";

/// Default token budgets matching Roblox Studio's live configuration.
pub const DEFAULT_LEADING_TOKENS: usize = 1000;
pub const DEFAULT_TRAILING_TOKENS: usize = 500;
pub const DEFAULT_RELATED_LEADING_TOKENS: usize = 1000;
pub const DEFAULT_RELATED_TRAILING_TOKENS: usize = 1000;
pub const DEFAULT_REQUIRED_FILES: usize = 10;
pub const DEFAULT_REQUIRED_TOKENS: usize = 1200;

/// Request payload for `POST https://apis.roblox.com/assistant/code-completion`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CodeCompletionRequest {
    pub request_id: String,
    pub name: String,
    pub full_name: String,
    pub class_name: String,
    pub leading_source: String,
    pub trailing_source: String,
    pub meta: BTreeMap<String, String>,
}

/// One completion choice returned in `choices[]`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodeCompletionChoice {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// Response payload from `POST https://apis.roblox.com/assistant/code-completion` (HTTP 200).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodeCompletionResponse {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub created: Option<i64>,
    #[serde(default)]
    pub test_group: Option<String>,
    #[serde(default)]
    pub quota_usage: Option<Value>,
    #[serde(default)]
    pub choices: Vec<CodeCompletionChoice>,
    #[serde(default)]
    pub meta: BTreeMap<String, Value>,
}

impl CodeCompletionResponse {
    /// Returns the first non-empty choice text, matching Studio's response handler.
    pub fn first_text(&self) -> Option<&str> {
        self.choices
            .first()
            .map(|c| c.text.as_str())
            .filter(|t| !t.is_empty())
    }
}

/// Classified HTTP response status matching Studio's code-completion status mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeAssistStatus {
    Ok,
    NoContent,
    Filtered,
    UsageExceeded,
    TooManyRequests,
    HttpError(u16),
}

/// Parsed HTTP response from `POST /assistant/code-completion`.
#[derive(Clone, Debug)]
pub struct CodeAssistHttpOutcome {
    pub http_status: u16,
    pub status: CodeAssistStatus,
    pub result: Option<CodeCompletionResponse>,
    pub error_body: Option<String>,
}

/// One decoded `CodeAssistNotification` SignalR payload.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CodeAssistAsyncResponse {
    #[serde(rename = "requestId", default)]
    pub request_id: String,
    #[serde(rename = "isFinal", default)]
    pub is_final: bool,
    #[serde(rename = "SequenceNumber", alias = "sequenceNumber", default)]
    pub sequence_number: i32,
    #[serde(rename = "responseType", default)]
    pub response_type: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(rename = "streamId", default)]
    pub stream_id: Option<String>,
    #[serde(rename = "streamSequenceNumber", default)]
    pub stream_sequence_number: Option<i32>,
}

/// One ordered streaming chunk delivered by [`CodeAssistSequenceBuffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeAssistStreamPacket {
    pub request_id: String,
    pub text: String,
    pub is_first: bool,
    pub is_final: bool,
}

/// Reorders sequenced `CodeAssistNotification` packets (`0, 1, 2, ...`) per request.
#[derive(Debug, Default)]
pub struct CodeAssistSequenceBuffer {
    next_seq: i32,
    buffered: BTreeMap<i32, CodeAssistAsyncResponse>,
}

impl CodeAssistSequenceBuffer {
    pub fn new() -> Self {
        Self {
            next_seq: 0,
            buffered: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, msg: CodeAssistAsyncResponse) -> Vec<CodeAssistStreamPacket> {
        if msg.sequence_number < self.next_seq {
            return Vec::new();
        }
        self.buffered.insert(msg.sequence_number, msg);
        let mut out = Vec::new();
        while let Some(item) = self.buffered.remove(&self.next_seq) {
            let seq = self.next_seq;
            self.next_seq += 1;
            if item.response_type == "stream_chunk" {
                out.push(CodeAssistStreamPacket {
                    request_id: item.request_id,
                    text: item.content.unwrap_or_default(),
                    is_first: seq == 0,
                    is_final: item.is_final,
                });
            }
        }
        out
    }
}

/// Parses SignalR `notification` arguments: `["CodeAssistNotification", "<detail JSON>", ...]`.
pub fn parse_code_assist_notification(args: &[Value]) -> Option<CodeAssistAsyncResponse> {
    let namespace = args.first()?.as_str()?;
    if namespace != CODE_ASSIST_SIGNALR_NAMESPACE {
        return None;
    }
    let detail_raw = args.get(1)?.as_str()?;
    serde_json::from_str::<CodeAssistAsyncResponse>(detail_raw).ok()
}

/// Sends a single Code Assist completion request (`POST https://apis.roblox.com/assistant/code-completion`).
#[cfg(not(target_arch = "wasm32"))]
pub fn send_code_completion(
    session: &Session,
    req: &CodeCompletionRequest,
) -> Result<CodeAssistHttpOutcome> {
    let body = serde_json::to_vec(req)?;
    let (status, text) = session.post_csrf_with_timeout(
        CODE_COMPLETION_URL,
        "application/json",
        &body,
        &[("User-Agent", STUDIO_USER_AGENT)],
        Some(Duration::from_secs(15)),
    )?;
    parse_http_outcome(status, text)
}

/// Browser (`wasm32`) async Code Assist completion request.
#[cfg(target_arch = "wasm32")]
pub async fn send_code_completion_async(
    session: &Session,
    req: &CodeCompletionRequest,
) -> Result<CodeAssistHttpOutcome> {
    let body = serde_json::to_vec(req)?;
    let (status, text) = session
        .post_csrf_async(
            CODE_COMPLETION_URL,
            "application/json",
            &body,
            &[("User-Agent", STUDIO_USER_AGENT)],
        )
        .await?;
    parse_http_outcome(status, text)
}

pub fn parse_http_outcome(status: u16, body: String) -> Result<CodeAssistHttpOutcome> {
    match status {
        200 => {
            if body.trim().is_empty() {
                return Ok(CodeAssistHttpOutcome {
                    http_status: 200,
                    status: CodeAssistStatus::Ok,
                    result: None,
                    error_body: None,
                });
            }
            let parsed: CodeCompletionResponse = serde_json::from_str(&body).map_err(|e| {
                Error::new(format!("Code Assist response JSON parse failed: {e}"))
            })?;
            Ok(CodeAssistHttpOutcome {
                http_status: 200,
                status: CodeAssistStatus::Ok,
                result: Some(parsed),
                error_body: None,
            })
        }
        204 => Ok(CodeAssistHttpOutcome {
            http_status: 204,
            status: CodeAssistStatus::NoContent,
            result: None,
            error_body: None,
        }),
        402 => Ok(CodeAssistHttpOutcome {
            http_status: 402,
            status: CodeAssistStatus::UsageExceeded,
            result: None,
            error_body: (!body.is_empty()).then_some(body),
        }),
        406 => Ok(CodeAssistHttpOutcome {
            http_status: 406,
            status: CodeAssistStatus::Filtered,
            result: None,
            error_body: (!body.is_empty()).then_some(body),
        }),
        429 => Ok(CodeAssistHttpOutcome {
            http_status: 429,
            status: CodeAssistStatus::TooManyRequests,
            result: None,
            error_body: (!body.is_empty()).then_some(body),
        }),
        other => Ok(CodeAssistHttpOutcome {
            http_status: other,
            status: CodeAssistStatus::HttpError(other),
            result: None,
            error_body: (!body.is_empty()).then_some(body),
        }),
    }
}

// ---------------------------------------------------------------------------
// Exact Studio token-budget slicing (ASCII letters <= 20, digits <= 4, ws 1, other 1)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Alpha,
    Digit,
    Whitespace,
    Other,
}

#[inline]
fn char_class(c: char) -> CharClass {
    if c.is_ascii_alphabetic() {
        CharClass::Alpha
    } else if c.is_ascii_digit() {
        CharClass::Digit
    } else if matches!(c, ' ' | '\t' | '\n' | '\r') {
        CharClass::Whitespace
    } else {
        CharClass::Other
    }
}

#[inline]
fn max_len_for_class(cls: CharClass) -> usize {
    match cls {
        CharClass::Alpha => 20,
        CharClass::Digit => 4,
        CharClass::Whitespace | CharClass::Other => 1,
    }
}

/// Returns the leading slice of `source[..cursor_byte]` containing at most `max_tokens` tokens,
/// scanning backwards from `cursor_byte` with Studio's exact character-class token rules.
pub fn slice_leading_tokens(source: &str, cursor_byte: usize, max_tokens: usize) -> &str {
    let end = clamp_char_boundary(source, cursor_byte);
    if end == 0 || max_tokens == 0 {
        return "";
    }
    let prefix = &source[..end];
    let mut iter = prefix.char_indices().rev();
    let Some((first_idx, first_ch)) = iter.next() else {
        return "";
    };
    let mut cur_class = char_class(first_ch);
    let mut cur_len = 1usize;
    let mut tokens_used = 1usize;
    let mut start_byte = first_idx;

    for (idx, ch) in iter {
        let cls = char_class(ch);
        let same_token = cls == cur_class
            && matches!(cls, CharClass::Alpha | CharClass::Digit)
            && cur_len < max_len_for_class(cls);
        if same_token {
            cur_len += 1;
            start_byte = idx;
        } else {
            if tokens_used >= max_tokens {
                break;
            }
            tokens_used += 1;
            cur_class = cls;
            cur_len = 1;
            start_byte = idx;
        }
    }
    &source[start_byte..end]
}

/// Returns the trailing slice of `source[cursor_byte..]` containing at most `max_tokens` tokens,
/// scanning forwards from `cursor_byte` with Studio's exact character-class token rules.
pub fn slice_trailing_tokens(source: &str, cursor_byte: usize, max_tokens: usize) -> &str {
    let start = clamp_char_boundary(source, cursor_byte);
    if start >= source.len() || max_tokens == 0 {
        return "";
    }
    let suffix = &source[start..];
    let mut iter = suffix.char_indices();
    let Some((_, first_ch)) = iter.next() else {
        return "";
    };
    let mut cur_class = char_class(first_ch);
    let mut cur_len = 1usize;
    let mut tokens_used = 1usize;
    let mut end_rel = first_ch.len_utf8();

    for (idx, ch) in iter {
        let cls = char_class(ch);
        let same_token = cls == cur_class
            && matches!(cls, CharClass::Alpha | CharClass::Digit)
            && cur_len < max_len_for_class(cls);
        if same_token {
            cur_len += 1;
            end_rel = idx + ch.len_utf8();
        } else {
            if tokens_used >= max_tokens {
                break;
            }
            tokens_used += 1;
            cur_class = cls;
            cur_len = 1;
            end_rel = idx + ch.len_utf8();
        }
    }
    &source[start..start + end_rel]
}

fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    let mut b = byte.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_serializes_with_exact_wire_keys() {
        let mut meta = BTreeMap::new();
        meta.insert("parentClassName".into(), "ServerScriptService".into());
        meta.insert("runContext".into(), "Legacy".into());
        meta.insert("inline_request".into(), "false".into());
        meta.insert("streaming_mode".into(), "true".into());
        meta.insert("lang_context_type".into(), "AfterComment".into());
        meta.insert("ac_compatible_mode".into(), "true".into());

        let req = CodeCompletionRequest {
            request_id: "req-123".into(),
            name: "Main".into(),
            full_name: "ServerScriptService.Main".into(),
            class_name: "Script".into(),
            leading_source: "-- greet players\n".into(),
            trailing_source: String::new(),
            meta,
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["request_id"], "req-123");
        assert_eq!(v["name"], "Main");
        assert_eq!(v["full_name"], "ServerScriptService.Main");
        assert_eq!(v["class_name"], "Script");
        assert_eq!(v["leading_source"], "-- greet players\n");
        assert_eq!(v["trailing_source"], "");
        assert_eq!(v["meta"]["lang_context_type"], "AfterComment");
        assert_eq!(v["meta"]["streaming_mode"], "true");
    }

    #[test]
    fn parses_code_assist_signalr_notification_and_reorders() {
        let args_1 = vec![
            json!("CodeAssistNotification"),
            json!(r#"{"requestId":"r1","isFinal":false,"SequenceNumber":1,"responseType":"stream_chunk","content":"world"}"#),
        ];
        let args_0 = vec![
            json!("CodeAssistNotification"),
            json!(r#"{"requestId":"r1","isFinal":false,"SequenceNumber":0,"responseType":"stream_chunk","content":"hello "}"#),
        ];
        let m1 = parse_code_assist_notification(&args_1).expect("parse 1");
        let m0 = parse_code_assist_notification(&args_0).expect("parse 0");
        let mut buf = CodeAssistSequenceBuffer::new();
        assert!(buf.push(m1).is_empty());
        let drained = buf.push(m0);
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].text, "hello ");
        assert!(drained[0].is_first);
        assert_eq!(drained[1].text, "world");
        assert!(!drained[1].is_first);
    }

    #[test]
    fn tokenizer_respects_char_classes_and_limits() {
        let src = "local x = 123456\nprint(x)";
        // Tokens from start: "local"(1), " "(2), "x"(3), " "(4), "="(5), " "(6), "1234"(7), "56"(8)
        assert_eq!(slice_trailing_tokens(src, 0, 7), "local x = 1234");
        assert_eq!(slice_trailing_tokens(src, 0, 8), "local x = 123456");
        // Reverse from end: ")"(1), "x"(2), "("(3), "print"(4), "\n"(5)
        assert_eq!(slice_leading_tokens(src, src.len(), 4), "print(x)");
    }

    #[test]
    #[ignore = "live Roblox Studio Code Assist endpoint probe"]
    fn probe_live_code_completion() {
        use std::time::Instant;
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        println!(
            "Signed in as {} (@{}, id={})",
            session.profile.display_name, session.profile.name, session.profile.id
        );

        let mut rt = crate::assistant::RealtimeConnection::connect(&session)
            .expect("SignalR connect failed");
        rt.set_read_timeout(Some(Duration::from_millis(250)));
        let sub_deadline = Instant::now() + Duration::from_secs(5);
        while !rt.is_subscribed() && Instant::now() < sub_deadline {
            let _ = rt.poll_code_assist_events();
        }
        println!("SignalR subscribed={}", rt.is_subscribed());

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let req_id = format!("rustudio-ca-probe-{ts}");
        let mut meta = BTreeMap::new();
        meta.insert("parentClassName".into(), "ServerScriptService".into());
        meta.insert("runContext".into(), "Legacy".into());
        meta.insert("inline_request".into(), "false".into());
        meta.insert("streaming_mode".into(), "true".into());
        meta.insert("lang_context_type".into(), "AfterComment".into());
        meta.insert("ac_compatible_mode".into(), "true".into());

        let req = CodeCompletionRequest {
            request_id: req_id.clone(),
            name: "PlayerWelcome".into(),
            full_name: "ServerScriptService.PlayerWelcome".into(),
            class_name: "Script".into(),
            leading_source: "local Players = game:GetService(\"Players\")\n\n-- Print a welcome message whenever a player joins\n".into(),
            trailing_source: String::new(),
            meta,
        };

        let outcome = send_code_completion(&session, &req).expect("send_code_completion failed");
        println!(
            "HTTP outcome: status={} ({:?}) result={:?} err={:?}",
            outcome.http_status, outcome.status, outcome.result, outcome.error_body
        );

        let mut seq = CodeAssistSequenceBuffer::new();
        let mut streamed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(events) = rt.poll_code_assist_events() {
                for ev in events {
                    println!("  SignalR CodeAssistNotification: {ev:?}");
                    if ev.request_id == req_id {
                        for pkt in seq.push(ev) {
                            streamed.push(pkt);
                        }
                    }
                }
            }
            if streamed.iter().any(|p| p.is_final) {
                break;
            }
        }
        rt.close();
        println!("Streamed packets: {streamed:?}");
        assert_eq!(outcome.http_status, 200);
    }
}
