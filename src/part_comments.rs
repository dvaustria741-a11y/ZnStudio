//! Team Create 3D commenting on Parts, Models, and Attachments.
//!
//! In live Team Create sessions, comments use Roblox Studio's native
//! `AnnotationsService` + `WorkspaceAnnotation` protocol so pins, replies,
//! edits, resolves, and deletes replicate two-way between Rustudio and
//! official Roblox Studio clients in real time.
//!
//! For offline/local `.rbxl` files without an active Team Create session,
//! comments fall back to the target instance's `Attributes` property under
//! [`COMMENTS_ATTR_KEY`] (`"_RustudioComments"`), integrating with local file
//! saving and Undo/Redo via `Document::set_props`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Key, Margin, Order, Pos2, Rect, RichText, Sense,
    Shadow, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use glam::Vec3;
use rbx_dom_weak::types::{Attributes, Ref, UniqueId, Variant};
use rbx_dom_weak::ustr;
use rustudio_core::doc::{self, Document};
use rustudio_core::math::Xform;
use rustudio_core::time::{SystemTime, UNIX_EPOCH};
use rustudio_engine::{theme, ti};
use rustudio_render::camera::Camera;
use serde::{Deserialize, Serialize};

/// Attribute key storing the serialized JSON array of [`PartComment`]s on an
/// instance's `Attributes` property for offline/local places.
pub const COMMENTS_ATTR_KEY: &str = "_RustudioComments";

/// Vertical lift (in studs) above a part's or model's top face when no explicit
/// `local_offset` is stored on a comment.
pub const DEFAULT_PIN_LIFT: f32 = 0.35;

/// A reply inside an offline [`PartComment`] thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommentReply {
    pub id: u64,
    pub author: String,
    pub author_id: u64,
    pub text: String,
    pub created_unix: i64,
}

/// An offline comment anchored to a `BasePart`, `Model`, `Attachment`, or other instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartComment {
    pub id: u64,
    pub author: String,
    pub author_id: u64,
    pub text: String,
    pub created_unix: i64,
    pub resolved: bool,
    /// Optional local-space offset on the target `BasePart` (or `Model`
    /// `PrimaryPart` / bounds center) so the pin tracks moves and rotations.
    /// Defaults to the top-center of the part when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_offset: Option<[f32; 3]>,
    #[serde(default)]
    pub replies: Vec<CommentReply>,
}

/// A native Roblox Studio reply (`WorkspaceAnnotation` / `Annotation` child
/// parented under a root `WorkspaceAnnotation`).
#[derive(Debug, Clone)]
pub struct NativeReply {
    pub ann_ref: Ref,
    pub unique_id_str: String,
    pub author_id: u64,
    pub author_color: Option<[f32; 3]>,
    pub contents: String,
    pub created_unix: i64,
    pub modified_unix: i64,
}

/// A native Roblox Studio top-level comment (`WorkspaceAnnotation` parented
/// directly under `AnnotationsService`).
#[derive(Debug, Clone)]
pub struct NativeAnnotation {
    pub ann_ref: Ref,
    pub unique_id_str: String,
    pub adornee: Option<Ref>,
    pub adornee_offset: [f32; 3],
    pub author_id: u64,
    pub author_color: Option<[f32; 3]>,
    pub contents: String,
    pub created_unix: i64,
    pub modified_unix: i64,
    pub resolved: bool,
    pub reply_count: i64,
    pub loading_replies: bool,
    pub channel_id: String,
    pub replies: Vec<NativeReply>,
}

/// Outbound Team Create `AnnotationsService` RPCs queued by the UI and flushed
/// by the active live session (`cloud_ui.rs` / `wasm_stubs.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationAction {
    CreateRoot {
        adornee: Option<Ref>,
        adornee_offset: [f32; 3],
        contents: String,
    },
    CreateReply {
        parent_ann: Ref,
        contents: String,
    },
    Edit {
        ann_ref: Ref,
        contents: String,
    },
    SetResolved {
        ann_ref: Ref,
        resolved: bool,
    },
    Delete {
        ann_ref: Ref,
    },
    LoadReplies {
        ann_ref: Ref,
    },
    LoadResolved {
        count: i32,
    },
}

/// Current Unix timestamp in whole seconds (works on desktop, mobile, and `wasm32`).
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

static LAST_ID: AtomicU64 = AtomicU64::new(0);
static UNIQUE_INDEX: AtomicU32 = AtomicU32::new(1);

/// Generates a monotonic, collision-free comment/reply identifier safe on native
/// and `wasm32-unknown-unknown` targets.
fn next_id() -> u64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);
    let base = ms.saturating_mul(1 << 16).max(1);
    let mut prev = LAST_ID.load(Ordering::Relaxed);
    loop {
        let next = base.max(prev.saturating_add(1));
        match LAST_ID.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

/// Formats a [`UniqueId`] into the hyphenated 36-character UUID string format
/// expected by `AnnotationsService.AnnotationEdited` and `Annotation:GetStringUniqueId()`.
pub fn unique_id_to_dashed(uid: &UniqueId) -> String {
    let hex32 = uid.to_string();
    if hex32.len() == 32 {
        format!(
            "{}-{}-{}-{}-{}",
            &hex32[0..8],
            &hex32[8..12],
            &hex32[12..16],
            &hex32[16..20],
            &hex32[20..32]
        )
    } else {
        hex32
    }
}

/// Generates a fresh [`UniqueId`] for a newly created `WorkspaceAnnotation`.
pub fn new_annotation_unique_id() -> UniqueId {
    let index = UNIQUE_INDEX.fetch_add(1, Ordering::Relaxed);
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let time = dur.as_secs() as u32;
    let seed = (dur.as_nanos() as u64)
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
        ^ ((index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    UniqueId::new(index, time, seed as i64)
}

/// Generates a fresh dashed UUID string for `AnnotationsService` RPC `requestId` parameters.
pub fn new_request_uuid() -> String {
    unique_id_to_dashed(&new_annotation_unique_id())
}

fn normalize_author(author: &str) -> String {
    let trimmed = author.trim();
    if trimmed.is_empty() {
        "Local".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns the `Ref` of `AnnotationsService` directly under `DataModel`, if present.
pub fn annotations_service_ref(doc: &Document) -> Option<Ref> {
    let root = doc.dom.root();
    root.children().iter().copied().find(|&r| {
        doc.dom
            .get_by_ref(r)
            .is_some_and(|i| i.class.as_str() == "AnnotationsService")
    })
}

/// Returns `true` when `AnnotationsService` currently holds at least one
/// `WorkspaceAnnotation` / `Annotation` child.
pub fn has_native_annotations(doc: &Document) -> bool {
    let Some(svc) = annotations_service_ref(doc) else {
        return false;
    };
    let Some(inst) = doc.dom.get_by_ref(svc) else {
        return false;
    };
    inst.children().iter().any(|&c| {
        doc.dom
            .get_by_ref(c)
            .is_some_and(|i| matches!(i.class.as_str(), "WorkspaceAnnotation" | "Annotation"))
    })
}

fn prop_i64(doc: &Document, r: Ref, name: &str) -> i64 {
    match doc.prop(r, name) {
        Some(Variant::Int64(v)) => v,
        Some(Variant::Int32(v)) => i64::from(v),
        _ => 0,
    }
}

fn prop_string(doc: &Document, r: Ref, name: &str) -> String {
    match doc.prop(r, name) {
        Some(Variant::String(s)) => s,
        _ => String::new(),
    }
}

fn prop_bool(doc: &Document, r: Ref, name: &str) -> bool {
    matches!(doc.prop(r, name), Some(Variant::Bool(true)))
}

fn prop_color3(doc: &Document, r: Ref, name: &str) -> Option<[f32; 3]> {
    match doc.prop(r, name) {
        Some(Variant::Color3(c)) => {
            if c.r == 0.0 && c.g == 0.0 && c.b == 0.0 {
                None
            } else {
                Some([c.r, c.g, c.b])
            }
        }
        Some(Variant::Color3uint8(c)) => {
            if c.r == 0 && c.g == 0 && c.b == 0 {
                None
            } else {
                Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
            }
        }
        _ => None,
    }
}

/// Returns the hyphenated `UniqueId` string for a native annotation instance,
/// falling back to `Instance.Name` if already formatted as a UUID.
pub fn annotation_unique_id_string(doc: &Document, ann_ref: Ref) -> String {
    if let Some(Variant::UniqueId(uid)) = doc.prop(ann_ref, "UniqueId") {
        return unique_id_to_dashed(&uid);
    }
    doc.dom
        .get_by_ref(ann_ref)
        .map(|i| i.name.clone())
        .unwrap_or_default()
}

/// Reads a single top-level native `WorkspaceAnnotation` (and its loaded reply
/// children) from the document.
pub fn read_native_annotation(doc: &Document, ann_ref: Ref) -> Option<NativeAnnotation> {
    let inst = doc.dom.get_by_ref(ann_ref)?;
    if !matches!(inst.class.as_str(), "WorkspaceAnnotation" | "Annotation") {
        return None;
    }
    let adornee = match doc.prop(ann_ref, "Adornee") {
        Some(Variant::Ref(r)) if r.is_some() && doc.exists(r) => Some(r),
        _ => None,
    };
    let adornee_offset = match doc.prop(ann_ref, "AdorneeOffset") {
        Some(Variant::Vector3(v)) => [v.x, v.y, v.z],
        _ => [0.0, 0.0, 0.0],
    };
    let author_id = prop_i64(doc, ann_ref, "AuthorId").max(0) as u64;
    let author_color = prop_color3(doc, ann_ref, "AuthorColor3");
    let contents = prop_string(doc, ann_ref, "Contents");
    let created_unix = prop_i64(doc, ann_ref, "CreationTimeUnix");
    let modified_unix = prop_i64(doc, ann_ref, "LastModifiedTimeUnix");
    let resolved = prop_bool(doc, ann_ref, "Resolved");
    let reply_count = prop_i64(doc, ann_ref, "ReplyCount").max(0);
    let loading_replies = prop_bool(doc, ann_ref, "LoadingReplies");
    let channel_id = prop_string(doc, ann_ref, "ChannelId");
    let unique_id_str = annotation_unique_id_string(doc, ann_ref);

    let mut replies: Vec<NativeReply> = inst
        .children()
        .iter()
        .copied()
        .filter_map(|child_ref| {
            let child = doc.dom.get_by_ref(child_ref)?;
            if !matches!(child.class.as_str(), "WorkspaceAnnotation" | "Annotation") {
                return None;
            }
            Some(NativeReply {
                ann_ref: child_ref,
                unique_id_str: annotation_unique_id_string(doc, child_ref),
                author_id: prop_i64(doc, child_ref, "AuthorId").max(0) as u64,
                author_color: prop_color3(doc, child_ref, "AuthorColor3"),
                contents: prop_string(doc, child_ref, "Contents"),
                created_unix: prop_i64(doc, child_ref, "CreationTimeUnix"),
                modified_unix: prop_i64(doc, child_ref, "LastModifiedTimeUnix"),
            })
        })
        .collect();
    replies.sort_by_key(|r| (r.created_unix, r.unique_id_str.clone()));

    Some(NativeAnnotation {
        ann_ref,
        unique_id_str,
        adornee,
        adornee_offset,
        author_id,
        author_color,
        contents,
        created_unix,
        modified_unix,
        resolved,
        reply_count,
        loading_replies,
        channel_id,
        replies,
    })
}

/// Reads all top-level native `WorkspaceAnnotation` threads under `AnnotationsService`.
pub fn all_native_annotations(doc: &Document) -> Vec<NativeAnnotation> {
    let Some(svc) = annotations_service_ref(doc) else {
        return Vec::new();
    };
    let Some(inst) = doc.dom.get_by_ref(svc) else {
        return Vec::new();
    };
    let mut out: Vec<NativeAnnotation> = inst
        .children()
        .iter()
        .copied()
        .filter_map(|c| read_native_annotation(doc, c))
        .collect();
    out.sort_by_key(|a| (a.created_unix, a.unique_id_str.clone()));
    out
}

/// Returns the world pivot transform of a `Model` (matching `Model:GetPivot()`).
pub fn model_pivot(doc: &Document, model_ref: Ref) -> Option<Xform> {
    if let Some(Variant::Ref(pp)) = doc.prop(model_ref, "PrimaryPart") {
        if pp.is_some()
            && doc.exists(pp)
            && doc
                .class_of(pp)
                .is_some_and(|c| c != "Terrain" && doc::is_a(&c, "BasePart"))
        {
            if let Some(xf) = doc::xform_of(doc, pp) {
                return Some(xf);
            }
        }
    }
    if let Some(Variant::CFrame(cf)) = doc.prop(model_ref, "WorldPivot") {
        return Some(Xform::from_cframe(&cf));
    }
    if let Some(Variant::OptionalCFrame(Some(cf))) = doc.prop(model_ref, "WorldPivotData") {
        return Some(Xform::from_cframe(&cf));
    }
    if let Some((min, max)) = subtree_part_bounds(doc, model_ref) {
        return Some(Xform {
            pos: (min + max) * 0.5,
            rot: glam::Mat3::IDENTITY,
        });
    }
    None
}

/// Converts a 3D world-space position into `WorkspaceAnnotation.AdorneeOffset`,
/// matching Roblox Studio's `WorkspaceAnnotation:SetAdorneeOffsetFromAbsolutePosition`.
pub fn adornee_offset_from_world_pos(
    doc: &Document,
    adornee: Option<Ref>,
    world_pos: Vec3,
) -> [f32; 3] {
    let Some(target) = adornee.filter(|&r| r.is_some() && doc.exists(r)) else {
        return world_pos.to_array();
    };
    let Some(inst) = doc.dom.get_by_ref(target) else {
        return world_pos.to_array();
    };
    let class = inst.class.as_str();
    if class != "Terrain" && doc::is_a(class, "BasePart") {
        if let Some(xf) = doc::xform_of(doc, target) {
            return xf.inverse().apply(world_pos).to_array();
        }
    } else if class == "Model" {
        if let Some(pivot) = model_pivot(doc, target) {
            return pivot.inverse().apply(world_pos).to_array();
        }
    } else if doc::is_a(class, "Attachment") {
        if let Some(xf) = rustudio_core::attachment::world(doc, target, true) {
            return xf.inverse().apply(world_pos).to_array();
        }
    }
    world_pos.to_array()
}

/// Computes the 3D world-space position of a native `WorkspaceAnnotation`,
/// matching Roblox Studio's `WorkspaceAnnotation:GetAbsolutePosition`.
pub fn workspace_annotation_world_pos(doc: &Document, ann_ref: Ref) -> Option<Vec3> {
    let offset = match doc.prop(ann_ref, "AdorneeOffset") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => Vec3::ZERO,
    };
    let adornee = match doc.prop(ann_ref, "Adornee") {
        Some(Variant::Ref(r)) if r.is_some() && doc.exists(r) => Some(r),
        _ => None,
    };
    let Some(target) = adornee else {
        return Some(offset);
    };
    let inst = doc.dom.get_by_ref(target)?;
    let class = inst.class.as_str();
    if class != "Terrain" && doc::is_a(class, "BasePart") {
        return doc::xform_of(doc, target).map(|xf| xf.apply(offset));
    }
    if class == "Model" {
        if let Some(pivot) = model_pivot(doc, target) {
            return Some(pivot.apply(offset));
        }
    }
    if doc::is_a(class, "Attachment") {
        if let Some(xf) = rustudio_core::attachment::world(doc, target, true) {
            return Some(xf.apply(offset));
        }
    }
    world_anchor_for(doc, target, Some(offset.to_array())).or(Some(offset))
}

fn parse_comments_from_attrs(attrs: &Attributes) -> Option<Vec<PartComment>> {
    let Variant::String(raw) = attrs.get(COMMENTS_ATTR_KEY)? else {
        return None;
    };
    serde_json::from_str::<Vec<PartComment>>(raw).ok()
}

/// Reads all offline [`PartComment`]s stored on `target`. Returns an empty `Vec`
/// if the instance does not exist, has no comments, or contains malformed JSON.
pub fn read_comments(doc: &Document, target: Ref) -> Vec<PartComment> {
    let Some(inst) = doc.dom.get_by_ref(target) else {
        return Vec::new();
    };
    let Some(Variant::Attributes(attrs)) = inst.properties.get(&doc::key("Attributes")) else {
        return Vec::new();
    };
    parse_comments_from_attrs(attrs).unwrap_or_default()
}

/// Writes `comments` into `target`'s `Attributes` property via `doc.set_props`,
/// preserving all unrelated user attributes and automatically recording an
/// undo/redo step.
///
/// When `comments` is empty, [`COMMENTS_ATTR_KEY`] is cleanly removed from
/// `Attributes`.
pub fn write_comments(doc: &mut Document, target: Ref, comments: &[PartComment], label: &str) {
    let Some(inst) = doc.dom.get_by_ref(target) else {
        return;
    };
    let attr_key = ustr("Attributes");
    let mut attrs = match inst.properties.get(&attr_key) {
        Some(Variant::Attributes(existing)) => existing.clone(),
        _ => Attributes::new(),
    };

    if comments.is_empty() {
        if attrs.get(COMMENTS_ATTR_KEY).is_none() {
            return;
        }
        attrs.remove(COMMENTS_ATTR_KEY);
    } else {
        let Ok(json) = serde_json::to_string(comments) else {
            return;
        };
        attrs.insert(COMMENTS_ATTR_KEY.to_string(), Variant::String(json));
    }

    doc.set_props(label, vec![(target, attr_key, Variant::Attributes(attrs))], None);
}

/// Appends a new offline comment to `target` and persists it via [`write_comments`].
/// Returns `None` if `target` does not exist or `text` is blank.
pub fn add_comment(
    doc: &mut Document,
    target: Ref,
    author: &str,
    author_id: u64,
    text: &str,
    local_offset: Option<[f32; 3]>,
) -> Option<PartComment> {
    if !doc.exists(target) {
        return None;
    }
    let clean = text.trim();
    if clean.is_empty() {
        return None;
    }
    let mut comments = read_comments(doc, target);
    let comment = PartComment {
        id: next_id(),
        author: normalize_author(author),
        author_id,
        text: clean.to_string(),
        created_unix: now_unix(),
        resolved: false,
        local_offset,
        replies: Vec::new(),
    };
    comments.push(comment.clone());
    write_comments(doc, target, &comments, "Add Comment");
    Some(comment)
}

/// Appends a reply to an existing offline comment on `target` and persists via
/// [`write_comments`].
pub fn add_reply(
    doc: &mut Document,
    target: Ref,
    comment_id: u64,
    author: &str,
    author_id: u64,
    text: &str,
) -> Option<CommentReply> {
    if !doc.exists(target) {
        return None;
    }
    let clean = text.trim();
    if clean.is_empty() {
        return None;
    }
    let mut comments = read_comments(doc, target);
    let parent = comments.iter_mut().find(|c| c.id == comment_id)?;
    let reply = CommentReply {
        id: next_id(),
        author: normalize_author(author),
        author_id,
        text: clean.to_string(),
        created_unix: now_unix(),
    };
    parent.replies.push(reply.clone());
    write_comments(doc, target, &comments, "Reply to Comment");
    Some(reply)
}

/// Toggles the `resolved` flag of `comment_id` on `target` and returns its new
/// resolved state, or `None` if not found.
pub fn toggle_resolved(doc: &mut Document, target: Ref, comment_id: u64) -> Option<bool> {
    if !doc.exists(target) {
        return None;
    }
    let mut comments = read_comments(doc, target);
    let item = comments.iter_mut().find(|c| c.id == comment_id)?;
    item.resolved = !item.resolved;
    let next = item.resolved;
    let label = if next {
        "Resolve Comment"
    } else {
        "Reopen Comment"
    };
    write_comments(doc, target, &comments, label);
    Some(next)
}

/// Deletes `comment_id` from `target`. Removes the `_RustudioComments`
/// attribute completely when the last comment is deleted.
pub fn delete_comment(doc: &mut Document, target: Ref, comment_id: u64) -> bool {
    if !doc.exists(target) {
        return false;
    }
    let mut comments = read_comments(doc, target);
    let before = comments.len();
    comments.retain(|c| c.id != comment_id);
    if comments.len() == before {
        return false;
    }
    write_comments(doc, target, &comments, "Delete Comment");
    true
}

/// Deletes `reply_id` from `comment_id` on `target`.
pub fn delete_reply(doc: &mut Document, target: Ref, comment_id: u64, reply_id: u64) -> bool {
    if !doc.exists(target) {
        return false;
    }
    let mut comments = read_comments(doc, target);
    let Some(parent) = comments.iter_mut().find(|c| c.id == comment_id) else {
        return false;
    };
    let before = parent.replies.len();
    parent.replies.retain(|r| r.id != reply_id);
    if parent.replies.len() == before {
        return false;
    }
    write_comments(doc, target, &comments, "Delete Comment Reply");
    true
}

/// Returns `(open_count, total_count)` of comments on `target` (counting both
/// native `WorkspaceAnnotation`s adorning `target` and legacy offline comments).
pub fn comment_counts(doc: &Document, target: Ref) -> (usize, usize) {
    let native = all_native_annotations(doc);
    let mut open = 0usize;
    let mut total = 0usize;
    for ann in native {
        if ann.adornee == Some(target) {
            total += 1;
            if !ann.resolved {
                open += 1;
            }
        }
    }
    let legacy = read_comments(doc, target);
    open += legacy.iter().filter(|c| !c.resolved).count();
    total += legacy.len();
    (open, total)
}

/// Scans the document (skipping unsaved internal services such as `CoreGui` and
/// `PluginGuiService`) and returns every instance that currently has at least
/// one stored offline [`PartComment`].
pub fn all_commented_instances(doc: &Document) -> Vec<(Ref, Vec<PartComment>)> {
    let attr_key = doc::key("Attributes");
    let root = doc.dom.root_ref();
    let Some(root_inst) = doc.dom.get_by_ref(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack: Vec<Ref> = Vec::new();
    for &top in root_inst.children() {
        let Some(top_inst) = doc.dom.get_by_ref(top) else {
            continue;
        };
        if let Some(&first_child) = top_inst.children().first() {
            if doc::in_unsaved_service(doc, first_child) {
                continue;
            }
            stack.extend_from_slice(top_inst.children());
        }
        if !doc::in_unsaved_service(doc, top) {
            if let Some(Variant::Attributes(attrs)) = top_inst.properties.get(&attr_key) {
                if let Some(comments) = parse_comments_from_attrs(attrs) {
                    if !comments.is_empty() {
                        out.push((top, comments));
                    }
                }
            }
        }
    }
    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if let Some(Variant::Attributes(attrs)) = inst.properties.get(&attr_key) {
            if let Some(comments) = parse_comments_from_attrs(attrs) {
                if !comments.is_empty() {
                    out.push((r, comments));
                }
            }
        }
        stack.extend_from_slice(inst.children());
    }
    out
}

/// World-space half extents of an oriented bounding box `(xf, size)`.
fn obb_world_half_extents(xf: &Xform, size: Vec3) -> Vec3 {
    let h = size * 0.5;
    let rx = xf.rot.x_axis.abs() * h.x;
    let ry = xf.rot.y_axis.abs() * h.y;
    let rz = xf.rot.z_axis.abs() * h.z;
    rx + ry + rz
}

fn base_part_anchor(doc: &Document, part: Ref, local_offset: Option<[f32; 3]>) -> Option<Vec3> {
    let xf = doc::xform_of(doc, part)?;
    if let Some(off) = local_offset {
        return Some(xf.apply(Vec3::from_array(off)));
    }
    let size = doc::vec3_of(doc.prop(part, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
    let half_y = obb_world_half_extents(&xf, size).y;
    Some(xf.pos + Vec3::Y * (half_y + DEFAULT_PIN_LIFT))
}

fn subtree_part_bounds(doc: &Document, root: Ref) -> Option<(Vec3, Vec3)> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut found = false;
    for inst in doc.dom.descendants_of(root) {
        let r = inst.referent();
        if r == root {
            continue;
        }
        if inst.class == "Terrain" || !doc::is_a(&inst.class, "BasePart") {
            continue;
        }
        let Some(xf) = doc::xform_of(doc, r) else {
            continue;
        };
        let size = doc::vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
        let half = obb_world_half_extents(&xf, size);
        min = min.min(xf.pos - half);
        max = max.max(xf.pos + half);
        found = true;
    }
    found.then_some((min, max))
}

/// Computes the 3D world-space anchor position for a comment pin on `target`.
pub fn world_anchor_for(doc: &Document, target: Ref, local_offset: Option<[f32; 3]>) -> Option<Vec3> {
    let inst = doc.dom.get_by_ref(target)?;
    let class = inst.class.as_str();

    if class != "Terrain" && doc::is_a(class, "BasePart") {
        return base_part_anchor(doc, target, local_offset);
    }

    if class == "Model" {
        if let Some(Variant::Ref(pp)) = doc.prop(target, "PrimaryPart") {
            if pp.is_some()
                && doc.exists(pp)
                && doc
                    .class_of(pp)
                    .is_some_and(|c| c != "Terrain" && doc::is_a(&c, "BasePart"))
            {
                return base_part_anchor(doc, pp, local_offset);
            }
        }
        if let Some((min, max)) = subtree_part_bounds(doc, target) {
            let center = (min + max) * 0.5;
            return Some(match local_offset {
                Some(off) => center + Vec3::from_array(off),
                None => Vec3::new(center.x, max.y + DEFAULT_PIN_LIFT, center.z),
            });
        }
        if let Some(Variant::CFrame(cf)) = doc.prop(target, "WorldPivot") {
            let xf = Xform::from_cframe(&cf);
            return Some(match local_offset {
                Some(off) => xf.apply(Vec3::from_array(off)),
                None => xf.pos + Vec3::Y * DEFAULT_PIN_LIFT,
            });
        }
        return None;
    }

    if doc::is_a(class, "Attachment") {
        let xf = rustudio_core::attachment::world(doc, target, true)?;
        return Some(match local_offset {
            Some(off) => xf.apply(Vec3::from_array(off)),
            None => xf.pos + Vec3::Y * DEFAULT_PIN_LIFT,
        });
    }

    if let Some((min, max)) = subtree_part_bounds(doc, target) {
        let center = (min + max) * 0.5;
        return Some(match local_offset {
            Some(off) => center + Vec3::from_array(off),
            None => Vec3::new(center.x, max.y + DEFAULT_PIN_LIFT, center.z),
        });
    }

    None
}

fn preferred_local_offset(comments: &[PartComment]) -> Option<[f32; 3]> {
    comments
        .iter()
        .find(|c| !c.resolved && c.local_offset.is_some())
        .or_else(|| comments.iter().find(|c| c.local_offset.is_some()))
        .and_then(|c| c.local_offset)
}

/// Formats a Unix timestamp relative to `now` (e.g. `"just now"`, `"5m ago"`,
/// `"2h ago"`, `"3d ago"`).
pub fn format_relative_time(created_unix: i64, now: i64) -> String {
    if created_unix <= 0 {
        return "just now".to_string();
    }
    let diff = now.saturating_sub(created_unix);
    if diff <= 45 {
        return "just now".to_string();
    }
    let mins = diff / 60;
    if mins < 60 {
        return format!("{}m ago", mins.max(1));
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    if days < 30 {
        return format!("{days}d ago");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}mo ago");
    }
    let years = days / 365;
    format!("{}y ago", years.max(1))
}

/// Resolves a Roblox `UserId` to a displayable username using the local user,
/// live `CollaboratorsService` / `Players` instances in the DOM, and cached lookups.
fn resolve_dom_username(doc: &Document, user_id: u64) -> Option<String> {
    if user_id == 0 {
        return None;
    }
    for &svc_ref in doc.dom.root().children() {
        let Some(svc) = doc.dom.get_by_ref(svc_ref) else {
            continue;
        };
        match svc.class.as_str() {
            "CollaboratorsService" => {
                for &c in svc.children() {
                    let Some(inst) = doc.dom.get_by_ref(c) else { continue };
                    let uid = prop_i64(doc, c, "UserId").max(0) as u64;
                    if uid == user_id {
                        let name = prop_string(doc, c, "Username");
                        if !name.is_empty() {
                            return Some(name);
                        }
                        if !inst.name.is_empty() && inst.name != "Collaborator" {
                            return Some(inst.name.clone());
                        }
                    }
                }
            }
            "Players" => {
                for &c in svc.children() {
                    let Some(inst) = doc.dom.get_by_ref(c) else { continue };
                    let uid = prop_i64(doc, c, "UserId").max(0) as u64;
                    if uid == user_id && !inst.name.is_empty() {
                        return Some(inst.name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn color3_to_egui(rgb: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn fallback_author_color(user_id: u64) -> Color32 {
    const PALETTE: [[u8; 3]; 6] = [
        [79, 191, 255],
        [250, 143, 64],
        [102, 217, 133],
        [217, 115, 245],
        [247, 199, 66],
        [245, 102, 133],
    ];
    let [r, g, b] = PALETTE[(user_id as usize) % PALETTE.len()];
    Color32::from_rgb(r, g, b)
}

/// Viewport overlay and popover UI state for 3D part commenting.
pub struct PartCommentsState {
    /// Whether 3D comment pins are visible in the viewport (default `true`).
    pub visible: bool,
    /// Roblox Studio `C` ("Toggle Comment Cursor") mode: clicking a part in
    /// the 3D viewport opens the comment composer at that exact 3D surface point.
    pub cursor_mode: bool,
    /// Whether resolved comments are shown in the viewport and popovers.
    pub show_resolved: bool,
    /// Currently open offline comment target OR new-comment composer target part.
    pub open_target: Option<Ref>,
    /// Currently open native `WorkspaceAnnotation` thread in Team Create.
    pub open_annotation: Option<Ref>,
    /// Exact 3D surface hit position captured when clicking a part in `C` mode.
    pub pending_world_pos: Option<Vec3>,
    /// Draft text for the new-comment or native reply composer.
    pub draft_text: String,
    /// Per-comment inline reply draft buffers keyed by offline `PartComment::id`.
    pub reply_drafts: HashMap<u64, String>,
    /// Requests auto-focus on the main comment composer next frame.
    pub focus_draft: bool,
    /// Inline edit state for a native `WorkspaceAnnotation` (root or reply).
    editing_annotation: Option<Ref>,
    edit_draft: String,
    focus_edit: bool,
    /// Which offline comment currently has its inline reply input open.
    active_reply_comment: Option<u64>,
    /// Requests auto-focus on a newly opened offline inline reply input.
    focus_reply_comment: Option<u64>,
    /// Last-frame screen hit rects for rendered 3D pins.
    pin_rects: Vec<(Ref, Rect)>,
    /// Last-frame screen rect of the open comment popover.
    popover_rect: Option<Rect>,
    /// Cached offline comment scan `(doc.id, doc.place_attributes_revision)`.
    cached_key: Option<(u64, u64)>,
    cached_entries: Vec<(Ref, Vec<PartComment>)>,
    /// Cached native annotations `(doc.id, doc.revision)`.
    cached_native_key: Option<(u64, u64)>,
    cached_native: Vec<NativeAnnotation>,
    /// Outbound Team Create `AnnotationsService` RPC queue.
    pending_actions: Vec<AnnotationAction>,
    /// Deduplicates `ServerLoadAnnotationReplies` requests per annotation `Ref`.
    requested_replies: HashSet<Ref>,
    /// Whether `ServerLoadResolvedAnnotations` was requested for the current doc.
    resolved_requested_doc: Option<u64>,
    /// Cached `UserId -> username` map for historical/offline comment authors.
    pub user_names: HashMap<u64, String>,
    requested_user_ids: HashSet<u64>,
    missing_user_ids: Vec<u64>,
}

impl Default for PartCommentsState {
    fn default() -> Self {
        Self {
            visible: true,
            cursor_mode: false,
            show_resolved: false,
            open_target: None,
            open_annotation: None,
            pending_world_pos: None,
            draft_text: String::new(),
            reply_drafts: HashMap::new(),
            focus_draft: false,
            editing_annotation: None,
            edit_draft: String::new(),
            focus_edit: false,
            active_reply_comment: None,
            focus_reply_comment: None,
            pin_rects: Vec::new(),
            popover_rect: None,
            cached_key: None,
            cached_entries: Vec::new(),
            cached_native_key: None,
            cached_native: Vec::new(),
            pending_actions: Vec::new(),
            requested_replies: HashSet::new(),
            resolved_requested_doc: None,
            user_names: HashMap::new(),
            requested_user_ids: HashSet::new(),
            missing_user_ids: Vec::new(),
        }
    }
}

enum PopoverAction {
    AddComment(String),
    AddReply(u64, String),
    ToggleResolved(u64),
    DeleteComment(u64),
    DeleteReply(u64, u64),
}

struct ProjectedPin {
    target: Ref,
    comments: Vec<PartComment>,
    screen_pos: Pos2,
    dist_sq: f32,
}

struct ProjectedNativePin {
    ann: NativeAnnotation,
    screen_pos: Pos2,
    dist_sq: f32,
}

impl PartCommentsState {
    /// Toggles Roblox Studio's comment cursor mode (`C`). Enabling it also
    /// ensures comment pins are visible.
    pub fn toggle_cursor_mode(&mut self) {
        self.cursor_mode = !self.cursor_mode;
        if self.cursor_mode {
            self.visible = true;
            self.close_popover();
        }
    }

    /// Opens the comment composer on `target` using its default top-center anchor.
    pub fn open_composer(&mut self, target: Ref) {
        self.open_composer_at(target, None);
    }

    /// Opens the comment composer on `target`, optionally pinned at an exact 3D
    /// world-space hit point (captured by clicking in `C` comment cursor mode).
    pub fn open_composer_at(&mut self, target: Ref, world_pos: Option<Vec3>) {
        self.visible = true;
        self.cursor_mode = false;
        self.open_annotation = None;
        self.editing_annotation = None;
        self.edit_draft.clear();
        if self.open_target != Some(target) {
            self.active_reply_comment = None;
            self.focus_reply_comment = None;
        }
        self.open_target = Some(target);
        self.pending_world_pos = world_pos;
        self.focus_draft = true;
    }

    /// Opens an existing native `WorkspaceAnnotation` thread popover.
    pub fn open_annotation_thread(&mut self, ann_ref: Ref) {
        self.visible = true;
        self.cursor_mode = false;
        self.open_target = None;
        self.pending_world_pos = None;
        self.editing_annotation = None;
        self.edit_draft.clear();
        self.open_annotation = Some(ann_ref);
        self.focus_draft = true;
    }

    /// Closes any currently open comment popover or composer.
    pub fn close_popover(&mut self) {
        self.open_target = None;
        self.open_annotation = None;
        self.pending_world_pos = None;
        self.popover_rect = None;
        self.active_reply_comment = None;
        self.focus_draft = false;
        self.focus_reply_comment = None;
        self.editing_annotation = None;
        self.edit_draft.clear();
        self.focus_edit = false;
    }

    /// Returns `true` when any comment popover or composer is open.
    pub fn is_popover_open(&self) -> bool {
        self.open_target.is_some() || self.open_annotation.is_some()
    }

    /// Resets per-document state when switching documents or reconnecting.
    pub fn reset_for_document(&mut self) {
        self.close_popover();
        self.cursor_mode = false;
        self.cached_key = None;
        self.cached_entries.clear();
        self.cached_native_key = None;
        self.cached_native.clear();
        self.pending_actions.clear();
        self.requested_replies.clear();
        self.resolved_requested_doc = None;
    }

    /// Drains queued Team Create `AnnotationsService` RPC actions.
    pub fn take_pending_actions(&mut self) -> Vec<AnnotationAction> {
        std::mem::take(&mut self.pending_actions)
    }

    /// Drains newly seen author `UserId`s that could not be resolved locally so
    /// the host can look them up asynchronously via the Roblox Users API.
    pub fn take_missing_user_ids(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.missing_user_ids)
    }

    /// Records resolved `UserId -> username` pairs from an async lookup.
    pub fn insert_user_names(&mut self, names: impl IntoIterator<Item = (u64, String)>) {
        for (id, name) in names {
            if !name.is_empty() {
                self.user_names.insert(id, name);
            }
        }
    }

    fn resolve_author_name(
        &mut self,
        doc: &Document,
        user_id: u64,
        self_author_name: &str,
        self_author_id: u64,
    ) -> String {
        if user_id == 0 {
            return normalize_author(self_author_name);
        }
        if self_author_id != 0 && user_id == self_author_id {
            return normalize_author(self_author_name);
        }
        if let Some(name) = self.user_names.get(&user_id) {
            return name.clone();
        }
        if let Some(name) = resolve_dom_username(doc, user_id) {
            self.user_names.insert(user_id, name.clone());
            return name;
        }
        if self.requested_user_ids.insert(user_id) {
            self.missing_user_ids.push(user_id);
        }
        format!("User {user_id}")
    }

    /// Returns `true` when `pos` lies over any rendered comment pin or the open
    /// comment thread popover, allowing `viewport.rs` to suppress click-through
    /// selection and camera orbit underneath.
    pub fn hit_test_pin(&self, pos: Pos2) -> bool {
        if self.popover_rect.is_some_and(|r| r.contains(pos)) {
            return true;
        }
        self.pin_rects.iter().any(|(_, r)| r.contains(pos))
    }

    /// Projects and draws 3D floating comment pins inside `rect` plus the
    /// anchored comment thread popover when a thread or composer is open.
    ///
    /// Returns `Some(target)` if the user clicked/tapped a 3D comment pin whose
    /// adornee can be selected.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_viewport_overlay(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        doc: &mut Document,
        cam: &Camera,
        author_name: &str,
        author_id: u64,
        is_live_tc: bool,
    ) -> Option<Ref> {
        self.pin_rects.clear();
        self.popover_rect = None;

        if self.cursor_mode {
            let p = ui.painter();
            let text = "Comment cursor — click a part to comment (C or Esc to exit)";
            let font = egui::FontId::proportional(12.0);
            let galley = p.layout_no_wrap(text.to_string(), font, theme::text());
            let pad = egui::vec2(12.0, 6.0);
            let sz = galley.size() + pad * 2.0;
            let pill = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 26.0),
                sz,
            );
            p.rect_filled(pill, 8.0, theme::panel_dark().gamma_multiply(0.94));
            p.rect_stroke(
                pill,
                8.0,
                Stroke::new(1.0, theme::accent()),
                egui::StrokeKind::Inside,
            );
            p.galley(pill.min + pad, galley, theme::text());
        }

        if !self.visible {
            return None;
        }

        let use_native = is_live_tc || has_native_annotations(doc);
        if use_native {
            self.draw_native_overlay(ui, rect, doc, cam, author_name, author_id, is_live_tc)
        } else {
            self.draw_legacy_overlay(ui, rect, doc, cam, author_name, author_id)
        }
    }

    // -------------------------------------------------------------------------
    // Native Roblox Studio AnnotationsService / WorkspaceAnnotation overlay
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn draw_native_overlay(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        doc: &Document,
        cam: &Camera,
        author_name: &str,
        author_id: u64,
        is_live_tc: bool,
    ) -> Option<Ref> {
        if let Some(ann_ref) = self.open_annotation {
            if !doc.exists(ann_ref) {
                self.close_popover();
            }
        }
        if let Some(target) = self.open_target {
            if !doc.exists(target) {
                self.close_popover();
            }
        }

        let native_key = (doc.id, doc.revision);
        if self.cached_native_key != Some(native_key) {
            self.cached_native = all_native_annotations(doc);
            self.cached_native_key = Some(native_key);
        }

        let clip_rect = rect.expand(24.0);
        let mut pins: Vec<ProjectedNativePin> = Vec::with_capacity(self.cached_native.len());
        let mut open_ann_screen_pos: Option<Pos2> = None;

        for ann in &self.cached_native {
            let is_open = self.open_annotation == Some(ann.ann_ref);
            if ann.resolved && !self.show_resolved && !is_open {
                continue;
            }
            let Some(world_pos) = workspace_annotation_world_pos(doc, ann.ann_ref) else {
                continue;
            };
            let Some(screen_pos) = cam.project(rect, world_pos) else {
                continue;
            };
            if is_open {
                open_ann_screen_pos = Some(screen_pos);
            }
            if !clip_rect.contains(screen_pos) {
                continue;
            }
            pins.push(ProjectedNativePin {
                ann: ann.clone(),
                screen_pos,
                dist_sq: cam.pos.distance_squared(world_pos),
            });
        }

        let active_ann = self.open_annotation;
        pins.sort_by(|a, b| {
            let a_open = active_ann == Some(a.ann.ann_ref);
            let b_open = active_ann == Some(b.ann.ann_ref);
            a_open
                .cmp(&b_open)
                .then_with(|| b.dist_sq.total_cmp(&a.dist_sq))
        });

        let mut clicked_adornee: Option<Ref> = None;
        let painter = ui.painter().with_clip_rect(rect);

        for pin in &pins {
            let ann = &pin.ann;
            let is_open = self.open_annotation == Some(ann.ann_ref);
            let total_msgs = 1usize + (ann.reply_count.max(ann.replies.len() as i64) as usize);
            let label_text = if ann.resolved {
                String::new()
            } else if total_msgs > 99 {
                "99+".to_string()
            } else {
                total_msgs.to_string()
            };

            let font = FontId::proportional(11.5);
            let pill_h = 24.0;
            let tail_h = 5.0;
            let icon_sz = 13.0;
            let text_w = if label_text.is_empty() {
                0.0
            } else {
                painter
                    .layout_no_wrap(label_text.clone(), font.clone(), Color32::WHITE)
                    .size()
                    .x
            };
            let pill_w = if label_text.is_empty() {
                26.0
            } else {
                (8.0 + icon_sz + 4.0 + text_w + 8.0).max(34.0)
            };

            let anchor = pin.screen_pos;
            let pill_rect = Rect::from_min_size(
                pos2(anchor.x - pill_w * 0.5, anchor.y - tail_h - pill_h),
                vec2(pill_w, pill_h),
            );
            let hit_w = pill_w.max(34.0);
            let hit_h = (pill_h + tail_h).max(30.0);
            let hit_rect = Rect::from_center_size(
                pos2(anchor.x, pill_rect.center().y + tail_h * 0.35),
                vec2(hit_w, hit_h),
            )
            .intersect(rect);
            if !hit_rect.is_positive() {
                continue;
            }

            let pin_id = ui.id().with(("native_ann_pin", ann.ann_ref));
            let resp = ui.interact(hit_rect, pin_id, Sense::click());
            let hovered = resp.hovered();

            let (fill, border, fg) = if ann.resolved {
                let s = theme::success();
                let alpha = if hovered || is_open { 235 } else { 185 };
                let fill = Color32::from_rgba_unmultiplied(s.r(), s.g(), s.b(), alpha);
                let border = if is_open {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(70)
                };
                (fill, border, Color32::WHITE)
            } else {
                let base = ann
                    .author_color
                    .map(color3_to_egui)
                    .unwrap_or_else(theme::accent);
                let fill = if hovered || is_open {
                    brighten(base, 18)
                } else {
                    base
                };
                let border = if is_open {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(80)
                };
                (fill, border, Color32::WHITE)
            };

            paint_pin_bubble(
                &painter,
                anchor,
                pill_rect,
                fill,
                border,
                fg,
                if ann.resolved { "check" } else { "message-circle" },
                &label_text,
                font,
                icon_sz,
                is_open || hovered,
            );

            let resp = if hovered {
                let author = self.resolve_author_name(doc, ann.author_id, author_name, author_id);
                let snippet: String = ann.contents.chars().take(64).collect();
                let tip = if ann.resolved {
                    format!("{author} (Resolved): {snippet}")
                } else {
                    format!("{author}: {snippet}")
                };
                resp.on_hover_text(tip)
            } else {
                resp
            };

            self.pin_rects.push((ann.ann_ref, hit_rect));

            if resp.clicked() {
                if let Some(adornee) = ann.adornee {
                    clicked_adornee = Some(adornee);
                }
                if self.open_annotation == Some(ann.ann_ref) {
                    self.close_popover();
                } else {
                    self.open_annotation_thread(ann.ann_ref);
                    if is_live_tc
                        && ann.reply_count as usize > ann.replies.len()
                        && self.requested_replies.insert(ann.ann_ref)
                    {
                        self.pending_actions.push(AnnotationAction::LoadReplies {
                            ann_ref: ann.ann_ref,
                        });
                    }
                }
            }
        }

        // Pending "New comment" pin when composing a new comment on a part.
        let mut composer_screen_pos: Option<Pos2> = None;
        if let Some(target) = self.open_target {
            if let Some(world_pos) = self
                .pending_world_pos
                .or_else(|| world_anchor_for(doc, target, None))
            {
                if let Some(screen_pos) = cam.project(rect, world_pos) {
                    composer_screen_pos = Some(screen_pos);
                    if clip_rect.contains(screen_pos) {
                        let font = FontId::proportional(11.5);
                        let pill_h = 24.0;
                        let tail_h = 5.0;
                        let icon_sz = 13.0;
                        let pill_w = 56.0;
                        let pill_rect = Rect::from_min_size(
                            pos2(screen_pos.x - pill_w * 0.5, screen_pos.y - tail_h - pill_h),
                            vec2(pill_w, pill_h),
                        );
                        paint_pin_bubble(
                            &painter,
                            screen_pos,
                            pill_rect,
                            theme::panel(),
                            theme::accent(),
                            theme::text(),
                            "message-circle-plus",
                            "New",
                            font,
                            icon_sz,
                            true,
                        );
                        self.pin_rects.push((target, pill_rect));
                    }
                }
            }
        }

        if let Some(ann_ref) = self.open_annotation {
            if let Some(ann) = read_native_annotation(doc, ann_ref) {
                if is_live_tc
                    && ann.reply_count as usize > ann.replies.len()
                    && self.requested_replies.insert(ann_ref)
                {
                    self.pending_actions
                        .push(AnnotationAction::LoadReplies { ann_ref });
                }
                self.draw_native_thread_popover(
                    ui,
                    rect,
                    doc,
                    &ann,
                    open_ann_screen_pos,
                    author_name,
                    author_id,
                    is_live_tc,
                );
            } else {
                self.close_popover();
            }
        } else if let Some(target) = self.open_target {
            if doc.exists(target) {
                self.draw_native_composer_popover(
                    ui,
                    rect,
                    doc,
                    target,
                    composer_screen_pos,
                    is_live_tc,
                );
            } else {
                self.close_popover();
            }
        }

        clicked_adornee
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_native_composer_popover(
        &mut self,
        ui: &mut Ui,
        viewport_rect: Rect,
        doc: &Document,
        target: Ref,
        pin_screen_pos: Option<Pos2>,
        is_live_tc: bool,
    ) {
        let part_name = doc
            .dom
            .get_by_ref(target)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part".to_string());
        let margin = 8.0;
        let pop_w = (viewport_rect.width() - margin * 2.0).clamp(220.0, 324.0);
        let est_h = 132.0;
        let anchor_pos = popover_anchor(viewport_rect, pin_screen_pos, pop_w, est_h, margin);

        let mut close_requested = false;
        let mut submit_text: Option<String> = None;
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close_requested = true;
        }

        let area_resp = egui::Area::new(Id::new("part_comments_popover"))
            .order(Order::Foreground)
            .fixed_pos(anchor_pos)
            .interactable(true)
            .show(&ctx, |ui| {
                popover_frame().show(ui, |ui| {
                    ui.set_width(pop_w - 20.0);
                    ui.horizontal(|ui| {
                        let (icon_r, _) =
                            ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                        ti::paint(ui.painter(), icon_r, "message-circle-plus", theme::accent());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Comment on {part_name}"))
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, "x", 22.0, theme::text_dim(), theme::text(), "Close")
                                .clicked()
                            {
                                close_requested = true;
                            }
                            let eye_icon = if self.show_resolved { "eye" } else { "eye-off" };
                            let eye_color = if self.show_resolved {
                                theme::accent()
                            } else {
                                theme::text_dim()
                            };
                            let eye_tip = if self.show_resolved {
                                "Hide resolved comments"
                            } else {
                                "Show resolved comments"
                            };
                            if icon_button(ui, eye_icon, 22.0, eye_color, theme::text(), eye_tip)
                                .clicked()
                            {
                                self.show_resolved = !self.show_resolved;
                                if self.show_resolved
                                    && is_live_tc
                                    && self.resolved_requested_doc != Some(doc.id)
                                {
                                    self.resolved_requested_doc = Some(doc.id);
                                    self.pending_actions
                                        .push(AnnotationAction::LoadResolved { count: 50 });
                                }
                            }
                        });
                    });

                    ui.add_space(6.0);
                    let composer_w = (ui.available_width() - 56.0).max(110.0);
                    ui.horizontal(|ui| {
                        let edit_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.draft_text)
                                .hint_text("Add a comment…")
                                .desired_width(composer_w),
                        );
                        if self.focus_draft {
                            edit_resp.request_focus();
                            self.focus_draft = false;
                        }
                        let enter_pressed = edit_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter));
                        let can_send = !self.draft_text.trim().is_empty();
                        let send_btn = egui::Button::new(
                            RichText::new("Post")
                                .size(11.5)
                                .strong()
                                .color(if can_send {
                                    Color32::WHITE
                                } else {
                                    theme::text_dim()
                                }),
                        )
                        .fill(if can_send {
                            theme::accent()
                        } else {
                            theme::panel_alt()
                        })
                        .corner_radius(CornerRadius::same(6));
                        if (enter_pressed || ui.add_enabled(can_send, send_btn).clicked())
                            && can_send
                        {
                            submit_text = Some(std::mem::take(&mut self.draft_text));
                        }
                    });
                });
            });

        self.popover_rect = Some(area_resp.response.rect);

        if let Some(contents) = submit_text {
            let clean = contents.trim().to_string();
            if !clean.is_empty() {
                let world_pos = self
                    .pending_world_pos
                    .or_else(|| world_anchor_for(doc, target, None))
                    .unwrap_or(Vec3::ZERO);
                let adornee_offset = adornee_offset_from_world_pos(doc, Some(target), world_pos);
                self.pending_actions.push(AnnotationAction::CreateRoot {
                    adornee: Some(target),
                    adornee_offset,
                    contents: clean,
                });
                self.open_target = None;
                self.pending_world_pos = None;
            }
        }

        if close_requested {
            self.close_popover();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_native_thread_popover(
        &mut self,
        ui: &mut Ui,
        viewport_rect: Rect,
        doc: &Document,
        ann: &NativeAnnotation,
        pin_screen_pos: Option<Pos2>,
        author_name: &str,
        author_id: u64,
        is_live_tc: bool,
    ) {
        let part_name = ann
            .adornee
            .and_then(|r| doc.dom.get_by_ref(r))
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "World".to_string());
        let now = now_unix();
        let root_author = self.resolve_author_name(doc, ann.author_id, author_name, author_id);
        let root_dot = ann
            .author_color
            .map(color3_to_egui)
            .unwrap_or_else(|| fallback_author_color(ann.author_id));
        let reply_authors: Vec<(String, Color32)> = ann
            .replies
            .iter()
            .map(|r| {
                let name = self.resolve_author_name(doc, r.author_id, author_name, author_id);
                let col = r
                    .author_color
                    .map(color3_to_egui)
                    .unwrap_or_else(|| fallback_author_color(r.author_id));
                (name, col)
            })
            .collect();

        let margin = 8.0;
        let pop_w = (viewport_rect.width() - margin * 2.0).clamp(240.0, 340.0);
        let est_h = (viewport_rect.height() - margin * 2.0).clamp(180.0, 400.0);
        let max_scroll_h = (viewport_rect.height() - 140.0).clamp(96.0, 280.0);
        let anchor_pos = popover_anchor(viewport_rect, pin_screen_pos, pop_w, est_h, margin);

        let mut close_requested = false;
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.editing_annotation.is_some() {
                self.editing_annotation = None;
                self.edit_draft.clear();
            } else {
                close_requested = true;
            }
        }

        let is_root_author = author_id == 0 || ann.author_id == author_id;

        let area_resp = egui::Area::new(Id::new("part_comments_popover"))
            .order(Order::Foreground)
            .fixed_pos(anchor_pos)
            .interactable(true)
            .show(&ctx, |ui| {
                popover_frame().show(ui, |ui| {
                    ui.set_width(pop_w - 20.0);

                    // ------------------------------------------------- Header
                    ui.horizontal(|ui| {
                        let (icon_r, _) =
                            ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                        ti::paint(ui.painter(), icon_r, "message-circle", root_dot);

                        ui.add(
                            egui::Label::new(
                                RichText::new(&part_name)
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );

                        if ann.resolved {
                            egui::Frame::NONE
                                .fill(theme::success().gamma_multiply(0.22))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("Resolved")
                                            .size(10.0)
                                            .strong()
                                            .color(theme::success()),
                                    );
                                });
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, "x", 22.0, theme::text_dim(), theme::text(), "Close")
                                .clicked()
                            {
                                close_requested = true;
                            }

                            let eye_icon = if self.show_resolved { "eye" } else { "eye-off" };
                            let eye_color = if self.show_resolved {
                                theme::accent()
                            } else {
                                theme::text_dim()
                            };
                            let eye_tip = if self.show_resolved {
                                "Hide resolved comments"
                            } else {
                                "Show resolved comments"
                            };
                            if icon_button(ui, eye_icon, 22.0, eye_color, theme::text(), eye_tip)
                                .clicked()
                            {
                                self.show_resolved = !self.show_resolved;
                                if self.show_resolved
                                    && is_live_tc
                                    && self.resolved_requested_doc != Some(doc.id)
                                {
                                    self.resolved_requested_doc = Some(doc.id);
                                    self.pending_actions
                                        .push(AnnotationAction::LoadResolved { count: 50 });
                                }
                            }

                            let resolve_col = if ann.resolved {
                                theme::success()
                            } else {
                                theme::text_dim()
                            };
                            let resolve_tip = if ann.resolved {
                                "Reopen thread"
                            } else {
                                "Resolve thread"
                            };
                            if icon_button(
                                ui,
                                "check",
                                22.0,
                                resolve_col,
                                theme::success(),
                                resolve_tip,
                            )
                            .clicked()
                            {
                                self.pending_actions.push(AnnotationAction::SetResolved {
                                    ann_ref: ann.ann_ref,
                                    resolved: !ann.resolved,
                                });
                            }
                        });
                    });

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // ------------------------------------------- Root + Replies
                    egui::ScrollArea::vertical()
                        .id_salt(("native_ann_scroll", ann.ann_ref))
                        .max_height(max_scroll_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            // Root message card
                            egui::Frame::NONE
                                .fill(if ann.resolved {
                                    theme::panel_dark()
                                } else {
                                    theme::panel_alt()
                                })
                                .stroke(Stroke::new(1.0, theme::divider()))
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        paint_author_dot(ui, root_dot);
                                        ui.label(
                                            RichText::new(&root_author)
                                                .size(11.5)
                                                .strong()
                                                .color(theme::text()),
                                        );
                                        ui.label(
                                            RichText::new(format_relative_time(
                                                ann.created_unix,
                                                now,
                                            ))
                                            .size(10.5)
                                            .color(theme::text_dim()),
                                        );
                                        if is_root_author {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if icon_button(
                                                        ui,
                                                        "trash",
                                                        18.0,
                                                        theme::text_dim(),
                                                        theme::error(),
                                                        "Delete comment",
                                                    )
                                                    .clicked()
                                                    {
                                                        self.pending_actions.push(
                                                            AnnotationAction::Delete {
                                                                ann_ref: ann.ann_ref,
                                                            },
                                                        );
                                                        close_requested = true;
                                                    }
                                                    if icon_button(
                                                        ui,
                                                        "pencil",
                                                        18.0,
                                                        theme::text_dim(),
                                                        theme::accent(),
                                                        "Edit comment",
                                                    )
                                                    .clicked()
                                                    {
                                                        self.editing_annotation = Some(ann.ann_ref);
                                                        self.edit_draft = ann.contents.clone();
                                                        self.focus_edit = true;
                                                    }
                                                },
                                            );
                                        }
                                    });
                                    ui.add_space(3.0);
                                    if self.editing_annotation == Some(ann.ann_ref) {
                                        self.draw_inline_edit(ui, ann.ann_ref);
                                    } else {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&ann.contents)
                                                    .size(12.0)
                                                    .color(if ann.resolved {
                                                        theme::text_dim()
                                                    } else {
                                                        theme::text()
                                                    }),
                                            )
                                            .wrap(),
                                        );
                                    }
                                });

                            // Replies
                            if !ann.replies.is_empty() {
                                ui.add_space(6.0);
                                for (idx, reply) in ann.replies.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(4.0);
                                    }
                                    let (ref r_author, r_dot) = reply_authors[idx];
                                    let is_reply_author =
                                        author_id == 0 || reply.author_id == author_id;
                                    egui::Frame::NONE
                                        .fill(theme::panel_dark())
                                        .stroke(Stroke::new(1.0, theme::divider()))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(8, 5))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                paint_author_dot(ui, r_dot);
                                                ui.label(
                                                    RichText::new(r_author)
                                                        .size(11.0)
                                                        .strong()
                                                        .color(theme::text()),
                                                );
                                                ui.label(
                                                    RichText::new(format_relative_time(
                                                        reply.created_unix,
                                                        now,
                                                    ))
                                                    .size(10.0)
                                                    .color(theme::text_dim()),
                                                );
                                                if is_reply_author {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if icon_button(
                                                                ui,
                                                                "trash",
                                                                16.0,
                                                                theme::text_dim(),
                                                                theme::error(),
                                                                "Delete reply",
                                                            )
                                                            .clicked()
                                                            {
                                                                self.pending_actions.push(
                                                                    AnnotationAction::Delete {
                                                                        ann_ref: reply.ann_ref,
                                                                    },
                                                                );
                                                            }
                                                            if icon_button(
                                                                ui,
                                                                "pencil",
                                                                16.0,
                                                                theme::text_dim(),
                                                                theme::accent(),
                                                                "Edit reply",
                                                            )
                                                            .clicked()
                                                            {
                                                                self.editing_annotation =
                                                                    Some(reply.ann_ref);
                                                                self.edit_draft =
                                                                    reply.contents.clone();
                                                                self.focus_edit = true;
                                                            }
                                                        },
                                                    );
                                                }
                                            });
                                            ui.add_space(2.0);
                                            if self.editing_annotation == Some(reply.ann_ref) {
                                                self.draw_inline_edit(ui, reply.ann_ref);
                                            } else {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&reply.contents)
                                                            .size(11.5)
                                                            .color(theme::text()),
                                                    )
                                                    .wrap(),
                                                );
                                            }
                                        });
                                }
                            } else if ann.loading_replies || ann.reply_count > 0 {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("Loading replies…")
                                        .size(11.0)
                                        .color(theme::text_dim()),
                                );
                            }
                        });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // ---------------------------------------- Reply Composer
                    let composer_w = (ui.available_width() - 56.0).max(110.0);
                    ui.horizontal(|ui| {
                        let edit_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.draft_text)
                                .hint_text("Reply…")
                                .desired_width(composer_w),
                        );
                        if self.focus_draft {
                            edit_resp.request_focus();
                            self.focus_draft = false;
                        }
                        let enter_pressed = edit_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter));
                        let can_send = !self.draft_text.trim().is_empty();
                        let send_btn = egui::Button::new(
                            RichText::new("Reply")
                                .size(11.5)
                                .strong()
                                .color(if can_send {
                                    Color32::WHITE
                                } else {
                                    theme::text_dim()
                                }),
                        )
                        .fill(if can_send {
                            theme::accent()
                        } else {
                            theme::panel_alt()
                        })
                        .corner_radius(CornerRadius::same(6));
                        if (enter_pressed || ui.add_enabled(can_send, send_btn).clicked())
                            && can_send
                        {
                            let text = std::mem::take(&mut self.draft_text);
                            let clean = text.trim().to_string();
                            if !clean.is_empty() {
                                self.pending_actions.push(AnnotationAction::CreateReply {
                                    parent_ann: ann.ann_ref,
                                    contents: clean,
                                });
                            }
                            edit_resp.request_focus();
                        }
                    });
                });
            });

        self.popover_rect = Some(area_resp.response.rect);

        if close_requested {
            self.close_popover();
        }
    }

    fn draw_inline_edit(&mut self, ui: &mut Ui, ann_ref: Ref) {
        let w = (ui.available_width() - 72.0).max(80.0);
        let mut cancel = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.edit_draft)
                    .hint_text("Edit comment…")
                    .desired_width(w),
            );
            if self.focus_edit {
                resp.request_focus();
                self.focus_edit = false;
            }
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let can_save = !self.edit_draft.trim().is_empty();
            let save_btn = egui::Button::new(RichText::new("Save").size(11.0).color(
                if can_save {
                    Color32::WHITE
                } else {
                    theme::text_dim()
                },
            ))
            .fill(if can_save {
                theme::accent()
            } else {
                theme::panel()
            })
            .corner_radius(CornerRadius::same(5));
            if (enter || ui.add_enabled(can_save, save_btn).clicked()) && can_save {
                let text = std::mem::take(&mut self.edit_draft);
                let clean = text.trim().to_string();
                if !clean.is_empty() {
                    self.pending_actions.push(AnnotationAction::Edit {
                        ann_ref,
                        contents: clean,
                    });
                }
                cancel = true;
            }
            if icon_button(ui, "x", 18.0, theme::text_dim(), theme::text(), "Cancel").clicked() {
                cancel = true;
            }
        });
        if cancel {
            self.editing_annotation = None;
            self.edit_draft.clear();
        }
    }

    // -------------------------------------------------------------------------
    // Offline / local `.rbxl` fallback overlay (`_RustudioComments` attribute)
    // -------------------------------------------------------------------------

    fn draw_legacy_overlay(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        doc: &mut Document,
        cam: &Camera,
        author_name: &str,
        author_id: u64,
    ) -> Option<Ref> {
        if let Some(target) = self.open_target {
            if !doc.exists(target) {
                self.close_popover();
            }
        }

        let key = (doc.id, doc.place_attributes_revision);
        if self.cached_key != Some(key) {
            self.cached_entries = all_commented_instances(doc);
            self.cached_key = Some(key);
        }
        if self.cached_entries.is_empty() && self.open_target.is_none() {
            return None;
        }
        let mut entries = self.cached_entries.clone();
        if let Some(open) = self.open_target {
            if !entries.iter().any(|(r, _)| *r == open) {
                entries.push((open, Vec::new()));
            }
        }

        let clip_rect = rect.expand(24.0);
        let mut pins: Vec<ProjectedPin> = Vec::with_capacity(entries.len());
        let mut open_screen_pos: Option<Pos2> = None;

        for (target, comments) in entries {
            let offset = preferred_local_offset(&comments);
            let world_pos = if self.open_target == Some(target) && comments.is_empty() {
                self.pending_world_pos
                    .or_else(|| world_anchor_for(doc, target, offset))
            } else {
                world_anchor_for(doc, target, offset)
            };
            let Some(world_pos) = world_pos else {
                continue;
            };
            let Some(screen_pos) = cam.project(rect, world_pos) else {
                continue;
            };
            if self.open_target == Some(target) {
                open_screen_pos = Some(screen_pos);
            }
            if !clip_rect.contains(screen_pos) {
                continue;
            }
            pins.push(ProjectedPin {
                target,
                comments,
                screen_pos,
                dist_sq: cam.pos.distance_squared(world_pos),
            });
        }

        let active_open = self.open_target;
        pins.sort_by(|a, b| {
            let a_open = active_open == Some(a.target);
            let b_open = active_open == Some(b.target);
            a_open
                .cmp(&b_open)
                .then_with(|| b.dist_sq.total_cmp(&a.dist_sq))
        });

        let mut clicked_target: Option<Ref> = None;
        let painter = ui.painter().with_clip_rect(rect);

        for pin in &pins {
            let open_count = pin.comments.iter().filter(|c| !c.resolved).count();
            let total_count = pin.comments.len();
            let is_open = self.open_target == Some(pin.target);
            let all_resolved = total_count > 0 && open_count == 0;

            let label_text = if total_count == 0 {
                "New".to_string()
            } else if open_count > 99 {
                "99+".to_string()
            } else if open_count > 0 {
                open_count.to_string()
            } else {
                String::new()
            };

            let font = FontId::proportional(11.5);
            let pill_h = 24.0;
            let tail_h = 5.0;
            let icon_sz = 13.0;
            let text_w = if label_text.is_empty() {
                0.0
            } else {
                painter
                    .layout_no_wrap(label_text.clone(), font.clone(), Color32::WHITE)
                    .size()
                    .x
            };
            let pill_w = if label_text.is_empty() {
                26.0
            } else {
                (8.0 + icon_sz + 4.0 + text_w + 8.0).max(34.0)
            };

            let anchor = pin.screen_pos;
            let pill_rect = Rect::from_min_size(
                pos2(anchor.x - pill_w * 0.5, anchor.y - tail_h - pill_h),
                vec2(pill_w, pill_h),
            );
            let hit_w = pill_w.max(34.0);
            let hit_h = (pill_h + tail_h).max(30.0);
            let hit_rect = Rect::from_center_size(
                pos2(anchor.x, pill_rect.center().y + tail_h * 0.35),
                vec2(hit_w, hit_h),
            )
            .intersect(rect);

            if !hit_rect.is_positive() {
                continue;
            }

            let pin_id = ui.id().with(("part_comment_pin", pin.target));
            let resp = ui.interact(hit_rect, pin_id, Sense::click());
            let hovered = resp.hovered();

            let (fill, border, fg) = if open_count > 0 {
                let base = theme::accent();
                let fill = if hovered || is_open {
                    brighten(base, 18)
                } else {
                    base
                };
                let border = if is_open {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(70)
                };
                (fill, border, Color32::WHITE)
            } else if all_resolved {
                let s = theme::success();
                let alpha = if hovered || is_open || self.show_resolved {
                    235
                } else {
                    175
                };
                let fill = Color32::from_rgba_unmultiplied(s.r(), s.g(), s.b(), alpha);
                let border = if is_open {
                    Color32::WHITE
                } else {
                    Color32::from_white_alpha(65)
                };
                (fill, border, Color32::WHITE)
            } else {
                let fill = if hovered {
                    theme::panel_alt()
                } else {
                    theme::panel()
                };
                (fill, theme::accent(), theme::text())
            };

            let icon_name = if all_resolved {
                "check"
            } else if total_count == 0 {
                "message-circle-plus"
            } else {
                "message-circle"
            };

            paint_pin_bubble(
                &painter,
                anchor,
                pill_rect,
                fill,
                border,
                fg,
                icon_name,
                &label_text,
                font,
                icon_sz,
                is_open || hovered,
            );

            let resp = if hovered {
                let part_name = doc
                    .dom
                    .get_by_ref(pin.target)
                    .map(|i| i.name.as_str())
                    .unwrap_or("Instance");
                let summary = if total_count == 0 {
                    format!("{part_name} • Add comment")
                } else if open_count > 0 {
                    format!(
                        "{part_name} • {open_count} open{}",
                        if total_count > open_count {
                            format!(" ({} resolved)", total_count - open_count)
                        } else {
                            String::new()
                        }
                    )
                } else {
                    format!("{part_name} • {total_count} resolved")
                };
                resp.on_hover_text(summary)
            } else {
                resp
            };

            self.pin_rects.push((pin.target, hit_rect));

            if resp.clicked() {
                clicked_target = Some(pin.target);
                if self.open_target == Some(pin.target) {
                    self.close_popover();
                } else {
                    self.open_target = Some(pin.target);
                    self.pending_world_pos = None;
                    self.active_reply_comment = None;
                    self.focus_reply_comment = None;
                    self.focus_draft = total_count == 0;
                }
            }
        }

        if let Some(target) = self.open_target {
            if doc.exists(target) {
                self.draw_popover(
                    ui,
                    rect,
                    doc,
                    target,
                    open_screen_pos,
                    author_name,
                    author_id,
                );
            } else {
                self.close_popover();
            }
        }

        clicked_target
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_popover(
        &mut self,
        ui: &mut Ui,
        viewport_rect: Rect,
        doc: &mut Document,
        target: Ref,
        pin_screen_pos: Option<Pos2>,
        author_name: &str,
        author_id: u64,
    ) {
        let part_name = doc
            .dom
            .get_by_ref(target)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part".to_string());
        let comments = read_comments(doc, target);
        let open_count = comments.iter().filter(|c| !c.resolved).count();
        let resolved_count = comments.len().saturating_sub(open_count);
        let now = now_unix();

        let margin = 8.0;
        let pop_w = (viewport_rect.width() - margin * 2.0).clamp(220.0, 324.0);
        let est_h = (viewport_rect.height() - margin * 2.0).clamp(180.0, 380.0);
        let max_scroll_h = (viewport_rect.height() - 136.0).clamp(96.0, 270.0);
        let anchor_pos = popover_anchor(viewport_rect, pin_screen_pos, pop_w, est_h, margin);

        let mut close_requested = false;
        let mut actions: Vec<PopoverAction> = Vec::new();
        let ctx = ui.ctx().clone();

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close_requested = true;
        }

        let area_resp = egui::Area::new(Id::new("part_comments_popover"))
            .order(Order::Foreground)
            .fixed_pos(anchor_pos)
            .interactable(true)
            .show(&ctx, |ui| {
                popover_frame().show(ui, |ui| {
                    ui.set_width(pop_w - 20.0);

                    ui.horizontal(|ui| {
                        let (icon_r, _) =
                            ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                        ti::paint(ui.painter(), icon_r, "message-circle", theme::accent());

                        ui.add(
                            egui::Label::new(
                                RichText::new(&part_name)
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );

                        if open_count > 0 {
                            let badge = format!("{open_count}");
                            egui::Frame::NONE
                                .fill(theme::accent())
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(badge)
                                            .size(10.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                });
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, "x", 22.0, theme::text_dim(), theme::text(), "Close")
                                .clicked()
                            {
                                close_requested = true;
                            }

                            let eye_icon = if self.show_resolved { "eye" } else { "eye-off" };
                            let eye_color = if self.show_resolved {
                                theme::accent()
                            } else {
                                theme::text_dim()
                            };
                            let eye_tip = if self.show_resolved {
                                "Hide resolved comments"
                            } else {
                                "Show resolved comments"
                            };
                            if icon_button(ui, eye_icon, 22.0, eye_color, theme::text(), eye_tip)
                                .clicked()
                            {
                                self.show_resolved = !self.show_resolved;
                            }
                        });
                    });

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);

                    let visible_comments: Vec<&PartComment> = comments
                        .iter()
                        .filter(|c| self.show_resolved || !c.resolved)
                        .collect();

                    egui::ScrollArea::vertical()
                        .id_salt(("part_comments_scroll", target))
                        .max_height(max_scroll_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if comments.is_empty() {
                                ui.add_space(6.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "No comments on this part yet. Write a note below for your collaborators.",
                                        )
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(6.0);
                            } else if visible_comments.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{resolved_count} resolved comment{} hidden.",
                                            if resolved_count == 1 { "" } else { "s" }
                                        ))
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                    );
                                    if ui
                                        .link(
                                            RichText::new("Show resolved")
                                                .size(11.5)
                                                .color(theme::accent()),
                                        )
                                        .clicked()
                                    {
                                        self.show_resolved = true;
                                    }
                                });
                            } else {
                                for (idx, comment) in visible_comments.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(6.0);
                                    }
                                    self.draw_comment_card(ui, comment, now, &mut actions);
                                }
                                if !self.show_resolved && resolved_count > 0 {
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .link(
                                                RichText::new(format!(
                                                    "Show {resolved_count} resolved comment{}",
                                                    if resolved_count == 1 { "" } else { "s" }
                                                ))
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                            )
                                            .clicked()
                                        {
                                            self.show_resolved = true;
                                        }
                                    });
                                }
                            }
                        });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let composer_w = (ui.available_width() - 56.0).max(110.0);
                    ui.horizontal(|ui| {
                        let edit_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.draft_text)
                                .hint_text("Add a comment…")
                                .desired_width(composer_w),
                        );

                        if self.focus_draft {
                            edit_resp.request_focus();
                            self.focus_draft = false;
                        }

                        let enter_pressed = edit_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter));
                        let can_send = !self.draft_text.trim().is_empty();

                        let send_btn = egui::Button::new(
                            RichText::new("Send")
                                .size(11.5)
                                .strong()
                                .color(if can_send {
                                    Color32::WHITE
                                } else {
                                    theme::text_dim()
                                }),
                        )
                        .fill(if can_send {
                            theme::accent()
                        } else {
                            theme::panel_alt()
                        })
                        .corner_radius(CornerRadius::same(6));

                        let send_clicked = ui.add_enabled(can_send, send_btn).clicked();

                        if (enter_pressed || send_clicked) && can_send {
                            let text = std::mem::take(&mut self.draft_text);
                            actions.push(PopoverAction::AddComment(text));
                            edit_resp.request_focus();
                        }
                    });
                });
            });

        self.popover_rect = Some(area_resp.response.rect);

        for action in actions {
            match action {
                PopoverAction::AddComment(text) => {
                    let local_offset = self
                        .pending_world_pos
                        .take()
                        .map(|wp| adornee_offset_from_world_pos(doc, Some(target), wp));
                    add_comment(doc, target, author_name, author_id, &text, local_offset);
                }
                PopoverAction::AddReply(comment_id, text) => {
                    add_reply(doc, target, comment_id, author_name, author_id, &text);
                    self.reply_drafts.remove(&comment_id);
                }
                PopoverAction::ToggleResolved(comment_id) => {
                    toggle_resolved(doc, target, comment_id);
                }
                PopoverAction::DeleteComment(comment_id) => {
                    delete_comment(doc, target, comment_id);
                    self.reply_drafts.remove(&comment_id);
                    if self.active_reply_comment == Some(comment_id) {
                        self.active_reply_comment = None;
                    }
                }
                PopoverAction::DeleteReply(comment_id, reply_id) => {
                    delete_reply(doc, target, comment_id, reply_id);
                }
            }
        }

        if close_requested {
            self.close_popover();
        }
    }

    fn draw_comment_card(
        &mut self,
        ui: &mut Ui,
        comment: &PartComment,
        now: i64,
        actions: &mut Vec<PopoverAction>,
    ) {
        let card_fill = if comment.resolved {
            theme::panel_dark()
        } else {
            theme::panel_alt()
        };
        let border_col = if comment.resolved {
            Color32::from_rgba_unmultiplied(
                theme::success().r(),
                theme::success().g(),
                theme::success().b(),
                75,
            )
        } else {
            theme::divider()
        };

        egui::Frame::NONE
            .fill(card_fill)
            .stroke(Stroke::new(1.0, border_col))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.horizontal(|ui| {
                    let author_col = if comment.resolved {
                        theme::text_dim()
                    } else {
                        theme::text()
                    };
                    ui.label(
                        RichText::new(&comment.author)
                            .size(11.5)
                            .strong()
                            .color(author_col),
                    );
                    ui.label(
                        RichText::new(format_relative_time(comment.created_unix, now))
                            .size(10.5)
                            .color(theme::text_dim()),
                    );
                    if comment.resolved {
                        ui.label(
                            RichText::new("• Resolved")
                                .size(10.5)
                                .color(theme::success()),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(
                            ui,
                            "trash",
                            18.0,
                            theme::text_dim(),
                            theme::error(),
                            "Delete comment",
                        )
                        .clicked()
                        {
                            actions.push(PopoverAction::DeleteComment(comment.id));
                        }

                        let resolve_col = if comment.resolved {
                            theme::success()
                        } else {
                            theme::text_dim()
                        };
                        let resolve_tip = if comment.resolved {
                            "Reopen comment"
                        } else {
                            "Mark resolved"
                        };
                        if icon_button(
                            ui,
                            "check",
                            18.0,
                            resolve_col,
                            theme::success(),
                            resolve_tip,
                        )
                        .clicked()
                        {
                            actions.push(PopoverAction::ToggleResolved(comment.id));
                        }
                    });
                });

                ui.add_space(2.0);
                let body_col = if comment.resolved {
                    theme::text_dim()
                } else {
                    theme::text()
                };
                ui.add(
                    egui::Label::new(RichText::new(&comment.text).size(12.0).color(body_col))
                        .wrap(),
                );

                if !comment.replies.is_empty() {
                    ui.add_space(5.0);
                    egui::Frame::NONE
                        .fill(theme::panel())
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(7, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (r_idx, reply) in comment.replies.iter().enumerate() {
                                if r_idx > 0 {
                                    ui.add_space(4.0);
                                    ui.separator();
                                    ui.add_space(3.0);
                                }
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&reply.author)
                                            .size(11.0)
                                            .strong()
                                            .color(theme::text()),
                                    );
                                    ui.label(
                                        RichText::new(format_relative_time(
                                            reply.created_unix,
                                            now,
                                        ))
                                        .size(10.0)
                                        .color(theme::text_dim()),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if icon_button(
                                                ui,
                                                "x",
                                                16.0,
                                                theme::text_dim(),
                                                theme::error(),
                                                "Delete reply",
                                            )
                                            .clicked()
                                            {
                                                actions.push(PopoverAction::DeleteReply(
                                                    comment.id, reply.id,
                                                ));
                                            }
                                        },
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&reply.text)
                                            .size(11.5)
                                            .color(theme::text()),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                }

                ui.add_space(4.0);
                if self.active_reply_comment == Some(comment.id) {
                    let draft = self.reply_drafts.entry(comment.id).or_default();
                    let w = (ui.available_width() - 68.0).max(80.0);
                    let mut cancel_reply = false;
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(draft)
                                .hint_text("Write a reply…")
                                .desired_width(w),
                        );
                        if self.focus_reply_comment == Some(comment.id) {
                            resp.request_focus();
                            self.focus_reply_comment = None;
                        }

                        let enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let can_reply = !draft.trim().is_empty();
                        let reply_btn = egui::Button::new(
                            RichText::new("Reply")
                                .size(11.0)
                                .color(if can_reply {
                                    Color32::WHITE
                                } else {
                                    theme::text_dim()
                                }),
                        )
                        .fill(if can_reply {
                            theme::accent()
                        } else {
                            theme::panel()
                        })
                        .corner_radius(CornerRadius::same(5));

                        if (enter || ui.add_enabled(can_reply, reply_btn).clicked()) && can_reply {
                            let text = std::mem::take(draft);
                            actions.push(PopoverAction::AddReply(comment.id, text));
                            cancel_reply = true;
                        }

                        if icon_button(
                            ui,
                            "x",
                            18.0,
                            theme::text_dim(),
                            theme::text(),
                            "Cancel reply",
                        )
                        .clicked()
                        {
                            cancel_reply = true;
                        }
                    });
                    if cancel_reply {
                        self.active_reply_comment = None;
                    }
                } else {
                    ui.horizontal(|ui| {
                        let reply_label = if comment.replies.is_empty() {
                            "Reply".to_string()
                        } else {
                            format!("Reply ({})", comment.replies.len())
                        };
                        if ui
                            .link(
                                RichText::new(reply_label)
                                    .size(11.0)
                                    .color(theme::accent()),
                            )
                            .clicked()
                        {
                            self.active_reply_comment = Some(comment.id);
                            self.focus_reply_comment = Some(comment.id);
                        }
                    });
                }
            });
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_pin_bubble(
    painter: &egui::Painter,
    anchor: Pos2,
    pill_rect: Rect,
    fill: Color32,
    border: Color32,
    fg: Color32,
    icon_name: &str,
    label_text: &str,
    font: FontId,
    icon_sz: f32,
    emphasized: bool,
) {
    let shadow_rect = pill_rect.translate(vec2(0.0, 2.0));
    painter.rect_filled(
        shadow_rect,
        CornerRadius::same(12),
        Color32::from_black_alpha(95),
    );
    let tip = pos2(anchor.x, anchor.y);
    let tri = vec![
        pos2(anchor.x - 4.5, pill_rect.max.y - 1.0),
        pos2(anchor.x + 4.5, pill_rect.max.y - 1.0),
        tip,
    ];
    painter.add(Shape::convex_polygon(tri, fill, Stroke::NONE));
    painter.rect_filled(pill_rect, CornerRadius::same(12), fill);
    painter.rect_stroke(
        pill_rect,
        CornerRadius::same(12),
        Stroke::new(if emphasized { 1.5 } else { 1.0 }, border),
        StrokeKind::Inside,
    );
    if label_text.is_empty() {
        let icon_rect = Rect::from_center_size(pill_rect.center(), vec2(icon_sz, icon_sz));
        ti::paint(painter, icon_rect, icon_name, fg);
    } else {
        let icon_rect = Rect::from_center_size(
            pos2(pill_rect.min.x + 8.0 + icon_sz * 0.5, pill_rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        ti::paint(painter, icon_rect, icon_name, fg);
        painter.text(
            pos2(icon_rect.max.x + 4.0, pill_rect.center().y),
            Align2::LEFT_CENTER,
            label_text,
            font,
            fg,
        );
    }
}

fn paint_author_dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, color);
}

fn popover_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(theme::panel())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(10))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(120),
        })
}

fn popover_anchor(
    viewport_rect: Rect,
    pin_screen_pos: Option<Pos2>,
    pop_w: f32,
    est_h: f32,
    margin: f32,
) -> Pos2 {
    let min_x = viewport_rect.min.x + margin;
    let max_x = (viewport_rect.max.x - margin - pop_w).max(min_x);
    let min_y = viewport_rect.min.y + margin;
    let max_y = (viewport_rect.max.y - margin - est_h).max(min_y);
    if let Some(pin) = pin_screen_pos {
        let prefer_right = pin.x + 24.0;
        let prefer_left = pin.x - pop_w - 24.0;
        let x = if prefer_right + pop_w <= viewport_rect.max.x - margin {
            prefer_right
        } else if prefer_left >= min_x {
            prefer_left
        } else {
            (pin.x - pop_w * 0.5).clamp(min_x, max_x)
        };
        let y = (pin.y - 42.0).clamp(min_y, max_y);
        pos2(x, y)
    } else {
        pos2(max_x, min_y + 4.0)
    }
}

fn icon_button(
    ui: &mut Ui,
    icon: &str,
    size: f32,
    color: Color32,
    hover_color: Color32,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), theme::hover_bg());
    }
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat((size - 6.0).max(10.0)));
    ti::paint(
        ui.painter(),
        icon_rect,
        icon,
        if resp.hovered() { hover_color } else { color },
    );
    resp.on_hover_text(tooltip)
}

fn brighten(c: Color32, delta: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(
        c.r().saturating_add(delta),
        c.g().saturating_add(delta),
        c.b().saturating_add(delta),
        c.a(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use std::f32::consts::FRAC_PI_2;

    fn make_part_in_workspace(doc: &mut Document, name: &str, pos: Vec3, size: Vec3) -> Ref {
        let ws = doc.default_parent();
        doc.insert(ws, doc::new_part(name, 1, pos, size, [160, 160, 160]))
    }

    #[test]
    fn unique_id_to_dashed_matches_studio_uuid_layout() {
        let uid = UniqueId::new(1, 0x6b17_df3f, 0x2789_0360_a77b_c67au64 as i64);
        let dashed = unique_id_to_dashed(&uid);
        assert_eq!(dashed.len(), 36);
        assert_eq!(dashed, "27890360-a77b-c67a-6b17-df3f00000001");
    }

    #[test]
    fn native_workspace_annotation_coordinate_round_trip() {
        let mut doc = Document::new_place();
        let part = make_part_in_workspace(
            &mut doc,
            "RotatedBlock",
            Vec3::new(12.0, 5.0, -8.0),
            Vec3::new(4.0, 2.0, 6.0),
        );
        let rotated = Xform {
            pos: Vec3::new(12.0, 5.0, -8.0),
            rot: glam::Mat3::from_rotation_y(FRAC_PI_2),
        };
        doc.set_props(
            "Rotate",
            vec![(part, ustr("CFrame"), Variant::CFrame(rotated.to_cframe()))],
            None,
        );

        let clicked_world = Vec3::new(14.5, 6.25, -6.0);
        let offset = adornee_offset_from_world_pos(&doc, Some(part), clicked_world);

        let svc = doc
            .dom
            .insert(doc.dom.root_ref(), InstanceBuilder::new("AnnotationsService"));
        let ann = doc.dom.insert(
            svc,
            InstanceBuilder::new("WorkspaceAnnotation")
                .with_property("Adornee", Variant::Ref(part))
                .with_property(
                    "AdorneeOffset",
                    Variant::Vector3(rbx_types::Vector3::new(offset[0], offset[1], offset[2])),
                )
                .with_property("Contents", Variant::String("Check bevel".into()))
                .with_property("AuthorId", Variant::Int64(42)),
        );

        let resolved_world = workspace_annotation_world_pos(&doc, ann).expect("world pos");
        assert!((resolved_world - clicked_world).length() < 1e-4);

        // Unattached world annotation (Adornee = nil) returns AdorneeOffset directly.
        let world_only = doc.dom.insert(
            svc,
            InstanceBuilder::new("WorkspaceAnnotation")
                .with_property(
                    "AdorneeOffset",
                    Variant::Vector3(rbx_types::Vector3::new(1.0, 2.0, 3.0)),
                )
                .with_property("Contents", Variant::String("Floating note".into())),
        );
        let pos = workspace_annotation_world_pos(&doc, world_only).expect("world only pos");
        assert!((pos - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-4);
    }

    #[test]
    fn native_annotations_read_threads_and_replies_from_annotations_service() {
        let mut doc = Document::new_place();
        let part = make_part_in_workspace(&mut doc, "Tower", Vec3::ZERO, Vec3::splat(4.0));
        let svc = doc
            .dom
            .insert(doc.dom.root_ref(), InstanceBuilder::new("AnnotationsService"));
        let uid_root = new_annotation_unique_id();
        let root_ann = doc.dom.insert(
            svc,
            InstanceBuilder::new("WorkspaceAnnotation")
                .with_property("Adornee", Variant::Ref(part))
                .with_property("AdorneeOffset", Variant::Vector3(rbx_types::Vector3::new(0.0, 2.0, 0.0)))
                .with_property("AuthorId", Variant::Int64(100))
                .with_property("Contents", Variant::String("Root comment".into()))
                .with_property("CreationTimeUnix", Variant::Int64(1000))
                .with_property("ReplyCount", Variant::Int64(1))
                .with_property("UniqueId", Variant::UniqueId(uid_root)),
        );
        let _reply_ann = doc.dom.insert(
            root_ann,
            InstanceBuilder::new("WorkspaceAnnotation")
                .with_property("AuthorId", Variant::Int64(200))
                .with_property("Contents", Variant::String("Reply text".into()))
                .with_property("CreationTimeUnix", Variant::Int64(1005)),
        );

        assert!(has_native_annotations(&doc));
        let all = all_native_annotations(&doc);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].adornee, Some(part));
        assert_eq!(all[0].contents, "Root comment");
        assert_eq!(all[0].unique_id_str, unique_id_to_dashed(&uid_root));
        assert_eq!(all[0].replies.len(), 1);
        assert_eq!(all[0].replies[0].contents, "Reply text");
        assert_eq!(comment_counts(&doc, part), (1, 1));
    }

    #[test]
    fn round_trip_crud_preserves_user_attributes_and_cleans_up() {
        let mut doc = Document::new_place();
        let part = make_part_in_workspace(&mut doc, "BridgeDeck", Vec3::ZERO, Vec3::new(10.0, 2.0, 6.0));

        let mut initial_attrs = Attributes::new();
        initial_attrs.insert("Damage".to_string(), Variant::Float64(25.0));
        initial_attrs.insert("Team".to_string(), Variant::String("Blue".to_string()));
        doc.set_props(
            "Seed User Attributes",
            vec![(part, ustr("Attributes"), Variant::Attributes(initial_attrs))],
            None,
        );

        let c1 = add_comment(
            &mut doc,
            part,
            "Builderman",
            156,
            "Needs guardrails on the east edge",
            Some([1.5, 1.0, 0.0]),
        )
        .expect("comment created");
        assert_eq!(c1.author, "Builderman");
        assert_eq!(c1.author_id, 156);
        assert!(!c1.resolved);
        assert_eq!(c1.local_offset, Some([1.5, 1.0, 0.0]));

        assert!(add_comment(&mut doc, part, "Builderman", 156, "   ", None).is_none());

        let r1 = add_reply(&mut doc, part, c1.id, "Alice", 42, "On it!")
            .expect("reply created");
        assert_eq!(r1.author, "Alice");
        assert_eq!(r1.text, "On it!");

        let stored = read_comments(&doc, part);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, c1.id);
        assert_eq!(stored[0].replies.len(), 1);
        assert_eq!(stored[0].replies[0].id, r1.id);
        assert_eq!(comment_counts(&doc, part), (1, 1));

        assert_eq!(toggle_resolved(&mut doc, part, c1.id), Some(true));
        assert_eq!(comment_counts(&doc, part), (0, 1));
        assert_eq!(toggle_resolved(&mut doc, part, c1.id), Some(false));
        assert_eq!(comment_counts(&doc, part), (1, 1));

        assert!(delete_reply(&mut doc, part, c1.id, r1.id));
        assert!(read_comments(&doc, part)[0].replies.is_empty());
        assert!(delete_comment(&mut doc, part, c1.id));
        assert!(read_comments(&doc, part).is_empty());

        let inst = doc.dom.get_by_ref(part).unwrap();
        let Some(Variant::Attributes(attrs)) = inst.properties.get(&ustr("Attributes")) else {
            panic!("Attributes property should still hold user attributes");
        };
        assert!(attrs.get(COMMENTS_ATTR_KEY).is_none());
        assert_eq!(attrs.get("Damage"), Some(&Variant::Float64(25.0)));
        assert_eq!(attrs.get("Team"), Some(&Variant::String("Blue".to_string())));
    }

    #[test]
    fn undo_redo_integrates_with_document_history() {
        let mut doc = Document::new_place();
        let part = make_part_in_workspace(&mut doc, "SpawnPad", Vec3::ZERO, Vec3::new(6.0, 1.0, 6.0));

        let c1 = add_comment(&mut doc, part, "", 0, "Center this pad", None)
            .expect("comment added");
        assert_eq!(c1.author, "Local");
        assert_eq!(read_comments(&doc, part).len(), 1);

        assert_eq!(toggle_resolved(&mut doc, part, c1.id), Some(true));
        assert!(read_comments(&doc, part)[0].resolved);

        assert!(doc.undo().is_some());
        let after_undo_resolve = read_comments(&doc, part);
        assert_eq!(after_undo_resolve.len(), 1);
        assert!(!after_undo_resolve[0].resolved);

        assert!(doc.undo().is_some());
        assert!(read_comments(&doc, part).is_empty());

        assert!(doc.redo().is_some());
        let after_redo_add = read_comments(&doc, part);
        assert_eq!(after_redo_add.len(), 1);
        assert_eq!(after_redo_add[0].text, "Center this pad");
        assert!(!after_redo_add[0].resolved);

        assert!(doc.redo().is_some());
        assert!(read_comments(&doc, part)[0].resolved);
    }

    #[test]
    fn world_anchor_handles_base_part_with_and_without_local_offset() {
        let mut doc = Document::new_place();
        let part = make_part_in_workspace(
            &mut doc,
            "Pillar",
            Vec3::new(10.0, 4.0, -2.0),
            Vec3::new(2.0, 6.0, 2.0),
        );

        let top = world_anchor_for(&doc, part, None).expect("anchor exists");
        assert!((top - Vec3::new(10.0, 4.0 + 3.0 + DEFAULT_PIN_LIFT, -2.0)).length() < 1e-4);

        let rotated = Xform {
            pos: Vec3::new(10.0, 4.0, -2.0),
            rot: glam::Mat3::from_rotation_y(FRAC_PI_2),
        };
        doc.set_props(
            "Rotate Pillar",
            vec![(part, ustr("CFrame"), Variant::CFrame(rotated.to_cframe()))],
            None,
        );

        let offset = [2.0, 1.0, 0.0];
        let anchored = world_anchor_for(&doc, part, Some(offset)).expect("offset anchor");
        let expected = rotated.apply(Vec3::from_array(offset));
        assert!((anchored - expected).length() < 1e-4);
    }

    #[test]
    fn world_anchor_handles_model_primary_part_and_child_centroid() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Arch"));

        let left = doc.insert(
            model,
            doc::new_part("Left", 1, Vec3::new(0.0, 3.0, 0.0), Vec3::new(2.0, 2.0, 2.0), [200, 200, 200]),
        );
        let _right = doc.insert(
            model,
            doc::new_part("Right", 1, Vec3::new(10.0, 5.0, 0.0), Vec3::new(2.0, 2.0, 2.0), [200, 200, 200]),
        );

        let centroid_top = world_anchor_for(&doc, model, None).expect("model centroid anchor");
        assert!((centroid_top - Vec3::new(5.0, 6.0 + DEFAULT_PIN_LIFT, 0.0)).length() < 1e-4);

        doc.set_props(
            "Set PrimaryPart",
            vec![(model, ustr("PrimaryPart"), Variant::Ref(left))],
            None,
        );
        let primary_top = world_anchor_for(&doc, model, None).expect("primary part anchor");
        assert!((primary_top - Vec3::new(0.0, 4.0 + DEFAULT_PIN_LIFT, 0.0)).length() < 1e-4);
    }

    #[test]
    fn all_commented_instances_scans_workspace_and_skips_uncommented() {
        let mut doc = Document::new_place();
        let a = make_part_in_workspace(&mut doc, "PartA", Vec3::ZERO, Vec3::ONE);
        let _b = make_part_in_workspace(&mut doc, "PartB", Vec3::X * 5.0, Vec3::ONE);
        let c = make_part_in_workspace(&mut doc, "PartC", Vec3::X * 10.0, Vec3::ONE);

        add_comment(&mut doc, a, "Dev1", 1, "Check lighting", None);
        add_comment(&mut doc, c, "Dev2", 2, "Fix collision", None);

        let found = all_commented_instances(&doc);
        assert_eq!(found.len(), 2);
        let refs: Vec<Ref> = found.iter().map(|(r, _)| *r).collect();
        assert!(refs.contains(&a));
        assert!(refs.contains(&c));
    }

    #[test]
    fn format_relative_time_covers_buckets() {
        let now = 1_700_000_000;
        assert_eq!(format_relative_time(now + 10, now), "just now");
        assert_eq!(format_relative_time(now - 30, now), "just now");
        assert_eq!(format_relative_time(now - 300, now), "5m ago");
        assert_eq!(format_relative_time(now - 7_200, now), "2h ago");
        assert_eq!(format_relative_time(now - 86_400 * 4, now), "4d ago");
        assert_eq!(format_relative_time(now - 86_400 * 65, now), "2mo ago");
        assert_eq!(format_relative_time(now - 86_400 * 400, now), "1y ago");
    }

    #[test]
    fn state_hit_test_and_open_composer() {
        let mut state = PartCommentsState::default();
        assert!(state.visible);
        assert!(!state.show_resolved);

        let r = Ref::new();
        state.visible = false;
        state.open_composer(r);
        assert!(state.visible);
        assert_eq!(state.open_target, Some(r));
        assert!(state.focus_draft);

        let pin_rect = Rect::from_min_size(pos2(100.0, 100.0), vec2(36.0, 30.0));
        state.pin_rects.push((r, pin_rect));
        assert!(state.hit_test_pin(pos2(115.0, 115.0)));
        assert!(!state.hit_test_pin(pos2(20.0, 20.0)));

        state.close_popover();
        assert_eq!(state.open_target, None);
    }
}
