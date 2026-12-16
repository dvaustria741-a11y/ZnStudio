//! The REST matchmaker for a Team Create join (docs/TEAMCREATE.md §3).
//!
//! The call order is: `GetCanCollaborate` (with a
//! `robloxctx-authenticated-userid` header), then `POST
//! gamejoin.roblox.com/v1/team-create {gameJoinAttemptId, placeId}`, polled
//! until ready, yielding a join script.
//!
//! **Every call here changes server state** (it can start an RCC server), so
//! callers explicitly request a live join. [`Matchmaker::join`] requires
//! [`LiveJoinConsent`]; the live-session entry point supplies it for that request.

use crate::error::{NetError, Result};
use crate::joinscript::JoinScript;
use rustudio_account::Session;

/// `POST gamejoin.roblox.com/v1/team-create` — the matchmaker.
pub const GAMEJOIN_TEAM_CREATE: &str = "https://gamejoin.roblox.com/v1/team-create";
/// `POST .../team-create-service/v1/GetCanCollaborate`. Needs a
/// `robloxctx-authenticated-userid` header, supplied by the matchmaker.
pub const CAN_COLLABORATE: &str =
    "https://apis.roblox.com/team-create-service/v1/GetCanCollaborate";

/// The matchmaker request body (`TeamCreateRequest`). Only the two required
/// fields; the optional ones (gamerTag, joinOrigin, …) are omitted.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TeamCreateRequest {
    #[serde(rename = "gameJoinAttemptId")]
    pub game_join_attempt_id: String,
    #[serde(rename = "placeId")]
    pub place_id: u64,
}

impl TeamCreateRequest {
    pub fn new(place_id: u64, game_join_attempt_id: impl Into<String>) -> Self {
        TeamCreateRequest {
            game_join_attempt_id: game_join_attempt_id.into(),
            place_id,
        }
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("TeamCreateRequest serializes")
    }
}

/// The matchmaker reply (`GameJoinResponse`). `status`: by Studio's game-join
/// convention, 0/1 mean wait-and-poll and 2 means ready (docs/TEAMCREATE.md §3.4,
/// recalled). `join_script` is the inner `JoinInformation` JSON (or fetched
/// from `join_script_url`).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct GameJoinResponse {
    #[serde(default, rename = "status")]
    pub status: i64,
    #[serde(default, rename = "message")]
    pub message: Option<String>,
    #[serde(default, rename = "jobId")]
    pub job_id: Option<String>,
    #[serde(default, rename = "joinScript", alias = "settings")]
    pub join_script: Option<serde_json::Value>,
    #[serde(default, rename = "joinScriptUrl")]
    pub join_script_url: Option<String>,
    #[serde(default, rename = "queuePosition")]
    pub queue_position: Option<i64>,
}

impl GameJoinResponse {
    pub fn is_ready(&self) -> bool {
        self.status == 2 && (self.join_script.is_some() || self.join_script_url.is_some())
    }
    pub fn is_waiting(&self) -> bool {
        matches!(self.status, 0 | 1)
    }
    /// Parse the inner join script, if present inline.
    pub fn parse_join_script(&self) -> Result<JoinScript> {
        let v = self
            .join_script
            .as_ref()
            .ok_or_else(|| NetError::JoinScript("no inline joinScript".into()))?;
        // The joinScript can be an object or a JSON string holding an object.
        let text = match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        JoinScript::parse(&text).map_err(NetError::JoinScript)
    }
}

/// `GetCanCollaborate` request body.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CanCollaborateRequest {
    #[serde(rename = "universeId")]
    pub universe_id: u64,
}

impl CanCollaborateRequest {
    pub fn to_json(universe_id: u64) -> String {
        serde_json::to_string(&CanCollaborateRequest { universe_id })
            .expect("CanCollaborateRequest serializes")
    }
}

/// A capability token proving the caller means to open a live session (which
/// can start an RCC server). Construct it only at a real user action.
pub struct LiveJoinConsent(());
impl LiveJoinConsent {
    /// The caller affirms the user asked to join this live Team Create
    /// session and understands it contacts Roblox and may start a server.
    pub fn user_requested_live_join() -> Self {
        LiveJoinConsent(())
    }
}

/// Maximum total time spent waiting on Roblox's matchmaker before giving up.
/// Cold Team Create servers occasionally take ~2–3 minutes when Roblox is
/// allocating or failing over an RCC instance; cancelling exits immediately.
pub const MAX_MATCHMAKER_WAIT_SECS: u64 = 180;

/// Polling budget: Studio uses `FIntStudioTeamCreateGamejoinRequestTimeoutMs`
/// = 10000 per attempt (docs/TEAMCREATE.md §3.3).
#[derive(Debug, Clone, Copy)]
pub struct PollBudget {
    pub attempts: u32,
    pub delay_ms: u64,
}
impl Default for PollBudget {
    fn default() -> Self {
        PollBudget {
            // Warm/normal joins finish in 1–15 s; cold starts or RCC failovers
            // can take 90–180 s. Stepped polling (`poll_delay_ms`) keeps early
            // polls at 1 s and eases to 2–3 s for longer waits.
            attempts: 120,
            delay_ms: 1000,
        }
    }
}

pub struct Matchmaker<'a> {
    session: &'a Session,
}

/// `POST gamejoin.roblox.com/v1/team-create-preemptive`: warms the RCC.
pub const GAMEJOIN_TEAM_CREATE_PREEMPTIVE: &str =
    "https://gamejoin.roblox.com/v1/team-create-preemptive";

/// What the matchmaker handed back: the join script plus the raw JSON (a
/// secret: it holds the tickets and tokens; never log or persist it except
/// to a 0600 research file the caller shreds).
pub struct JoinResult {
    pub join: JoinScript,
    pub raw: crate::Redacted,
}

impl<'a> Matchmaker<'a> {
    pub fn new(session: &'a Session) -> Self {
        Matchmaker { session }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn post(&self, url: &str, body: &str) -> Result<(u16, String)> {
        self.post_timeout(url, body, rustudio_core::time::Duration::from_secs(10))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn post_timeout(&self, url: &str, body: &str, timeout: rustudio_core::time::Duration) -> Result<(u16, String)> {
        let uid = self.session.profile.id.to_string();
        Ok(self.session.post_csrf_with_timeout(
            url,
            "application/json",
            body.as_bytes(),
            &[
                ("robloxctx-authenticated-userid", uid.as_str()),
                // gamejoin answers a browser user agent with HTTP 500
                // InternalServerError [verified: live 2026-11-05].
                ("User-Agent", "RobloxStudio/WinInet"),
            ],
            Some(timeout),
        )?)
    }

    /// `GetCanCollaborate` for a universe. Read-only on Roblox's side.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn can_collaborate(&self, universe_id: u64) -> Result<()> {
        let (status, text) = self.post(CAN_COLLABORATE, &CanCollaborateRequest::to_json(universe_id))?;
        if status != 200 {
            return Err(NetError::Http { what: "GetCanCollaborate".into(), status });
        }
        let v: serde_json::Value = serde_json::from_str(&text)?;
        if v.get("CanCollaborate").and_then(|b| b.as_bool()) == Some(true) {
            Ok(())
        } else {
            let code = v
                .get("Error")
                .or_else(|| v.get("canCollaborateError"))
                .or_else(|| v.get("CanCollaborateError"))
                .or_else(|| v.get("error"))
                .or_else(|| v.get("reason"))
                .and_then(|e| e.as_str())
                .unwrap_or("unknown");
            let reason = match code {
                "NotAgeVerified" => "Account age verification is required to collaborate on this experience (NotAgeVerified)".to_string(),
                "OutsideAgeBucket" | "OutsideOwnerAgeBucket" | "OutsideAgeBucketTcPc" => {
                    format!("Account age restrictions prevent Team Create collaboration on this experience ({code})")
                }
                "TooManyCollaborators" => "This Team Create session has reached its maximum number of active collaborators (TooManyCollaborators)".to_string(),
                "PCBlock" => "Parental controls block Team Create collaboration on this account (PCBlock)".to_string(),
                "NotAuthorized" => "This account does not have edit permission for this experience (NotAuthorized)".to_string(),
                "AgeVerificationCountryBlocked" => "Age verification restrictions in your region block collaboration (AgeVerificationCountryBlocked)".to_string(),
                "OtherCollaboratorSettingsPreventTrust" | "OtherUserCannotCollaborate" => {
                    format!("Collaborator privacy or trust settings prevented joining ({code})")
                }
                other => format!("This account cannot collaborate on this universe ({other})"),
            };
            Err(NetError::CannotCollaborate(reason))
        }
    }

    /// The whole Studio open sequence (docs/TEAMCREATE.md §3): GetCanCollaborate,
    /// team-create-preemptive, then `/v1/team-create` polled until ready.
    /// **State-changing** (it can start an RCC): requires [`LiveJoinConsent`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn join(
        &self,
        universe_id: u64,
        place_id: u64,
        consent: LiveJoinConsent,
        budget: PollBudget,
    ) -> Result<JoinResult> {
        self.join_with_progress(universe_id, place_id, consent, budget, &mut |_, _| {})
    }

    /// [`Self::join`], reporting each poll: (attempt, Roblox's message).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn join_with_progress(
        &self,
        universe_id: u64,
        place_id: u64,
        consent: LiveJoinConsent,
        budget: PollBudget,
        progress: &mut dyn FnMut(u32, &str),
    ) -> Result<JoinResult> {
        let never_cancel = std::sync::atomic::AtomicBool::new(false);
        self.join_with_progress_cancel(universe_id, place_id, consent, budget, &never_cancel, progress)
    }

    /// [`Self::join_with_progress`], stopping promptly when `cancel` is set.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn join_with_progress_cancel(
        &self,
        universe_id: u64,
        place_id: u64,
        _consent: LiveJoinConsent,
        budget: PollBudget,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(u32, &str),
    ) -> Result<JoinResult> {
        use std::sync::atomic::Ordering;
        let started = rustudio_core::time::Instant::now();
        let total = rustudio_core::time::Duration::from_secs(MAX_MATCHMAKER_WAIT_SECS);
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        self.can_collaborate(universe_id)?;
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        let attempt_id = new_attempt_id();
        let body = TeamCreateRequest::new(place_id, attempt_id).to_json();
        // The pre-warm reply is informational ({status, message}); Studio
        // carries on regardless of it.
        match self.post(GAMEJOIN_TEAM_CREATE_PREEMPTIVE, &body) {
            Ok((200, _)) => {}
            Ok((status, _)) => {
                log::warn!("Team Create pre-warm (place={place_id}): HTTP {status}");
            }
            Err(err) => {
                log::warn!("Team Create pre-warm (place={place_id}) failed: {err}");
            }
        }
        let mut last = String::new();
        let mut last_logged_state: Option<(i64, Option<String>, Option<i64>)> = None;
        let mut consecutive_errors: u32 = 0;
        let mut polls: u32 = 0;
        for attempt in 0..budget.attempts {
            if cancel.load(Ordering::Acquire) {
                log::info!("Team Create matchmaker cancelled (place={place_id}, attempt={})", attempt + 1);
                return Err(NetError::Other("Cancelled".into()));
            }
            progress(attempt + 1, &last);
            let remaining = total.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            polls = attempt + 1;
            let reply = self.post_timeout(
                GAMEJOIN_TEAM_CREATE,
                &body,
                remaining.min(rustudio_core::time::Duration::from_secs(10)),
            );
            let (status, text) = match reply {
                Ok((status, _)) if retryable_http(status) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    last = format!("Temporary server error (HTTP {status}); retrying");
                    log::warn!(
                        "Team Create matchmaker (place={place_id}, attempt={polls}): HTTP {status}; retrying"
                    );
                    progress(polls, &last);
                    let wait = rustudio_core::time::Duration::from_millis(retry_delay_ms(
                        budget.delay_ms,
                        consecutive_errors,
                    ))
                    .min(total.saturating_sub(started.elapsed()));
                    if sleep_cancellable(wait, cancel) {
                        log::info!("Team Create matchmaker cancelled (place={place_id}, attempt={polls})");
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    continue;
                }
                Ok(reply) => reply,
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    last = format!("Request timed out or connection failed ({err}); retrying");
                    log::warn!(
                        "Team Create matchmaker (place={place_id}, attempt={polls}): request failed: {err}"
                    );
                    progress(polls, &last);
                    let wait = rustudio_core::time::Duration::from_millis(retry_delay_ms(
                        budget.delay_ms,
                        consecutive_errors,
                    ))
                    .min(total.saturating_sub(started.elapsed()));
                    if sleep_cancellable(wait, cancel) {
                        log::info!("Team Create matchmaker cancelled (place={place_id}, attempt={polls})");
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    continue;
                }
            };
            if status != 200 {
                log::warn!("Team Create matchmaker (place={place_id}, attempt={polls}): HTTP {status}");
                return Err(NetError::Http { what: "Team Create request".into(), status });
            }
            consecutive_errors = 0;
            let resp: GameJoinResponse = serde_json::from_str(&text)?;
            if resp.is_ready() {
                let raw = match resp.join_script.as_ref() {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                return Ok(JoinResult { join: resp.parse_join_script()?, raw: crate::Redacted::new(raw) });
            }
            if !resp.is_waiting() {
                let msg = resp.message.unwrap_or_default();
                log::warn!(
                    "Team Create matchmaker rejected (place={place_id}, attempt={polls}): status={}, message={msg:?}",
                    resp.status
                );
                return Err(NetError::Other(format!(
                    "matchmaker status {}: {msg}",
                    resp.status
                )));
            }
            let state_key = (resp.status, resp.message.clone(), resp.queue_position);
            if last_logged_state.as_ref() != Some(&state_key) || polls % 15 == 0 {
                log::info!(
                    "Team Create matchmaker waiting (place={place_id}, attempt={polls}): status={}, message={:?}, queue={:?}",
                    resp.status,
                    resp.message,
                    resp.queue_position
                );
                last_logged_state = Some(state_key);
            }
            last = waiting_summary(&resp);
            progress(polls, &last);
            let wait = rustudio_core::time::Duration::from_millis(poll_delay_ms(
                budget.delay_ms,
                polls,
            ))
            .min(total.saturating_sub(started.elapsed()));
            if sleep_cancellable(wait, cancel) {
                log::info!("Team Create matchmaker cancelled (place={place_id}, attempt={polls})");
                return Err(NetError::Other("Cancelled".into()));
            }
        }
        log::warn!(
            "Team Create matchmaker timed out (place={place_id}, attempts={polls}, elapsed={:.1}s): last={last:?}",
            started.elapsed().as_secs_f32()
        );
        Err(NetError::MatchmakerTimeout(last))
    }

    #[cfg(target_arch = "wasm32")]
    async fn post_async(&self, url: &str, body: &str) -> Result<(u16, String)> {
        let uid = self.session.profile.id.to_string();
        Ok(self
            .session
            .post_csrf_async(
                url,
                "application/json",
                body.as_bytes(),
                &[
                    ("robloxctx-authenticated-userid", uid.as_str()),
                    // gamejoin answers a browser user agent with HTTP 500
                    // InternalServerError [verified: live 2026-11-05].
                    ("User-Agent", "RobloxStudio/WinInet"),
                ],
            )
            .await?)
    }

    /// Async `GetCanCollaborate` for `wasm32`.
    #[cfg(target_arch = "wasm32")]
    pub async fn can_collaborate_async(&self, universe_id: u64) -> Result<()> {
        let (status, text) = self
            .post_async(CAN_COLLABORATE, &CanCollaborateRequest::to_json(universe_id))
            .await?;
        if status != 200 {
            return Err(NetError::Http {
                what: "GetCanCollaborate".into(),
                status,
            });
        }
        let v: serde_json::Value = serde_json::from_str(&text)?;
        if v.get("CanCollaborate").and_then(|b| b.as_bool()) == Some(true) {
            Ok(())
        } else {
            Err(NetError::CannotCollaborate(
                v.get("Error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
            ))
        }
    }

    /// Async Studio open sequence for `wasm32`: `GetCanCollaborate`,
    /// `team-create-preemptive`, then `/v1/team-create` polled until ready.
    #[cfg(target_arch = "wasm32")]
    pub async fn join_with_progress_async(
        &self,
        universe_id: u64,
        place_id: u64,
        _consent: LiveJoinConsent,
        budget: PollBudget,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(u32, &str),
    ) -> Result<JoinResult> {
        use std::sync::atomic::Ordering;
        let started = rustudio_core::time::Instant::now();
        let total = rustudio_core::time::Duration::from_secs(MAX_MATCHMAKER_WAIT_SECS);
        self.can_collaborate_async(universe_id).await?;
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        let attempt_id = new_attempt_id();
        let body = TeamCreateRequest::new(place_id, attempt_id).to_json();
        match self.post_async(GAMEJOIN_TEAM_CREATE_PREEMPTIVE, &body).await {
            Ok((200, _)) => {}
            Ok((status, _)) => {
                log::warn!("Team Create pre-warm (place={place_id}): HTTP {status}");
            }
            Err(err) => {
                log::warn!("Team Create pre-warm (place={place_id}) failed: {err}");
            }
        }
        let mut last = String::new();
        let mut last_logged_state: Option<(i64, Option<String>, Option<i64>)> = None;
        let mut consecutive_errors: u32 = 0;
        let mut polls: u32 = 0;
        for attempt in 0..budget.attempts {
            if cancel.load(Ordering::Acquire) {
                return Err(NetError::Other("Cancelled".into()));
            }
            progress(attempt + 1, &last);
            let remaining = total.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            polls = attempt + 1;
            let reply = self.post_async(GAMEJOIN_TEAM_CREATE, &body).await;
            let (status, text) = match reply {
                Ok((status, _)) if retryable_http(status) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    last = format!("Temporary server error (HTTP {status}); retrying");
                    log::warn!(
                        "Team Create matchmaker (place={place_id}, attempt={polls}): HTTP {status}; retrying"
                    );
                    progress(polls, &last);
                    let wait = rustudio_core::time::Duration::from_millis(retry_delay_ms(
                        budget.delay_ms,
                        consecutive_errors,
                    ))
                    .min(total.saturating_sub(started.elapsed()));
                    rustudio_account::web::web_http::sleep_ms(wait.as_millis() as u32).await;
                    continue;
                }
                Ok(reply) => reply,
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    last = format!("Request timed out or connection failed ({err}); retrying");
                    log::warn!(
                        "Team Create matchmaker (place={place_id}, attempt={polls}): request failed: {err}"
                    );
                    progress(polls, &last);
                    let wait = rustudio_core::time::Duration::from_millis(retry_delay_ms(
                        budget.delay_ms,
                        consecutive_errors,
                    ))
                    .min(total.saturating_sub(started.elapsed()));
                    rustudio_account::web::web_http::sleep_ms(wait.as_millis() as u32).await;
                    continue;
                }
            };
            if status != 200 {
                log::warn!("Team Create matchmaker (place={place_id}, attempt={polls}): HTTP {status}");
                return Err(NetError::Http {
                    what: "Team Create request".into(),
                    status,
                });
            }
            consecutive_errors = 0;
            let resp: GameJoinResponse = serde_json::from_str(&text)?;
            if resp.is_ready() {
                let raw = match resp.join_script.as_ref() {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                return Ok(JoinResult {
                    join: resp.parse_join_script()?,
                    raw: crate::Redacted::new(raw),
                });
            }
            if !resp.is_waiting() {
                let msg = resp.message.unwrap_or_default();
                log::warn!(
                    "Team Create matchmaker rejected (place={place_id}, attempt={polls}): status={}, message={msg:?}",
                    resp.status
                );
                return Err(NetError::Other(format!(
                    "matchmaker status {}: {msg}",
                    resp.status
                )));
            }
            let state_key = (resp.status, resp.message.clone(), resp.queue_position);
            if last_logged_state.as_ref() != Some(&state_key) || polls % 15 == 0 {
                log::info!(
                    "Team Create matchmaker waiting (place={place_id}, attempt={polls}): status={}, message={:?}, queue={:?}",
                    resp.status,
                    resp.message,
                    resp.queue_position
                );
                last_logged_state = Some(state_key);
            }
            last = waiting_summary(&resp);
            progress(polls, &last);
            let wait = rustudio_core::time::Duration::from_millis(poll_delay_ms(
                budget.delay_ms,
                polls,
            ))
            .min(total.saturating_sub(started.elapsed()));
            rustudio_account::web::web_http::sleep_ms(wait.as_millis() as u32).await;
        }
        log::warn!(
            "Team Create matchmaker timed out (place={place_id}, attempts={polls}, elapsed={:.1}s): last={last:?}",
            started.elapsed().as_secs_f32()
        );
        Err(NetError::MatchmakerTimeout(last))
    }
}

pub(crate) fn retryable_http(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// Stepped poll cadence while waiting on `status = 0 | 1`: fast (1× base) for
/// the first 10 polls so warm/normal joins connect immediately, then 2× for
/// polls 11..=25, then 3× (capped at 3 s) for longer cold starts so we don't
/// hammer `gamejoin.roblox.com` at 1 Hz over a multi-minute boot.
pub(crate) fn poll_delay_ms(base_ms: u64, polls: u32) -> u64 {
    let mult = match polls {
        0..=10 => 1,
        11..=25 => 2,
        _ => 3,
    };
    base_ms.saturating_mul(mult).min(3_000)
}

/// Bounded exponential backoff for consecutive HTTP 408/429/5xx or transport
/// errors during matchmaking so rate limits aren't hammered at 1 Hz.
pub(crate) fn retry_delay_ms(base_ms: u64, consecutive_errors: u32) -> u64 {
    let shift = consecutive_errors.saturating_sub(1).min(4);
    base_ms.saturating_mul(1u64 << shift).min(10_000)
}

/// Human-readable summary of a waiting `GameJoinResponse` (no secrets).
pub(crate) fn waiting_summary(resp: &GameJoinResponse) -> String {
    if let Some(msg) = resp.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        return msg.to_string();
    }
    let base = match resp.status {
        1 => "server is loading the place (status 1)",
        _ => "waiting for Roblox to allocate a server (status 0)",
    };
    match resp.queue_position {
        Some(pos) if pos > 0 => format!("{base}, queue position {pos}"),
        _ => base.to_string(),
    }
}

/// Sleeps up to `duration`, returning `true` immediately if `cancel` is set.
#[cfg(not(target_arch = "wasm32"))]
fn sleep_cancellable(
    duration: rustudio_core::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> bool {
    use std::sync::atomic::Ordering;
    let started = rustudio_core::time::Instant::now();
    let step = rustudio_core::time::Duration::from_millis(50);
    loop {
        if cancel.load(Ordering::Acquire) {
            return true;
        }
        let remaining = duration.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(step));
    }
}

/// A fresh GUID-shaped join-attempt id. Not a secret.
pub(crate) fn new_attempt_id() -> String {
    // A v4-looking id from the system clock and address entropy. The server
    // only needs it unique per attempt; it is not a credential.
    use rustudio_core::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let a = (n & 0xffff_ffff) as u32;
    let b = ((n >> 32) & 0xffff) as u16;
    let c = 0x4000u16 | (((n >> 48) & 0x0fff) as u16);
    let d = 0x8000u16 | (((n >> 60) & 0x3fff) as u16);
    let e = n & 0xffff_ffff_ffff;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_temporary_failures_but_not_permission_denials() {
        for status in [408, 429, 500, 502, 503, 504] { assert!(retryable_http(status)); }
        for status in [200, 400, 401, 403, 404] { assert!(!retryable_http(status)); }
    }

    #[test]
    fn request_body_shape() {
        let r = TeamCreateRequest::new(100000000000004, "ABC-123");
        let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
        assert_eq!(v["placeId"], 100000000000004u64);
        assert_eq!(v["gameJoinAttemptId"], "ABC-123");
        assert_eq!(v.as_object().unwrap().len(), 2);
    }

    #[test]
    fn can_collaborate_body() {
        let v: serde_json::Value =
            serde_json::from_str(&CanCollaborateRequest::to_json(10000000003)).unwrap();
        assert_eq!(v["universeId"], 10000000003u64);
    }

    #[test]
    fn response_ready_and_waiting() {
        let ready: GameJoinResponse = serde_json::from_str(
            r#"{"status":2,"joinScript":{"MachineAddress":"1.2.3.4","ServerPort":5}}"#,
        )
        .unwrap();
        assert!(ready.is_ready());
        let js = ready.parse_join_script().unwrap();
        assert_eq!(js.machine_address, "1.2.3.4");

        let waiting: GameJoinResponse = serde_json::from_str(r#"{"status":0}"#).unwrap();
        assert!(waiting.is_waiting() && !waiting.is_ready());
    }

    #[test]
    fn attempt_id_is_guid_shaped() {
        let id = new_attempt_id();
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[4].len(), 12);
    }

    #[test]
    fn poll_delay_steps_up_for_slow_cold_starts() {
        assert_eq!(poll_delay_ms(1000, 1), 1000);
        assert_eq!(poll_delay_ms(1000, 10), 1000);
        assert_eq!(poll_delay_ms(1000, 11), 2000);
        assert_eq!(poll_delay_ms(1000, 25), 2000);
        assert_eq!(poll_delay_ms(1000, 26), 3000);
        assert_eq!(poll_delay_ms(1000, 100), 3000);
        assert_eq!(poll_delay_ms(0, 50), 0);
    }

    #[test]
    fn default_poll_budget_covers_max_wait() {
        let budget = PollBudget::default();
        let total_sleep_ms: u64 = (1..=budget.attempts)
            .map(|p| poll_delay_ms(budget.delay_ms, p))
            .sum();
        assert!(total_sleep_ms >= MAX_MATCHMAKER_WAIT_SECS * 1000);
    }

    #[test]
    fn retry_backoff_scales_and_caps() {
        assert_eq!(retry_delay_ms(1000, 1), 1000);
        assert_eq!(retry_delay_ms(1000, 2), 2000);
        assert_eq!(retry_delay_ms(1000, 3), 4000);
        assert_eq!(retry_delay_ms(1000, 4), 8000);
        assert_eq!(retry_delay_ms(1000, 5), 10_000);
        assert_eq!(retry_delay_ms(1000, 20), 10_000);
    }

    #[test]
    fn waiting_summary_describes_status_and_message() {
        let with_msg: GameJoinResponse =
            serde_json::from_str(r#"{"status":0,"message":"Waiting for an available server"}"#)
                .unwrap();
        assert_eq!(waiting_summary(&with_msg), "Waiting for an available server");

        let status0: GameJoinResponse = serde_json::from_str(r#"{"status":0}"#).unwrap();
        assert!(waiting_summary(&status0).contains("status 0"));

        let status1: GameJoinResponse =
            serde_json::from_str(r#"{"status":1,"queuePosition":3}"#).unwrap();
        let summary = waiting_summary(&status1);
        assert!(summary.contains("status 1"));
        assert!(summary.contains("queue position 3"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn sleep_cancellable_exits_immediately_when_cancelled() {
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let started = std::time::Instant::now();
        assert!(sleep_cancellable(
            rustudio_core::time::Duration::from_secs(5),
            &cancel
        ));
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
    }
}
