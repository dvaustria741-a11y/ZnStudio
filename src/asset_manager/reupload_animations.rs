//! Batch re-upload / migrate animations referenced in the current place or
//! selection.
//!
//! Scans `Animation.AnimationId` / `AnimationContent` properties (and optionally `rbxassetid://` /
//! `roblox.com/asset/?id=` URIs inside Luau scripts), downloads each accessible
//! animation from Roblox, validates that the payload is an `AnimationClip`
//! (`KeyframeSequence` or `CurveAnimation`), re-uploads it to the chosen owner
//! (`My Inventory` or a Roblox Group), caches the uploaded bytes locally for
//! immediate playback, and rewrites all matching references in a single Undo
//! step.
//!
//! Works across Desktop, Web (`wasm32`), and Mobile UIs.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use rustc_hash::FxHashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::Sender;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rbx_dom_weak::types::{Content, ContentId, Ref, Variant};
use rbx_dom_weak::{ustr, Ustr};
use rustudio_account::cloud::{AssetUploadRequest, CloudApi, Endpoints};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_core::assets::AssetRef;
use rustudio_core::doc::{self, Document};
use rustudio_engine::theme;

use crate::app::Editor;
use super::{contains_ascii_ci, id_contains_str, AssetKind};

#[cfg(not(target_arch = "wasm32"))]
const REUPLOAD_CONCURRENCY: usize = 3;
const MAX_ANIM_BYTES: usize = 16 * 1024 * 1024;
const MAX_DISPLAY_NAME_LEN: usize = 50;

const SIDEBAR_WIDTH: f32 = 192.0;
const ENTRY_HEIGHT: f32 = 38.0;
const FOOTER_HEIGHT: f32 = 52.0;
const LABEL_COL_WIDTH: f32 = 166.0;
const STUDIO_BLUE: Color32 = Color32::from_rgb(0, 162, 255);
const STUDIO_BLUE_HOVER: Color32 = Color32::from_rgb(38, 178, 255);
const STUDIO_GREEN: Color32 = Color32::from_rgb(52, 199, 89);
const ANIM_GREEN: Color32 = Color32::from_rgb(95, 208, 128);

/// Temp-data key (`Vec<egui::Rect>`) storing non-scrollable dialog chrome rects
/// (top tab bar / sidebar + sticky footer) so mobile `TouchScroll` passes taps
/// directly to buttons without buffering.
pub const REUPLOAD_NO_SCROLL_RECTS_KEY: &str = "reupload_anims_no_scroll_rects";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
enum DialogTab {
    #[default]
    Animations,
    Options,
    Results,
}

impl DialogTab {
    const ALL: [DialogTab; 3] = [DialogTab::Animations, DialogTab::Options, DialogTab::Results];

    fn label(self) -> &'static str {
        match self {
            DialogTab::Animations => "Animations",
            DialogTab::Options => "Options",
            DialogTab::Results => "Results",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            DialogTab::Animations => "run",
            DialogTab::Options => "settings",
            DialogTab::Results => "terminal",
        }
    }
}

/// What subset of the place to scan for animation references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScanScope {
    WholePlace,
    Selection { roots: Vec<Ref>, label: String },
}

impl ScanScope {
    fn subtitle(&self) -> String {
        match self {
            Self::WholePlace => "Entire Place".into(),
            Self::Selection { label, .. } => format!("Selection: {label}"),
        }
    }
}

/// A single `AnimationId` / `AnimationContent` property occurrence on an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnimPropRef {
    pub(crate) inst: Ref,
    pub(crate) prop: Ustr,
    pub(crate) original: String,
}

/// Aggregated occurrences of an asset ID inside one Luau script's `.Source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptRef {
    pub(crate) inst: Ref,
    pub(crate) script_name: String,
    pub(crate) count: usize,
}

/// Live state for one unique source animation ID in the modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItemStatus {
    Pending,
    Downloading,
    Uploading,
    Uploaded { new_id: u64, reused: bool },
    Skipped(String),
    Failed(String),
}

/// One deduplicated animation asset candidate discovered in the scan scope.
#[derive(Debug, Clone)]
pub(crate) struct AnimCandidate {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) instance_refs: Vec<AnimPropRef>,
    pub(crate) script_refs: Vec<ScriptRef>,
    pub(crate) selected: bool,
    pub(crate) status: ItemStatus,
}

impl AnimCandidate {
    fn unique_instance_count(&self) -> usize {
        let mut seen = HashSet::with_capacity(self.instance_refs.len());
        for pref in &self.instance_refs {
            seen.insert(pref.inst);
        }
        seen.len()
    }

    fn script_occurrence_count(&self) -> usize {
        self.script_refs.iter().map(|s| s.count).sum()
    }

    fn is_script_only(&self) -> bool {
        self.instance_refs.is_empty() && !self.script_refs.is_empty()
    }
}

/// Outcome of processing a single animation candidate on a background worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItemOutcome {
    Uploaded {
        new_id: u64,
        reused: bool,
        display_name: String,
    },
    Skipped(String),
    Failed(String),
}

#[derive(Debug)]
enum BatchEvent {
    Downloading(usize),
    Uploading(usize),
    Done { idx: usize, outcome: ItemOutcome },
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DocStamp {
    doc_id: u64,
    revision: u64,
    account: u64,
}

impl DocStamp {
    fn matches(&self, doc: &Document, account: Option<u64>) -> bool {
        self.doc_id == doc.id && self.revision == doc.place_revision && Some(self.account) == account
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ApplySummary {
    pub(crate) prop_updates: usize,
    pub(crate) script_updates: usize,
    pub(crate) script_occurrences: usize,
    pub(crate) modified_scripts: Vec<(Ref, String)>,
}

impl ApplySummary {
    fn total_refs(&self) -> usize {
        self.prop_updates + self.script_occurrences
    }
}

/// Persistent session state owned by `AssetManager`.
#[derive(Default)]
pub(super) struct ReuploadState {
    /// Session dedupe cache: `(account_id, target_group, old_id) -> new_id`.
    /// Prevents duplicate uploads on Roblox if the user cancels/retries or
    /// re-runs on overlapping selections.
    known: HashMap<(u64, Option<u64>, u64), u64>,
    modal: Option<ReuploadModal>,
}

impl ReuploadState {
    pub(super) fn clear_session(&mut self) {
        self.known.clear();
    }
}

enum Phase {
    Review,
    Running {
        rx: Receiver<BatchEvent>,
        cancel: Arc<AtomicBool>,
        cancelling: bool,
        total: usize,
        completed: usize,
        /// Indices into `candidates` that were included in this batch.
        batch_indices: Vec<usize>,
    },
    Done {
        cancelled: bool,
        applied: ApplySummary,
        mapping: Vec<(u64, u64, String)>,
    },
}

struct ReuploadModal {
    stamp: DocStamp,
    scope: ScanScope,
    include_scripts: bool,
    group_id: Option<u64>,
    candidates: Vec<AnimCandidate>,
    phase: Phase,
    tab: DialogTab,
    query: String,
    copied_mapping: bool,
}

/// Error returned when validating downloaded animation bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExtractError {
    NotAnAnimation(String),
    Invalid(String),
}

// ---------------------------------------------------------------------------
// Scanning & ID parsing
// ---------------------------------------------------------------------------

/// Parses an explicit Roblox asset URI prefix at the start of `s`, returning
/// `(prefix_len, asset_id, total_match_len)` when valid.
fn match_asset_uri_at(s: &str) -> Option<(usize, u64, usize)> {
    const PREFIXES: &[&str] = &[
        "rbxassetid://",
        "https://www.roblox.com/asset/?id=",
        "http://www.roblox.com/asset/?id=",
        "https://www.roblox.com/asset?id=",
        "http://www.roblox.com/asset?id=",
        "https://roblox.com/asset/?id=",
        "http://roblox.com/asset/?id=",
    ];
    for &prefix in PREFIXES {
        let Some(head) = s.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let rest = &s[prefix.len()..];
        let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len == 0 {
            return None;
        }
        let id = rest[..digit_len].parse::<u64>().ok()?;
        if id == 0 {
            return None;
        }
        return Some((prefix.len(), id, prefix.len() + digit_len));
    }
    None
}

/// Extracts an animation asset ID from an `AnimationId` property value.
/// Accepts `rbxassetid://<id>`, `roblox.com/asset/?id=<id>`, and bare positive
/// integers (common on `Animation.AnimationId`).
pub(crate) fn parse_anim_prop_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().ok().filter(|&id| id > 0);
    }
    if let Some((_, id, total)) = match_asset_uri_at(trimmed) {
        if total == trimmed.len() {
            return Some(id);
        }
    }
    crate::anim_editor::publish::parse_animation_asset_id(trimmed)
}

/// Finds all explicit asset URIs in `source`, returning `(byte_start, prefix_len, id, total_len)`.
fn find_script_asset_uris(source: &str) -> Vec<(usize, usize, u64, usize)> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // Fast pre-filter: every prefix starts with 'r'/'R' or 'h'/'H'.
        if matches!(b, b'r' | b'R' | b'h' | b'H') && source.is_char_boundary(i) {
            // Avoid matching inside a longer identifier like `my_rbxassetid://`.
            let prev_ident = i > 0 && {
                let p = bytes[i - 1];
                p.is_ascii_alphanumeric() || p == b'_'
            };
            if !prev_ident {
                if let Some((plen, id, total)) = match_asset_uri_at(&source[i..]) {
                    // Reject versioned URLs (`&version=...`) or malformed trailing alphanumeric junk.
                    let after = source.get(i + total..).unwrap_or("");
                    let versioned = after.starts_with("?version=") || after.starts_with("&version=");
                    if !versioned {
                        out.push((i, plen, id, total));
                        i += total;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Tries to infer a friendly identifier right before a script URI match, e.g.
/// `Slash1 = "rbxassetid://123"` -> `Some("Slash1")`.
fn infer_script_key_name(source: &str, match_start: usize) -> Option<String> {
    let before = &source[..match_start];
    let line_start = before.rfind('\n').map(|p| p + 1).unwrap_or(0);
    let line = before[line_start..].trim_end();
    // Strip opening quote / parenthesis / `=` / `:` from the right.
    let line = line.trim_end_matches(|c: char| matches!(c, '"' | '\'' | '(' | ' ' | '\t'));
    let eq = line.rfind('=').or_else(|| line.rfind(':'))?;
    let lhs = line[..eq].trim();
    // Handle `["HeavySlash"]` or `['HeavySlash']`
    if let Some(inner) = lhs.strip_suffix(']') {
        if let Some(open) = inner.rfind('[') {
            let key = inner[open + 1..].trim().trim_matches(|c| c == '"' || c == '\'');
            if !key.is_empty() && key.len() <= 36 {
                return Some(key.to_string());
            }
        }
    }
    // Handle `local Slash1` or `Anims.Slash1`
    let ident: String = lhs
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let lower = ident.to_ascii_lowercase();
    if ident.is_empty()
        || ident.len() > 36
        || matches!(
            lower.as_str(),
            "animationid" | "id" | "local" | "return" | "value" | "anim" | "animation"
        )
    {
        None
    } else {
        Some(ident)
    }
}

/// Scans `doc` within `scope` for deduplicated animation asset IDs using a
/// streaming DFS stack (no intermediate 500k-ref `Vec`/`HashSet` allocations).
pub(crate) fn scan_animations(
    doc: &Document,
    scope: &ScanScope,
    include_scripts: bool,
) -> Vec<AnimCandidate> {
    struct Acc {
        best_name: Option<String>,
        fallback_name: Option<String>,
        instance_refs: Vec<AnimPropRef>,
        script_counts: HashMap<Ref, (String, usize)>,
    }

    let mut stack: Vec<Ref> = match scope {
        ScanScope::WholePlace => {
            let root_ref = doc.dom.root_ref();
            doc.dom
                .get_by_ref(root_ref)
                .map(|root| {
                    root.children()
                        .iter()
                        .rev()
                        .copied()
                        .filter(|&c| {
                            doc.dom.get_by_ref(c).is_some_and(|i| {
                                !doc::UNSAVED_SERVICES.contains(&i.class.as_str())
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        ScanScope::Selection { roots, .. } => doc.top_level(roots).into_iter().rev().collect(),
    };

    let anim_content_key = ustr("AnimationContent");
    let anim_id_key = ustr("AnimationId");
    let source_key = ustr("Source");
    let mut map: FxHashMap<u64, Acc> = FxHashMap::default();
    let record_prop = |map: &mut FxHashMap<u64, Acc>, doc: &Document, inst: &rbx_dom_weak::Instance, r: Ref, prop: Ustr, val: &Variant| {
        let raw_str = match val {
            Variant::Content(c) => c.as_uri(),
            Variant::ContentId(c) => Some(c.as_str()),
            Variant::String(s) => Some(s.as_str()),
            _ => None,
        };
        let Some(raw) = raw_str else { return };
        let Some(id) = parse_anim_prop_id(raw) else {
            return;
        };
        let entry = map.entry(id).or_insert_with(|| Acc {
            best_name: None,
            fallback_name: None,
            instance_refs: Vec::new(),
            script_counts: HashMap::new(),
        });
        let trimmed = inst.name.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("Animation")
            && !trimmed.eq_ignore_ascii_case("AnimationPlayer")
        {
            entry.best_name.get_or_insert_with(|| trimmed.to_string());
        } else if !trimmed.is_empty() {
            // If the Animation itself is just named "Animation", use parent's name if helpful.
            let parent_name = doc
                .dom
                .get_by_ref(inst.parent())
                .map(|p| p.name.trim())
                .filter(|n| !n.is_empty() && !matches!(*n, "Workspace" | "ReplicatedStorage" | "ServerStorage" | "StarterPlayer" | "DataModel"));
            if let Some(pn) = parent_name {
                entry
                    .fallback_name
                    .get_or_insert_with(|| format!("{pn} · {trimmed}"));
            } else {
                entry.fallback_name.get_or_insert_with(|| trimmed.to_string());
            }
        }
        entry.instance_refs.push(AnimPropRef {
            inst: r,
            prop,
            original: raw.to_string(),
        });
    };

    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        for &child in inst.children().iter().rev() {
            stack.push(child);
        }
        let class = inst.class.as_str();

        // 1. Animation instances and AnimationId / AnimationContent properties.
        // Sort matching properties deterministically (AnimationContent before AnimationId)
        // since `inst.properties` is a hash map; use direct O(1) lookups for non-Animation.
        if class == "Animation" {
            let mut anim_props: Vec<(Ustr, &Variant)> = inst
                .properties
                .iter()
                .filter_map(|(prop, val)| {
                    let pname = prop.as_str();
                    let is_anim_prop = matches!(pname, "AnimationId" | "AnimationContent")
                        || pname.ends_with("Id");
                    is_anim_prop.then_some((*prop, val))
                })
                .collect();
            anim_props.sort_by_key(|(p, _)| p.as_str());
            for (prop, val) in anim_props {
                record_prop(&mut map, doc, inst, r, prop, val);
            }
        } else {
            if let Some(val) = inst.properties.get(&anim_content_key) {
                record_prop(&mut map, doc, inst, r, anim_content_key, val);
            }
            if let Some(val) = inst.properties.get(&anim_id_key) {
                record_prop(&mut map, doc, inst, r, anim_id_key, val);
            }
        }

        // 2. Optional Luau script source scan.
        if include_scripts && doc::is_a(class, "LuaSourceContainer") {
            let Some(Variant::String(source)) = inst.properties.get(&source_key) else {
                continue;
            };
            for (pos, _plen, id, _total) in find_script_asset_uris(source) {
                let entry = map.entry(id).or_insert_with(|| Acc {
                    best_name: None,
                    fallback_name: None,
                    instance_refs: Vec::new(),
                    script_counts: HashMap::new(),
                });
                if entry.best_name.is_none() {
                    if let Some(key) = infer_script_key_name(source, pos) {
                        entry.best_name = Some(key);
                    } else if entry.fallback_name.is_none() && !inst.name.trim().is_empty() {
                        entry.fallback_name = Some(inst.name.trim().to_string());
                    }
                }
                entry
                    .script_counts
                    .entry(r)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (inst.name.clone(), 1));
            }
        }
    }

    let mut out: Vec<AnimCandidate> = map
        .into_iter()
        .map(|(id, acc)| {
            let name = acc
                .best_name
                .or(acc.fallback_name)
                .unwrap_or_else(|| format!("Animation {id}"));
            let script_refs = acc
                .script_counts
                .into_iter()
                .map(|(inst, (script_name, count))| ScriptRef {
                    inst,
                    script_name,
                    count,
                })
                .collect();
            AnimCandidate {
                id,
                name,
                instance_refs: acc.instance_refs,
                script_refs,
                selected: true,
                status: ItemStatus::Pending,
            }
        })
        .collect();

    // Sort: instance-backed animations first, then script-only, alphabetically by name.
    out.sort_by(|a, b| {
        a.is_script_only()
            .cmp(&b.is_script_only())
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Sanitizes an animation display name for Roblox's asset upload API (1..=50 chars).
pub(crate) fn sanitize_display_name(raw: &str, old_id: u64) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    let trimmed: String = cleaned.chars().take(MAX_DISPLAY_NAME_LEN).collect();
    if trimmed.trim().is_empty() {
        format!("Animation {old_id}")
    } else {
        trimmed.trim().to_string()
    }
}

// ---------------------------------------------------------------------------
// Payload validation & binary .rbxm normalization
// ---------------------------------------------------------------------------

/// Validates that `raw` (optionally gzipped binary `.rbxm` or XML `.rbxmx`)
/// decodes to an `AnimationClip` (`KeyframeSequence` or `CurveAnimation`) and
/// returns normalized binary `.rbxm` bytes suitable for `assetType: "Animation"`.
pub(crate) fn extract_animation_rbxm(raw: &[u8]) -> Result<Vec<u8>, ExtractError> {
    if raw.is_empty() {
        return Err(ExtractError::Invalid("Downloaded asset is empty.".into()));
    }
    let mut inflated = Vec::new();
    let data: &[u8] = if raw.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        flate2::read::GzDecoder::new(raw)
            .take((MAX_ANIM_BYTES + 1) as u64)
            .read_to_end(&mut inflated)
            .map_err(|e| ExtractError::Invalid(format!("Failed to decompress asset: {e}")))?;
        inflated.as_slice()
    } else {
        raw
    };
    if data.len() > MAX_ANIM_BYTES {
        return Err(ExtractError::NotAnAnimation("Asset exceeds animation size limit.".into()));
    }
    // Quick header sniff: Roblox binary starts with `<roblox!`, XML starts with `<roblox` (optionally after BOM/whitespace).
    let trimmed = {
        let s = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
        let first = s
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .unwrap_or(s.len());
        &s[first..]
    };
    let looks_roblox = trimmed.starts_with(b"<roblox!")
        || trimmed.starts_with(b"<roblox ")
        || trimmed.starts_with(b"<roblox>");
    if !looks_roblox {
        return Err(ExtractError::NotAnAnimation(
            "Not a Roblox animation asset (e.g. image, audio, or mesh).".into(),
        ));
    }
    if !trimmed.starts_with(b"<roblox!")
        && trimmed.windows(9).any(|w| w.eq_ignore_ascii_case(b"<!DOCTYPE"))
    {
        return Err(ExtractError::Invalid("Unexpected HTML/DOCTYPE payload.".into()));
    }

    let dom = Document::decode(trimmed)
        .map_err(|e| ExtractError::Invalid(format!("Could not decode animation: {e}")))?;
    let root = dom.root();
    let clip_roots: Vec<Ref> = root
        .children()
        .iter()
        .copied()
        .filter(|&child| {
            dom.get_by_ref(child)
                .is_some_and(|inst| doc::is_a(inst.class.as_str(), "AnimationClip"))
        })
        .collect();
    if clip_roots.is_empty() {
        let first_class = root
            .children()
            .first()
            .and_then(|&c| dom.get_by_ref(c))
            .map(|i| i.class.as_str())
            .unwrap_or("empty");
        return Err(ExtractError::NotAnAnimation(format!(
            "Not an animation ({first_class})."
        )));
    }

    let mut out = Vec::new();
    doc::binary_to_writer(&mut out, &dom, &clip_roots)
        .map_err(|e| ExtractError::Invalid(format!("Failed to encode animation .rbxm: {e}")))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Rewriting references (single atomic Undo step)
// ---------------------------------------------------------------------------

/// Replaces exact asset URI occurrences in `source` according to `mapping`,
/// preserving each URI's prefix style (`rbxassetid://` or `https://.../asset/?id=`).
/// Returns `(new_source, replacement_count)`.
pub(crate) fn rewrite_script_source(
    source: &str,
    mapping: &HashMap<u64, u64>,
) -> (String, usize) {
    let matches = find_script_asset_uris(source);
    if matches.is_empty() {
        return (source.to_string(), 0);
    }
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    let mut count = 0usize;
    for (start, plen, old_id, total) in matches {
        if let Some(&new_id) = mapping.get(&old_id) {
            if new_id != old_id && new_id > 0 {
                out.push_str(&source[cursor..start + plen]);
                out.push_str(&new_id.to_string());
                cursor = start + total;
                count += 1;
            }
        }
    }
    if count == 0 {
        return (source.to_string(), 0);
    }
    out.push_str(&source[cursor..]);
    (out, count)
}

/// Applies all successful `old_id -> new_id` mappings to `doc` in a single Undo step.
pub(crate) fn apply_reupload_mapping(
    doc: &mut Document,
    candidates: &[AnimCandidate],
    mapping: &HashMap<u64, u64>,
    include_scripts: bool,
) -> ApplySummary {
    let mut summary = ApplySummary::default();
    if mapping.is_empty() {
        return summary;
    }

    let mut edits: Vec<(Ref, Ustr, Variant)> = Vec::new();
    let mut script_targets: HashMap<Ref, HashMap<u64, u64>> = HashMap::new();

    for cand in candidates {
        let Some(&new_id) = mapping.get(&cand.id).filter(|&&id| id > 0 && id != cand.id) else {
            continue;
        };
        let remote = format!("rbxassetid://{new_id}");

        let mut updated_insts: HashSet<Ref> = HashSet::new();
        for pref in &cand.instance_refs {
            let Some(inst) = doc.dom.get_by_ref(pref.inst) else {
                continue;
            };
            let Some(val) = inst.properties.get(&pref.prop) else {
                continue;
            };
            let cur_str = match val {
                Variant::Content(c) => c.as_uri(),
                Variant::ContentId(c) => Some(c.as_str()),
                Variant::String(s) => Some(s.as_str()),
                _ => None,
            };
            if cur_str != Some(pref.original.as_str()) {
                continue;
            }
            let next = match val {
                Variant::Content(_) => Variant::Content(Content::from_uri(remote.as_str())),
                Variant::ContentId(_) => Variant::ContentId(ContentId::from(remote.as_str())),
                Variant::String(_) => Variant::String(remote.clone()),
                _ => continue,
            };
            edits.push((pref.inst, pref.prop, next));
            if updated_insts.insert(pref.inst) {
                summary.prop_updates += 1;
            }
        }

        if include_scripts {
            for sref in &cand.script_refs {
                script_targets
                    .entry(sref.inst)
                    .or_default()
                    .insert(cand.id, new_id);
            }
        }
    }

    let source_key = ustr("Source");
    for (script_ref, script_map) in script_targets {
        let Some(inst) = doc.dom.get_by_ref(script_ref) else {
            continue;
        };
        let Some(Variant::String(src)) = inst.properties.get(&source_key) else {
            continue;
        };
        let (rewritten, count) = rewrite_script_source(src, &script_map);
        if count > 0 && rewritten != *src {
            edits.push((script_ref, source_key, Variant::String(rewritten.clone())));
            summary.script_updates += 1;
            summary.script_occurrences += count;
            summary.modified_scripts.push((script_ref, rewritten));
        }
    }

    if !edits.is_empty() {
        doc.set_props("Re-upload animations", edits, None);
    }
    summary
}

/// Formats a clean human/Lua-friendly copyable mapping table.
pub(crate) fn format_id_mapping(mapping: &[(u64, u64, String)]) -> String {
    let mut out = String::new();
    for (old_id, new_id, name) in mapping {
        out.push_str(&format!("{old_id} -> {new_id}  -- {name}\n"));
    }
    out
}

// ---------------------------------------------------------------------------
// Single-item worker (mock-testable on desktop, plus wasm32 async worker)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct UploadJob {
    idx: usize,
    old_id: u64,
    display_name: String,
    prior_new_id: Option<u64>,
    script_only: bool,
}

fn format_download_error(asset_id: u64, raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("403")
        || lower.contains("permission")
        || lower.contains("not authorized")
        || lower.contains("forbidden")
        || lower.contains("access denied")
    {
        "Private / no access (HTTP 403)".into()
    } else if lower.contains("404") || lower.contains("not found") || lower.contains("deleted") {
        "Not found or deleted (HTTP 404)".into()
    } else if lower.contains("archived") {
        "Archived on Roblox".into()
    } else if lower.contains("moderat") {
        "Moderated on Roblox".into()
    } else if lower.contains("401") || lower.contains("authentication") {
        "Sign-in expired (HTTP 401)".into()
    } else {
        format!("Download failed for {asset_id}: {raw}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cache_uploaded_animation_disk(asset_id: u64, rbxm_bytes: &[u8]) {
    let cache_path = rustudio_core::assets::cache_path(AssetRef {
        id: asset_id,
        version: None,
    });
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&cache_path, rbxm_bytes).is_ok() {
        rustudio_core::assets::forget_refusals();
        rustudio_core::assets::content_track(&format!("rbxassetid://{asset_id}"), 2);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn reupload_single_with<F>(
    api: &CloudApi,
    job: &UploadJob,
    group_id: Option<u64>,
    universe_id: Option<u64>,
    cache_to_disk: bool,
    mut download: F,
    mut on_stage: impl FnMut(bool),
) -> ItemOutcome
where
    F: FnMut(u64) -> Result<Vec<u8>, String>,
{
    if let Some(new_id) = job.prior_new_id {
        return ItemOutcome::Uploaded {
            new_id,
            reused: true,
            display_name: job.display_name.clone(),
        };
    }

    on_stage(false); // Downloading
    let raw = match download(job.old_id) {
        Ok(b) => b,
        Err(err) => {
            let msg = format_download_error(job.old_id, &err);
            return if job.script_only && msg.contains("HTTP 403") {
                ItemOutcome::Skipped(msg)
            } else {
                ItemOutcome::Failed(msg)
            };
        }
    };

    let rbxm = match extract_animation_rbxm(&raw) {
        Ok(bytes) => bytes,
        Err(ExtractError::NotAnAnimation(why)) => return ItemOutcome::Skipped(why),
        Err(ExtractError::Invalid(why)) => return ItemOutcome::Failed(why),
    };

    on_stage(true); // Uploading
    let uploaded = match api.upload_asset_ex(&AssetUploadRequest {
        asset_type: "Animation",
        display_name: &job.display_name,
        description: "Re-uploaded with Rustudio",
        group_id,
        asset_id: None,
        expected_price: None,
        filename: "animation.rbxm",
        mime: "model/x-rbxm",
        bytes: &rbxm,
        resolve_image_id: false,
    }) {
        Ok(u) => u,
        Err(e) => return ItemOutcome::Failed(e.0),
    };

    if let Some(uid) = universe_id.filter(|&u| u > 0) {
        let _ = api.grant_universe_asset_permissions_report(uid, &[uploaded.asset_id], None);
    }

    if cache_to_disk {
        cache_uploaded_animation_disk(uploaded.asset_id, &rbxm);
    }
    ItemOutcome::Uploaded {
        new_id: uploaded.asset_id,
        reused: false,
        display_name: job.display_name.clone(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_reupload_batch(
    session: rustudio_account::session::Session,
    ep: Endpoints,
    jobs: Vec<UploadJob>,
    group_id: Option<u64>,
    universe_id: Option<u64>,
    cancel: Arc<AtomicBool>,
    tx: Sender<BatchEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    rustudio_core::assets::forget_refusals();
    let workers = REUPLOAD_CONCURRENCY.min(jobs.len().max(1));
    let queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(jobs)));
    let mut handles = Vec::with_capacity(workers);

    for i in 0..workers {
        let sess = session.downloader();
        let ep = ep.clone();
        let queue = queue.clone();
        let cancel = cancel.clone();
        let tx = tx.clone();
        let notify = notify.clone();
        let handle = std::thread::Builder::new()
            .name(format!("anim-reupload-{i}"))
            .spawn(move || {
                let api = CloudApi::new(sess, ep, None);
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let job = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some(job) = job else { break };
                    let idx = job.idx;
                    let outcome = reupload_single_with(
                        &api,
                        &job,
                        group_id,
                        universe_id,
                        true,
                        |id| {
                            // Prefer the authenticated session download (respects private
                            // user/group assets), falling back to public_cached (disk cache
                            // + anonymous delivery for public animations).
                            match api.session.download_asset(id, None) {
                                Ok(bytes) if !bytes.is_empty() => Ok(bytes),
                                auth_err => match rustudio_core::assets::public_cached(id) {
                                    Ok(bytes) if !bytes.is_empty() => Ok((*bytes).clone()),
                                    pub_err => match auth_err {
                                        Err(e) => Err(e.0),
                                        _ => pub_err.map(|b| (*b).clone()),
                                    },
                                },
                            }
                        },
                        |uploading| {
                            let ev = if uploading {
                                BatchEvent::Uploading(idx)
                            } else {
                                BatchEvent::Downloading(idx)
                            };
                            let _ = tx.send(ev);
                            notify();
                        },
                    );
                    let _ = tx.send(BatchEvent::Done { idx, outcome });
                    notify();
                }
            });
        if let Ok(h) = handle {
            handles.push(h);
        }
    }

    for h in handles {
        let _ = h.join();
    }
    let _ = tx.send(BatchEvent::Finished);
    notify();
}

// ---------------------------------------------------------------------------
// Editor integration & responsive modal UI (Desktop, Web, Mobile)
// ---------------------------------------------------------------------------

impl Editor {
    /// Opens the Re-upload Animations modal for the entire open place.
    pub fn open_reupload_animations_place(&mut self) {
        self.open_reupload_animations(ScanScope::WholePlace);
    }

    /// Opens the Re-upload Animations modal scoped to the current Explorer selection
    /// (falling back to the whole place if nothing is selected).
    pub fn open_reupload_animations_selection(&mut self) {
        let sel = self.game.doc.selection.clone();
        if sel.is_empty() {
            self.open_reupload_animations(ScanScope::WholePlace);
            return;
        }
        let top = self.game.doc.top_level(&sel);
        let label = if top.len() == 1 {
            self.game
                .doc
                .dom
                .get_by_ref(top[0])
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "Selection".into())
        } else {
            format!("{} items", top.len())
        };
        self.open_reupload_animations(ScanScope::Selection { roots: top, label });
    }

    /// Populates sample animations in the current place and opens the real
    /// `Re-upload Animations` modal for `--ui-shots` visual verification.
    pub(crate) fn open_reupload_animations_ui_shot(&mut self, mobile: bool) {
        use rbx_dom_weak::InstanceBuilder;
        let ws = self.game.doc.default_parent();
        let kit = self
            .game
            .doc
            .insert(ws, InstanceBuilder::new("Folder").with_name("CombatKit"));
        for (name, id) in [
            ("hallo ex 2 chain", "rbxassetid://96691625837529"),
            ("HeavyCombo", "rbxassetid://84120551902"),
            ("IdleLoop", "rbxassetid://77391044211"),
        ] {
            self.game.doc.insert(
                kit,
                InstanceBuilder::new("Animation")
                    .with_name(name)
                    .with_property("AnimationId", ContentId::from(id)),
            );
        }
        self.game.doc.insert(
            kit,
            InstanceBuilder::new("ModuleScript")
                .with_name("CombatAnims")
                .with_property(
                    "Source",
                    "return {\n  Slash = \"rbxassetid://96691625837529\",\n  Dash = \"rbxassetid://66201884120\",\n}\n"
                        .to_string(),
                ),
        );
        self.asset_manager.user_name = "DemoUser".into();
        self.asset_manager.groups = Some(Ok(vec![(987654, "PBE Studio".into())]));
        self.asset_manager.experience_rev = u64::MAX;
        self.asset_manager.navigate(super::Scope::Experience);
        if mobile {
            rustudio_core::rustudio_settings::set_mobile_ui(true);
        } else {
            rustudio_core::rustudio_settings::set_mobile_ui(false);
            self.ui
                .panel_requests
                .push((crate::app::Tab::AssetManager, Some(true)));
        }
        let scope = if mobile {
            ScanScope::Selection {
                roots: vec![kit],
                label: "CombatKit".into(),
            }
        } else {
            ScanScope::WholePlace
        };
        let candidates = scan_animations(&self.game.doc, &scope, true);
        let account = self.game.account.user_id().unwrap_or(12345678);
        self.asset_manager.reupload_animations.modal = Some(ReuploadModal {
            stamp: DocStamp {
                doc_id: self.game.doc.id,
                revision: self.game.doc.place_revision,
                account,
            },
            scope,
            include_scripts: true,
            group_id: Some(987654),
            candidates,
            phase: Phase::Review,
            tab: DialogTab::Animations,
            query: String::new(),
            copied_mapping: false,
        });
    }

    fn open_reupload_animations(&mut self, scope: ScanScope) {
        if self.game.is_playing() {
            self.warn("Stop playtesting before re-uploading animations.");
            return;
        }
        if self.asset_manager.reupload_animations.modal.is_some() {
            return;
        }
        let Some(account) = self.game.account.user_id().filter(|&u| u > 0) else {
            self.warn("Sign in to your Roblox account to re-upload animations.");
            self.game.account.open = true;
            return;
        };
        if !self.asset_manager.signed_in || self.asset_manager.session.is_none() {
            if let Some(c) = self.game.account.shared_client() {
                if let Ok(g) = c.try_lock() {
                    if let Some(client) = g.as_ref() {
                        self.asset_manager
                            .set_session(Some((client.session.downloader(), client.user_id())));
                    }
                }
            }
        }
        if self.asset_manager.session.is_none() {
            self.warn("Sign in to your Roblox account to re-upload animations.");
            self.game.account.open = true;
            return;
        }
        if self.asset_manager.groups.is_none() && !self.asset_manager.groups_loading {
            self.asset_manager.fetch_groups();
        }

        let include_scripts = false;
        let candidates = scan_animations(&self.game.doc, &scope, include_scripts);
        let group_id = self.asset_manager_default_upload_group();
        let stamp = DocStamp {
            doc_id: self.game.doc.id,
            revision: self.game.doc.place_revision,
            account,
        };
        self.asset_manager.reupload_animations.modal = Some(ReuploadModal {
            stamp,
            scope,
            include_scripts,
            group_id,
            candidates,
            phase: Phase::Review,
            tab: DialogTab::Animations,
            query: String::new(),
            copied_mapping: false,
        });
    }

    /// Per-frame tick & modal renderer for Re-upload Animations (called inside
    /// `Editor::asset_manager_tick` so it works on Desktop, Web, and Mobile).
    pub(super) fn reupload_animations_tick(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.asset_manager.reupload_animations.modal.take() else {
            ctx.data_mut(|d| {
                d.remove::<Vec<Rect>>(egui::Id::new(REUPLOAD_NO_SCROLL_RECTS_KEY));
            });
            return;
        };
        let doc_current = !self.game.is_playing()
            && modal
                .stamp
                .matches(&self.game.doc, self.game.account.user_id());

        // Poll background batch progress if running.
        let mut finish_batch: Option<(bool, Vec<usize>)> = None;
        if let Phase::Running {
            rx,
            cancelling,
            completed,
            batch_indices,
            ..
        } = &mut modal.phase
        {
            let mut finished = false;
            loop {
                match rx.try_recv() {
                    Ok(BatchEvent::Downloading(idx)) => {
                        if let Some(c) = modal.candidates.get_mut(idx) {
                            c.status = ItemStatus::Downloading;
                        }
                    }
                    Ok(BatchEvent::Uploading(idx)) => {
                        if let Some(c) = modal.candidates.get_mut(idx) {
                            c.status = ItemStatus::Uploading;
                        }
                    }
                    Ok(BatchEvent::Done { idx, outcome }) => {
                        *completed += 1;
                        if let Some(c) = modal.candidates.get_mut(idx) {
                            match outcome {
                                ItemOutcome::Uploaded {
                                    new_id,
                                    reused,
                                    display_name,
                                } => {
                                    self.asset_manager.reupload_animations.known.insert(
                                        (modal.stamp.account, modal.group_id, c.id),
                                        new_id,
                                    );
                                    if !reused {
                                        self.asset_manager.record_upload(
                                            new_id,
                                            display_name,
                                            "Re-uploaded animation".into(),
                                            AssetKind::Animation,
                                            modal.group_id,
                                        );
                                    }
                                    c.status = ItemStatus::Uploaded { new_id, reused };
                                }
                                ItemOutcome::Skipped(why) => {
                                    c.status = ItemStatus::Skipped(why);
                                }
                                ItemOutcome::Failed(why) => {
                                    c.status = ItemStatus::Failed(why);
                                }
                            }
                        }
                    }
                    Ok(BatchEvent::Finished) => {
                        finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
            if finished {
                finish_batch = Some((*cancelling, batch_indices.clone()));
            }
        }

        if let Some((cancelled, _batch_indices)) = finish_batch {
            let mut id_map: HashMap<u64, u64> = HashMap::new();
            let mut mapping_rows: Vec<(u64, u64, String)> = Vec::new();
            for c in &modal.candidates {
                if let ItemStatus::Uploaded { new_id, .. } = c.status {
                    id_map.insert(c.id, new_id);
                    mapping_rows.push((c.id, new_id, c.name.clone()));
                }
            }
            let applied = if doc_current && !id_map.is_empty() {
                let summary = apply_reupload_mapping(
                    &mut self.game.doc,
                    &modal.candidates,
                    &id_map,
                    modal.include_scripts,
                );
                for (script_ref, new_src) in &summary.modified_scripts {
                    if let Some(buf) = self.scripts.bufs.get_mut(script_ref) {
                        buf.text = new_src.clone();
                    }
                }
                let new_ids: Vec<u64> = id_map.values().copied().collect();
                #[cfg(not(target_arch = "wasm32"))]
                rustudio_core::assets::forget_refusals();
                if self.game.assets.retry_ids(&new_ids) {
                    self.game.asset_gen += 1;
                }
                self.asset_manager.experience_rev = u64::MAX;
                summary
            } else {
                if !doc_current && !id_map.is_empty() {
                    self.warn(
                        "Place or account changed during upload; new animations were uploaded to Roblox (remembered for reuse) without modifying the current place.",
                    );
                }
                ApplySummary::default()
            };

            let uploaded_count = mapping_rows.len();
            let failed_count = modal
                .candidates
                .iter()
                .filter(|c| matches!(c.status, ItemStatus::Failed(_)))
                .count();
            if uploaded_count > 0 {
                self.info(format!(
                    "Re-uploaded {} animation(s) and updated {} reference(s) ({} failed).",
                    uploaded_count,
                    applied.total_refs(),
                    failed_count
                ));
            } else if cancelled {
                self.info("Animation re-upload cancelled.");
            } else {
                self.warn(format!(
                    "No animations were re-uploaded ({failed_count} failed)."
                ));
            }

            modal.phase = Phase::Done {
                cancelled,
                applied,
                mapping: mapping_rows,
            };
            modal.tab = DialogTab::Results;
        }

        // Draw Studio / MCP-style dialog (sidebar + scrollable content + sticky footer
        // on Desktop, top tab strip + full safe-area sheet on Mobile).
        let mut open = true;
        let mut want_close = false;
        let mut start_upload = false;
        let mut rescan = false;
        let mut switch_whole_place = false;
        let mut copy_mapping_text: Option<String> = None;

        let groups: Vec<(u64, String)> = self
            .asset_manager
            .groups
            .as_ref()
            .and_then(|g| g.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let user_name = self.asset_manager.user_name.clone();
        let known = &self.asset_manager.reupload_animations.known;

        let screen = ctx.content_rect();
        let [ins_l, ins_t, ins_r, ins_b] = crate::android_bridge::safe_insets_for(ctx);
        let safe = Rect::from_min_max(
            Pos2::new(screen.min.x + ins_l, screen.min.y + ins_t),
            Pos2::new(
                (screen.max.x - ins_r).max(screen.min.x + ins_l + 260.0),
                (screen.max.y - ins_b).max(screen.min.y + ins_t + 240.0),
            ),
        );
        let narrow = safe.width() < 640.0
            || safe.height() < 500.0
            || rustudio_core::rustudio_settings::mobile_ui();
        let touch_sized = narrow
            || rustudio_core::rustudio_settings::touch_device()
            || rustudio_core::rustudio_settings::mobile_ui();
        let pad = if narrow { Vec2::new(12.0, 12.0) } else { Vec2::splat(40.0) };
        let max_size = (safe.size() - pad).max(Vec2::new(260.0, 220.0));
        let def_size = if narrow {
            max_size
        } else {
            Vec2::new(780.0, 560.0).min(max_size)
        };
        let def_pos = safe.center() - def_size * 0.5;
        let is_running = matches!(modal.phase, Phase::Running { .. });

        let mut no_scroll_rects: Vec<Rect> = Vec::new();
        let mut body_top_y: Option<f32> = None;

        let mut win = egui::Window::new("Re-upload Animations")
            .id(egui::Id::new("reupload_animations_panel"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .constrain_to(safe)
            .max_size(max_size)
            .resizable(!narrow)
            .movable(!narrow)
            .collapsible(false)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .inner_margin(egui::Margin::ZERO)
                    .stroke(Stroke::new(1.0, theme::divider())),
            );
        win = if narrow {
            win.fixed_pos(def_pos).fixed_size(def_size)
        } else {
            win.default_pos(def_pos)
                .default_size(def_size)
                .min_size(Vec2::new(620.0, 420.0).min(max_size))
        };

        win.show(ctx, |ui| {
            let full = ui.available_rect_before_wrap();
            let min_w = if narrow { full.width().max(240.0) } else { full.width().max(620.0) };
            let min_h = if narrow { full.height().max(180.0) } else { full.height().max(380.0) };
            let full = Rect::from_min_size(full.min, Vec2::new(min_w, min_h));
            body_top_y = Some(full.min.y);
            ui.allocate_rect(full, Sense::hover());

            let footer_h = FOOTER_HEIGHT;
            let body_h = (full.height() - footer_h - 1.0).max(120.0);
            let hsep_rect = Rect::from_min_size(
                Pos2::new(full.min.x, full.min.y + body_h),
                Vec2::new(full.width(), 1.0),
            );
            let footer_rect =
                Rect::from_min_max(Pos2::new(full.min.x, hsep_rect.max.y), full.max);
            no_scroll_rects.push(footer_rect);

            let p = ui.painter();
            p.rect_filled(footer_rect, 0.0, theme::panel_dark());
            p.rect_filled(hsep_rect, 0.0, theme::divider());

            if narrow {
                // Compact top tab strip for narrow / mobile screens (matching mcp/ui.rs).
                let tab_bar_h = 42.0;
                let tab_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), tab_bar_h));
                no_scroll_rects.push(tab_rect);
                let tab_sep = Rect::from_min_size(
                    Pos2::new(full.min.x, tab_rect.max.y),
                    Vec2::new(full.width(), 1.0),
                );
                let content_outer = Rect::from_min_max(
                    Pos2::new(full.min.x, tab_sep.max.y),
                    Pos2::new(full.max.x, hsep_rect.min.y),
                );

                let p = ui.painter();
                p.rect_filled(tab_rect, 0.0, theme::panel_dark());
                p.rect_filled(tab_sep, 0.0, theme::divider());
                p.rect_filled(content_outer, 0.0, theme::panel());

                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(tab_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(tab_rect);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        draw_top_tabs(ui, &mut modal, tab_rect.width());
                    },
                );

                let content_inner = Rect::from_min_max(
                    Pos2::new(content_outer.min.x + 14.0, content_outer.min.y + 10.0),
                    Pos2::new(content_outer.max.x - 10.0, content_outer.max.y - 8.0),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(content_inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(content_outer);
                        egui::ScrollArea::vertical()
                            .id_salt(("reupload_anim_scroll", modal.tab))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width((content_inner.width() - 14.0).max(200.0));
                                draw_page(
                                    ui,
                                    &mut modal,
                                    &groups,
                                    &user_name,
                                    known,
                                    doc_current,
                                    true,
                                    touch_sized,
                                    &mut rescan,
                                    &mut switch_whole_place,
                                    &mut copy_mapping_text,
                                );
                            });
                    },
                );
            } else {
                // Full Experience Settings / MCP split: left sidebar + right scrollable content.
                let sidebar_rect = Rect::from_min_size(full.min, Vec2::new(SIDEBAR_WIDTH, body_h));
                no_scroll_rects.push(sidebar_rect);
                let vsep_rect = Rect::from_min_size(
                    Pos2::new(sidebar_rect.max.x, full.min.y),
                    Vec2::new(1.0, body_h),
                );
                let content_outer = Rect::from_min_max(
                    Pos2::new(vsep_rect.max.x, full.min.y),
                    Pos2::new(full.max.x, full.min.y + body_h),
                );

                let p = ui.painter();
                p.rect_filled(sidebar_rect, 0.0, theme::panel_dark());
                p.rect_filled(content_outer, 0.0, theme::panel());
                p.rect_filled(vsep_rect, 0.0, theme::divider());

                let sidebar_inner = Rect::from_min_max(
                    Pos2::new(sidebar_rect.min.x, sidebar_rect.min.y + 8.0),
                    Pos2::new(sidebar_rect.max.x, sidebar_rect.max.y - 8.0),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(sidebar_inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(sidebar_rect);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        draw_sidebar(ui, &mut modal);
                    },
                );

                let content_inner = Rect::from_min_max(
                    Pos2::new(content_outer.min.x + 26.0, content_outer.min.y + 18.0),
                    Pos2::new(content_outer.max.x - 18.0, content_outer.max.y - 14.0),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(content_inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(content_outer);
                        egui::ScrollArea::vertical()
                            .id_salt(("reupload_anim_scroll", modal.tab))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width((content_inner.width() - 16.0).max(240.0));
                                draw_page(
                                    ui,
                                    &mut modal,
                                    &groups,
                                    &user_name,
                                    known,
                                    doc_current,
                                    false,
                                    touch_sized,
                                    &mut rescan,
                                    &mut switch_whole_place,
                                    &mut copy_mapping_text,
                                );
                            });
                    },
                );
            }

            // Sticky dark footer (exact match to mcp/ui.rs).
            let footer_inner =
                footer_rect.shrink2(Vec2::new(if narrow { 10.0 } else { 18.0 }, 6.0));
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(footer_inner)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| {
                    ui.set_clip_rect(footer_rect);
                    draw_footer(
                        ui,
                        &mut modal,
                        &groups,
                        doc_current,
                        narrow,
                        touch_sized,
                        &mut start_upload,
                        &mut want_close,
                        &mut copy_mapping_text,
                    );
                },
            );
        });

        if let Some(text) = copy_mapping_text {
            copy_text_cross_platform(ctx, text);
            self.info("Copied animation ID mapping to clipboard.");
        }

        if let Some(r) = ctx.memory(|m| m.area_rect(egui::Id::new("reupload_animations_panel"))) {
            if let Some(top_y) = body_top_y {
                if top_y > r.min.y {
                    no_scroll_rects.push(Rect::from_min_max(r.min, Pos2::new(r.max.x, top_y)));
                }
            }
        }

        // Prevent closing mid-upload from window 'X' unless user clicks Cancel.
        let closing = (!open && !is_running) || want_close;
        if closing {
            ctx.data_mut(|d| {
                d.remove::<Vec<Rect>>(egui::Id::new(REUPLOAD_NO_SCROLL_RECTS_KEY));
            });
            return;
        }
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::new(REUPLOAD_NO_SCROLL_RECTS_KEY), no_scroll_rects);
        });

        if switch_whole_place && doc_current {
            modal.scope = ScanScope::WholePlace;
            rescan = true;
        }

        if rescan && doc_current {
            let prev_unselected: HashSet<u64> = modal
                .candidates
                .iter()
                .filter(|c| !c.selected)
                .map(|c| c.id)
                .collect();
            let mut next = scan_animations(&self.game.doc, &modal.scope, modal.include_scripts);
            for c in &mut next {
                if prev_unselected.contains(&c.id) {
                    c.selected = false;
                }
            }
            modal.candidates = next;
        }

        if start_upload {
            let Some(session) = self
                .asset_manager
                .session
                .as_ref()
                .filter(|s| s.profile.id == modal.stamp.account)
                .map(|s| s.downloader())
            else {
                self.warn("Account changed. Reopen Re-upload Animations and sign in again.");
                return;
            };

            let group_id = modal.group_id;
            let universe_id = self
                .game
                .doc
                .cloud
                .as_ref()
                .map(|c| c.universe_id)
                .filter(|&u| u > 0)
                .or_else(|| self.live_team_create_ids().map(|(u, _)| u));
            let mut jobs = Vec::new();
            let mut batch_indices = Vec::new();
            for (idx, cand) in modal.candidates.iter_mut().enumerate() {
                if !cand.selected {
                    continue;
                }
                cand.status = ItemStatus::Pending;
                batch_indices.push(idx);
                let prior_new_id = self
                    .asset_manager
                    .reupload_animations
                    .known
                    .get(&(modal.stamp.account, group_id, cand.id))
                    .copied();
                jobs.push(UploadJob {
                    idx,
                    old_id: cand.id,
                    display_name: sanitize_display_name(&cand.name, cand.id),
                    prior_new_id,
                    script_only: cand.is_script_only(),
                });
            }

            if !jobs.is_empty() {
                let total = jobs.len();
                let (tx, rx) = channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let repaint_ctx = ctx.clone();

                #[cfg(not(target_arch = "wasm32"))]
                {
                    let cancel_c = cancel.clone();
                    let notify: Arc<dyn Fn() + Send + Sync> =
                        Arc::new(move || repaint_ctx.request_repaint());
                    let _ = std::thread::Builder::new()
                        .name("anim-reupload-coord".into())
                        .spawn(move || {
                            run_reupload_batch(
                                session.downloader(),
                                Endpoints::default(),
                                jobs,
                                group_id,
                                universe_id,
                                cancel_c,
                                tx,
                                notify,
                            );
                        });
                }

                #[cfg(target_arch = "wasm32")]
                {
                    let cancel_c = cancel.clone();
                    let api = CloudApi::new(session.downloader(), Endpoints::default(), None);
                    self.asset_manager.pool.spawn_web(move |_| async move {
                        for job in jobs {
                            if cancel_c.load(Ordering::Relaxed) {
                                break;
                            }
                            let idx = job.idx;
                            let outcome = if let Some(new_id) = job.prior_new_id {
                                ItemOutcome::Uploaded {
                                    new_id,
                                    reused: true,
                                    display_name: job.display_name.clone(),
                                }
                            } else {
                                let _ = tx.send(BatchEvent::Downloading(idx));
                                repaint_ctx.request_repaint();
                                match crate::anim_editor::publish::download_animation_bytes_async(
                                    job.old_id,
                                )
                                .await
                                {
                                    Err(err) => {
                                        let msg = format_download_error(job.old_id, &err);
                                        if job.script_only && msg.contains("HTTP 403") {
                                            ItemOutcome::Skipped(msg)
                                        } else {
                                            ItemOutcome::Failed(msg)
                                        }
                                    }
                                    Ok(raw) => match extract_animation_rbxm(&raw) {
                                        Err(ExtractError::NotAnAnimation(why)) => {
                                            ItemOutcome::Skipped(why)
                                        }
                                        Err(ExtractError::Invalid(why)) => ItemOutcome::Failed(why),
                                        Ok(rbxm) => {
                                            let _ = tx.send(BatchEvent::Uploading(idx));
                                            repaint_ctx.request_repaint();
                                            match api
                                                .upload_asset_ex_async(&AssetUploadRequest {
                                                    asset_type: "Animation",
                                                    display_name: &job.display_name,
                                                    description: "Re-uploaded with Rustudio",
                                                    group_id,
                                                    asset_id: None,
                                                    expected_price: None,
                                                    filename: "animation.rbxm",
                                                    mime: "model/x-rbxm",
                                                    bytes: &rbxm,
                                                    resolve_image_id: false,
                                                })
                                                .await
                                            {
                                                Ok(u) => {
                                                    if let Some(uid) = universe_id.filter(|&v| v > 0) {
                                                        let _ = api
                                                            .grant_universe_asset_permissions_async_report(
                                                                uid,
                                                                &[u.asset_id],
                                                                None,
                                                            )
                                                            .await;
                                                    }
                                                    rustudio_core::studio_vfs::insert_rbx_asset(
                                                        u.asset_id,
                                                        Arc::new(rbxm),
                                                    );
                                                    ItemOutcome::Uploaded {
                                                        new_id: u.asset_id,
                                                        reused: false,
                                                        display_name: job.display_name.clone(),
                                                    }
                                                }
                                                Err(e) => ItemOutcome::Failed(e.0),
                                            }
                                        }
                                    },
                                }
                            };
                            let _ = tx.send(BatchEvent::Done { idx, outcome });
                            repaint_ctx.request_repaint();
                        }
                        let _ = tx.send(BatchEvent::Finished);
                        repaint_ctx.request_repaint();
                        None
                    });
                }

                modal.phase = Phase::Running {
                    rx,
                    cancel,
                    cancelling: false,
                    total,
                    completed: 0,
                    batch_indices,
                };
                modal.tab = DialogTab::Results;
                ctx.request_repaint();
            }
        }

        if matches!(modal.phase, Phase::Running { .. }) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        self.asset_manager.reupload_animations.modal = Some(modal);
    }
}

// ---------------------------------------------------------------------------
// Studio / MCP-style UI components (matching app/src/mcp/ui.rs)
// ---------------------------------------------------------------------------

fn copy_text_cross_platform(ctx: &egui::Context, text: String) {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, JsValue};
        let copied = web_sys::window()
            .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("__rswCopyText")).ok())
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
            .and_then(|f| f.call1(&JsValue::NULL, &JsValue::from_str(&text)).ok())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if copied {
            return;
        }
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    crate::android_bridge::clipboard_set(&text);
    ctx.copy_text(text);
}

fn modal_status_badge(modal: &ReuploadModal) -> (Color32, String) {
    match &modal.phase {
        Phase::Review => {
            let sel = modal.candidates.iter().filter(|c| c.selected).count();
            if sel > 0 {
                (STUDIO_BLUE, format!("{sel} Selected"))
            } else if modal.candidates.is_empty() {
                (theme::text_dim(), "None Found".into())
            } else {
                (theme::text_dim(), "0 Selected".into())
            }
        }
        Phase::Running {
            completed,
            total,
            cancelling,
            ..
        } => {
            if *cancelling {
                (theme::warn(), "Cancelling".into())
            } else {
                (STUDIO_BLUE, format!("Uploading {completed}/{total}"))
            }
        }
        Phase::Done {
            cancelled,
            mapping,
            ..
        } => {
            if *cancelled {
                (theme::warn(), "Cancelled".into())
            } else if !mapping.is_empty() {
                (STUDIO_GREEN, format!("{} Uploaded", mapping.len()))
            } else {
                (theme::warn(), "No Uploads".into())
            }
        }
    }
}

fn owner_label(group_id: Option<u64>, groups: &[(u64, String)]) -> String {
    group_id
        .and_then(|gid| {
            groups
                .iter()
                .find(|(id, _)| *id == gid)
                .map(|(id, name)| format!("{name} ({id})"))
        })
        .unwrap_or_else(|| "My Inventory".into())
}

fn draw_sidebar(ui: &mut egui::Ui, modal: &mut ReuploadModal) {
    let (col, badge) = modal_status_badge(modal);
    ui.add_space(4.0);
    egui::Frame::NONE
        .inner_margin(egui::Margin {
            left: 14,
            right: 12,
            top: 4,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new("Re-upload Anims")
                        .strong()
                        .size(13.0)
                        .color(theme::text()),
                )
                .truncate(),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(modal.scope.subtitle())
                        .size(11.0)
                        .color(theme::text_dim()),
                )
                .truncate(),
            );
            ui.add_space(6.0);
            status_pill(ui, col, &badge);
        });

    let (div_r, _) = ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, 1.0), Sense::hover());
    ui.painter().rect_filled(div_r, 0.0, theme::divider());
    ui.add_space(6.0);

    for tab in DialogTab::ALL {
        let selected = modal.tab == tab;
        let (r, resp) =
            ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, ENTRY_HEIGHT), Sense::click());
        let p = ui.painter();

        if selected {
            p.rect_filled(r, 0.0, theme::active_tab());
            let bar = Rect::from_min_size(r.min, Vec2::new(3.0, r.height()));
            p.rect_filled(bar, 0.0, STUDIO_BLUE);
        } else if resp.hovered() {
            p.rect_filled(r, 0.0, theme::hover_bg());
        }

        let icon_col = if selected {
            STUDIO_BLUE
        } else if resp.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        };
        let icon_r =
            Rect::from_center_size(Pos2::new(r.min.x + 22.0, r.center().y), Vec2::splat(16.0));
        rustudio_engine::ti::paint(p, icon_r, tab.icon(), icon_col);

        let text_col = if selected { Color32::WHITE } else { theme::text() };
        p.text(
            Pos2::new(r.min.x + 38.0, r.center().y),
            egui::Align2::LEFT_CENTER,
            tab.label(),
            FontId::proportional(13.0),
            text_col,
        );

        match tab {
            DialogTab::Animations if !modal.candidates.is_empty() => {
                p.text(
                    Pos2::new(r.max.x - 14.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    modal.candidates.len().to_string(),
                    FontId::proportional(11.0),
                    theme::text_dim(),
                );
            }
            DialogTab::Results => match &modal.phase {
                Phase::Running {
                    completed, total, ..
                } => {
                    p.text(
                        Pos2::new(r.max.x - 14.0, r.center().y),
                        egui::Align2::RIGHT_CENTER,
                        format!("{completed}/{total}"),
                        FontId::proportional(11.0),
                        STUDIO_BLUE,
                    );
                }
                Phase::Done { mapping, .. } => {
                    let failed = modal
                        .candidates
                        .iter()
                        .filter(|c| matches!(c.status, ItemStatus::Failed(_)))
                        .count();
                    let badge_col = if failed > 0 { theme::warn() } else { STUDIO_GREEN };
                    p.text(
                        Pos2::new(r.max.x - 14.0, r.center().y),
                        egui::Align2::RIGHT_CENTER,
                        mapping.len().to_string(),
                        FontId::proportional(11.0),
                        badge_col,
                    );
                }
                Phase::Review => {}
            },
            _ => {}
        }

        if resp.clicked() {
            modal.tab = tab;
        }
    }
}

fn draw_top_tabs(ui: &mut egui::Ui, modal: &mut ReuploadModal, total_w: f32) {
    let tab_w = (total_w / DialogTab::ALL.len() as f32).max(60.0);
    for tab in DialogTab::ALL {
        let selected = modal.tab == tab;
        let (r, resp) = ui.allocate_exact_size(Vec2::new(tab_w, 42.0), Sense::click());
        let p = ui.painter();
        if selected {
            p.rect_filled(r, 0.0, theme::active_tab());
            let bar = Rect::from_min_size(
                Pos2::new(r.min.x, r.max.y - 3.0),
                Vec2::new(r.width(), 3.0),
            );
            p.rect_filled(bar, 0.0, STUDIO_BLUE);
        } else if resp.hovered() {
            p.rect_filled(r, 0.0, theme::hover_bg());
        }
        let col = if selected { Color32::WHITE } else { theme::text_dim() };
        let label = match tab {
            DialogTab::Animations if !modal.candidates.is_empty() => {
                format!("{} ({})", tab.label(), modal.candidates.len())
            }
            DialogTab::Results => match &modal.phase {
                Phase::Running {
                    completed, total, ..
                } => format!("{} ({completed}/{total})", tab.label()),
                Phase::Done { mapping, .. } => format!("{} ({})", tab.label(), mapping.len()),
                Phase::Review => tab.label().to_string(),
            },
            _ => tab.label().to_string(),
        };
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::proportional(12.0),
            col,
        );
        if resp.clicked() {
            modal.tab = tab;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_page(
    ui: &mut egui::Ui,
    modal: &mut ReuploadModal,
    groups: &[(u64, String)],
    user_name: &str,
    known: &HashMap<(u64, Option<u64>, u64), u64>,
    doc_current: bool,
    narrow: bool,
    touch_sized: bool,
    rescan: &mut bool,
    switch_whole_place: &mut bool,
    copy_mapping_text: &mut Option<String>,
) {
    if touch_sized {
        ui.spacing_mut().interact_size.y = ui.spacing().interact_size.y.max(36.0);
    }

    // Page title header (matching Experience Settings / MCP UI).
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(modal.tab.label())
                .size(20.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(modal.scope.subtitle())
                    .size(12.0)
                    .color(theme::text_dim()),
            );
        });
    });
    ui.add_space(10.0);
    section_divider(ui);
    ui.add_space(12.0);

    if !doc_current && matches!(modal.phase, Phase::Review) {
        warning_banner(
            ui,
            "The open place or Roblox account changed. Close and reopen to scan again.",
        );
        ui.add_space(10.0);
    }

    match modal.tab {
        DialogTab::Animations => draw_animations_tab(
            ui,
            modal,
            groups,
            known,
            narrow,
            touch_sized,
            rescan,
        ),
        DialogTab::Options => draw_options_tab(
            ui,
            modal,
            groups,
            user_name,
            narrow,
            touch_sized,
            rescan,
            switch_whole_place,
        ),
        DialogTab::Results => draw_results_tab(ui, modal, touch_sized, copy_mapping_text),
    }
}

fn draw_animations_tab(
    ui: &mut egui::Ui,
    modal: &mut ReuploadModal,
    groups: &[(u64, String)],
    known: &HashMap<(u64, Option<u64>, u64), u64>,
    narrow: bool,
    touch_sized: bool,
    rescan: &mut bool,
) {
    let locked = matches!(modal.phase, Phase::Running { .. });

    // Top configuration & filter card.
    card_frame(ui, |ui| {
        let dest = owner_label(modal.group_id, groups);
        if narrow {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Owner").size(12.5).color(theme::text_dim()));
                ui.add_space(4.0);
                ui.add_enabled_ui(!locked, |ui| {
                    egui::ComboBox::from_id_salt("reupload_anim_owner_top")
                        .selected_text(dest)
                        .width((ui.available_width() - 12.0).max(120.0))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut modal.group_id, None, "My Inventory");
                            for (id, name) in groups {
                                ui.selectable_value(
                                    &mut modal.group_id,
                                    Some(*id),
                                    format!("{name} ({id})"),
                                );
                            }
                        });
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Include script references")
                        .size(12.5)
                        .color(theme::text()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!locked, |ui| {
                        if studio_toggle(ui, &mut modal.include_scripts, touch_sized).changed() {
                            *rescan = true;
                        }
                    });
                });
            });
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Owner").size(12.5).color(theme::text_dim()));
                ui.add_enabled_ui(!locked, |ui| {
                    egui::ComboBox::from_id_salt("reupload_anim_owner_top")
                        .selected_text(dest)
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut modal.group_id, None, "My Inventory");
                            for (id, name) in groups {
                                ui.selectable_value(
                                    &mut modal.group_id,
                                    Some(*id),
                                    format!("{name} ({id})"),
                                );
                            }
                        });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!locked, |ui| {
                        if studio_toggle(ui, &mut modal.include_scripts, touch_sized).changed() {
                            *rescan = true;
                        }
                    });
                    ui.label(
                        RichText::new("Include scripts")
                            .size(12.5)
                            .color(theme::text()),
                    )
                    .on_hover_text(
                        "Scan Script, LocalScript, and ModuleScript sources for rbxassetid:// animation URIs",
                    );
                });
            });
        }

        ui.add_space(8.0);
        section_divider(ui);
        ui.add_space(8.0);

        // Search filter + All / None controls.
        let draw_search_box = |ui: &mut egui::Ui, query: &mut String, search_w: f32| {
            let h = if touch_sized { 34.0 } else { 26.0 };
            let (sr, _) = ui.allocate_exact_size(Vec2::new(search_w, h), Sense::hover());
            ui.painter().rect_filled(sr, 4.0, theme::panel_alt());
            ui.painter().rect_stroke(
                sr,
                4.0,
                Stroke::new(1.0, theme::divider()),
                egui::StrokeKind::Inside,
            );
            rustudio_engine::ti::paint(
                ui.painter(),
                Rect::from_center_size(Pos2::new(sr.min.x + 13.0, sr.center().y), Vec2::splat(14.0)),
                "search",
                theme::text_dim(),
            );
            let clear_w = if query.is_empty() { 6.0 } else { 24.0 };
            let edit_r = Rect::from_min_max(
                Pos2::new(sr.min.x + 25.0, sr.min.y + 4.0),
                Pos2::new(sr.max.x - clear_w, sr.max.y - 4.0),
            );
            ui.put(
                edit_r,
                egui::TextEdit::singleline(query)
                    .frame(egui::Frame::NONE)
                    .hint_text(
                        RichText::new("Filter by name or asset ID…")
                            .color(theme::text_dim())
                            .size(12.0),
                    ),
            );
            if !query.is_empty() {
                let cr = Rect::from_center_size(
                    Pos2::new(sr.max.x - 12.0, sr.center().y),
                    Vec2::splat(16.0),
                );
                let cresp = ui.interact(cr, ui.id().with("reupload_clear_q"), Sense::click());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    cr.shrink(2.0),
                    "x",
                    if cresp.hovered() { theme::text() } else { theme::text_dim() },
                );
                if cresp.clicked() {
                    query.clear();
                }
            }
        };

        if narrow {
            let search_w = ui.available_width().max(120.0);
            draw_search_box(ui, &mut modal.query, search_w);
            if !modal.candidates.is_empty() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!locked, |ui| {
                        if secondary_small_btn(ui, "Select All", touch_sized).clicked() {
                            for c in &mut modal.candidates {
                                c.selected = true;
                            }
                        }
                        if secondary_small_btn(ui, "None", touch_sized).clicked() {
                            for c in &mut modal.candidates {
                                c.selected = false;
                            }
                        }
                    });
                    let sel = modal.candidates.iter().filter(|c| c.selected).count();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{sel} / {} selected", modal.candidates.len()))
                                .size(11.5)
                                .color(theme::text_dim()),
                        );
                    });
                });
            }
        } else {
            ui.horizontal(|ui| {
                let search_w = (ui.available_width() - 140.0).max(160.0);
                draw_search_box(ui, &mut modal.query, search_w);
                if !modal.candidates.is_empty() {
                    ui.add_enabled_ui(!locked, |ui| {
                        if secondary_small_btn(ui, "Select All", touch_sized).clicked() {
                            for c in &mut modal.candidates {
                                c.selected = true;
                            }
                        }
                        if secondary_small_btn(ui, "None", touch_sized).clicked() {
                            for c in &mut modal.candidates {
                                c.selected = false;
                            }
                        }
                    });
                }
            });
        }
    });

    ui.add_space(10.0);

    if modal.candidates.is_empty() {
        card_frame(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), ir, "run", theme::text_dim());
                ui.add_space(8.0);
                ui.label(
                    RichText::new("No animations found in this scope")
                        .size(13.5)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(4.0);
                let hint = if modal.include_scripts {
                    "No Animation instances or script rbxassetid:// URIs were found."
                } else {
                    "Turn on \"Include scripts\" above if animation IDs are stored in Luau scripts."
                };
                ui.add(
                    egui::Label::new(RichText::new(hint).size(12.0).color(theme::text_dim()))
                        .wrap(),
                );
                ui.add_space(14.0);
            });
        });
        return;
    }

    let q = modal.query.trim().to_ascii_lowercase();
    let filtered: Vec<usize> = modal
        .candidates
        .iter()
        .enumerate()
        .filter(|(_, cand)| {
            q.is_empty()
                || contains_ascii_ci(&cand.name, &q)
                || id_contains_str(cand.id, &q)
        })
        .map(|(idx, _)| idx)
        .collect();
    if filtered.is_empty() {
        card_frame(ui, |ui| {
            ui.label(
                RichText::new(format!("No animations match \"{}\".", modal.query.trim()))
                    .size(12.5)
                    .color(theme::text_dim()),
            );
        });
        return;
    }

    // Virtualize candidate cards against the outer scroll viewport so thousands
    // of script/place animations never pay per-frame widget layout off-screen.
    let card_h = if touch_sized { 56.0 } else { 50.0 };
    let gap = 6.0;
    let stride = card_h + gap;
    let list_top = ui.cursor().top();
    let clip = ui.clip_rect();
    let total = filtered.len();
    let first = (((clip.min.y - list_top) / stride).floor().max(0.0) as usize).min(total);
    let last = ((((clip.max.y - list_top) / stride).ceil().max(0.0) as usize) + 1)
        .min(total)
        .max(first);

    ui.spacing_mut().item_spacing.y = 0.0;
    if first > 0 {
        ui.add_space(first as f32 * stride);
    }
    for &idx in &filtered[first..last] {
        let cand = &mut modal.candidates[idx];
        let reused = known
            .get(&(modal.stamp.account, modal.group_id, cand.id))
            .copied();
        draw_animation_card(ui, cand, reused, locked, touch_sized, card_h);
        ui.add_space(gap);
    }
    if last < total {
        ui.add_space((total - last) as f32 * stride);
    }
}

fn draw_animation_card(
    ui: &mut egui::Ui,
    cand: &mut AnimCandidate,
    reused: Option<u64>,
    locked: bool,
    touch_sized: bool,
    card_h: f32,
) {
    let border = if cand.selected {
        Color32::from_rgba_unmultiplied(STUDIO_BLUE.r(), STUDIO_BLUE.g(), STUDIO_BLUE.b(), 110)
    } else {
        theme::divider()
    };
    let (card_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), card_h), Sense::hover());
    let resp = ui
        .scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
            egui::Frame::NONE
                .fill(theme::panel_dark())
                .stroke(Stroke::new(1.0, border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(12, if touch_sized { 10 } else { 8 }))
                .show(ui, |ui| {
                    ui.set_min_height((card_h - if touch_sized { 20.0 } else { 16.0 }).max(24.0));
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // Custom Studio checkbox.
                let box_sz = if touch_sized { 20.0 } else { 17.0 };
                let (cr, _) = ui.allocate_exact_size(Vec2::splat(box_sz), Sense::hover());
                let p = ui.painter();
                if cand.selected {
                    p.rect_filled(cr, 4.0, STUDIO_BLUE);
                    rustudio_engine::ti::paint(p, cr.shrink(2.5), "check", Color32::WHITE);
                } else {
                    p.rect_filled(cr, 4.0, theme::panel_alt());
                    p.rect_stroke(
                        cr,
                        4.0,
                        Stroke::new(1.0, theme::divider()),
                        egui::StrokeKind::Inside,
                    );
                }

                ui.add_space(6.0);

                // Right-aligned usage/status pills first so title truncates gracefully.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if let Some(new_id) = reused {
                        mini_pill(ui, STUDIO_GREEN, &format!("Reuse #{new_id}"));
                    }
                    let sn = cand.script_occurrence_count();
                    if sn > 0 {
                        let s = if sn == 1 {
                            "1 script".to_string()
                        } else {
                            format!("{sn} scripts")
                        };
                        mini_pill(ui, STUDIO_BLUE, &s);
                    }
                    if !cand.instance_refs.is_empty() {
                        let n = cand.unique_instance_count();
                        let s = if n == 1 {
                            "1 anim".to_string()
                        } else {
                            format!("{n} anims")
                        };
                        mini_pill(ui, ANIM_GREEN, &s);
                    }

                    ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(&cand.name)
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("rbxassetid://{}", cand.id))
                                    .monospace()
                                    .size(11.0)
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });
                });
            });
        });
        })
        .response;

    if !locked && ui.interact(resp.rect, ui.id().with(("anim_card", cand.id)), Sense::click()).clicked() {
        cand.selected = !cand.selected;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_options_tab(
    ui: &mut egui::Ui,
    modal: &mut ReuploadModal,
    groups: &[(u64, String)],
    user_name: &str,
    narrow: bool,
    touch_sized: bool,
    rescan: &mut bool,
    switch_whole_place: &mut bool,
) {
    let locked = matches!(modal.phase, Phase::Running { .. });

    section_heading(ui, "Destination");
    ui.add_space(8.0);
    setting_row(ui, narrow, "Account", |ui| {
        let acct = if user_name.is_empty() {
            format!("User {}", modal.stamp.account)
        } else {
            format!("{user_name} ({})", modal.stamp.account)
        };
        ui.label(RichText::new(acct).size(13.0).color(theme::text()));
    });
    ui.add_space(8.0);
    setting_row(ui, narrow, "Upload Owner", |ui| {
        let dest = owner_label(modal.group_id, groups);
        ui.add_enabled_ui(!locked, |ui| {
            egui::ComboBox::from_id_salt("reupload_anim_owner_opt")
                .selected_text(dest)
                .width(if narrow { ui.available_width().max(160.0) } else { 260.0 })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut modal.group_id, None, "My Inventory");
                    for (id, name) in groups {
                        ui.selectable_value(
                            &mut modal.group_id,
                            Some(*id),
                            format!("{name} ({id})"),
                        );
                    }
                });
        });
        ui.add_space(3.0);
        ui.add(
            egui::Label::new(
                RichText::new("Uploaded animations will be owned by this user or group.")
                    .size(11.5)
                    .color(theme::text_dim()),
            )
            .wrap(),
        );
    });

    ui.add_space(14.0);
    section_divider(ui);
    ui.add_space(12.0);

    section_heading(ui, "Discovery & Replacement");
    ui.add_space(8.0);
    setting_row(ui, narrow, "Include Script References", |ui| {
        ui.add_enabled_ui(!locked, |ui| {
            if toggle_row(ui, &mut modal.include_scripts, touch_sized) {
                *rescan = true;
            }
        });
        ui.add_space(3.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Scans Script, LocalScript, and ModuleScript sources for rbxassetid:// and roblox.com/asset/?id= URIs. Non-animation assets (sounds, images, models) are verified and skipped automatically.",
                )
                .size(11.5)
                .color(theme::text_dim()),
            )
            .wrap(),
        );
    });
    ui.add_space(10.0);
    setting_row(ui, narrow, "Scan Scope", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(modal.scope.subtitle())
                    .size(13.0)
                    .color(theme::text()),
            );
            if matches!(modal.scope, ScanScope::Selection { .. }) {
                ui.add_enabled_ui(!locked, |ui| {
                    if secondary_small_btn(ui, "Switch to Entire Place", touch_sized).clicked() {
                        *switch_whole_place = true;
                    }
                });
            }
        });
    });

    ui.add_space(14.0);
    info_banner(
        ui,
        "Downloads accessible animations from Roblox, uploads copies to the chosen owner, caches them locally for immediate playback, and updates all references in a single Undo step. Private animations locked to another creator return HTTP 403 and are skipped.",
    );
}

fn draw_results_tab(
    ui: &mut egui::Ui,
    modal: &mut ReuploadModal,
    touch_sized: bool,
    copy_mapping_text: &mut Option<String>,
) {
    match &mut modal.phase {
        Phase::Review => {
            card_frame(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(14.0);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                    rustudio_engine::ti::paint(ui.painter(), ir, "upload", theme::text_dim());
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("No uploads started yet")
                            .size(13.5)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Review your animation list and click Re-upload & Replace in the footer to begin.",
                            )
                            .size(12.0)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                    ui.add_space(14.0);
                });
            });
        }
        Phase::Running {
            cancelling,
            total,
            completed,
            batch_indices,
            ..
        } => {
            let frac = if *total == 0 {
                1.0
            } else {
                (*completed as f32 / *total as f32).clamp(0.0, 1.0)
            };
            card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(if *cancelling {
                            "Cancelling batch…"
                        } else {
                            "Re-uploading animations…"
                        })
                        .size(13.0)
                        .strong()
                        .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{completed} / {total}"))
                                .monospace()
                                .size(12.0)
                                .color(STUDIO_BLUE),
                        );
                    });
                });
                ui.add_space(8.0);
                studio_progress_bar(ui, frac);
                if *cancelling {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Waiting for active uploads to finish cleanly…")
                            .size(11.5)
                            .color(theme::warn()),
                    );
                }
            });

            ui.add_space(10.0);
            for &ci in batch_indices.iter() {
                if let Some(cand) = modal.candidates.get(ci) {
                    draw_result_card(ui, cand);
                    ui.add_space(5.0);
                }
            }
        }
        Phase::Done {
            cancelled,
            applied,
            mapping,
        } => {
            let uploaded = mapping.len();
            let skipped = modal
                .candidates
                .iter()
                .filter(|c| matches!(c.status, ItemStatus::Skipped(_)))
                .count();
            let failed = modal
                .candidates
                .iter()
                .filter(|c| matches!(c.status, ItemStatus::Failed(_)))
                .count();

            card_frame(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let (col, title) = if *cancelled {
                        (theme::warn(), "Upload Cancelled")
                    } else if uploaded > 0 {
                        (STUDIO_GREEN, "Re-upload Complete")
                    } else {
                        (theme::warn(), "No Animations Re-uploaded")
                    };
                    status_pill(ui, col, title);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "{uploaded} uploaded · {} refs updated · {skipped} skipped · {failed} failed",
                            applied.total_refs()
                        ))
                        .size(12.0)
                        .color(theme::text()),
                    );
                });
                if applied.total_refs() > 0 {
                    ui.add_space(6.0);
                    let detail = if applied.script_updates > 0 {
                        format!(
                            "Updated {} Animation properties and {} occurrences across {} script(s). Press Undo to revert all changes in one step.",
                            applied.prop_updates, applied.script_occurrences, applied.script_updates
                        )
                    } else {
                        format!(
                            "Updated {} Animation properties in this place. Press Undo to revert all changes in one step.",
                            applied.prop_updates
                        )
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(detail).size(11.5).color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                }
            });

            if !mapping.is_empty() {
                ui.add_space(10.0);
                let mapping_str = format_id_mapping(mapping);
                card_frame(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("ID Mapping")
                                .size(13.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let lbl = if modal.copied_mapping { "Copied!" } else { "Copy" };
                            if secondary_small_btn(ui, lbl, touch_sized).clicked() {
                                *copy_mapping_text = Some(mapping_str.clone());
                                modal.copied_mapping = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(theme::bg())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(mapping_str.trim_end())
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::text()),
                                )
                                .wrap(),
                            );
                        });
                });
            }

            ui.add_space(10.0);
            section_heading(ui, "Per-Animation Details");
            ui.add_space(6.0);
            for cand in &modal.candidates {
                if !matches!(cand.status, ItemStatus::Pending) {
                    draw_result_card(ui, cand);
                    ui.add_space(5.0);
                }
            }
        }
    }
}

fn draw_result_card(ui: &mut egui::Ui, cand: &AnimCandidate) {
    let (col, badge, detail) = match &cand.status {
        ItemStatus::Pending => (theme::text_dim(), "Queued".into(), None),
        ItemStatus::Downloading => (STUDIO_BLUE, "Downloading…".into(), None),
        ItemStatus::Uploading => (STUDIO_BLUE, "Uploading…".into(), None),
        ItemStatus::Uploaded { new_id, reused } => (
            STUDIO_GREEN,
            if *reused {
                format!("Reused #{new_id}")
            } else {
                format!("Uploaded #{new_id}")
            },
            None,
        ),
        ItemStatus::Skipped(why) => (theme::text_dim(), "Skipped".into(), Some(why.as_str())),
        ItemStatus::Failed(why) => (theme::error(), "Failed".into(), Some(why.as_str())),
    };
    card_frame(ui, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                status_pill(ui, col, &badge);
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(
                        egui::Label::new(
                            RichText::new(&cand.name)
                                .size(12.5)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("rbxassetid://{}", cand.id))
                                .monospace()
                                .size(11.0)
                                .color(theme::text_dim()),
                        )
                        .truncate(),
                    );
                });
            });
        });
        if let Some(why) = detail {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(why).size(11.5).color(col)).wrap(),
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_footer(
    ui: &mut egui::Ui,
    modal: &mut ReuploadModal,
    groups: &[(u64, String)],
    doc_current: bool,
    narrow: bool,
    touch_sized: bool,
    start_upload: &mut bool,
    want_close: &mut bool,
    copy_mapping_text: &mut Option<String>,
) {
    let (dot_col, _) = modal_status_badge(modal);
    let sel_count = modal.candidates.iter().filter(|c| c.selected).count();
    let owner = owner_label(modal.group_id, groups);

    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        match &mut modal.phase {
            Phase::Review => {
                let label = if narrow {
                    format!("Re-upload ({sel_count})")
                } else {
                    format!("Re-upload & Replace ({sel_count})")
                };
                ui.add_enabled_ui(doc_current && sel_count > 0, |ui| {
                    if primary_btn(ui, &label, if narrow { 116.0 } else { 164.0 }, touch_sized)
                        .clicked()
                    {
                        *start_upload = true;
                    }
                });
                ui.add_space(6.0);
                if secondary_btn(ui, "Cancel", if narrow { 68.0 } else { 78.0 }, touch_sized)
                    .clicked()
                {
                    *want_close = true;
                }
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dr, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 4.0, dot_col);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{owner} · {sel_count} selected"))
                                .size(12.0)
                                .color(theme::text_dim()),
                        )
                        .truncate(),
                    );
                });
            }
            Phase::Running {
                cancel,
                cancelling,
                completed,
                total,
                ..
            } => {
                ui.add_enabled_ui(!*cancelling, |ui| {
                    if secondary_btn(ui, "Cancel", 80.0, touch_sized).clicked() {
                        cancel.store(true, Ordering::Relaxed);
                        *cancelling = true;
                    }
                });
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dr, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 4.0, dot_col);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Processing {completed} of {total}…"))
                                .size(12.0)
                                .color(theme::text_dim()),
                        )
                        .truncate(),
                    );
                });
            }
            Phase::Done {
                applied, mapping, ..
            } => {
                if primary_btn(ui, "Done", if narrow { 68.0 } else { 84.0 }, touch_sized).clicked()
                {
                    *want_close = true;
                }
                if !mapping.is_empty() {
                    ui.add_space(6.0);
                    let lbl = if modal.copied_mapping {
                        "Copied!"
                    } else if narrow {
                        "Copy IDs"
                    } else {
                        "Copy Mapping"
                    };
                    if secondary_btn(ui, lbl, if narrow { 78.0 } else { 104.0 }, touch_sized)
                        .clicked()
                    {
                        *copy_mapping_text = Some(format_id_mapping(mapping));
                        modal.copied_mapping = true;
                    }
                }
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dr, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    ui.painter().circle_filled(dr.center(), 4.0, dot_col);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} uploaded · {} refs updated",
                                mapping.len(),
                                applied.total_refs()
                            ))
                            .size(12.0)
                            .color(theme::text_dim()),
                        )
                        .truncate(),
                    );
                });
            }
        }
    });
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(14.0).strong().color(Color32::WHITE));
}

fn section_divider(ui: &mut egui::Ui) {
    let w = ui.available_width().max(1.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::divider());
}

fn setting_row(ui: &mut egui::Ui, narrow: bool, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    if narrow {
        ui.label(RichText::new(label).size(13.0).strong().color(theme::text()));
        ui.add_space(4.0);
        body(ui);
        return;
    }
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(LABEL_COL_WIDTH, 22.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_min_width(LABEL_COL_WIDTH);
                ui.set_max_width(LABEL_COL_WIDTH);
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(label).size(13.0).color(theme::text())).wrap());
            },
        );
        ui.add_space(10.0);
        ui.vertical(|ui| {
            body(ui);
        });
    });
}

fn toggle_row(ui: &mut egui::Ui, value: &mut bool, touch_sized: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed = studio_toggle(ui, value, touch_sized).changed();
        ui.add_space(6.0);
        let lbl = ui.add(
            egui::Label::new(
                RichText::new(if *value { "On" } else { "Off" })
                    .size(12.5)
                    .strong()
                    .color(if *value { STUDIO_BLUE } else { theme::text_dim() }),
            )
            .sense(Sense::click()),
        );
        if lbl.clicked() {
            *value = !*value;
            changed = true;
        }
    });
    changed
}

fn studio_toggle(ui: &mut egui::Ui, on: &mut bool, touch_sized: bool) -> egui::Response {
    let desired = if touch_sized {
        Vec2::new(48.0, 36.0)
    } else {
        Vec2::new(36.0, 20.0)
    };
    let (hit_rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let pill_size = if touch_sized {
        Vec2::new(44.0, 26.0)
    } else {
        desired
    };
    let rect = Rect::from_center_size(hit_rect.center(), pill_size);
    let p = ui.painter();
    let radius = rect.height() * 0.5;
    let bg = if *on {
        if resp.hovered() {
            STUDIO_BLUE_HOVER
        } else {
            STUDIO_BLUE
        }
    } else if resp.hovered() {
        Color32::from_rgb(76, 80, 92)
    } else {
        Color32::from_rgb(60, 63, 74)
    };
    p.rect_filled(rect, radius, bg);
    let knob_x = if *on {
        rect.max.x - radius
    } else {
        rect.min.x + radius
    };
    p.circle_filled(Pos2::new(knob_x, rect.center().y), radius - 3.0, Color32::WHITE);
    resp
}

fn studio_progress_bar(ui: &mut egui::Ui, frac: f32) {
    let w = ui.available_width().max(60.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 4.0, theme::panel_alt());
    let fill_w = (rect.width() * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 8.0 } else { 0.0 });
    if fill_w > 0.0 {
        let fill = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        p.rect_filled(fill, 4.0, STUDIO_BLUE);
    }
}

fn status_pill(ui: &mut egui::Ui, col: Color32, text: &str) {
    let pill_bg = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 32);
    egui::Frame::NONE
        .fill(pill_bg)
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 14.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                ui.painter().circle_filled(dr.center(), 3.2, col);
                ui.label(RichText::new(text).size(10.5).color(col));
            });
        });
}

fn mini_pill(ui: &mut egui::Ui, col: Color32, text: &str) {
    let pill_bg = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 28);
    egui::Frame::NONE
        .fill(pill_bg)
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 14.0;
            ui.label(RichText::new(text).size(10.5).color(col));
        });
}

fn card_frame(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn warning_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(240, 180, 60, 26))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(240, 180, 60, 90),
        ))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.5).color(theme::warn())).wrap());
        });
}

fn info_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(0, 162, 255, 22))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(0, 162, 255, 70),
        ))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.5).color(theme::text())).wrap());
        });
}

fn primary_btn(ui: &mut egui::Ui, label: &str, min_w: f32, touch_sized: bool) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 30.0 };
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .strong()
                .size(13.0)
                .color(Color32::WHITE),
        )
        .fill(STUDIO_BLUE)
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(min_w, min_h)),
    )
}

fn secondary_btn(
    ui: &mut egui::Ui,
    label: &str,
    min_w: f32,
    touch_sized: bool,
) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 30.0 };
    ui.add(
        egui::Button::new(RichText::new(label).size(13.0).color(theme::text()))
            .fill(theme::panel_alt())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(min_w, min_h)),
    )
}

fn secondary_small_btn(ui: &mut egui::Ui, label: &str, touch_sized: bool) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 26.0 };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(theme::text()))
            .fill(theme::panel_alt())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(0.0, min_h)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_account::mock::{MockReply, MockServer};
    use rustudio_account::{Cookie, Profile, Session};
    use std::sync::Mutex;

    fn sample_keyframe_rbxm(name: &str) -> Vec<u8> {
        let mut dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ks = dom.insert(root, InstanceBuilder::new("KeyframeSequence").with_name(name));
        let kf = dom.insert(
            ks,
            InstanceBuilder::new("Keyframe").with_property("Time", 0.0_f32),
        );
        dom.insert(kf, InstanceBuilder::new("Pose").with_name("HumanoidRootPart"));
        let mut bytes = Vec::new();
        doc::binary_to_writer(&mut bytes, &dom, &[ks]).unwrap();
        bytes
    }

    fn sample_part_rbxm() -> Vec<u8> {
        let mut dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let p = dom.insert(root, InstanceBuilder::new("Part").with_name("Brick"));
        let mut bytes = Vec::new();
        doc::binary_to_writer(&mut bytes, &dom, &[p]).unwrap();
        bytes
    }

    #[test]
    fn scans_deduplicates_and_scopes_animations_and_scripts() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let folder_a = doc.insert(ws, InstanceBuilder::new("Folder").with_name("CombatKit"));
        let folder_b = doc.insert(ws, InstanceBuilder::new("Folder").with_name("Other"));

        doc.insert(
            folder_a,
            InstanceBuilder::new("Animation")
                .with_name("Slash1")
                .with_property("AnimationId", ContentId::from("rbxassetid://111")),
        );
        doc.insert(
            folder_a,
            InstanceBuilder::new("Animation")
                .with_name("Animation")
                .with_property("AnimationId", ContentId::from("rbxassetid://111")),
        );
        doc.insert(
            folder_a,
            InstanceBuilder::new("ModuleScript")
                .with_name("AnimList")
                .with_property(
                    "Source",
                    "return {\n  Slash1 = \"rbxassetid://111\",\n  Dash = \"rbxassetid://222\",\n  Sfx = \"https://www.roblox.com/asset/?id=333\",\n}\n"
                        .to_string(),
                ),
        );
        doc.insert(
            folder_b,
            InstanceBuilder::new("Animation")
                .with_name("Idle")
                .with_property("AnimationId", Variant::String("444".to_string())),
        );

        // Whole place without scripts -> only 111 (2 uses) and 444 (1 use).
        let whole_no_scripts = scan_animations(&doc, &ScanScope::WholePlace, false);
        assert_eq!(whole_no_scripts.len(), 2);
        let c111 = whole_no_scripts.iter().find(|c| c.id == 111).unwrap();
        assert_eq!(c111.name, "Slash1");
        assert_eq!(c111.instance_refs.len(), 2);
        assert!(c111.script_refs.is_empty());

        // Selection scoped to CombatKit with scripts -> 111, 222, 333 (and NOT 444).
        let sel_scope = ScanScope::Selection {
            roots: vec![folder_a],
            label: "CombatKit".into(),
        };
        let scoped = scan_animations(&doc, &sel_scope, true);
        let ids: Vec<u64> = scoped.iter().map(|c| c.id).collect();
        assert!(ids.contains(&111));
        assert!(ids.contains(&222));
        assert!(ids.contains(&333));
        assert!(!ids.contains(&444));
        let c222 = scoped.iter().find(|c| c.id == 222).unwrap();
        assert_eq!(c222.name, "Dash");
        assert!(c222.is_script_only());
    }

    #[test]
    fn extract_animation_rbxm_accepts_clips_and_rejects_non_animations() {
        let clip_bytes = sample_keyframe_rbxm("Slash");
        let normalized = extract_animation_rbxm(&clip_bytes).unwrap();
        assert!(normalized.starts_with(b"<roblox!"));

        // Gzipped KeyframeSequence should also decompress and normalize cleanly.
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&clip_bytes).unwrap();
        let gz_bytes = gz.finish().unwrap();
        assert!(extract_animation_rbxm(&gz_bytes).is_ok());

        // Non-animation Roblox model (Part) -> NotAnAnimation.
        let part_bytes = sample_part_rbxm();
        assert!(matches!(
            extract_animation_rbxm(&part_bytes),
            Err(ExtractError::NotAnAnimation(_))
        ));

        // Raw PNG/audio bytes -> NotAnAnimation.
        assert!(matches!(
            extract_animation_rbxm(b"\x89PNG\r\n\x1a\nfake"),
            Err(ExtractError::NotAnAnimation(_))
        ));
    }

    #[test]
    fn apply_reupload_mapping_updates_instances_and_scripts_in_one_undo_step() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let a1 = doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("Slash")
                .with_property("AnimationId", ContentId::from("rbxassetid://1001")),
        );
        let a2 = doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("SlashContent")
                .with_property("AnimationId", Variant::Content(Content::from_uri("rbxassetid://1001"))),
        );
        let script = doc.insert(
            ws,
            InstanceBuilder::new("ModuleScript")
                .with_name("CombatAnims")
                .with_property(
                    "Source",
                    "local M = {\n  Slash = \"rbxassetid://1001\",\n  SlashLong = \"rbxassetid://100199\",\n  Legacy = \"https://www.roblox.com/asset/?id=1001\",\n  Sound = \"rbxassetid://5555\",\n}\nreturn M\n"
                        .to_string(),
                ),
        );

        let cands = scan_animations(&doc, &ScanScope::WholePlace, true);
        let mut map = HashMap::new();
        map.insert(1001, 9001);

        let summary = apply_reupload_mapping(&mut doc, &cands, &map, true);
        assert_eq!(summary.prop_updates, 2);
        assert_eq!(summary.script_updates, 1);
        assert_eq!(summary.script_occurrences, 2);

        // Verify property variant types are preserved.
        assert_eq!(
            doc.prop(a1, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://9001")))
        );
        assert_eq!(
            doc.prop(a2, "AnimationId"),
            Some(Variant::Content(Content::from_uri("rbxassetid://9001")))
        );

        // Verify script source replaced ONLY exact 1001 matches, NOT 100199 or 5555!
        let Some(Variant::String(new_src)) = doc.prop(script, "Source") else {
            panic!("missing Source");
        };
        assert!(new_src.contains("Slash = \"rbxassetid://9001\""));
        assert!(new_src.contains("SlashLong = \"rbxassetid://100199\""));
        assert!(new_src.contains("Legacy = \"https://www.roblox.com/asset/?id=9001\""));
        assert!(new_src.contains("Sound = \"rbxassetid://5555\""));

        // Single Undo restores everything cleanly.
        assert!(doc.undo().is_some());
        assert_eq!(
            doc.prop(a1, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://1001")))
        );
        let Some(Variant::String(restored_src)) = doc.prop(script, "Source") else {
            panic!("missing Source");
        };
        assert!(restored_src.contains("Slash = \"rbxassetid://1001\""));
        assert!(restored_src.contains("Legacy = \"https://www.roblox.com/asset/?id=1001\""));
    }

    #[test]
    fn scans_and_rewrites_animation_content_and_twins() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let equip = doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("EquipAnim")
                .with_property(
                    "AnimationContent",
                    Variant::Content(Content::from_uri("rbxassetid://14038853412")),
                ),
        );
        let player = doc.insert(
            ws,
            InstanceBuilder::new("AnimationPlayer")
                .with_name("WalkPlayer")
                .with_property(
                    "AnimationContent",
                    Variant::Content(Content::from_uri("rbxassetid://14038853412")),
                ),
        );
        let both = doc.insert(
            ws,
            InstanceBuilder::new("Animation")
                .with_name("TwinAnim")
                .with_property(
                    "AnimationContent",
                    Variant::Content(Content::from_uri("rbxassetid://14038853412")),
                )
                .with_property("AnimationId", ContentId::from("rbxassetid://14038853412")),
        );

        let cands = scan_animations(&doc, &ScanScope::WholePlace, false);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].id, 14038853412);
        assert_eq!(cands[0].name, "EquipAnim");
        // Both AnimationContent and AnimationId exist on `both`, but unique_instance_count
        // reports 3 animation instances rather than double-counting the twin pair.
        assert_eq!(cands[0].unique_instance_count(), 3);

        let mut map = HashMap::new();
        map.insert(14038853412, 99887766);
        let summary = apply_reupload_mapping(&mut doc, &cands, &map, false);
        assert_eq!(summary.prop_updates, 3);

        assert_eq!(
            doc.prop(equip, "AnimationContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://99887766")))
        );
        assert_eq!(
            doc.prop(player, "AnimationContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://99887766")))
        );
        assert_eq!(
            doc.prop(both, "AnimationContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://99887766")))
        );
        assert_eq!(
            doc.prop(both, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://99887766")))
        );

        // Single Undo restores all instances cleanly.
        assert!(doc.undo().is_some());
        assert_eq!(
            doc.prop(equip, "AnimationContent"),
            Some(Variant::Content(Content::from_uri("rbxassetid://14038853412")))
        );
        assert_eq!(
            doc.prop(both, "AnimationId"),
            Some(Variant::ContentId(ContentId::from("rbxassetid://14038853412")))
        );
    }

    #[test]
    fn reupload_single_with_uploads_valid_clip_and_skips_sound_in_script() {
        let clip_bytes = sample_keyframe_rbxm("Combo1");
        let uploaded_count = Arc::new(Mutex::new(0usize));
        let uploaded_c = uploaded_count.clone();
        let server = MockServer::start(Arc::new(move |req| {
            if req.method == "POST" && req.path == "/apis/assets/user-auth/v1/assets" {
                *uploaded_c.lock().unwrap() += 1;
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"777001"}}"#)
            } else {
                MockReply::json(404, r#"{"message":"not found"}"#)
            }
        }))
        .unwrap();
        let session = Session::unchecked(
            Cookie::new("mock-cookie-for-reupload-test").unwrap(),
            Profile {
                id: 42,
                name: "dev".into(),
                display_name: "Dev".into(),
            },
        );
        let api = CloudApi::new(session, Endpoints::mock(&server.base), None);

        // 1. Valid animation uploads cleanly.
        let job = UploadJob {
            idx: 0,
            old_id: 123,
            display_name: "Combo1".into(),
            prior_new_id: None,
            script_only: false,
        };
        let out = reupload_single_with(&api, &job, Some(99), None, false, |_| Ok(clip_bytes.clone()), |_| {});
        assert_eq!(
            out,
            ItemOutcome::Uploaded {
                new_id: 777001,
                reused: false,
                display_name: "Combo1".into(),
            }
        );
        assert_eq!(*uploaded_count.lock().unwrap(), 1);

        // 2. Script-only sound ID is skipped without calling the upload API.
        let sound_job = UploadJob {
            idx: 1,
            old_id: 456,
            display_name: "SwingSfx".into(),
            prior_new_id: None,
            script_only: true,
        };
        let sound_out = reupload_single_with(&api, &sound_job, Some(99), None, false, |_| Ok(b"OggSfake".to_vec()), |_| {});
        assert!(matches!(sound_out, ItemOutcome::Skipped(_)));
        assert_eq!(*uploaded_count.lock().unwrap(), 1);

        // 3. Reused prior ID skips download and upload.
        let reused_job = UploadJob {
            idx: 2,
            old_id: 123,
            display_name: "Combo1".into(),
            prior_new_id: Some(777001),
            script_only: false,
        };
        let reused_out = reupload_single_with(&api, &reused_job, Some(99), None, false, |_| panic!("should not download"), |_| {});
        assert_eq!(
            reused_out,
            ItemOutcome::Uploaded {
                new_id: 777001,
                reused: true,
                display_name: "Combo1".into(),
            }
        );
        assert_eq!(*uploaded_count.lock().unwrap(), 1);
    }
}
