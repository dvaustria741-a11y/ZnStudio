//! Jupiter Operational Transform (OT) client state machine and
//! `RemoteCursorService` wire JSON codec for Roblox Team Create Live Scripting.
//!
//! Wire format matches Studio's `LiveScriptingService` (`SendOperation`,
//! `SendAtomicOperation`, `BeginEdit`, `OpenedWithSource`, `EndEdit`) and
//! `RemoteCursorService` (`UpdateClientRemoteCursorPosition`,
//! `BroadcastRemoteCursorPositions`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single atomic operation kind inside a `JupiterOp` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomKind {
    Insert = 0,
    Delete = 1,
}

/// One UTF-8 byte-indexed insert or delete atom matching Roblox Studio / RCC's
/// `LiveScriptingService` `JupiterOperation` wire format.
///
/// Note: helper functions that return editor caret transforms (`cursor_atoms`,
/// `atoms_byte_to_char`, `diff_to_char_atoms`) produce char-indexed `Atom`s
/// suitable for `transform_char_offset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Atom {
    pub kind: AtomKind,
    /// Zero-based UTF-8 byte offset in the document (or char offset for
    /// `cursor_atoms` passed to [`transform_char_offset`]).
    pub position: usize,
    pub contents: String,
}

impl Atom {
    pub fn insert(position: usize, contents: impl Into<String>) -> Self {
        Self {
            kind: AtomKind::Insert,
            position,
            contents: contents.into(),
        }
    }

    pub fn delete(position: usize, contents: impl Into<String>) -> Self {
        Self {
            kind: AtomKind::Delete,
            position,
            contents: contents.into(),
        }
    }

    /// Length of `contents` in UTF-8 bytes (matches Roblox `LiveScriptingService`).
    pub fn byte_len(&self) -> usize {
        self.contents.len()
    }

    pub fn char_len(&self) -> usize {
        self.contents.chars().count()
    }
}

/// Jupiter 2-component state vector (`local` client ops, `remote` server ops).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamps {
    pub local: u64,
    pub remote: u64,
}

/// One wire `JupiterOperation` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JupiterOp {
    pub atoms: Vec<Atom>,
    pub timestamps: Timestamps,
}

impl JupiterOp {
    pub fn to_json(&self) -> String {
        let atoms: Vec<Value> = self
            .atoms
            .iter()
            .filter(|a| !a.contents.is_empty())
            .map(|a| {
                serde_json::json!({
                    "type": a.kind as u8,
                    "position": a.position,
                    "contents": a.contents,
                })
            })
            .collect();
        serde_json::json!({
            "payload": { "atoms": atoms },
            "timestamps": {
                "local": self.timestamps.local,
                "remote": self.timestamps.remote,
            }
        })
        .to_string()
    }

    pub fn from_json(input: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(input).map_err(|e| format!("invalid JupiterOp JSON: {e}"))?;
        let payload = root
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing payload object".to_string())?;
        let raw_atoms = payload
            .get("atoms")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing payload.atoms array".to_string())?;
        let mut atoms = Vec::with_capacity(raw_atoms.len());
        for a in raw_atoms {
            let ty = a
                .get("type")
                .and_then(Value::as_u64)
                .ok_or_else(|| "atom missing numeric type".to_string())?;
            let kind = match ty {
                0 => AtomKind::Insert,
                1 => AtomKind::Delete,
                other => return Err(format!("unknown Jupiter atom type {other}")),
            };
            let position = a
                .get("position")
                .and_then(Value::as_u64)
                .ok_or_else(|| "atom missing numeric position".to_string())?
                as usize;
            let contents = a
                .get("contents")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !contents.is_empty() {
                atoms.push(Atom {
                    kind,
                    position,
                    contents,
                });
            }
        }
        let ts_obj = root
            .get("timestamps")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing timestamps object".to_string())?;
        let local = ts_obj.get("local").and_then(Value::as_u64).unwrap_or(0);
        let remote = ts_obj.get("remote").and_then(Value::as_u64).unwrap_or(0);
        Ok(Self {
            atoms,
            timestamps: Timestamps { local, remote },
        })
    }
}

/// Rounds `idx` down to the nearest valid UTF-8 char boundary (`<= s.len()`).
fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Rounds `idx` up to the nearest valid UTF-8 char boundary (`<= s.len()`).
fn ceil_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Computes minimal UTF-8 byte-indexed delete/insert atoms transforming `old`
/// into `new`. Atom boundaries are always aligned to UTF-8 scalar boundaries
/// so multi-byte characters are never split on the wire.
pub fn diff_to_atoms(old: &str, new: &str) -> Vec<Atom> {
    if old == new {
        return Vec::new();
    }
    let mut prefix = 0usize;
    for (oc, nc) in old.chars().zip(new.chars()) {
        if oc != nc {
            break;
        }
        prefix += oc.len_utf8();
    }

    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let mut suffix = 0usize;
    for (oc, nc) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if oc != nc {
            break;
        }
        suffix += oc.len_utf8();
    }

    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;

    let mut atoms = Vec::new();
    if old_end > prefix {
        atoms.push(Atom::delete(prefix, &old[prefix..old_end]));
    }
    if new_end > prefix {
        atoms.push(Atom::insert(prefix, &new[prefix..new_end]));
    }
    atoms
}

/// Computes minimal char-indexed delete/insert atoms transforming `old` into
/// `new`, suitable for [`transform_char_offset`] in char-indexed editors.
pub fn diff_to_char_atoms(old: &str, new: &str) -> Vec<Atom> {
    let byte_atoms = diff_to_atoms(old, new);
    atoms_byte_to_char(old, &byte_atoms)
}

/// Converts sequential UTF-8 byte-indexed `byte_atoms` (starting from
/// `base_text`) into equivalent char-indexed atoms for [`transform_char_offset`].
pub fn atoms_byte_to_char(base_text: &str, byte_atoms: &[Atom]) -> Vec<Atom> {
    if byte_atoms.is_empty() {
        return Vec::new();
    }
    let mut doc = base_text.to_string();
    let mut out = Vec::with_capacity(byte_atoms.len());
    for atom in byte_atoms {
        if atom.contents.is_empty() {
            continue;
        }
        let byte_pos = floor_char_boundary(&doc, atom.position);
        let char_pos = doc[..byte_pos].chars().count();
        match atom.kind {
            AtomKind::Insert => {
                out.push(Atom::insert(char_pos, atom.contents.clone()));
                doc.insert_str(byte_pos, &atom.contents);
            }
            AtomKind::Delete => {
                let end = ceil_char_boundary(&doc, byte_pos.saturating_add(atom.byte_len()));
                let deleted = doc[byte_pos..end].to_string();
                doc.replace_range(byte_pos..end, "");
                if !deleted.is_empty() {
                    out.push(Atom::delete(char_pos, deleted));
                }
            }
        }
    }
    out
}

/// Applies UTF-8 byte-indexed `atoms` sequentially to `text` using safe bounds
/// clamping and UTF-8 char-boundary alignment.
pub fn apply_atoms(text: &str, atoms: &[Atom]) -> String {
    if atoms.is_empty() {
        return text.to_string();
    }
    let mut doc = text.to_string();
    for atom in atoms {
        if atom.contents.is_empty() {
            continue;
        }
        let pos = floor_char_boundary(&doc, atom.position);
        match atom.kind {
            AtomKind::Insert => {
                doc.insert_str(pos, &atom.contents);
            }
            AtomKind::Delete => {
                let end = ceil_char_boundary(&doc, pos.saturating_add(atom.byte_len()));
                doc.replace_range(pos..end, "");
            }
        }
    }
    doc
}

/// Transforms a single char cursor offset through a sequence of char-indexed
/// atoms (such as `OpenedResult::cursor_atoms` or `diff_to_char_atoms`).
pub fn transform_char_offset(mut offset: usize, atoms: &[Atom]) -> usize {
    for atom in atoms {
        let len = atom.char_len();
        if len == 0 {
            continue;
        }
        match atom.kind {
            AtomKind::Insert => {
                if atom.position <= offset {
                    offset += len;
                }
            }
            AtomKind::Delete => {
                let end = atom.position + len;
                if offset >= end {
                    offset -= len;
                } else if offset > atom.position {
                    offset = atom.position;
                }
            }
        }
    }
    offset
}

fn byte_slice(s: &str, start: usize, end: usize) -> String {
    let lo = floor_char_boundary(s, start);
    let hi = ceil_char_boundary(s, end).max(lo);
    s[lo..hi].to_string()
}

/// Operational transform of concurrent UTF-8 byte-indexed atoms `(a, b)`
/// generated from the same document state. Returns `(a', b')` such that:
/// `apply_atoms(&apply_atoms(doc, &[a]), &b') == apply_atoms(&apply_atoms(doc, &[b]), &a')`.
/// When both insert at the exact same position, `a_wins` places `a` before `b`.
pub fn transform_atom_pair(a: &Atom, b: &Atom, a_wins: bool) -> (Vec<Atom>, Vec<Atom>) {
    let al = a.byte_len();
    let bl = b.byte_len();
    if al == 0 {
        return (Vec::new(), vec![b.clone()]);
    }
    if bl == 0 {
        return (vec![a.clone()], Vec::new());
    }

    match (a.kind, b.kind) {
        (AtomKind::Insert, AtomKind::Insert) => {
            if a.position < b.position || (a.position == b.position && a_wins) {
                (
                    vec![a.clone()],
                    vec![Atom::insert(b.position + al, b.contents.clone())],
                )
            } else {
                (
                    vec![Atom::insert(a.position + bl, a.contents.clone())],
                    vec![b.clone()],
                )
            }
        }
        (AtomKind::Insert, AtomKind::Delete) => {
            let b_end = b.position + bl;
            if a.position <= b.position {
                (
                    vec![a.clone()],
                    vec![Atom::delete(b.position + al, b.contents.clone())],
                )
            } else if a.position >= b_end {
                (
                    vec![Atom::insert(a.position - bl, a.contents.clone())],
                    vec![b.clone()],
                )
            } else {
                // Insert falls strictly inside Delete range: split Delete around Insert.
                let split = a.position - b.position;
                let left = byte_slice(&b.contents, 0, split);
                let right = byte_slice(&b.contents, split, bl);
                let mut b_prime = Vec::new();
                if !left.is_empty() {
                    b_prime.push(Atom::delete(b.position, left));
                }
                if !right.is_empty() {
                    // After deleting `left` at b.position, `a` sits at b.position..b.position+al,
                    // so `right` begins at b.position + al.
                    b_prime.push(Atom::delete(b.position + al, right));
                }
                (vec![Atom::insert(b.position, a.contents.clone())], b_prime)
            }
        }
        (AtomKind::Delete, AtomKind::Insert) => {
            let (b_prime, a_prime) = transform_atom_pair(b, a, !a_wins);
            (a_prime, b_prime)
        }
        (AtomKind::Delete, AtomKind::Delete) => {
            let a_start = a.position;
            let a_end = a.position + al;
            let b_start = b.position;
            let b_end = b.position + bl;

            if a_end <= b_start {
                (
                    vec![a.clone()],
                    vec![Atom::delete(b_start - al, b.contents.clone())],
                )
            } else if b_end <= a_start {
                (
                    vec![Atom::delete(a_start - bl, a.contents.clone())],
                    vec![b.clone()],
                )
            } else {
                // Overlapping deletes: remove overlap from both sides.
                let ov_start = a_start.max(b_start);
                let ov_end = a_end.min(b_end);
                let mut a_prime = Vec::new();
                let mut b_prime = Vec::new();

                if a_start < ov_start {
                    let pre = byte_slice(&a.contents, 0, ov_start - a_start);
                    if !pre.is_empty() {
                        a_prime.push(Atom::delete(a_start, pre));
                    }
                }
                if a_end > ov_end {
                    let post = byte_slice(&a.contents, ov_end - a_start, al);
                    if !post.is_empty() {
                        a_prime.push(Atom::delete(b_start.min(a_start), post));
                    }
                }

                if b_start < ov_start {
                    let pre = byte_slice(&b.contents, 0, ov_start - b_start);
                    if !pre.is_empty() {
                        b_prime.push(Atom::delete(b_start, pre));
                    }
                }
                if b_end > ov_end {
                    let post = byte_slice(&b.contents, ov_end - b_start, bl);
                    if !post.is_empty() {
                        b_prime.push(Atom::delete(a_start.min(b_start), post));
                    }
                }
                (a_prime, b_prime)
            }
        }
    }
}

/// Transforms a single atom `a` sequentially against a list `b_seq`.
fn transform_atom_vs_list(a: &Atom, b_seq: &[Atom], a_wins: bool) -> (Vec<Atom>, Vec<Atom>) {
    let mut a_cur = vec![a.clone()];
    let mut b_out = Vec::with_capacity(b_seq.len());
    for b in b_seq {
        let mut b_cur = vec![b.clone()];
        let mut a_next = Vec::with_capacity(a_cur.len());
        for ai in &a_cur {
            if b_cur.is_empty() {
                a_next.push(ai.clone());
            } else if b_cur.len() == 1 {
                let (ap, bp) = transform_atom_pair(ai, &b_cur[0], a_wins);
                a_next.extend(ap);
                b_cur = bp;
            } else {
                // `b_cur` split into multiple Delete pieces; thread `ai` sequentially
                // through each piece without reusing an untransformed `b`.
                let (ap, bp) = transform_atom_vs_list(ai, &b_cur, a_wins);
                a_next.extend(ap);
                b_cur = bp;
            }
        }
        a_cur = a_next;
        b_out.extend(b_cur);
    }
    (a_cur, b_out)
}

/// Transforms two sequential UTF-8 byte-indexed atom lists `(a_list, b_list)`
/// generated from the same base document state.
pub fn transform_lists(a_list: &[Atom], b_list: &[Atom], a_wins: bool) -> (Vec<Atom>, Vec<Atom>) {
    let mut b_cur: Vec<Atom> = b_list.to_vec();
    let mut a_out: Vec<Atom> = Vec::with_capacity(a_list.len());

    for a in a_list {
        let (ap, bp) = transform_atom_vs_list(a, &b_cur, a_wins);
        a_out.extend(ap);
        b_cur = bp;
    }

    (a_out, b_cur)
}

/// Lifecycle state of a single script's `LiveScriptingService` Jupiter OT session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtSessionState {
    /// `BeginEdit(session_id, script_guid)` was sent; awaiting `OpenedWithSource`.
    /// Edits are buffered locally and never sent as `SendOperation` or `SendAtomicOperation`.
    Joining,
    /// Server acknowledged `BeginEdit` via `OpenedWithSource`; live OT `SendOperation` is active.
    Open,
    /// Server ended the session via `KickFromEdit`/`FailedToOpen` (or an atomic commit
    /// is still draining before `BeginEdit`); awaiting backoff/drain before sending a fresh
    /// `BeginEdit` with a new `session_id`.
    Reopening,
}

/// Outcome of `JupiterClient::on_opened_with_rebase` when `OpenedWithSource` arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedResult {
    /// Authoritative merged document text after reconciling any pre-open local edits.
    pub text: String,
    /// Atoms transforming the local editor's pre-open text into `text`, used to
    /// shift the local caret/selection without scrambling.
    pub cursor_atoms: Vec<Atom>,
    /// If local edits were buffered while `Joining`/`Reopening`, the initial
    /// `SendOperation` to transmit immediately on the newly opened OT session.
    pub pending_op: Option<JupiterOp>,
    /// Whether `text` differs from what the local editor already displayed.
    pub editor_text_changed: bool,
}

/// Performs a 3-way operational transform merge of concurrent local (`base -> local_text`)
/// and server (`base -> server_text`) edits. Server wins same-position insert tiebreaks.
/// Returns `(merged_text, cursor_atoms)` where `cursor_atoms` transforms char offsets from
/// `local_text` into `merged_text`.
pub fn rebase_concurrent_edit(base: &str, local_text: &str, server_text: &str) -> (String, Vec<Atom>) {
    if server_text == base {
        return (local_text.to_string(), Vec::new());
    }
    if local_text == server_text {
        return (server_text.to_string(), Vec::new());
    }
    if local_text == base {
        let remote_atoms = diff_to_char_atoms(base, server_text);
        return (server_text.to_string(), remote_atoms);
    }
    let local_atoms = diff_to_atoms(base, local_text);
    let remote_atoms = diff_to_atoms(base, server_text);
    let (local_prime, remote_prime) = transform_lists(&local_atoms, &remote_atoms, false);
    let merged = apply_atoms(server_text, &local_prime);
    let cursor_atoms = if merged == local_text {
        Vec::new()
    } else {
        atoms_byte_to_char(local_text, &remote_prime)
    };
    (merged, cursor_atoms)
}

/// Client-side Jupiter OT session for one open live-editing script document.
#[derive(Clone, Debug)]
pub struct JupiterClient {
    pub session_id: i32,
    pub script_guid: String,
    pub state: OtSessionState,
    /// Current local document text while `Open`, or the last server baseline while `Joining`/`Reopening`.
    pub text: String,
    /// Last server-acknowledged document text. Maintains the invariant
    /// `self.text == apply_atoms(&self.server_text, all_outgoing_atoms)` while `Open`.
    pub server_text: String,
    /// Latest local text typed while `Joining` or `Reopening` (before `OpenedWithSource`).
    pub pending_local_text: Option<String>,
    /// Intermediate snapshots of our own unacknowledged outgoing ops preserved across
    /// `on_kicked` so re-entry recognizes whether the server kept none, some, or all of
    /// our pre-kick edits without duplicating text.
    candidate_bases: Vec<String>,
    /// Consecutive `KickFromEdit` / `FailedToOpen` failures (reset to 0 on `OpenedWithSource`).
    pub retry_count: u32,
    pub local_ts: u64,
    pub remote_ts: u64,
    pub outgoing: Vec<JupiterOp>,
}

impl JupiterClient {
    pub fn new(session_id: i32, script_guid: String) -> Self {
        Self::new_joining(session_id, script_guid, String::new())
    }

    pub fn new_joining(session_id: i32, script_guid: String, base_text: String) -> Self {
        Self {
            session_id,
            script_guid,
            state: OtSessionState::Joining,
            text: base_text.clone(),
            server_text: base_text,
            pending_local_text: None,
            candidate_bases: Vec::new(),
            retry_count: 0,
            local_ts: 0,
            remote_ts: 0,
            outgoing: Vec::new(),
        }
    }

    /// Creates a placeholder session in `Reopening` state (e.g. while waiting for an
    /// already in-flight atomic commit to finish before sending `BeginEdit`).
    pub fn new_waiting_to_join(
        script_guid: String,
        base_text: String,
        local_text: Option<String>,
    ) -> Self {
        let pending = local_text.filter(|t| t != &base_text);
        Self {
            session_id: 0,
            script_guid,
            state: OtSessionState::Reopening,
            text: base_text.clone(),
            server_text: base_text,
            pending_local_text: pending,
            candidate_bases: Vec::new(),
            retry_count: 0,
            local_ts: 0,
            remote_ts: 0,
            outgoing: Vec::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.state == OtSessionState::Open
    }

    pub fn is_joining(&self) -> bool {
        self.state == OtSessionState::Joining
    }

    pub fn is_reopening(&self) -> bool {
        self.state == OtSessionState::Reopening
    }

    /// Returns the text currently owned by the local editor for this session.
    pub fn effective_local_text(&self) -> &str {
        match self.state {
            OtSessionState::Open => &self.text,
            OtSessionState::Joining | OtSessionState::Reopening => {
                self.pending_local_text.as_deref().unwrap_or(&self.text)
            }
        }
    }

    /// True if there are local edits that have not yet been acknowledged by the server.
    pub fn has_unconfirmed_edits(&self) -> bool {
        !self.outgoing.is_empty()
            || self
                .pending_local_text
                .as_deref()
                .is_some_and(|p| p != self.server_text)
    }

    /// Buffers a local edit made while `Joining` or `Reopening`.
    pub fn buffer_local_edit(&mut self, new_text: &str) {
        if new_text == self.text && self.pending_local_text.is_none() {
            return;
        }
        self.pending_local_text = Some(new_text.to_string());
    }

    /// Exponential retry backoff in milliseconds after `KickFromEdit` / `FailedToOpen`.
    pub fn retry_backoff_ms(retry_count: u32) -> u64 {
        match retry_count {
            0 => 0,
            1 => 250,
            2 => 500,
            3 => 1_000,
            4 => 2_000,
            _ => 4_000,
        }
    }

    /// Server acknowledged `BeginEdit` with `OpenedWithSource(id, source)`.
    /// Resets session state cleanly when no pre-open local edits need rebasing.
    pub fn on_opened(&mut self, source: String) {
        self.state = OtSessionState::Open;
        self.text = source.clone();
        self.server_text = source;
        self.pending_local_text = None;
        self.candidate_bases.clear();
        self.retry_count = 0;
        self.local_ts = 0;
        self.remote_ts = 0;
        self.outgoing.clear();
    }

    /// Server acknowledged `BeginEdit` with `OpenedWithSource(id, server_source)`.
    /// Reconciles any local edits buffered while `Joining` or `Reopening` without
    /// clobbering user typing, scrambling the cursor, or duplicating already-applied
    /// pre-kick ops.
    pub fn on_opened_with_rebase(&mut self, server_source: String) -> OpenedResult {
        let base = self.server_text.clone();
        let prev_displayed = self.effective_local_text().to_string();
        let pending = self.pending_local_text.take();
        let candidate_bases = std::mem::take(&mut self.candidate_bases);

        self.state = OtSessionState::Open;
        self.text = server_source.clone();
        self.server_text = server_source.clone();
        self.retry_count = 0;
        self.local_ts = 0;
        self.remote_ts = 0;
        self.outgoing.clear();

        let Some(local_text) = pending else {
            let editor_text_changed = server_source != prev_displayed;
            let cursor_atoms = if editor_text_changed {
                diff_to_char_atoms(&prev_displayed, &server_source)
            } else {
                Vec::new()
            };
            return OpenedResult {
                text: server_source,
                cursor_atoms,
                pending_op: None,
                editor_text_changed,
            };
        };

        if local_text == server_source {
            return OpenedResult {
                text: server_source,
                cursor_atoms: Vec::new(),
                pending_op: None,
                editor_text_changed: false,
            };
        }

        // If `server_source` matches our pre-join baseline OR any unacked snapshot from
        // before a kick, no remote peer diverged — simply emit the remaining delta so
        // pre-kick edits are never duplicated and the user's caret stays completely still.
        let matches_known_local_snapshot =
            server_source == base || candidate_bases.iter().any(|b| b == &server_source);
        if matches_known_local_snapshot {
            let pending_op = self.local_edit(&local_text);
            return OpenedResult {
                text: local_text,
                cursor_atoms: Vec::new(),
                pending_op,
                editor_text_changed: false,
            };
        }

        // A peer concurrently modified the script while we were joining/reopening.
        // 3-way OT merge against `base` (server wins tiebreaks).
        let (merged, cursor_atoms) = rebase_concurrent_edit(&base, &local_text, &server_source);
        let pending_op = self.local_edit(&merged);
        let editor_text_changed = merged != local_text;
        OpenedResult {
            text: merged,
            cursor_atoms,
            pending_op,
            editor_text_changed,
        }
    }

    /// Transitions the session into `Reopening` after `KickFromEdit`, `FailedToOpen`,
    /// or a transport send failure. Preserves all local text and intermediate unacked
    /// snapshots so re-entry never drops or duplicates keystrokes.
    pub fn on_kicked(&mut self, current_local_text: Option<&str>) {
        let mut bases = Vec::with_capacity(self.outgoing.len() + 2);
        bases.push(self.server_text.clone());
        let mut snap = self.server_text.clone();
        for op in &self.outgoing {
            snap = apply_atoms(&snap, &op.atoms);
            if bases.last().is_none_or(|last| last != &snap) {
                bases.push(snap.clone());
            }
        }
        // Carry forward any previous candidate bases if kicked repeatedly before opening.
        for prev in std::mem::take(&mut self.candidate_bases) {
            if !bases.iter().any(|b| b == &prev) {
                bases.push(prev);
            }
        }

        let local_text = current_local_text
            .map(str::to_string)
            .unwrap_or_else(|| self.effective_local_text().to_string());

        self.state = OtSessionState::Reopening;
        self.retry_count = self.retry_count.saturating_add(1);
        self.text = self.server_text.clone();
        self.pending_local_text = if local_text != self.server_text {
            Some(local_text)
        } else {
            None
        };
        self.candidate_bases = bases;
        self.local_ts = 0;
        self.remote_ts = 0;
        self.outgoing.clear();
    }

    /// Updates the known server baseline while `Joining`/`Reopening` (for example, when an
    /// already in-flight `SendAtomicOperation` is confirmed before `BeginEdit` completes).
    pub fn advance_confirmed_server_text(&mut self, server_source: String) {
        if self.is_open() {
            return;
        }
        if !self.candidate_bases.iter().any(|b| b == &self.server_text) {
            self.candidate_bases.push(self.server_text.clone());
        }
        if !self.candidate_bases.iter().any(|b| b == &server_source) {
            self.candidate_bases.push(server_source.clone());
        }
        self.server_text = server_source.clone();
        self.text = server_source;
        if self.pending_local_text.as_deref() == Some(self.server_text.as_str()) {
            self.pending_local_text = None;
        }
    }

    /// Transitions `Reopening -> Joining` with a newly allocated `session_id`,
    /// preserving `server_text`, `candidate_bases`, `pending_local_text`, and `retry_count`.
    pub fn begin_rejoin(&mut self, new_session_id: i32) {
        self.session_id = new_session_id;
        self.state = OtSessionState::Joining;
        self.local_ts = 0;
        self.remote_ts = 0;
        self.outgoing.clear();
    }

    /// Records a local edit to `new_text` and returns the `JupiterOp` to transmit
    /// via `LiveScriptingService.SendOperation`, or `None` if text is unchanged or
    /// the session is not yet `Open`.
    pub fn local_edit(&mut self, new_text: &str) -> Option<JupiterOp> {
        if !self.is_open() {
            return None;
        }
        let atoms = diff_to_atoms(&self.text, new_text);
        if atoms.is_empty() {
            return None;
        }
        self.text = new_text.to_string();
        let op = JupiterOp {
            atoms,
            timestamps: Timestamps {
                local: self.local_ts,
                remote: self.remote_ts,
            },
        };
        self.local_ts += 1;
        self.outgoing.push(op.clone());
        Some(op)
    }

    /// Integrates a remote `SendOperation` from the Team Create server.
    /// Returns `(updated_text, transformed_atoms)` so the editor can adjust the
    /// user's local caret/selection offsets cleanly.
    pub fn receive_remote(&mut self, remote_op: &JupiterOp) -> (String, Vec<Atom>) {
        if !self.is_open() {
            return (self.effective_local_text().to_string(), Vec::new());
        }
        // Advance `server_text` by any local ops newly acknowledged by the server's
        // remote clock, then apply `remote_op` to keep `self.text == apply(server_text, outgoing)`.
        let mut remaining = Vec::with_capacity(self.outgoing.len());
        for op in self.outgoing.drain(..) {
            if op.timestamps.local < remote_op.timestamps.remote {
                self.server_text = apply_atoms(&self.server_text, &op.atoms);
            } else {
                remaining.push(op);
            }
        }
        self.outgoing = remaining;
        self.server_text = apply_atoms(&self.server_text, &remote_op.atoms);

        let mut incoming = remote_op.atoms.clone();
        for queued in &mut self.outgoing {
            // Server wins tiebreaks (`a_wins = false` for local queued op).
            let (local_prime, remote_prime) = transform_lists(&queued.atoms, &incoming, false);
            queued.atoms = local_prime;
            incoming = remote_prime;
        }

        let before_text = self.text.clone();
        self.text = apply_atoms(&self.text, &incoming);
        let cursor_atoms = atoms_byte_to_char(&before_text, &incoming);
        self.remote_ts = self.remote_ts.max(remote_op.timestamps.local.saturating_add(1));
        (self.text.clone(), cursor_atoms)
    }

    pub fn timestamps(&self) -> Timestamps {
        Timestamps {
            local: self.local_ts,
            remote: self.remote_ts,
        }
    }
}

/// One remote collaborator caret/selection span inside a script document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorSpan {
    pub anchor_line: usize,
    pub anchor_col: usize,
    pub pos_line: usize,
    pub pos_col: usize,
}

/// Remote collaborator cursor set matching Studio's `RemoteCursorService` wire format.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserCursors {
    pub owner_user_id: i64,
    pub player_name: String,
    pub cursors: Vec<CursorSpan>,
    /// Wire key is intentionally spelled `"maybeOudated"` to match Studio.
    pub maybe_outdated: bool,
}

/// Encodes a client's cursor/selection update for
/// `RemoteCursorService.UpdateClientRemoteCursorPosition`.
///
/// Wire format uses 0-based line/column indices (`anchorLineIndex`,
/// `anchorCursorIndex`, `positionLineIndex`, `positionCursorIndex`), top-level
/// `"cursors"`, and `"serializedTimestamps"` as a JSON string.
pub fn encode_remote_cursor(cursors: &[CursorSpan], ts: Timestamps) -> String {
    let items: Vec<Value> = cursors
        .iter()
        .map(|c| {
            serde_json::json!({
                "anchorLineIndex": c.anchor_line.saturating_sub(1),
                "anchorCursorIndex": c.anchor_col.saturating_sub(1),
                "positionLineIndex": c.pos_line.saturating_sub(1),
                "positionCursorIndex": c.pos_col.saturating_sub(1),
            })
        })
        .collect();
    let ts_str = serde_json::json!({
        "local": ts.local,
        "remote": ts.remote,
    })
    .to_string();
    serde_json::json!({
        "cursors": items,
        "serializedTimestamps": ts_str,
    })
    .to_string()
}

fn parse_one_user_cursors(obj: &serde_json::Map<String, Value>) -> Option<UserCursors> {
    let owner_user_id = obj
        .get("ownerUserId")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))?;
    let player_name = obj
        .get("playerName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let maybe_outdated = obj
        .get("maybeOudated")
        .or_else(|| obj.get("maybeOutdated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut cursors = Vec::new();
    if let Some(arr) = obj.get("cursors").and_then(Value::as_array) {
        for item in arr {
            let Some(m) = item.as_object() else { continue };
            let to_one_based = |k: &str| -> Option<usize> {
                m.get(k)
                    .and_then(Value::as_i64)
                    .filter(|&v| v >= 0)
                    .map(|v| (v as usize).saturating_add(1))
            };
            let Some(pos_line) = to_one_based("positionLineIndex") else {
                continue;
            };
            let pos_col = to_one_based("positionCursorIndex").unwrap_or(1);
            let anchor_line = to_one_based("anchorLineIndex").unwrap_or(pos_line);
            let anchor_col = to_one_based("anchorCursorIndex").unwrap_or(pos_col);
            cursors.push(CursorSpan {
                anchor_line,
                anchor_col,
                pos_line,
                pos_col,
            });
        }
    }
    Some(UserCursors {
        owner_user_id,
        player_name,
        cursors,
        maybe_outdated,
    })
}

/// Decodes a `RemoteCursorService.BroadcastRemoteCursorPositions` JSON payload.
/// Accepts single-user object, user-id keyed map, or array forms.
pub fn decode_remote_cursors(json: &str) -> Vec<UserCursors> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(uc_val) = root.get("userCursors").or(Some(&root)) else {
        return out;
    };
    match uc_val {
        Value::Object(map) => {
            if let Some(single) = parse_one_user_cursors(map) {
                out.push(single);
            } else {
                for v in map.values() {
                    if let Some(inner) = v.as_object().and_then(parse_one_user_cursors) {
                        out.push(inner);
                    }
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(inner) = v.as_object().and_then(parse_one_user_cursors) {
                    out.push(inner);
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jupiter_op_json_roundtrip() {
        let op = JupiterOp {
            atoms: vec![Atom::delete(3, "old"), Atom::insert(3, "new🦊")],
            timestamps: Timestamps { local: 4, remote: 2 },
        };
        let s = op.to_json();
        let parsed = JupiterOp::from_json(&s).unwrap();
        assert_eq!(parsed, op);
    }

    #[test]
    fn unicode_diff_and_apply() {
        let a = "local s = 'héllo 🦊 world'\n";
        let b = "local s = 'héllo 🚀 世界 world'\n";
        let atoms = diff_to_atoms(a, b);
        assert_eq!(apply_atoms(a, &atoms), b);
    }

    #[test]
    fn two_clients_converge_under_concurrent_edits() {
        let initial = "local x = 10\nprint(x)\n";
        let mut client_a = JupiterClient::new(1, "guid-1".into());
        let mut client_b = JupiterClient::new(2, "guid-1".into());
        client_a.on_opened(initial.into());
        client_b.on_opened(initial.into());

        // Simulated server state for each client link (classic Jupiter 2-party).
        let mut server_doc = initial.to_string();
        let mut srv_a_local = 0u64; // server->A ops
        let mut srv_a_remote = 0u64; // A->server ops processed
        let mut srv_a_out: Vec<JupiterOp> = Vec::new();
        let mut srv_b_local = 0u64;
        let mut srv_b_remote = 0u64;
        let mut srv_b_out: Vec<JupiterOp> = Vec::new();

        // Concurrent edits on both clients before either hears from server.
        let op_a1 = client_a.local_edit("local x = 100\nprint(x)\n").unwrap();
        let op_a2 = client_a.local_edit("local x = 100\nprint(x, 'A')\n").unwrap();
        let op_b1 = client_b.local_edit("local value = 10\nprint(x)\n").unwrap();
        let op_b2 = client_b.local_edit("local value = 10\nwarn(x)\n").unwrap();

        let mut deliver_to_server = |from_a: bool, op: JupiterOp| -> JupiterOp {
            if from_a {
                srv_a_out.retain(|q| q.timestamps.local >= op.timestamps.remote);
                let mut inc = op.atoms.clone();
                for q in &mut srv_a_out {
                    let (qp, ip) = transform_lists(&q.atoms, &inc, true);
                    q.atoms = qp;
                    inc = ip;
                }
                server_doc = apply_atoms(&server_doc, &inc);
                srv_a_remote += 1;
                let fwd = JupiterOp {
                    atoms: inc,
                    timestamps: Timestamps {
                        local: srv_b_local,
                        remote: srv_b_remote,
                    },
                };
                srv_b_local += 1;
                srv_b_out.push(fwd.clone());
                fwd
            } else {
                srv_b_out.retain(|q| q.timestamps.local >= op.timestamps.remote);
                let mut inc = op.atoms.clone();
                for q in &mut srv_b_out {
                    let (qp, ip) = transform_lists(&q.atoms, &inc, true);
                    q.atoms = qp;
                    inc = ip;
                }
                server_doc = apply_atoms(&server_doc, &inc);
                srv_b_remote += 1;
                let fwd = JupiterOp {
                    atoms: inc,
                    timestamps: Timestamps {
                        local: srv_a_local,
                        remote: srv_a_remote,
                    },
                };
                srv_a_local += 1;
                srv_a_out.push(fwd.clone());
                fwd
            }
        };

        let b_gets_1 = deliver_to_server(true, op_a1);
        let a_gets_1 = deliver_to_server(false, op_b1);
        let b_gets_2 = deliver_to_server(true, op_a2);
        let a_gets_2 = deliver_to_server(false, op_b2);

        client_b.receive_remote(&b_gets_1);
        client_a.receive_remote(&a_gets_1);
        client_b.receive_remote(&b_gets_2);
        client_a.receive_remote(&a_gets_2);

        assert_eq!(client_a.text, server_doc);
        assert_eq!(client_b.text, server_doc);
    }

    #[test]
    fn caret_offset_transforms_cleanly() {
        let atoms = vec![Atom::insert(2, "hello"), Atom::delete(0, "ab")];
        // offset 4 -> +5 = 9 -> -2 = 7
        assert_eq!(transform_char_offset(4, &atoms), 7);
    }

    #[test]
    fn remote_cursor_json_roundtrip_preserves_wire_spelling() {
        let span = CursorSpan {
            anchor_line: 10,
            anchor_col: 3,
            pos_line: 10,
            pos_col: 9,
        };
        let c2s = encode_remote_cursor(&[span], Timestamps { local: 1, remote: 2 });
        let v: Value = serde_json::from_str(&c2s).unwrap();
        assert_eq!(v["cursors"][0]["anchorLineIndex"], 9);
        assert_eq!(v["cursors"][0]["anchorCursorIndex"], 2);
        assert_eq!(v["cursors"][0]["positionLineIndex"], 9);
        assert_eq!(v["cursors"][0]["positionCursorIndex"], 8);
        assert!(v["serializedTimestamps"].is_string());

        let s2c = serde_json::json!({
            "userCursors": [{
                "ownerUserId": 42,
                "playerName": "Builder",
                "cursors": [{
                    "anchorLineIndex": 9,
                    "anchorCursorIndex": 2,
                    "positionLineIndex": 9,
                    "positionCursorIndex": 8,
                }],
                "maybeOudated": false,
            }],
            "timestamps": "{\"local\":1,\"remote\":2}"
        })
        .to_string();
        let decoded = decode_remote_cursors(&s2c);
        assert_eq!(
            decoded,
            vec![UserCursors {
                owner_user_id: 42,
                player_name: "Builder".into(),
                cursors: vec![span],
                maybe_outdated: false,
            }]
        );
    }

    #[test]
    fn editing_before_opened_with_source_rebases_without_clobbering_or_moving_caret() {
        let base = "local embeds = {}\n";
        let mut client = JupiterClient::new_joining(1, "guid-npc".into(), base.into());
        assert!(client.is_joining());
        assert!(client.local_edit("local embeds = {}\nif #embeds > 0 then").is_none());

        // User types while BeginEdit is still in flight.
        client.buffer_local_edit("local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)\nend\n");
        assert_eq!(
            client.effective_local_text(),
            "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)\nend\n"
        );

        // Server acknowledges BeginEdit with unchanged base source.
        let opened = client.on_opened_with_rebase(base.into());
        assert!(client.is_open());
        assert!(!opened.editor_text_changed);
        assert!(opened.cursor_atoms.is_empty());
        assert_eq!(
            opened.text,
            "local embeds = {}\nif #embeds > 0 then\n\tprint(embeds)\nend\n"
        );
        let op = opened.pending_op.expect("buffered edit flushed via SendOperation");
        assert_eq!(op.timestamps, Timestamps { local: 0, remote: 0 });
        assert_eq!(apply_atoms(base, &op.atoms), opened.text);
        assert_eq!(client.local_ts, 1);
    }

    #[test]
    fn editing_before_opened_with_source_merges_concurrent_peer_edit_and_shifts_caret() {
        let base = "local a = 1\nlocal b = 2\n";
        let mut client = JupiterClient::new_joining(1, "guid-npc".into(), base.into());
        // Local user appends at the end while BeginEdit is in flight.
        let local_typed = "local a = 1\nlocal b = 2\nif #embeds > 0 then";
        client.buffer_local_edit(local_typed);
        let local_caret = local_typed.chars().count();

        // Peer concurrently inserted a header comment at line 1 before OpenedWithSource.
        let server_src = "-- peer header\nlocal a = 1\nlocal b = 2\n";
        let opened = client.on_opened_with_rebase(server_src.into());
        assert!(opened.editor_text_changed);
        assert_eq!(
            opened.text,
            "-- peer header\nlocal a = 1\nlocal b = 2\nif #embeds > 0 then"
        );
        let shifted_caret = transform_char_offset(local_caret, &opened.cursor_atoms);
        assert_eq!(shifted_caret, opened.text.chars().count());
        let op = opened.pending_op.expect("rebased local delta sent");
        assert_eq!(apply_atoms(server_src, &op.atoms), opened.text);
    }

    #[test]
    fn kick_and_rejoin_recognizes_partially_applied_unacked_ops_without_duplication() {
        let s0 = "local x = 1\n";
        let mut client = JupiterClient::new_joining(1, "guid-npc".into(), s0.into());
        client.on_opened(s0.into());

        // Client sends two rapid ops before server kicks the session.
        let s1 = "local x = 1\nif #embeds > 0 then\n";
        let s2 = "local x = 1\nif #embeds > 0 then\n\tprint(embeds)\n";
        let _op0 = client.local_edit(s1).unwrap();
        let _op1 = client.local_edit(s2).unwrap();

        // Server kicks with "User not in session" after applying op0 (s1) but dropping op1.
        client.on_kicked(Some(s2));
        assert!(client.is_reopening());
        assert_eq!(client.retry_count, 1);

        // User keeps typing during cooldown!
        let s3 = "local x = 1\nif #embeds > 0 then\n\tprint(embeds)\nend\n";
        client.buffer_local_edit(s3);

        // Rejoin with a new session id.
        client.begin_rejoin(2);
        assert!(client.is_joining());
        assert_eq!(client.session_id, 2);

        // Server opens session 2 with s1 (op0 was kept, op1 was dropped).
        let opened = client.on_opened_with_rebase(s1.into());
        assert!(client.is_open());
        assert_eq!(client.retry_count, 0);
        assert_eq!(opened.text, s3);
        assert!(!opened.editor_text_changed);
        assert!(opened.cursor_atoms.is_empty());
        let op = opened.pending_op.expect("remaining delta after s1 sent");
        assert_eq!(apply_atoms(s1, &op.atoms), s3);
    }

    #[test]
    fn diff_and_ot_use_utf8_byte_offsets_and_preserve_char_cursor_with_unicode() {
        // Multi-byte emoji (4 bytes) and accented char (2 bytes) before the edit.
        let base = "-- 🦊 café\nlocal x = 1\n";
        let edited = "-- 🦊 café\nlocal x = 2\n";
        let atoms = diff_to_atoms(base, edited);
        let expected_byte_pos = base.find('1').unwrap();
        assert_ne!(
            expected_byte_pos,
            base[..expected_byte_pos].chars().count(),
            "byte offset must differ from char offset"
        );
        assert_eq!(
            atoms,
            vec![
                Atom::delete(expected_byte_pos, "1"),
                Atom::insert(expected_byte_pos, "2"),
            ]
        );
        assert_eq!(apply_atoms(base, &atoms), edited);

        // Replacing one 4-byte emoji with another must never split UTF-8 bytes.
        let e_atoms = diff_to_atoms("a🦊b", "a🚀b");
        assert_eq!(e_atoms, vec![Atom::delete(1, "🦊"), Atom::insert(1, "🚀")]);
        assert_eq!(apply_atoms("a🦊b", &e_atoms), "a🚀b");

        // Concurrent edits on a Unicode script converge and shift char caret cleanly.
        let mut client = JupiterClient::new_joining(1, "guid-uni".into(), base.into());
        client.on_opened(base.into());
        let local_op = client.local_edit(edited).unwrap();
        assert_eq!(local_op.atoms[0].position, expected_byte_pos);

        // Peer concurrently inserts a 4-byte emoji header at byte 0.
        let remote_op = JupiterOp {
            atoms: vec![Atom::insert(0, "-- 🚀\n")],
            timestamps: Timestamps { local: 0, remote: 0 },
        };
        let local_caret_chars = edited.chars().count();
        let (merged, cursor_atoms) = client.receive_remote(&remote_op);
        assert_eq!(merged, "-- 🚀\n-- 🦊 café\nlocal x = 2\n");
        let shifted = transform_char_offset(local_caret_chars, &cursor_atoms);
        assert_eq!(shifted, merged.chars().count());
    }

    #[test]
    fn transform_lists_converges_when_insert_splits_concurrent_delete() {
        // Peer A deletes a span and inserts a replacement; Peer B inserts twice inside that span.
        let doc = "0123456789";
        let a_list = vec![Atom::delete(2, "234567"), Atom::insert(2, "X")];
        let b_list = vec![Atom::insert(4, "AA"), Atom::insert(8, "BB")];
        let (a_prime, b_prime) = transform_lists(&a_list, &b_list, false);
        let ab = apply_atoms(&apply_atoms(doc, &a_list), &b_prime);
        let ba = apply_atoms(&apply_atoms(doc, &b_list), &a_prime);
        assert_eq!(ab, ba, "TP1 convergence failed: ab={ab:?} vs ba={ba:?}");

        // Symmetric check with a_wins = true and Unicode contents.
        let udoc = "αβγδεζηθ";
        let ua = vec![Atom::delete(2, "βγδε"), Atom::insert(2, "🦊")];
        let ub = vec![Atom::insert(4, "🚀"), Atom::insert(10, "✨")];
        let (ua_p, ub_p) = transform_lists(&ua, &ub, true);
        let uab = apply_atoms(&apply_atoms(udoc, &ua), &ub_p);
        let uba = apply_atoms(&apply_atoms(udoc, &ub), &ua_p);
        assert_eq!(uab, uba, "Unicode TP1 convergence failed: uab={uab:?} vs uba={uba:?}");
    }

    #[test]
    fn receive_remote_does_not_overshoot_remote_ts_on_duplicate_timestamp() {
        let mut client = JupiterClient::new(1, "guid-dup".into());
        client.on_opened("abc".into());
        let op0 = JupiterOp {
            atoms: Vec::new(),
            timestamps: Timestamps { local: 0, remote: 0 },
        };
        client.receive_remote(&op0);
        assert_eq!(client.remote_ts, 1);
        // Replayed / duplicate local=0 message must not advance remote_ts to 2.
        client.receive_remote(&op0);
        assert_eq!(client.remote_ts, 1);
    }
}
