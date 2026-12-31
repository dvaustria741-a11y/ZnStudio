//! Shared Team Create Live Scripting state machine (native + wasm32).
//!
//! Coordinates per-script transitions between:
//! - Not in a live editing session (serialized `SendAtomicOperation` with compare-and-set
//!   conflict recovery and coalescing),
//! - `Joining` (`BeginEdit` in flight — edits buffered locally, never sent as atomic ops),
//! - `Open` (active Jupiter OT `SendOperation` session),
//! - `Reopening` (backoff after `KickFromEdit`/`FailedToOpen` or waiting for an in-flight
//!   atomic commit to drain before sending `BeginEdit`).

use rbx_types::Ref;
use rustudio_core::time::{Duration, Instant};
use rustudio_net::jupiter::{
    Atom, JupiterClient, JupiterOp, OpenedResult, OtSessionState, Timestamps,
    rebase_concurrent_edit,
};
use std::collections::HashMap;

/// An in-flight `LiveScriptingService.SendAtomicOperation` request.
#[derive(Clone, Debug)]
pub struct PendingAtomicCommit {
    pub server_id: u64,
    pub sent_at: Instant,
    /// Server source snapshot used for the compare-and-set MD5 precondition.
    pub base: String,
    /// Target text submitted in this `SendAtomicOperation`.
    pub text: String,
    /// `true` for automatic Live Scripting updates; `false` for explicit Draft commits.
    pub is_live_auto: bool,
    /// `true` when this commit is already a one-shot conflict-recovery retry.
    pub retried: bool,
}

/// Request to start a `LiveScriptingService.BeginEdit(session_id, script_guid)` session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeginEditPlan {
    pub session_id: i32,
    pub script_guid: String,
    /// True when this is the first open of the tab (caller should also request peer cursors).
    pub request_remote_cursors: bool,
}

/// Actions to take when a script editor tab closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseTabPlan {
    /// If `Some(sid)`, transmit `LiveScriptingService.EndEdit(sid)`.
    /// Omitted when the session was already kicked/never sent `BeginEdit`.
    pub send_end_edit: Option<i32>,
    /// If `Some((guid, ts))`, broadcast empty cursor payload to clear our peer cursor.
    pub clear_cursor: Option<(String, Timestamps)>,
    /// If the tab closed while `Joining`/`Reopening` with unsynced local edits,
    /// `(script_guid, unsynced_text)` so caller can flush via atomic update after `EndEdit`.
    pub pending_unsynced_edit: Option<(String, String)>,
}

/// Action planned for a local `LiveOp::Source` edit in Live Scripting mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalSourceAction {
    /// Transmit `LiveScriptingService.SendOperation(session_id, op_json)` on an `Open` OT session.
    SendOtOp {
        reference: Ref,
        session_id: i32,
        op_json: String,
    },
    /// Edit buffered locally (OT session `Joining`/`Reopening`, unchanged text, or
    /// coalesced behind an already in-flight atomic commit). Must NOT send atomic or property.
    Buffered,
    /// Transmit `LiveScriptingService.SendAtomicOperation(request, guid, base, text)`.
    SendAtomic {
        request: i64,
        guid: String,
        base: String,
        text: String,
    },
    /// Fallback to `send_property("Source")` when `LiveScriptingService` or `ScriptGuid` is absent.
    SendPropertyFallback { text: String },
}

/// Action returned when `LiveScriptingService.OpenedWithSource(sid, source)` matches a `Joining` session.
#[derive(Clone, Debug)]
pub struct OpenedScriptAction {
    pub script_ref: Ref,
    pub session_id: i32,
    pub server_source: String,
    pub opened: OpenedResult,
}

/// Action returned when `LiveScriptingService.SendOperation(sid, op)` applies to an `Open` session.
#[derive(Clone, Debug)]
pub struct RemoteOpAction {
    pub script_ref: Ref,
    pub new_text: String,
    pub transformed_atoms: Vec<Atom>,
    /// `false` for pure server ACKs / no-op ops where the buffer and cursor need not be touched.
    pub changed: bool,
}

/// Outcome of handling `LiveScriptingService.KickFromEdit` or `LiveScriptingService.FailedToOpen`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KickOutcome {
    /// Kick referenced an already-closed or superseded `session_id`; ignore without warning spam.
    Stale,
    /// Active/joining session transitioned into `Reopening` with exponential backoff.
    TransitionedToReopening {
        script_ref: Ref,
        retry_count: u32,
        backoff_ms: u64,
        warn_message: Option<String>,
    },
}

/// Outcome of handling `LiveScriptingService.SendAtomicUpdateResponse(request, status)`.
#[derive(Clone, Debug)]
pub enum AtomicResponseOutcome {
    /// Request succeeded (`status == 0`). Caller should call `drafts.confirmed(server_id, text)`.
    Confirmed {
        server_id: u64,
        text: String,
        is_live_auto: bool,
        /// Optional coalesced follow-up `SendAtomicOperation` to transmit immediately.
        follow_up: Option<FollowUpAtomic>,
    },
    /// Live auto atomic update was rejected (`status == 2`) while a newer `ChangeProperty("Source")`
    /// arrived, so we 3-way OT merged and scheduled a single conflict-recovery retry.
    RebaseAndRetry {
        server_id: u64,
        script_ref: Option<Ref>,
        new_server_base: String,
        merged_text: String,
        cursor_atoms: Vec<Atom>,
        request: i64,
        guid: String,
    },
    /// Live auto atomic update conflicted, but an OT session is now open/joining/reopening for
    /// this script and will reconcile via `BeginEdit` / `OpenedWithSource`.
    DeferredToOtSession {
        server_id: u64,
        deferred_server_source: Option<String>,
    },
    /// Live auto atomic update was rejected and cannot be retried automatically.
    RejectedLiveAuto {
        server_id: u64,
        deferred_server_source: Option<String>,
        concurrent_conflict: bool,
    },
    /// Explicit Collaborative Editing draft commit was rejected.
    RejectedDraft {
        server_id: u64,
        deferred_server_source: Option<String>,
        conflict: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowUpAtomic {
    pub request: i64,
    pub guid: String,
    pub base: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct TimedOutCommit {
    pub server_id: u64,
    pub is_live_auto: bool,
    pub deferred_server_source: Option<String>,
}

/// Per-connection Live Scripting coordinator shared by desktop (`cloud_ui`) and web (`wasm_stubs`).
pub struct LiveScriptingState {
    pub configuration_sent: bool,
    pub next_script_request: i64,
    pub script_commits: HashMap<i64, PendingAtomicCommit>,
    pub ot_sessions: HashMap<Ref, JupiterClient>,
    pub ot_by_session_id: HashMap<i32, Ref>,
    pub next_ot_session_id: i32,
    pub ot_retry_after: HashMap<Ref, Instant>,
    /// Latest local edit coalesced while an atomic commit for `server_id` is in flight.
    pub pending_atomic_sources: HashMap<u64, String>,
    /// Latest server `ChangeProperty("Source")` observed while an atomic commit was in flight.
    pub deferred_server_sources: HashMap<u64, String>,
}

impl Default for LiveScriptingState {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveScriptingState {
    pub fn new() -> Self {
        Self {
            configuration_sent: false,
            next_script_request: 1,
            script_commits: HashMap::new(),
            ot_sessions: HashMap::new(),
            ot_by_session_id: HashMap::new(),
            next_ot_session_id: 1,
            ot_retry_after: HashMap::new(),
            pending_atomic_sources: HashMap::new(),
            deferred_server_sources: HashMap::new(),
        }
    }

    pub fn has_commit_in_flight(&self, server_id: u64) -> bool {
        self.script_commits.values().any(|c| c.server_id == server_id)
    }

    pub fn has_unconfirmed_edits(&self) -> bool {
        !self.script_commits.is_empty()
            || !self.pending_atomic_sources.is_empty()
            || self.ot_sessions.values().any(JupiterClient::has_unconfirmed_edits)
    }

    pub fn ot_session(&self, reference: Ref) -> Option<&JupiterClient> {
        self.ot_sessions.get(&reference)
    }

    pub fn has_ot_session(&self, reference: Ref) -> bool {
        self.ot_sessions.contains_key(&reference)
    }

    pub fn has_open_ot_session(&self, reference: Ref) -> bool {
        self.ot_sessions.get(&reference).is_some_and(JupiterClient::is_open)
    }

    pub fn ref_for_session_id(&self, sid: i32) -> Option<Ref> {
        self.ot_by_session_id.get(&sid).copied()
    }

    pub fn ref_for_guid(&self, guid: &str) -> Option<Ref> {
        self.ot_sessions
            .iter()
            .find(|(_, c)| c.script_guid == guid)
            .map(|(&r, _)| r)
    }

    fn allocate_ot_session_id(&mut self) -> i32 {
        let sid = self.next_ot_session_id;
        self.next_ot_session_id = self.next_ot_session_id.saturating_add(1).max(1);
        sid
    }

    pub fn allocate_request_id(&mut self) -> Result<i64, &'static str> {
        let req = self.next_script_request;
        self.next_script_request = self
            .next_script_request
            .checked_add(1)
            .ok_or("Script request counter exhausted")?;
        Ok(req)
    }

    /// Registers an explicit (Collaborative Editing) draft atomic commit.
    pub fn record_draft_commit(
        &mut self,
        request: i64,
        server_id: u64,
        base: String,
        text: String,
        now: Instant,
    ) {
        self.script_commits.insert(
            request,
            PendingAtomicCommit {
                server_id,
                sent_at: now,
                base,
                text,
                is_live_auto: false,
                retried: false,
            },
        );
    }

    /// Ensures an open script tab has a Live Scripting OT session (or starts/rejoins one
    /// when eligible). Safe to call every frame from `script_tab_ui`:
    /// - Never duplicates `BeginEdit` when already `Joining` or `Open`.
    /// - Respects exponential backoff after `KickFromEdit` / `FailedToOpen`.
    /// - Serializes strictly behind any already in-flight `SendAtomicOperation` for `server_id`.
    pub fn ensure_tab_opened(
        &mut self,
        reference: Ref,
        server_id: u64,
        guid: &str,
        current_source: &str,
        confirmed_server_source: Option<&str>,
        now: Instant,
    ) -> Option<BeginEditPlan> {
        if let Some(state) = self.ot_sessions.get(&reference).map(|c| c.state) {
            match state {
                OtSessionState::Joining | OtSessionState::Open => return None,
                OtSessionState::Reopening => {
                    if self
                        .ot_retry_after
                        .get(&reference)
                        .is_some_and(|&deadline| now < deadline)
                    {
                        return None;
                    }
                    if self.has_commit_in_flight(server_id) {
                        return None;
                    }
                    let sid = self.allocate_ot_session_id();
                    let script_guid = {
                        let client = self.ot_sessions.get_mut(&reference)?;
                        if current_source != client.effective_local_text() {
                            client.buffer_local_edit(current_source);
                        }
                        client.begin_rejoin(sid);
                        client.script_guid.clone()
                    };
                    self.ot_by_session_id.insert(sid, reference);
                    self.ot_retry_after.remove(&reference);
                    self.pending_atomic_sources.remove(&server_id);
                    return Some(BeginEditPlan {
                        session_id: sid,
                        script_guid,
                        request_remote_cursors: false,
                    });
                }
            }
        }

        // First time opening this tab in Live Scripting mode.
        self.pending_atomic_sources.remove(&server_id);
        let base = confirmed_server_source.unwrap_or(current_source).to_string();

        if self.has_commit_in_flight(server_id) {
            // Wait for the already in-flight atomic commit to complete before sending BeginEdit
            // so the server never sees an atomic op overlap with a live editing session.
            let local_text = (current_source != base).then(|| current_source.to_string());
            let client = JupiterClient::new_waiting_to_join(guid.to_string(), base, local_text);
            self.ot_sessions.insert(reference, client);
            return None;
        }

        let sid = self.allocate_ot_session_id();
        let mut client = JupiterClient::new_joining(sid, guid.to_string(), base.clone());
        if current_source != base {
            client.buffer_local_edit(current_source);
        }
        self.ot_by_session_id.insert(sid, reference);
        self.ot_sessions.insert(reference, client);
        Some(BeginEditPlan {
            session_id: sid,
            script_guid: guid.to_string(),
            request_remote_cursors: true,
        })
    }

    /// Reverts a `BeginEdit` transition when the transport failed to enqueue the event.
    pub fn rollback_begin_edit(&mut self, reference: Ref, session_id: i32, now: Instant) {
        self.ot_by_session_id.remove(&session_id);
        if let Some(client) = self.ot_sessions.get_mut(&reference) {
            if client.session_id == session_id && client.is_joining() {
                client.on_kicked(None);
                let backoff = Duration::from_millis(JupiterClient::retry_backoff_ms(client.retry_count));
                self.ot_retry_after.insert(reference, now + backoff);
            }
        }
    }

    /// Closes an open script tab's OT session (if any).
    pub fn close_tab(&mut self, reference: Ref) -> CloseTabPlan {
        self.ot_retry_after.remove(&reference);
        let Some(client) = self.ot_sessions.remove(&reference) else {
            return CloseTabPlan {
                send_end_edit: None,
                clear_cursor: None,
                pending_unsynced_edit: None,
            };
        };
        let send_end_edit = match client.state {
            OtSessionState::Joining | OtSessionState::Open => {
                self.ot_by_session_id.remove(&client.session_id);
                Some(client.session_id)
            }
            OtSessionState::Reopening => None,
        };
        let clear_cursor = client
            .is_open()
            .then(|| (client.script_guid.clone(), client.timestamps()));
        let pending_unsynced_edit = client
            .pending_local_text
            .filter(|t| t != &client.server_text)
            .map(|t| (client.script_guid.clone(), t));
        CloseTabPlan {
            send_end_edit,
            clear_cursor,
            pending_unsynced_edit,
        }
    }

    /// Plans how to synchronize a local `LiveOp::Source` edit in Live Scripting mode.
    ///
    /// Critical invariant: if `reference` has an entry in `ot_sessions` (whether `Joining`,
    /// `Open`, or `Reopening`), this NEVER falls through to `SendAtomicOperation` or
    /// `SendPropertyFallback`.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_local_source_edit(
        &mut self,
        reference: Option<Ref>,
        server_id: u64,
        guid: Option<&str>,
        text: &str,
        confirmed_server_source: Option<&str>,
        has_script_service: bool,
        now: Instant,
    ) -> LocalSourceAction {
        if let Some(r) = reference {
            if let Some(client) = self.ot_sessions.get_mut(&r) {
                return match client.state {
                    OtSessionState::Open => {
                        if !has_script_service {
                            client.buffer_local_edit(text);
                            return LocalSourceAction::Buffered;
                        }
                        if let Some(op) = client.local_edit(text) {
                            LocalSourceAction::SendOtOp {
                                reference: r,
                                session_id: client.session_id,
                                op_json: op.to_json(),
                            }
                        } else {
                            LocalSourceAction::Buffered
                        }
                    }
                    OtSessionState::Joining | OtSessionState::Reopening => {
                        client.buffer_local_edit(text);
                        LocalSourceAction::Buffered
                    }
                };
            }
        }

        // Script is not in a live editing session (e.g. edited while tab is closed).
        if has_script_service {
            if let (Some(guid), Some(base)) = (guid, confirmed_server_source) {
                if self.has_commit_in_flight(server_id) {
                    self.pending_atomic_sources
                        .insert(server_id, text.to_string());
                    return LocalSourceAction::Buffered;
                }
                if text == base {
                    self.pending_atomic_sources.remove(&server_id);
                    return LocalSourceAction::Buffered;
                }
                if let Ok(request) = self.allocate_request_id() {
                    self.script_commits.insert(
                        request,
                        PendingAtomicCommit {
                            server_id,
                            sent_at: now,
                            base: base.to_string(),
                            text: text.to_string(),
                            is_live_auto: true,
                            retried: false,
                        },
                    );
                    return LocalSourceAction::SendAtomic {
                        request,
                        guid: guid.to_string(),
                        base: base.to_string(),
                        text: text.to_string(),
                    };
                }
                return LocalSourceAction::Buffered;
            }
        }

        LocalSourceAction::SendPropertyFallback {
            text: text.to_string(),
        }
    }

    /// Reverts a queued `SendAtomicOperation` if the transport failed to enqueue it.
    pub fn rollback_atomic_send(&mut self, request: i64) {
        self.script_commits.remove(&request);
    }

    /// Handles a transport failure when sending `LiveScriptingService.SendOperation`.
    /// Never falls back to `SendAtomicOperation`; transitions the session into `Reopening`
    /// so its Jupiter timestamps re-synchronize cleanly on re-entry.
    pub fn on_ot_send_failed(&mut self, reference: Ref, current_local_text: &str, now: Instant) {
        if let Some(client) = self.ot_sessions.get_mut(&reference) {
            let sid = client.session_id;
            self.ot_by_session_id.remove(&sid);
            client.on_kicked(Some(current_local_text));
            let backoff = Duration::from_millis(JupiterClient::retry_backoff_ms(client.retry_count));
            self.ot_retry_after.insert(reference, now + backoff);
        }
    }

    /// Handles `LiveScriptingService.OpenedWithSource(sid, source)`.
    pub fn on_opened_with_source(
        &mut self,
        sid: i32,
        server_source: String,
    ) -> Option<OpenedScriptAction> {
        let script_ref = *self.ot_by_session_id.get(&sid)?;
        let client = self.ot_sessions.get_mut(&script_ref)?;
        if client.session_id != sid || !client.is_joining() {
            return None;
        }
        self.ot_retry_after.remove(&script_ref);
        let opened = client.on_opened_with_rebase(server_source.clone());
        Some(OpenedScriptAction {
            script_ref,
            session_id: sid,
            server_source,
            opened,
        })
    }

    /// Handles `LiveScriptingService.SendOperation(sid, op)`.
    pub fn on_remote_operation(
        &mut self,
        sid: i32,
        remote_op: &JupiterOp,
    ) -> Option<RemoteOpAction> {
        let script_ref = *self.ot_by_session_id.get(&sid)?;
        let client = self.ot_sessions.get_mut(&script_ref)?;
        if client.session_id != sid || !client.is_open() {
            return None;
        }
        let old_text = client.text.clone();
        let (new_text, transformed_atoms) = client.receive_remote(remote_op);
        let changed = !transformed_atoms.is_empty() || new_text != old_text;
        Some(RemoteOpAction {
            script_ref,
            new_text,
            transformed_atoms,
            changed,
        })
    }

    /// Handles `LiveScriptingService.KickFromEdit(sid, msg)` or `FailedToOpen(sid, msg)`.
    pub fn on_kicked_or_failed(
        &mut self,
        sid: i32,
        msg: &str,
        current_local_text: Option<&str>,
        now: Instant,
    ) -> KickOutcome {
        let Some(script_ref) = self.ot_by_session_id.remove(&sid) else {
            return KickOutcome::Stale;
        };
        let Some(client) = self.ot_sessions.get_mut(&script_ref) else {
            return KickOutcome::Stale;
        };
        if client.session_id != sid {
            return KickOutcome::Stale;
        }
        client.on_kicked(current_local_text);
        let backoff_ms = JupiterClient::retry_backoff_ms(client.retry_count);
        self.ot_retry_after
            .insert(script_ref, now + Duration::from_millis(backoff_ms));
        KickOutcome::TransitionedToReopening {
            script_ref,
            retry_count: client.retry_count,
            backoff_ms,
            warn_message: (!msg.is_empty()).then(|| format!("Live Scripting: {msg}")),
        }
    }

    /// Handles `LiveScriptingService.SendAtomicUpdateResponse(request, status)`.
    pub fn on_atomic_update_response(
        &mut self,
        request: i64,
        status: u32,
        script_ref: Option<Ref>,
        guid: Option<&str>,
        now: Instant,
    ) -> Option<AtomicResponseOutcome> {
        let commit = self.script_commits.remove(&request)?;
        let deferred_server = self.deferred_server_sources.remove(&commit.server_id);
        let ot_owns_script = script_ref.is_some_and(|r| self.ot_sessions.contains_key(&r));

        match (status, commit.is_live_auto) {
            (0, true) => {
                let confirmed_text = commit.text;
                if let Some(r) = script_ref {
                    if let Some(client) = self.ot_sessions.get_mut(&r) {
                        client.advance_confirmed_server_text(confirmed_text.clone());
                    }
                }
                let mut follow_up = None;
                if let Some(next_text) = self.pending_atomic_sources.remove(&commit.server_id) {
                    if next_text != confirmed_text && !ot_owns_script {
                        if let Some(guid) = guid {
                            if let Ok(req) = self.allocate_request_id() {
                                self.script_commits.insert(
                                    req,
                                    PendingAtomicCommit {
                                        server_id: commit.server_id,
                                        sent_at: now,
                                        base: confirmed_text.clone(),
                                        text: next_text.clone(),
                                        is_live_auto: true,
                                        retried: false,
                                    },
                                );
                                follow_up = Some(FollowUpAtomic {
                                    request: req,
                                    guid: guid.to_string(),
                                    base: confirmed_text.clone(),
                                    text: next_text,
                                });
                            }
                        }
                    }
                }
                Some(AtomicResponseOutcome::Confirmed {
                    server_id: commit.server_id,
                    text: confirmed_text,
                    is_live_auto: true,
                    follow_up,
                })
            }
            (0, false) => Some(AtomicResponseOutcome::Confirmed {
                server_id: commit.server_id,
                text: commit.text,
                is_live_auto: false,
                follow_up: None,
            }),
            (2, true) => {
                if ot_owns_script {
                    self.pending_atomic_sources.remove(&commit.server_id);
                    if let (Some(r), Some(srv)) = (script_ref, deferred_server.as_ref()) {
                        if let Some(client) = self.ot_sessions.get_mut(&r) {
                            client.advance_confirmed_server_text(srv.clone());
                        }
                    }
                    return Some(AtomicResponseOutcome::DeferredToOtSession {
                        server_id: commit.server_id,
                        deferred_server_source: deferred_server,
                    });
                }
                let desired = self
                    .pending_atomic_sources
                    .remove(&commit.server_id)
                    .unwrap_or(commit.text);
                if !commit.retried {
                    if let (Some(server_src), Some(guid)) = (deferred_server.as_ref(), guid) {
                        if server_src != &commit.base {
                            let (merged, cursor_atoms) =
                                rebase_concurrent_edit(&commit.base, &desired, server_src);
                            if merged == *server_src {
                                return Some(AtomicResponseOutcome::Confirmed {
                                    server_id: commit.server_id,
                                    text: server_src.clone(),
                                    is_live_auto: true,
                                    follow_up: None,
                                });
                            }
                            if let Ok(req) = self.allocate_request_id() {
                                self.script_commits.insert(
                                    req,
                                    PendingAtomicCommit {
                                        server_id: commit.server_id,
                                        sent_at: now,
                                        base: server_src.clone(),
                                        text: merged.clone(),
                                        is_live_auto: true,
                                        retried: true,
                                    },
                                );
                                return Some(AtomicResponseOutcome::RebaseAndRetry {
                                    server_id: commit.server_id,
                                    script_ref,
                                    new_server_base: server_src.clone(),
                                    merged_text: merged,
                                    cursor_atoms,
                                    request: req,
                                    guid: guid.to_string(),
                                });
                            }
                        }
                    }
                }
                Some(AtomicResponseOutcome::RejectedLiveAuto {
                    server_id: commit.server_id,
                    deferred_server_source: deferred_server,
                    concurrent_conflict: true,
                })
            }
            (2, false) => Some(AtomicResponseOutcome::RejectedDraft {
                server_id: commit.server_id,
                deferred_server_source: deferred_server,
                conflict: true,
            }),
            (_, true) => {
                self.pending_atomic_sources.remove(&commit.server_id);
                Some(AtomicResponseOutcome::RejectedLiveAuto {
                    server_id: commit.server_id,
                    deferred_server_source: deferred_server,
                    concurrent_conflict: false,
                })
            }
            (_, false) => Some(AtomicResponseOutcome::RejectedDraft {
                server_id: commit.server_id,
                deferred_server_source: deferred_server,
                conflict: false,
            }),
        }
    }

    /// Processes a replicated `ChangeProperty("Source", source)` from the server.
    /// Returns `true` if caller should update `live.drafts.receive(server_id, source)`.
    pub fn on_server_source_property(
        &mut self,
        server_id: u64,
        reference: Option<Ref>,
        source: &str,
    ) -> bool {
        if reference.is_some_and(|r| self.ot_sessions.contains_key(&r)) {
            return false;
        }
        if self.has_commit_in_flight(server_id) {
            self.deferred_server_sources
                .insert(server_id, source.to_string());
            return false;
        }
        true
    }

    /// Returns the local source text that must be preserved over a stale replicated
    /// `ChangeProperty("Source")` echo (covering drafts, ALL OT session states including
    /// `Joining`/`Reopening`, coalesced pending atomic edits, and in-flight atomic commits).
    pub fn keep_local_source_over_replicated(
        &self,
        server_id: u64,
        reference: Ref,
        uncommitted_draft_text: Option<&str>,
    ) -> Option<String> {
        if let Some(draft) = uncommitted_draft_text {
            return Some(draft.to_string());
        }
        if let Some(client) = self.ot_sessions.get(&reference) {
            return Some(client.effective_local_text().to_string());
        }
        if let Some(pending) = self.pending_atomic_sources.get(&server_id) {
            return Some(pending.clone());
        }
        self.script_commits
            .iter()
            .filter(|(_, c)| c.server_id == server_id)
            .max_by_key(|(req, _)| *req)
            .map(|(_, c)| c.text.clone())
    }

    /// Expires atomic commits that have not been acknowledged within `timeout`.
    pub fn prune_timed_out_commits(&mut self, timeout: Duration) -> Vec<TimedOutCommit> {
        let expired_reqs: Vec<i64> = self
            .script_commits
            .iter()
            .filter_map(|(&req, c)| (c.sent_at.elapsed() > timeout).then_some(req))
            .collect();
        let mut out = Vec::with_capacity(expired_reqs.len());
        for req in expired_reqs {
            if let Some(commit) = self.script_commits.remove(&req) {
                self.pending_atomic_sources.remove(&commit.server_id);
                let deferred_server_source =
                    self.deferred_server_sources.remove(&commit.server_id);
                out.push(TimedOutCommit {
                    server_id: commit.server_id,
                    is_live_auto: commit.is_live_auto,
                    deferred_server_source,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_net::jupiter::{Atom, Timestamps, apply_atoms, transform_char_offset};

    fn dummy_ref() -> Ref {
        Ref::new()
    }

    #[test]
    fn editing_before_session_join_ack_never_sends_atomic_and_flushes_via_ot() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let server_id = 101;
        let guid = "{NPC-SYSTEM-GUID}";
        let base = "local embeds = {}\n";
        let now = Instant::now();

        // 1. User opens script tab -> BeginEdit(1, guid) sent; state is Joining.
        let begin = ls
            .ensure_tab_opened(r, server_id, guid, base, Some(base), now)
            .expect("initial BeginEdit");
        assert_eq!(begin.session_id, 1);
        assert!(begin.request_remote_cursors);
        assert!(ls.ot_session(r).unwrap().is_joining());

        // Subsequent frames calling ensure_tab_opened must NOT send duplicate BeginEdit.
        assert!(ls
            .ensure_tab_opened(r, server_id, guid, base, Some(base), now)
            .is_none());

        // 2. User types rapidly BEFORE OpenedWithSource arrives.
        let typed1 = "local embeds = {}\nif #embeds > 0 then";
        let act1 = ls.plan_local_source_edit(Some(r), server_id, Some(guid), typed1, Some(base), true, now);
        assert_eq!(act1, LocalSourceAction::Buffered);
        assert!(ls.script_commits.is_empty(), "must NEVER send SendAtomicOperation while Joining");

        let typed2 = "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)\nend\n";
        let act2 = ls.plan_local_source_edit(Some(r), server_id, Some(guid), typed2, Some(base), true, now);
        assert_eq!(act2, LocalSourceAction::Buffered);
        assert!(ls.script_commits.is_empty());

        // Stale replicated ChangeProperty("Source") while Joining must NOT clobber typed2!
        assert!(!ls.on_server_source_property(server_id, Some(r), base));
        assert_eq!(
            ls.keep_local_source_over_replicated(server_id, r, None).as_deref(),
            Some(typed2)
        );

        // 3. Server acknowledges BeginEdit with OpenedWithSource(1, base).
        let opened = ls
            .on_opened_with_source(1, base.into())
            .expect("matching OpenedWithSource");
        assert_eq!(opened.script_ref, r);
        assert!(!opened.opened.editor_text_changed);
        assert!(opened.opened.cursor_atoms.is_empty());
        assert_eq!(opened.opened.text, typed2);
        let op = opened.opened.pending_op.expect("buffered typing flushed via SendOperation");
        assert_eq!(apply_atoms(base, &op.atoms), typed2);
        assert!(ls.has_open_ot_session(r));

        // 4. Subsequent typing goes straight through SendOperation.
        let typed3 = "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds, 1)\nend\n";
        let act3 = ls.plan_local_source_edit(Some(r), server_id, Some(guid), typed3, Some(typed2), true, now);
        assert!(matches!(act3, LocalSourceAction::SendOtOp { session_id: 1, .. }));
    }

    #[test]
    fn atomic_to_live_session_transition_serializes_without_overlap() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let server_id = 202;
        let guid = "{ATOMIC-TO-LIVE}";
        let s0 = "return 1\n";
        let s1 = "return 2\n";
        let s2 = "return 2\n-- typed after tab opened\n";
        let now = Instant::now();

        // 1. Script edited while closed -> sends SendAtomicOperation(req=1).
        let act = ls.plan_local_source_edit(Some(r), server_id, Some(guid), s1, Some(s0), true, now);
        let req = match act {
            LocalSourceAction::SendAtomic { request, base, text, .. } => {
                assert_eq!(base, s0);
                assert_eq!(text, s1);
                request
            }
            other => panic!("expected SendAtomic, got {other:?}"),
        };
        assert!(ls.has_commit_in_flight(server_id));

        // 2. User opens the script tab while atomic commit req=1 is still in flight!
        // Must NOT send BeginEdit yet (would collide on server with SendAtomicOperation).
        assert!(ls
            .ensure_tab_opened(r, server_id, guid, s1, Some(s0), now)
            .is_none());
        assert!(ls.ot_session(r).unwrap().is_reopening());

        // 3. User types s2 while waiting for atomic ack -> buffered in OT session, NOT second atomic!
        let act2 = ls.plan_local_source_edit(Some(r), server_id, Some(guid), s2, Some(s0), true, now);
        assert_eq!(act2, LocalSourceAction::Buffered);
        assert_eq!(ls.script_commits.len(), 1);

        // 4. Atomic response arrives (status=0) -> script_commits clears.
        let resp = ls
            .on_atomic_update_response(req, 0, Some(r), Some(guid), now)
            .expect("atomic response");
        assert!(matches!(
            resp,
            AtomicResponseOutcome::Confirmed {
                server_id: 202,
                is_live_auto: true,
                follow_up: None,
                ..
            }
        ));
        assert!(!ls.has_commit_in_flight(server_id));

        // 5. Next frame ensure_tab_opened now transitions Reopening -> Joining and sends BeginEdit!
        let begin = ls
            .ensure_tab_opened(r, server_id, guid, s2, Some(s1), now)
            .expect("BeginEdit sent once atomic drained");
        assert_eq!(begin.session_id, 1);

        // 6. Server responds with OpenedWithSource(1, s1) -> delta s1->s2 is flushed cleanly!
        let opened = ls.on_opened_with_source(1, s1.into()).expect("opened");
        let op = opened.opened.pending_op.expect("pending delta sent");
        assert_eq!(apply_atoms(s1, &op.atoms), s2);
    }

    #[test]
    fn concurrent_server_change_recovers_via_deferred_source_and_single_retry() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let server_id = 303;
        let guid = "{CONCURRENT-ATOMIC}";
        let base = "local a = 1\nlocal b = 2\n";
        let local_edit = "local a = 1\nlocal b = 2\nlocal c = 3\n";
        let peer_edit = "-- peer comment\nlocal a = 1\nlocal b = 2\n";
        let now = Instant::now();

        // 1. Closed script sends SendAtomicOperation(req=1).
        let req1 = match ls.plan_local_source_edit(Some(r), server_id, Some(guid), local_edit, Some(base), true, now) {
            LocalSourceAction::SendAtomic { request, .. } => request,
            other => panic!("expected SendAtomic, got {other:?}"),
        };

        // 2. While req1 is in flight, a peer edits the script and server replicates ChangeProperty("Source").
        assert!(!ls.on_server_source_property(server_id, Some(r), peer_edit));

        // 3. Server rejects req1 with status=2 ("script changed concurrently on the server").
        let outcome = ls
            .on_atomic_update_response(req1, 2, Some(r), Some(guid), now)
            .expect("response");
        let req2 = match outcome {
            AtomicResponseOutcome::RebaseAndRetry {
                new_server_base,
                merged_text,
                cursor_atoms,
                request,
                ..
            } => {
                assert_eq!(new_server_base, peer_edit);
                assert_eq!(merged_text, "-- peer comment\nlocal a = 1\nlocal b = 2\nlocal c = 3\n");
                let shifted = transform_char_offset(local_edit.chars().count(), &cursor_atoms);
                assert_eq!(shifted, merged_text.chars().count());
                request
            }
            other => panic!("expected RebaseAndRetry, got {other:?}"),
        };

        // 4. If even the retry conflicts (status=2), must NOT loop infinitely!
        let second = ls
            .on_atomic_update_response(req2, 2, Some(r), Some(guid), now)
            .expect("second response");
        assert!(matches!(
            second,
            AtomicResponseOutcome::RejectedLiveAuto {
                concurrent_conflict: true,
                ..
            }
        ));
        assert!(!ls.has_commit_in_flight(server_id));
    }

    #[test]
    fn user_not_in_session_kick_backs_off_preserves_typing_and_reenters_cleanly() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let server_id = 404;
        let guid = "{KICK-REENTRY}";
        let s0 = "local embeds = {}\n";
        let t0 = Instant::now();

        // 1. Open session 1 and receive OpenedWithSource.
        let b1 = ls
            .ensure_tab_opened(r, server_id, guid, s0, Some(s0), t0)
            .unwrap();
        assert_eq!(b1.session_id, 1);
        ls.on_opened_with_source(1, s0.into()).unwrap();

        // 2. User types two ops on session 1.
        let s1 = "local embeds = {}\nif #embeds > 0 then";
        let s2 = "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)";
        assert!(matches!(
            ls.plan_local_source_edit(Some(r), server_id, Some(guid), s1, Some(s0), true, t0),
            LocalSourceAction::SendOtOp { session_id: 1, .. }
        ));
        assert!(matches!(
            ls.plan_local_source_edit(Some(r), server_id, Some(guid), s2, Some(s0), true, t0),
            LocalSourceAction::SendOtOp { session_id: 1, .. }
        ));

        // 3. Server kicks session 1 with "Internal Error: User not in session, please file a bug report."
        let kick1 = ls.on_kicked_or_failed(
            1,
            "Internal Error: User not in session, please file a bug report.",
            Some(s2),
            t0,
        );
        assert!(matches!(
            kick1,
            KickOutcome::TransitionedToReopening {
                retry_count: 1,
                backoff_ms: 250,
                warn_message: Some(_),
                ..
            }
        ));

        // 4. Duplicate KickFromEdit for already-kicked session 1 (from the second in-flight op)
        // must be treated as Stale (no warning spam, no extra backoff).
        let kick_dup = ls.on_kicked_or_failed(
            1,
            "Internal Error: User not in session, please file a bug report.",
            Some(s2),
            t0,
        );
        assert_eq!(kick_dup, KickOutcome::Stale);

        // 5. Next frame (16ms later) ensure_tab_opened must respect 250ms backoff (no 60fps loop!).
        let t_soon = t0 + Duration::from_millis(16);
        assert!(ls
            .ensure_tab_opened(r, server_id, guid, s2, Some(s0), t_soon)
            .is_none());

        // 6. User keeps typing during cooldown -> buffered locally, NEVER falls back to atomic!
        let s3 = "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)\nend\n";
        assert_eq!(
            ls.plan_local_source_edit(Some(r), server_id, Some(guid), s3, Some(s0), true, t_soon),
            LocalSourceAction::Buffered
        );
        assert!(ls.script_commits.is_empty());

        // 7. After backoff elapses, ensure_tab_opened sends BeginEdit(2, guid).
        let t_retry = t0 + Duration::from_millis(300);
        let b2 = ls
            .ensure_tab_opened(r, server_id, guid, s3, Some(s0), t_retry)
            .expect("rejoin BeginEdit after backoff");
        assert_eq!(b2.session_id, 2);
        assert!(!b2.request_remote_cursors);

        // Stale OpenedWithSource for old session 1 must be ignored.
        assert!(ls.on_opened_with_source(1, s0.into()).is_none());

        // 8. Server opens session 2 with s1 (having kept op0 and dropped op1).
        let opened = ls.on_opened_with_source(2, s1.into()).expect("session 2 opened");
        assert_eq!(opened.opened.text, s3);
        assert!(!opened.opened.editor_text_changed);
        assert!(opened.opened.cursor_atoms.is_empty());
        let op = opened.opened.pending_op.expect("flushes s1 -> s3 delta");
        assert_eq!(apply_atoms(s1, &op.atoms), s3);
        assert!(ls.has_open_ot_session(r));
    }

    #[test]
    fn remote_ack_with_empty_atoms_does_not_mark_editor_changed() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let s0 = "local x = 1\n";
        let s1 = "local x = 2\n";
        let now = Instant::now();

        ls.ensure_tab_opened(r, 1, "g", s0, Some(s0), now).unwrap();
        ls.on_opened_with_source(1, s0.into()).unwrap();
        ls.plan_local_source_edit(Some(r), 1, Some("g"), s1, Some(s0), true, now);

        // Pure server ACK acknowledging local op 0 with no remote edits.
        let ack = JupiterOp {
            atoms: Vec::new(),
            timestamps: Timestamps { local: 0, remote: 1 },
        };
        let res = ls.on_remote_operation(1, &ack).expect("ack processed");
        assert!(!res.changed);
        assert!(res.transformed_atoms.is_empty());
        assert_eq!(res.new_text, s1);
        assert!(ls.ot_session(r).unwrap().outgoing.is_empty());
        assert_eq!(ls.ot_session(r).unwrap().server_text, s1);

        // Real remote insert at start of file shifts caret cleanly.
        let remote = JupiterOp {
            atoms: vec![Atom::insert(0, "-- header\n")],
            timestamps: Timestamps { local: 1, remote: 1 },
        };
        let res2 = ls.on_remote_operation(1, &remote).expect("remote op");
        assert!(res2.changed);
        assert_eq!(res2.new_text, "-- header\nlocal x = 2\n");
        assert_eq!(transform_char_offset(s1.chars().count(), &res2.transformed_atoms), res2.new_text.chars().count());
    }

    #[test]
    fn ot_send_failure_transitions_to_reopening_without_atomic_fallback() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let s0 = "return 1\n";
        let s1 = "return 2\n";
        let now = Instant::now();

        ls.ensure_tab_opened(r, 1, "g", s0, Some(s0), now).unwrap();
        ls.on_opened_with_source(1, s0.into()).unwrap();
        assert!(matches!(
            ls.plan_local_source_edit(Some(r), 1, Some("g"), s1, Some(s0), true, now),
            LocalSourceAction::SendOtOp { session_id: 1, .. }
        ));

        ls.on_ot_send_failed(r, s1, now);
        assert!(ls.ot_session(r).unwrap().is_reopening());
        assert!(ls.script_commits.is_empty());
        assert_eq!(ls.ot_session(r).unwrap().effective_local_text(), s1);
    }

    #[test]
    fn closing_kicked_tab_does_not_send_end_edit() {
        let mut ls = LiveScriptingState::new();
        let r = dummy_ref();
        let s0 = "return 1\n";
        let now = Instant::now();

        ls.ensure_tab_opened(r, 1, "g", s0, Some(s0), now).unwrap();
        ls.on_kicked_or_failed(1, "User not in session", Some(s0), now);
        let plan = ls.close_tab(r);
        assert_eq!(plan.send_end_edit, None);
        assert!(plan.clear_cursor.is_none());
    }
}
