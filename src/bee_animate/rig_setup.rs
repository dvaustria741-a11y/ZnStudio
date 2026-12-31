//! One-click & full-control Model and Accessory rigging for Clip Editor+.
//!
//! Produces 100% native Roblox rigs (`AnimationController` + `Animator` +
//! `Motor6D` joints) so any animated `Model` or `Accessory` edits with full
//! Clip Editor+ gizmos/curves and publishes as a standard Roblox `Animation`.

use std::collections::{HashMap, HashSet};

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::attachment::model_pivot;
use rustudio_core::body::{is_rigid_joint, joint_frames, joint_parts};
use rustudio_core::doc::{self, Document};
use rustudio_core::math::{cf_inv, cf_mul, Xform};

use crate::anim_editor::rig;
use crate::anim_editor::state::ValidationSeverity;

const IDENTITY: Xform = Xform {
    pos: Vec3::ZERO,
    rot: Mat3::IDENTITY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelRigMode {
    /// Every non-root BasePart gets its own Motor6D so each piece can animate.
    #[default]
    AllParts,
    /// Direct child Models / Accessories act as rigid limbs (1 Motor6D each).
    SubModelsAsLimbs,
    /// Welds all parts together and drives the whole model with one Motor6D.
    WholeModel,
}

impl ModelRigMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllParts => "All parts (separate joints)",
            Self::SubModelsAsLimbs => "Sub-models as limbs",
            Self::WholeModel => "Whole model (single joint)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JointPivotMode {
    /// Joint rotates around the child part's center (`C1 = Identity`).
    #[default]
    ChildCenter,
    /// Joint rotates halfway between parent and child (hinge-like).
    Midpoint,
    /// Joint rotates around the parent part's center (`C0 = Identity`).
    ParentCenter,
    /// Preserves an existing `AccessoryWeld` / `RigidConstraint` pivot when available.
    AttachmentPoint,
}

impl JointPivotMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ChildCenter => "Child center",
            Self::Midpoint => "Midpoint (hinge)",
            Self::ParentCenter => "Parent center",
            Self::AttachmentPoint => "Attachment point",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootChoice {
    /// Inserts an invisible, anchored `RootPart` at the model's pivot so every
    /// visible part can animate freely.
    CreateRootPart,
    /// Uses an existing BasePart inside the model as the anchored root.
    UseExisting(Ref),
}

impl Default for RootChoice {
    fn default() -> Self {
        Self::CreateRootPart
    }
}

#[derive(Debug, Clone)]
pub struct ModelRigOptions {
    pub mode: ModelRigMode,
    pub root: RootChoice,
    pub pivot: JointPivotMode,
    pub unanchor_moving_parts: bool,
    pub fix_duplicate_names: bool,
}

impl Default for ModelRigOptions {
    fn default() -> Self {
        Self {
            mode: ModelRigMode::AllParts,
            root: RootChoice::CreateRootPart,
            pivot: JointPivotMode::ChildCenter,
            unanchor_moving_parts: true,
            fix_duplicate_names: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RigModelResult {
    pub model_ref: Ref,
    pub root_part_ref: Ref,
    pub motor_count: usize,
    pub first_joint_part: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct JointOpResult {
    pub motor_ref: Ref,
    pub part1_name: String,
    pub renamed_from: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessoryAnimStatus {
    Animated {
        motor_ref: Ref,
        parent_part_ref: Ref,
        parent_part_name: String,
    },
    Welded {
        weld_ref: Ref,
        parent_part_ref: Ref,
        parent_part_name: String,
    },
    Unattached,
}

#[derive(Debug, Clone)]
pub struct RigAccessoryInfo {
    pub acc_ref: Ref,
    pub name: String,
    pub handle_ref: Option<Ref>,
    pub handle_name: String,
    pub extra_parts: usize,
    pub status: AccessoryAnimStatus,
}

#[derive(Debug, Clone)]
pub struct RigJointEntry {
    pub motor_ref: Ref,
    pub motor_name: String,
    pub part0_ref: Ref,
    pub part0_name: String,
    pub part1_ref: Ref,
    pub part1_name: String,
}

#[derive(Debug, Clone)]
pub enum SelectionRigCandidate {
    /// A plain `Model` that is not yet a valid animation rig (or has errors).
    UnriggedModel {
        model_ref: Ref,
        name: String,
        part_count: usize,
        submodel_count: usize,
        has_controller: bool,
        has_joints: bool,
    },
    /// A standalone `Accessory` outside any valid rig.
    StandaloneAccessory {
        acc_ref: Ref,
        name: String,
        part_count: usize,
    },
}

// ============================================================================
// Inspection & Discovery Helpers
// ============================================================================

fn is_base_part(doc: &Document, r: Ref) -> bool {
    doc.class_of(r)
        .is_some_and(|c| doc::is_a(c.as_str(), "BasePart"))
}

fn ref_prop(doc: &Document, r: Ref, key: &str) -> Option<Ref> {
    match doc.prop(r, key) {
        Some(Variant::Ref(x)) if x.is_some() && doc.exists(x) => Some(x),
        _ => None,
    }
}

fn cframe_of(doc: &Document, r: Ref) -> Xform {
    match doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => IDENTITY,
    }
}

fn cframe_prop(doc: &Document, r: Ref, key: &str) -> Xform {
    match doc.prop(r, key) {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => IDENTITY,
    }
}

fn collect_descendants(doc: &Document, root: Ref) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    if let Some(inst) = doc.dom.get_by_ref(root) {
        for &c in inst.children().iter().rev() {
            stack.push(c);
        }
    }
    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if inst.name == "AnimSaves" || inst.name == "RBX_ANIMSAVES" {
            continue;
        }
        out.push(r);
        for &c in inst.children().iter().rev() {
            stack.push(c);
        }
    }
    out
}

pub fn collect_base_parts(doc: &Document, root: Ref) -> Vec<Ref> {
    collect_descendants(doc, root)
        .into_iter()
        .filter(|&r| is_base_part(doc, r))
        .collect()
}

/// Finds the `Handle` (or first descendant `BasePart`) of an `Accessory`.
pub fn find_accessory_handle(doc: &Document, acc_ref: Ref) -> Option<Ref> {
    let inst = doc.dom.get_by_ref(acc_ref)?;
    if let Some(&h) = inst.children().iter().find(|&&c| {
        is_base_part(doc, c)
            && doc
                .dom
                .get_by_ref(c)
                .is_some_and(|ci| ci.name == "Handle")
    }) {
        return Some(h);
    }
    if let Some(&h) = inst.children().iter().find(|&&c| is_base_part(doc, c)) {
        return Some(h);
    }
    collect_base_parts(doc, acc_ref).into_iter().next()
}

/// Suggests the most intuitive default rigging mode for `model`.
pub fn suggested_rig_mode(doc: &Document, model: Ref) -> ModelRigMode {
    let parts = collect_base_parts(doc, model);
    if parts.len() <= 1 {
        return ModelRigMode::AllParts;
    }
    let has_submodels = doc.dom.get_by_ref(model).is_some_and(|m| {
        m.children().iter().any(|&c| {
            matches!(
                doc.class_of(c).as_deref(),
                Some("Model") | Some("Accessory")
            ) && !collect_base_parts(doc, c).is_empty()
        })
    });
    if has_submodels || parts.len() > 16 {
        ModelRigMode::SubModelsAsLimbs
    } else {
        ModelRigMode::AllParts
    }
}

/// Inspects the current Explorer selection for a plain `Model` or standalone
/// `Accessory` that isn't yet a valid animation rig.
pub fn selection_rig_candidate(doc: &Document) -> Option<SelectionRigCandidate> {
    let &sel = doc.selection.first()?;
    // Walk upward from the selection; if it's already inside a valid rig with
    // no validation errors, don't suggest rigging it as a new standalone model.
    let mut first_model = None;
    let mut first_accessory = None;
    let mut cur = sel;
    while let Some(inst) = doc.dom.get_by_ref(cur) {
        let cls = inst.class.as_str();
        if cls == "Workspace" || doc::is_service(cls) {
            break;
        }
        if rig::is_valid_rig_candidate(doc, cur) {
            let issues = rig::validate_rig(doc, cur);
            let has_errors = issues
                .iter()
                .any(|i| i.severity == ValidationSeverity::Error);
            if !has_errors {
                return None;
            }
            // Invalid rig (e.g., has AnimationController but no Motor6Ds yet).
            if first_model.is_none() {
                first_model = Some(cur);
            }
        } else if cls == "Model" && first_model.is_none() {
            first_model = Some(cur);
        } else if cls == "Accessory" && first_accessory.is_none() {
            first_accessory = Some(cur);
        }
        cur = inst.parent();
    }

    if let Some(model_ref) = first_model {
        let parts = collect_base_parts(doc, model_ref);
        if parts.is_empty() {
            return None;
        }
        let inst = doc.dom.get_by_ref(model_ref)?;
        let submodel_count = inst
            .children()
            .iter()
            .filter(|&&c| {
                matches!(
                    doc.class_of(c).as_deref(),
                    Some("Model") | Some("Accessory")
                ) && !collect_base_parts(doc, c).is_empty()
            })
            .count();
        let has_controller = inst.children().iter().any(|&c| {
            matches!(
                doc.class_of(c).as_deref(),
                Some("Humanoid") | Some("AnimationController")
            )
        });
        let has_joints = collect_descendants(doc, model_ref).iter().any(|&r| {
            matches!(
                doc.class_of(r).as_deref(),
                Some("Motor6D") | Some("AnimationConstraint") | Some("Bone")
            )
        });
        return Some(SelectionRigCandidate::UnriggedModel {
            model_ref,
            name: inst.name.clone(),
            part_count: parts.len(),
            submodel_count,
            has_controller,
            has_joints,
        });
    }

    if let Some(acc_ref) = first_accessory {
        let parts = collect_base_parts(doc, acc_ref);
        if parts.is_empty() {
            return None;
        }
        let name = doc
            .dom
            .get_by_ref(acc_ref)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Accessory".into());
        return Some(SelectionRigCandidate::StandaloneAccessory {
            acc_ref,
            name,
            part_count: parts.len(),
        });
    }

    None
}

/// Checks whether the current Explorer selection is an external `Model`,
/// `Accessory`, or `BasePart` that can be attached into `active_rig`.
pub fn selection_attachable_to_rig(
    doc: &Document,
    active_rig: Ref,
) -> Option<(Ref, String, String, usize)> {
    let &sel = doc.selection.first()?;
    if sel == active_rig || doc.is_ancestor(active_rig, sel) || doc.is_ancestor(sel, active_rig) {
        return None;
    }
    if !doc.can_edit_structure(sel) {
        return None;
    }
    let inst = doc.dom.get_by_ref(sel)?;
    let cls = inst.class.as_str();
    if cls == "Model" || cls == "Accessory" {
        let count = collect_base_parts(doc, sel).len();
        if count == 0 {
            return None;
        }
        Some((sel, inst.name.clone(), cls.to_string(), count))
    } else if doc::is_a(cls, "BasePart") {
        Some((sel, inst.name.clone(), cls.to_string(), 1))
    } else {
        None
    }
}

fn rigid_constraint_endpoints(doc: &Document, r: Ref) -> Option<(Ref, Xform, Ref, Xform)> {
    let a0 = ref_prop(doc, r, "Attachment0")?;
    let a1 = ref_prop(doc, r, "Attachment1")?;
    let p0 = doc.dom.get_by_ref(a0)?.parent();
    let p1 = doc.dom.get_by_ref(a1)?.parent();
    if !is_base_part(doc, p0) || !is_base_part(doc, p1) {
        return None;
    }
    Some((p0, cframe_prop(doc, a0, "CFrame"), p1, cframe_prop(doc, a1, "CFrame")))
}

/// Lists every `Accessory` inside `rig_model` along with its animation status.
pub fn scan_rig_accessories(doc: &Document, rig_model: Ref) -> Vec<RigAccessoryInfo> {
    let descendants = collect_descendants(doc, rig_model);
    let desc_set: HashSet<Ref> = descendants.iter().copied().collect();

    let mut motors: Vec<(Ref, Ref, Ref)> = Vec::new();
    let mut welds: Vec<(Ref, Ref, Ref, bool)> = Vec::new();
    for &r in &descendants {
        let Some(cls) = doc.class_of(r) else {
            continue;
        };
        let cs = cls.as_str();
        if cs == "Motor6D" {
            if let (Some(p0), Some(p1)) = (ref_prop(doc, r, "Part0"), ref_prop(doc, r, "Part1")) {
                motors.push((r, p0, p1));
            }
        } else if cs == "RigidConstraint" {
            if let Some((p0, _, p1, _)) = rigid_constraint_endpoints(doc, r) {
                let is_acc_weld = doc
                    .dom
                    .get_by_ref(r)
                    .is_some_and(|i| i.name.contains("Accessory"));
                welds.push((r, p0, p1, is_acc_weld));
            }
        } else if is_rigid_joint(cs) && cs != "AnimationConstraint" {
            if let Some((p0, p1)) = joint_parts(doc, r) {
                let is_acc_weld = doc
                    .dom
                    .get_by_ref(r)
                    .is_some_and(|i| i.name == "AccessoryWeld");
                welds.push((r, p0, p1, is_acc_weld));
            }
        }
    }

    let mut out = Vec::new();
    for &acc_ref in &descendants {
        if doc.class_of(acc_ref).as_deref() != Some("Accessory") {
            continue;
        }
        let name = doc
            .dom
            .get_by_ref(acc_ref)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Accessory".into());
        let handle_ref = find_accessory_handle(doc, acc_ref);
        let handle_name = handle_ref
            .and_then(|h| doc.dom.get_by_ref(h).map(|i| i.name.clone()))
            .unwrap_or_default();
        let all_parts = collect_base_parts(doc, acc_ref);
        let extra_parts = all_parts.len().saturating_sub(usize::from(handle_ref.is_some()));

        let status = if let Some(href) = handle_ref {
            let acc_parts: HashSet<Ref> = all_parts.iter().copied().collect();
            if let Some(&(mref, p0, _)) = motors.iter().find(|&&(_, _, p1)| p1 == href) {
                let p0_name = doc
                    .dom
                    .get_by_ref(p0)
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| "?".into());
                AccessoryAnimStatus::Animated {
                    motor_ref: mref,
                    parent_part_ref: p0,
                    parent_part_name: p0_name,
                }
            } else {
                // Prefer AccessoryWeld / AccessoryRigidConstraint connecting handle to a body part outside the accessory.
                let found_weld = welds
                    .iter()
                    .filter_map(|&(wref, p0, p1, pref)| {
                        let body = if p0 == href && desc_set.contains(&p1) && !acc_parts.contains(&p1)
                        {
                            Some(p1)
                        } else if p1 == href && desc_set.contains(&p0) && !acc_parts.contains(&p0) {
                            Some(p0)
                        } else {
                            None
                        }?;
                        Some((wref, body, pref))
                    })
                    .max_by_key(|&(_, _, pref)| pref);
                if let Some((wref, body, _)) = found_weld {
                    let body_name = doc
                        .dom
                        .get_by_ref(body)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "?".into());
                    AccessoryAnimStatus::Welded {
                        weld_ref: wref,
                        parent_part_ref: body,
                        parent_part_name: body_name,
                    }
                } else {
                    AccessoryAnimStatus::Unattached
                }
            }
        } else {
            AccessoryAnimStatus::Unattached
        };

        out.push(RigAccessoryInfo {
            acc_ref,
            name,
            handle_ref,
            handle_name,
            extra_parts,
            status,
        });
    }
    out
}

/// Lists all `Motor6D` joints inside `rig_model`.
pub fn list_rig_motors(doc: &Document, rig_model: Ref) -> Vec<RigJointEntry> {
    let mut out = Vec::new();
    for r in collect_descendants(doc, rig_model) {
        if doc.class_of(r).as_deref() != Some("Motor6D") {
            continue;
        }
        let (Some(p0), Some(p1)) = (ref_prop(doc, r, "Part0"), ref_prop(doc, r, "Part1")) else {
            continue;
        };
        let motor_name = doc
            .dom
            .get_by_ref(r)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let part0_name = doc
            .dom
            .get_by_ref(p0)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let part1_name = doc
            .dom
            .get_by_ref(p1)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        out.push(RigJointEntry {
            motor_ref: r,
            motor_name,
            part0_ref: p0,
            part0_name,
            part1_ref: p1,
            part1_name,
        });
    }
    out
}

/// Lists `BasePart`s inside `rig_model` that aren't the root part and aren't
/// driven by any `Motor6D` or rigid weld yet.
pub fn find_loose_parts(doc: &Document, rig_model: Ref, root_part: Option<Ref>) -> Vec<Ref> {
    let descendants = collect_descendants(doc, rig_model);
    let mut connected: HashSet<Ref> = HashSet::new();
    if let Some(rp) = root_part {
        connected.insert(rp);
    }
    for &r in &descendants {
        let Some(cls) = doc.class_of(r) else {
            continue;
        };
        let cs = cls.as_str();
        if cs == "Motor6D" {
            if let Some(p1) = ref_prop(doc, r, "Part1") {
                connected.insert(p1);
            }
            if let Some(p0) = ref_prop(doc, r, "Part0") {
                connected.insert(p0);
            }
        } else if cs == "RigidConstraint" {
            if let Some((p0, _, p1, _)) = rigid_constraint_endpoints(doc, r) {
                connected.insert(p0);
                connected.insert(p1);
            }
        } else if is_rigid_joint(cs) {
            if let Some((p0, p1)) = joint_parts(doc, r) {
                connected.insert(p0);
                connected.insert(p1);
            }
        }
    }
    descendants
        .into_iter()
        .filter(|&r| is_base_part(doc, r) && !connected.contains(&r))
        .collect()
}

// ============================================================================
// Math & Naming Helpers
// ============================================================================

/// Computes `(C0, C1)` for a `Motor6D(Part0, Part1)` so that at `Transform = I`,
/// `Part0.CFrame * C0 * C1^-1 == Part1.CFrame` while placing the rotation pivot
/// according to `pivot`.
pub fn compute_motor_frames(cf0: Xform, cf1: Xform, pivot: JointPivotMode) -> (Xform, Xform) {
    match pivot {
        JointPivotMode::ChildCenter | JointPivotMode::AttachmentPoint => {
            // Part0 * (cf0^-1 * cf1) * I^-1 == cf1
            (cf_mul(&cf_inv(&cf0), &cf1), IDENTITY)
        }
        JointPivotMode::ParentCenter => {
            // Part0 * I * (cf1^-1 * cf0)^-1 == cf0 * cf0^-1 * cf1 == cf1
            (IDENTITY, cf_mul(&cf_inv(&cf1), &cf0))
        }
        JointPivotMode::Midpoint => {
            let mid = Xform {
                pos: (cf0.pos + cf1.pos) * 0.5,
                rot: cf0.rot,
            };
            (cf_mul(&cf_inv(&cf0), &mid), cf_mul(&cf_inv(&cf1), &mid))
        }
    }
}

fn sanitize_identifier(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ' ')
        .collect();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        "Part".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Collects all part & bone names currently participating in joints on `rig_model`.
fn used_joint_names(doc: &Document, rig_model: Ref, exclude: Option<Ref>) -> HashSet<String> {
    let mut used = HashSet::new();
    let descendants = collect_descendants(doc, rig_model);
    if let Some(pp) = ref_prop(doc, rig_model, "PrimaryPart") {
        if Some(pp) != exclude {
            if let Some(i) = doc.dom.get_by_ref(pp) {
                used.insert(i.name.clone());
            }
        }
    }
    for &r in &descendants {
        let Some(cls) = doc.class_of(r) else {
            continue;
        };
        match cls.as_str() {
            "Motor6D" => {
                for key in ["Part0", "Part1"] {
                    if let Some(p) = ref_prop(doc, r, key) {
                        if Some(p) != exclude {
                            if let Some(i) = doc.dom.get_by_ref(p) {
                                used.insert(i.name.clone());
                            }
                        }
                    }
                }
            }
            "Bone" => {
                if Some(r) != exclude {
                    if let Some(i) = doc.dom.get_by_ref(r) {
                        used.insert(i.name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    used
}

fn unique_name(base: &str, used: &HashSet<String>) -> String {
    let clean = sanitize_identifier(base);
    if !used.contains(&clean) {
        return clean;
    }
    for idx in 2..10_000 {
        let candidate = format!("{clean}_{idx}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    format!("{clean}_Joint")
}

fn would_create_cycle(
    doc: &Document,
    rig_model: Ref,
    part0: Ref,
    part1: Ref,
    ignore_motor: Option<Ref>,
) -> bool {
    if part0 == part1 {
        return true;
    }
    let mut parent_of: HashMap<Ref, Ref> = HashMap::new();
    for r in collect_descendants(doc, rig_model) {
        if Some(r) == ignore_motor || doc.class_of(r).as_deref() != Some("Motor6D") {
            continue;
        }
        if let (Some(p0), Some(p1)) = (ref_prop(doc, r, "Part0"), ref_prop(doc, r, "Part1")) {
            parent_of.insert(p1, p0);
        }
    }
    // Check if walking up from part0 reaches part1.
    let mut cur = part0;
    let mut seen = HashSet::new();
    while seen.insert(cur) {
        if cur == part1 {
            return true;
        }
        let Some(&next) = parent_of.get(&cur) else {
            break;
        };
        cur = next;
    }
    false
}

fn ensure_animation_controller(doc: &mut Document, model: Ref) {
    let controller = doc.dom.get_by_ref(model).and_then(|m| {
        m.children().iter().copied().find(|&c| {
            matches!(
                doc.class_of(c).as_deref(),
                Some("Humanoid") | Some("AnimationController")
            )
        })
    });
    let ctrl_ref = match controller {
        Some(c) => c,
        None => doc.insert(
            model,
            InstanceBuilder::new("AnimationController").with_name("AnimationController"),
        ),
    };
    let has_animator = doc.dom.get_by_ref(ctrl_ref).is_some_and(|c| {
        c.children()
            .iter()
            .any(|&ch| doc.class_of(ch).as_deref() == Some("Animator"))
    });
    if !has_animator {
        doc.insert(ctrl_ref, InstanceBuilder::new("Animator").with_name("Animator"));
    }
}

fn insert_motor6d(
    doc: &mut Document,
    parent: Ref,
    name: &str,
    part0: Ref,
    part1: Ref,
    c0: Xform,
    c1: Xform,
) -> Ref {
    doc.insert(
        parent,
        InstanceBuilder::new("Motor6D")
            .with_name(name)
            .with_property("Part0", Variant::Ref(part0))
            .with_property("Part1", Variant::Ref(part1))
            .with_property("C0", Variant::CFrame(c0.to_cframe()))
            .with_property("C1", Variant::CFrame(c1.to_cframe())),
    )
}

fn insert_weld_constraint(doc: &mut Document, parent: Ref, part0: Ref, part1: Ref) -> Ref {
    doc.insert(
        parent,
        InstanceBuilder::new("WeldConstraint")
            .with_name("RigWeld")
            .with_property("Part0", Variant::Ref(part0))
            .with_property("Part1", Variant::Ref(part1))
            .with_property("Enabled", Variant::Bool(true)),
    )
}

/// Removes rigid welds (`Weld`, `WeldConstraint`, `Snap`, `RigidConstraint`)
/// inside `scope` whose endpoints connect `a` and `b` (or connect `part` to any
/// part outside `allowed_group`).
fn remove_conflicting_welds(
    doc: &mut Document,
    scope: Ref,
    part: Ref,
    allowed_partners: Option<&HashSet<Ref>>,
    specific_partner: Option<Ref>,
) {
    let mut to_remove = Vec::new();
    for r in collect_descendants(doc, scope) {
        let Some(cls) = doc.class_of(r) else {
            continue;
        };
        let cs = cls.as_str();
        if cs == "Motor6D" || cs == "AnimationConstraint" || !is_rigid_joint(cs) {
            continue;
        }
        let pair = if cs == "RigidConstraint" {
            rigid_constraint_endpoints(doc, r).map(|(p0, _, p1, _)| (p0, p1))
        } else {
            joint_parts(doc, r)
        };
        let Some((p0, p1)) = pair else {
            continue;
        };
        let other = if p0 == part {
            p1
        } else if p1 == part {
            p0
        } else {
            continue;
        };
        if let Some(sp) = specific_partner {
            if other == sp {
                to_remove.push(r);
            }
        } else if let Some(allowed) = allowed_partners {
            if !allowed.contains(&other) {
                to_remove.push(r);
            }
        } else {
            to_remove.push(r);
        }
    }
    if !to_remove.is_empty() {
        doc.remove(&to_remove);
    }
}

fn weld_group_parts(doc: &mut Document, anchor_part: Ref, parts: &[Ref]) {
    let existing: HashSet<(Ref, Ref)> = collect_descendants(doc, anchor_part)
        .into_iter()
        .chain(parts.iter().flat_map(|&p| collect_descendants(doc, p)))
        .filter_map(|r| {
            let cls = doc.class_of(r)?;
            if !is_rigid_joint(cls.as_str()) {
                return None;
            }
            if cls.as_str() == "RigidConstraint" {
                rigid_constraint_endpoints(doc, r).map(|(a, _, b, _)| (a, b))
            } else {
                joint_parts(doc, r)
            }
        })
        .flat_map(|(a, b)| [(a, b), (b, a)])
        .collect();

    for &p in parts {
        if p == anchor_part {
            continue;
        }
        if !existing.contains(&(anchor_part, p)) {
            insert_weld_constraint(doc, p, anchor_part, p);
        }
    }
}

fn create_invisible_root_part(doc: &mut Document, model: Ref, used: &mut HashSet<String>) -> Ref {
    let pivot = model_pivot(doc, model);
    let name = unique_name("RootPart", used);
    used.insert(name.clone());
    doc.insert(
        model,
        InstanceBuilder::new("Part")
            .with_name(&name)
            .with_property("Size", Variant::Vector3(Vector3::new(1.0, 1.0, 1.0)))
            .with_property("CFrame", Variant::CFrame(pivot.to_cframe()))
            .with_property("Anchored", Variant::Bool(true))
            .with_property("Transparency", Variant::Float32(1.0))
            .with_property("CanCollide", Variant::Bool(false))
            .with_property("CanQuery", Variant::Bool(false))
            .with_property("CanTouch", Variant::Bool(false)),
    )
}

fn preferred_body_part(doc: &Document, rig_model: Ref) -> Option<Ref> {
    let desc = collect_descendants(doc, rig_model);
    for preferred in [
        "Head",
        "RightHand",
        "Right Arm",
        "UpperTorso",
        "Torso",
        "HumanoidRootPart",
    ] {
        if let Some(&r) = desc.iter().find(|&&r| {
            is_base_part(doc, r)
                && doc.dom.get_by_ref(r).is_some_and(|i| i.name == preferred)
        }) {
            return Some(r);
        }
    }
    ref_prop(doc, rig_model, "PrimaryPart")
        .filter(|&r| is_base_part(doc, r))
        .or_else(|| desc.into_iter().find(|&r| is_base_part(doc, r)))
}

// ============================================================================
// Public Rigging Operations (Atomic Undo Steps)
// ============================================================================

/// Converts a plain `Model` (or standalone `Accessory`, wrapping it in a `Model`)
/// into a valid native Roblox animation rig (`AnimationController` + `Animator`
/// + `PrimaryPart` + `Motor6D`s) in a single undo step.
pub fn rig_model_for_animation(
    doc: &mut Document,
    target: Ref,
    opts: &ModelRigOptions,
) -> Result<RigModelResult, String> {
    if !doc.exists(target) {
        return Err("Selected object no longer exists.".into());
    }
    let orig_class = doc.class_of(target).unwrap_or_default();
    let orig_name = doc
        .dom
        .get_by_ref(target)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Model".into());

    let mark = doc.undo_len();

    // If a standalone Accessory was selected, wrap it in a Model so Roblox's
    // AnimationController / Animator can drive it natively.
    let model = if orig_class.as_str() == "Accessory" {
        let parent = doc
            .dom
            .get_by_ref(target)
            .map(|i| i.parent())
            .unwrap_or_else(Ref::none);
        let wrapper_name = format!("{orig_name}Rig");
        let m = doc.insert(parent, InstanceBuilder::new("Model").with_name(&wrapper_name));
        doc.reparent(&[target], m);
        m
    } else if orig_class.as_str() == "Model" {
        target
    } else {
        return Err(format!("Cannot rig a {orig_class}; select a Model or Accessory."));
    };

    let existing_parts = collect_base_parts(doc, model);
    if existing_parts.is_empty() {
        return Err(format!("'{orig_name}' has no Parts to animate."));
    }

    ensure_animation_controller(doc, model);

    // Collect existing part names so we avoid collisions.
    let mut used_names: HashSet<String> = HashSet::new();
    for &p in &existing_parts {
        if let Some(i) = doc.dom.get_by_ref(p) {
            used_names.insert(i.name.clone());
        }
    }

    // Decide root part. In WholeModel mode (or 1-part models), always ensure an
    // invisible RootPart so the visible model actually has a Motor6D to move!
    let need_synthetic_root = matches!(opts.root, RootChoice::CreateRootPart)
        || opts.mode == ModelRigMode::WholeModel
        || existing_parts.len() == 1;

    let root_part = if need_synthetic_root {
        create_invisible_root_part(doc, model, &mut used_names)
    } else {
        match opts.root {
            RootChoice::UseExisting(r) if doc.exists(r) && is_base_part(doc, r) => r,
            _ => ref_prop(doc, model, "PrimaryPart")
                .filter(|&r| is_base_part(doc, r))
                .unwrap_or(existing_parts[0]),
        }
    };

    // Set Model.PrimaryPart = root_part and anchor the root part.
    doc.set_props(
        "Set Rig Root",
        vec![
            (model, ustr("PrimaryPart"), Variant::Ref(root_part)),
            (root_part, ustr("Anchored"), Variant::Bool(true)),
        ],
        None,
    );

    // Track already-driven Part1s so re-running on a partially rigged model never creates duplicates.
    let mut already_driven: HashSet<Ref> = HashSet::new();
    for r in collect_descendants(doc, model) {
        if doc.class_of(r).as_deref() == Some("Motor6D") {
            if let Some(p1) = ref_prop(doc, r, "Part1") {
                already_driven.insert(p1);
            }
        }
    }

    // Determine which parts become Motor6D-driven joints and which get welded into rigid limbs.
    let mut joint_targets: Vec<(Ref, Option<String>)> = Vec::new();
    let mut rigid_groups: Vec<(Ref, Vec<Ref>)> = Vec::new();

    match opts.mode {
        ModelRigMode::AllParts => {
            for &p in &existing_parts {
                if p != root_part && !already_driven.contains(&p) {
                    joint_targets.push((p, None));
                }
            }
        }
        ModelRigMode::SubModelsAsLimbs => {
            let mut claimed: HashSet<Ref> = HashSet::new();
            claimed.insert(root_part);
            let direct_children: Vec<Ref> = doc
                .dom
                .get_by_ref(model)
                .map(|m| m.children().to_vec())
                .unwrap_or_default();
            for ch in direct_children {
                let cls = doc.class_of(ch).unwrap_or_default();
                if cls.as_str() == "Model" || cls.as_str() == "Accessory" {
                    let sub_parts = collect_base_parts(doc, ch);
                    if sub_parts.is_empty() {
                        continue;
                    }
                    let driver = if cls.as_str() == "Accessory" {
                        find_accessory_handle(doc, ch).unwrap_or(sub_parts[0])
                    } else {
                        ref_prop(doc, ch, "PrimaryPart")
                            .filter(|&r| is_base_part(doc, r))
                            .unwrap_or(sub_parts[0])
                    };
                    let hint = doc.dom.get_by_ref(ch).map(|i| i.name.clone());
                    for &sp in &sub_parts {
                        claimed.insert(sp);
                    }
                    if driver != root_part && !already_driven.contains(&driver) {
                        joint_targets.push((driver, hint));
                    }
                    if sub_parts.len() > 1 {
                        rigid_groups.push((driver, sub_parts));
                    }
                }
            }
            for &p in &existing_parts {
                if !claimed.contains(&p) && !already_driven.contains(&p) {
                    joint_targets.push((p, None));
                }
            }
        }
        ModelRigMode::WholeModel => {
            let mover = ref_prop(doc, model, "PrimaryPart")
                .filter(|&r| r != root_part && is_base_part(doc, r))
                .or_else(|| existing_parts.iter().copied().find(|&p| p != root_part))
                .ok_or_else(|| "Model has no movable part.".to_string())?;
            if !already_driven.contains(&mover) {
                joint_targets.push((mover, None));
            }
            let group: Vec<Ref> = existing_parts
                .iter()
                .copied()
                .filter(|&p| p != root_part)
                .collect();
            if group.len() > 1 {
                rigid_groups.push((mover, group));
            }
        }
    }

    // Deduplicate names among root_part and all Motor6D-driven parts so Roblox's
    // Animator binds every joint without NameCollision errors.
    if opts.fix_duplicate_names {
        let mut taken: HashSet<String> = HashSet::new();
        if let Some(ri) = doc.dom.get_by_ref(root_part) {
            taken.insert(ri.name.clone());
        }
        for &p in &already_driven {
            if let Some(pi) = doc.dom.get_by_ref(p) {
                taken.insert(pi.name.clone());
            }
        }
        for &(p, ref sub_hint) in &joint_targets {
            let cur_name = doc
                .dom
                .get_by_ref(p)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "Part".into());
            let desired = if taken.contains(&cur_name) {
                if let Some(hint) = sub_hint {
                    if !taken.contains(hint) {
                        hint.clone()
                    } else {
                        unique_name(&format!("{hint}_{cur_name}"), &taken)
                    }
                } else {
                    unique_name(&cur_name, &taken)
                }
            } else {
                cur_name.clone()
            };
            if desired != cur_name {
                doc.rename(p, &desired);
            }
            taken.insert(desired);
        }
    }

    // Weld rigid sub-groups internally, and clear conflicting welds on driven parts.
    let mut allowed_by_driver: HashMap<Ref, HashSet<Ref>> = HashMap::new();
    for (driver, group) in &rigid_groups {
        let set: HashSet<Ref> = group.iter().copied().collect();
        allowed_by_driver.insert(*driver, set);
    }

    let root_cf = cframe_of(doc, root_part);
    let mut motor_count = 0usize;
    let mut first_joint_part = None;

    for &(part, _) in &joint_targets {
        remove_conflicting_welds(doc, model, part, allowed_by_driver.get(&part), None);
        let p_cf = cframe_of(doc, part);
        let (c0, c1) = compute_motor_frames(root_cf, p_cf, opts.pivot);
        let part_name = doc
            .dom
            .get_by_ref(part)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Joint".into());
        insert_motor6d(
            doc,
            root_part,
            &format!("{part_name}Motor"),
            root_part,
            part,
            c0,
            c1,
        );
        if first_joint_part.is_none() {
            first_joint_part = Some(part_name);
        }
        motor_count += 1;
    }

    for (driver, group) in &rigid_groups {
        weld_group_parts(doc, *driver, group);
    }

    if opts.unanchor_moving_parts {
        let mut unanchor_edits = Vec::new();
        for &p in &existing_parts {
            if p != root_part {
                unanchor_edits.push((p, ustr("Anchored"), Variant::Bool(false)));
            }
        }
        if !unanchor_edits.is_empty() {
            doc.set_props("Unanchor Moving Parts", unanchor_edits, None);
        }
    }

    doc.squash_undo_since(mark, format!("Rig '{orig_name}' for Animation"));

    let issues = rig::validate_rig(doc, model);
    if let Some(err) = issues
        .iter()
        .find(|i| i.severity == ValidationSeverity::Error)
    {
        return Err(format!("Rig setup has an issue: {}", err.message));
    }

    let summary = format!("Rigged '{orig_name}' ({motor_count} joint{})", if motor_count == 1 { "" } else { "s" });
    Ok(RigModelResult {
        model_ref: model,
        root_part_ref: root_part,
        motor_count,
        first_joint_part,
        summary,
    })
}

/// Converts an `Accessory` inside `rig_model` from a rigid `AccessoryWeld` /
/// `RigidConstraint` into a native `Motor6D` joint so it can be posed and
/// keyframed directly in Clip Editor+.
pub fn animate_accessory(
    doc: &mut Document,
    rig_model: Ref,
    acc_ref: Ref,
    target_parent_override: Option<Ref>,
    pivot_mode: JointPivotMode,
) -> Result<JointOpResult, String> {
    if !doc.exists(rig_model) || !doc.exists(acc_ref) {
        return Err("Rig or Accessory no longer exists.".into());
    }
    let acc_name = doc
        .dom
        .get_by_ref(acc_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Accessory".into());
    let handle_ref = find_accessory_handle(doc, acc_ref)
        .ok_or_else(|| format!("Accessory '{acc_name}' has no Handle part."))?;

    let all_acc_parts = collect_base_parts(doc, acc_ref);
    let acc_part_set: HashSet<Ref> = all_acc_parts.iter().copied().collect();

    // Find existing weld / RigidConstraint connecting handle to a body part.
    let descendants = collect_descendants(doc, rig_model);
    let desc_set: HashSet<Ref> = descendants.iter().copied().collect();

    // Check if already animated with a Motor6D.
    if let Some(&existing_motor) = descendants.iter().find(|&&r| {
        doc.class_of(r).as_deref() == Some("Motor6D")
            && ref_prop(doc, r, "Part1") == Some(handle_ref)
    }) {
        let part1_name = doc
            .dom
            .get_by_ref(handle_ref)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Handle".into());
        return Ok(JointOpResult {
            motor_ref: existing_motor,
            part1_name: part1_name.clone(),
            renamed_from: None,
            summary: format!("'{acc_name}' is already animated ({part1_name})"),
        });
    }

    // Look for an existing AccessoryWeld / Weld / RigidConstraint / WeldConstraint.
    struct FoundWeld {
        body_part: Ref,
        c0_body_to_handle: Option<(Xform, Xform)>,
    }

    let mut found_weld: Option<FoundWeld> = None;
    for &r in &descendants {
        let Some(cls) = doc.class_of(r) else {
            continue;
        };
        let cs = cls.as_str();
        if cs == "Motor6D" || cs == "AnimationConstraint" || !is_rigid_joint(cs) {
            continue;
        }
        if cs == "RigidConstraint" {
            if let Some((p0, c0, p1, c1)) = rigid_constraint_endpoints(doc, r) {
                if p0 == handle_ref && desc_set.contains(&p1) && !acc_part_set.contains(&p1) {
                    found_weld = Some(FoundWeld {
                        body_part: p1,
                        c0_body_to_handle: Some((c1, c0)),
                    });
                    break;
                } else if p1 == handle_ref && desc_set.contains(&p0) && !acc_part_set.contains(&p0)
                {
                    found_weld = Some(FoundWeld {
                        body_part: p0,
                        c0_body_to_handle: Some((c0, c1)),
                    });
                    break;
                }
            }
        } else if let Some((p0, p1, c0, c1)) = joint_frames(doc, r) {
            if p0 == handle_ref && desc_set.contains(&p1) && !acc_part_set.contains(&p1) {
                // AccessoryWeld has Part0 = Handle, Part1 = BodyPart:
                // Body = Handle * c0 * c1^-1  ==>  Handle = Body * c1 * c0^-1
                found_weld = Some(FoundWeld {
                    body_part: p1,
                    c0_body_to_handle: Some((c1, c0)),
                });
                if doc
                    .dom
                    .get_by_ref(r)
                    .is_some_and(|i| i.name == "AccessoryWeld")
                {
                    break;
                }
            } else if p1 == handle_ref && desc_set.contains(&p0) && !acc_part_set.contains(&p0) {
                found_weld = Some(FoundWeld {
                    body_part: p0,
                    c0_body_to_handle: Some((c0, c1)),
                });
                if doc
                    .dom
                    .get_by_ref(r)
                    .is_some_and(|i| i.name == "AccessoryWeld")
                {
                    break;
                }
            }
        } else if let Some((p0, p1)) = joint_parts(doc, r) {
            if p0 == handle_ref && desc_set.contains(&p1) && !acc_part_set.contains(&p1) {
                found_weld = Some(FoundWeld {
                    body_part: p1,
                    c0_body_to_handle: None,
                });
            } else if p1 == handle_ref && desc_set.contains(&p0) && !acc_part_set.contains(&p0) {
                found_weld = Some(FoundWeld {
                    body_part: p0,
                    c0_body_to_handle: None,
                });
            }
        }
    }

    let parent_part = target_parent_override
        .filter(|&r| doc.exists(r) && is_base_part(doc, r))
        .or_else(|| found_weld.as_ref().map(|w| w.body_part))
        .or_else(|| preferred_body_part(doc, rig_model))
        .ok_or_else(|| "Could not find a body part on the rig to attach to.".to_string())?;

    if would_create_cycle(doc, rig_model, parent_part, handle_ref, None) {
        return Err("Cannot attach accessory: would create a joint cycle.".into());
    }

    let (c0, c1) = match (pivot_mode, &found_weld) {
        (JointPivotMode::AttachmentPoint, Some(fw))
            if fw.body_part == parent_part && fw.c0_body_to_handle.is_some() =>
        {
            fw.c0_body_to_handle.unwrap()
        }
        _ => {
            let cf0 = cframe_of(doc, parent_part);
            let cf1 = cframe_of(doc, handle_ref);
            compute_motor_frames(cf0, cf1, pivot_mode)
        }
    };

    let mark = doc.undo_len();

    // Ensure unique part name if another joint already uses "Handle".
    let used = used_joint_names(doc, rig_model, Some(handle_ref));
    let orig_handle_name = doc
        .dom
        .get_by_ref(handle_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Handle".into());
    let mut renamed_from = None;
    let final_handle_name = if used.contains(&orig_handle_name) {
        let base = format!("{}_{}", sanitize_identifier(&acc_name), orig_handle_name);
        let next = unique_name(&base, &used);
        doc.rename(handle_ref, &next);
        renamed_from = Some(orig_handle_name);
        next
    } else {
        orig_handle_name
    };

    // Remove welds that rigidly lock handle_ref to parts outside the accessory.
    remove_conflicting_welds(doc, rig_model, handle_ref, Some(&acc_part_set), None);

    // Ensure any decorative sub-parts inside the accessory follow Handle cleanly.
    if all_acc_parts.len() > 1 {
        weld_group_parts(doc, handle_ref, &all_acc_parts);
    }
    let unanchor: Vec<_> = all_acc_parts
        .iter()
        .map(|&p| (p, ustr("Anchored"), Variant::Bool(false)))
        .collect();
    doc.set_props("Unanchor Accessory Parts", unanchor, None);

    let motor_name = format!("{}Motor", sanitize_identifier(&acc_name));
    let motor_ref = insert_motor6d(
        doc,
        handle_ref,
        &motor_name,
        parent_part,
        handle_ref,
        c0,
        c1,
    );

    doc.squash_undo_since(mark, format!("Animate Accessory '{acc_name}'"));

    let parent_name = doc
        .dom
        .get_by_ref(parent_part)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Rig".into());
    let summary = if let Some(ref old) = renamed_from {
        format!(
            "'{acc_name}' ready on {parent_name} (renamed {old} → {final_handle_name} to avoid duplicate Handle)"
        )
    } else {
        format!("'{acc_name}' ready to animate on {parent_name}")
    };

    Ok(JointOpResult {
        motor_ref,
        part1_name: final_handle_name,
        renamed_from,
        summary,
    })
}

/// Converts an animated accessory's `Motor6D` back into a standard Roblox
/// `AccessoryWeld` (`Weld`, `Part0 = Handle, Part1 = bodyPart`).
pub fn revert_accessory_to_weld(
    doc: &mut Document,
    rig_model: Ref,
    acc_ref: Ref,
) -> Result<String, String> {
    let acc_name = doc
        .dom
        .get_by_ref(acc_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Accessory".into());
    let handle_ref = find_accessory_handle(doc, acc_ref)
        .ok_or_else(|| format!("Accessory '{acc_name}' has no Handle."))?;
    let motor_ref = collect_descendants(doc, rig_model)
        .into_iter()
        .find(|&r| {
            doc.class_of(r).as_deref() == Some("Motor6D")
                && ref_prop(doc, r, "Part1") == Some(handle_ref)
        })
        .ok_or_else(|| format!("Accessory '{acc_name}' is not driven by a Motor6D."))?;

    let part0 = ref_prop(doc, motor_ref, "Part0")
        .ok_or_else(|| "Accessory Motor6D is missing Part0.".to_string())?;
    let c0 = cframe_prop(doc, motor_ref, "C0");
    let c1 = cframe_prop(doc, motor_ref, "C1");

    let mark = doc.undo_len();
    doc.remove(&[motor_ref]);
    // Roblox AccessoryWeld convention: Part0 = Handle, Part1 = BodyPart,
    // C0 = motor.C1, C1 = motor.C0.
    doc.insert(
        handle_ref,
        InstanceBuilder::new("Weld")
            .with_name("AccessoryWeld")
            .with_property("Part0", Variant::Ref(handle_ref))
            .with_property("Part1", Variant::Ref(part0))
            .with_property("C0", Variant::CFrame(c1.to_cframe()))
            .with_property("C1", Variant::CFrame(c0.to_cframe())),
    );
    doc.squash_undo_since(mark, format!("Revert '{acc_name}' to AccessoryWeld"));
    Ok(format!("Reverted '{acc_name}' back to AccessoryWeld"))
}

/// Attaches an external `Model`, `Accessory`, or `BasePart` into `rig_model` as
/// a native `Motor6D` joint under `parent_part` while preserving its exact world
/// position and rotation.
pub fn attach_to_rig(
    doc: &mut Document,
    rig_model: Ref,
    target: Ref,
    parent_part: Ref,
    rig_subparts: bool,
    pivot_mode: JointPivotMode,
) -> Result<JointOpResult, String> {
    if !doc.exists(rig_model) || !doc.exists(target) || !doc.exists(parent_part) {
        return Err("Target, rig, or parent part no longer exists.".into());
    }
    if target == rig_model || doc.is_ancestor(target, rig_model) {
        return Err("Cannot attach a rig into itself.".into());
    }
    let cls = doc.class_of(target).unwrap_or_default();
    let target_name = doc
        .dom
        .get_by_ref(target)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Object".into());

    let mark = doc.undo_len();
    if !doc.is_ancestor(rig_model, target) {
        doc.reparent(&[target], rig_model);
    }

    if cls.as_str() == "Accessory" {
        let res = animate_accessory(doc, rig_model, target, Some(parent_part), pivot_mode)?;
        doc.squash_undo_since(mark, format!("Attach '{target_name}' to Rig"));
        return Ok(res);
    }

    let (driver_part, extra_parts) = if cls.as_str() == "Model" {
        let parts = collect_base_parts(doc, target);
        if parts.is_empty() {
            return Err(format!("Model '{target_name}' has no Parts."));
        }
        let primary = ref_prop(doc, target, "PrimaryPart")
            .filter(|&r| is_base_part(doc, r))
            .unwrap_or(parts[0]);
        let others: Vec<Ref> = parts.into_iter().filter(|&p| p != primary).collect();
        (primary, others)
    } else if doc::is_a(cls.as_str(), "BasePart") {
        (target, Vec::new())
    } else {
        return Err(format!(
            "Cannot attach a {cls}; select a Model, Accessory, or Part."
        ));
    };

    if would_create_cycle(doc, rig_model, parent_part, driver_part, None) {
        return Err("Cannot attach object: would create a joint cycle.".into());
    }

    let mut used = used_joint_names(doc, rig_model, Some(driver_part));
    let orig_driver_name = doc
        .dom
        .get_by_ref(driver_part)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| target_name.clone());
    let mut renamed_from = None;
    let driver_name = if used.contains(&orig_driver_name) {
        let base = if cls.as_str() == "Model" {
            format!("{}_{}", sanitize_identifier(&target_name), orig_driver_name)
        } else {
            orig_driver_name.clone()
        };
        let next = unique_name(&base, &used);
        doc.rename(driver_part, &next);
        renamed_from = Some(orig_driver_name);
        next
    } else {
        orig_driver_name
    };
    used.insert(driver_name.clone());

    let group_set: HashSet<Ref> = std::iter::once(driver_part)
        .chain(extra_parts.iter().copied())
        .collect();
    remove_conflicting_welds(
        doc,
        rig_model,
        driver_part,
        if rig_subparts { None } else { Some(&group_set) },
        None,
    );

    let cf0 = cframe_of(doc, parent_part);
    let cf1 = cframe_of(doc, driver_part);
    let (c0, c1) = compute_motor_frames(cf0, cf1, pivot_mode);
    let motor_ref = insert_motor6d(
        doc,
        driver_part,
        &format!("{}Motor", sanitize_identifier(&driver_name)),
        parent_part,
        driver_part,
        c0,
        c1,
    );

    if rig_subparts {
        for &sub in &extra_parts {
            remove_conflicting_welds(doc, rig_model, sub, None, None);
            let sub_orig = doc
                .dom
                .get_by_ref(sub)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "Part".into());
            let sub_name = if used.contains(&sub_orig) {
                let next = unique_name(&sub_orig, &used);
                doc.rename(sub, &next);
                next
            } else {
                sub_orig
            };
            used.insert(sub_name.clone());
            let scf = cframe_of(doc, sub);
            let (sc0, sc1) = compute_motor_frames(cf1, scf, pivot_mode);
            insert_motor6d(
                doc,
                driver_part,
                &format!("{}Motor", sanitize_identifier(&sub_name)),
                driver_part,
                sub,
                sc0,
                sc1,
            );
        }
    } else if !extra_parts.is_empty() {
        let mut all = vec![driver_part];
        all.extend_from_slice(&extra_parts);
        weld_group_parts(doc, driver_part, &all);
    }

    let mut unanchor = vec![(driver_part, ustr("Anchored"), Variant::Bool(false))];
    for &p in &extra_parts {
        unanchor.push((p, ustr("Anchored"), Variant::Bool(false)));
    }
    doc.set_props("Unanchor Attached Parts", unanchor, None);

    let parent_name = doc
        .dom
        .get_by_ref(parent_part)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Rig".into());
    doc.squash_undo_since(mark, format!("Attach '{target_name}' to {parent_name}"));

    Ok(JointOpResult {
        motor_ref,
        part1_name: driver_name,
        renamed_from,
        summary: format!("Attached '{target_name}' to {parent_name}"),
    })
}

/// Creates a custom `Motor6D` between any two `BasePart`s inside `rig_model`.
pub fn create_custom_motor6d(
    doc: &mut Document,
    rig_model: Ref,
    part0: Ref,
    part1: Ref,
    pivot_mode: JointPivotMode,
) -> Result<JointOpResult, String> {
    if !doc.exists(rig_model) || !doc.exists(part0) || !doc.exists(part1) {
        return Err("Invalid part reference.".into());
    }
    if part0 == part1 {
        return Err("Parent and child parts must be different.".into());
    }
    if would_create_cycle(doc, rig_model, part0, part1, None) {
        return Err("That connection would create a circular joint dependency.".into());
    }
    // Check if part1 is already driven by a Motor6D.
    if collect_descendants(doc, rig_model).iter().any(|&r| {
        doc.class_of(r).as_deref() == Some("Motor6D") && ref_prop(doc, r, "Part1") == Some(part1)
    }) {
        let name = doc
            .dom
            .get_by_ref(part1)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part".into());
        return Err(format!("'{name}' is already driven by a Motor6D."));
    }

    let mark = doc.undo_len();

    let used = used_joint_names(doc, rig_model, Some(part1));
    let orig_name = doc
        .dom
        .get_by_ref(part1)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Part".into());
    let mut renamed_from = None;
    let final_name = if used.contains(&orig_name) {
        let next = unique_name(&orig_name, &used);
        doc.rename(part1, &next);
        renamed_from = Some(orig_name);
        next
    } else {
        orig_name
    };

    remove_conflicting_welds(doc, rig_model, part1, None, Some(part0));
    doc.set_props(
        "Unanchor Joint Part",
        vec![(part1, ustr("Anchored"), Variant::Bool(false))],
        None,
    );

    let (c0, c1) = compute_motor_frames(cframe_of(doc, part0), cframe_of(doc, part1), pivot_mode);
    let motor_ref = insert_motor6d(
        doc,
        part0,
        &format!("{}Motor", sanitize_identifier(&final_name)),
        part0,
        part1,
        c0,
        c1,
    );

    let p0_name = doc
        .dom
        .get_by_ref(part0)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Part0".into());
    doc.squash_undo_since(mark, format!("Add Motor6D {p0_name} → {final_name}"));

    Ok(JointOpResult {
        motor_ref,
        part1_name: final_name.clone(),
        renamed_from,
        summary: format!("Added Motor6D: {p0_name} → {final_name}"),
    })
}

/// Re-parents an existing `Motor6D` to a new `Part0`, preserving the exact world
/// pose of `Part1`.
pub fn reparent_motor6d(
    doc: &mut Document,
    rig_model: Ref,
    motor_ref: Ref,
    new_part0: Ref,
    pivot_mode: JointPivotMode,
) -> Result<String, String> {
    let Some(part1) = ref_prop(doc, motor_ref, "Part1") else {
        return Err("Motor6D is missing Part1.".into());
    };
    if would_create_cycle(doc, rig_model, new_part0, part1, Some(motor_ref)) {
        return Err("Cannot reparent joint: would create a cycle.".into());
    }
    let (c0, c1) =
        compute_motor_frames(cframe_of(doc, new_part0), cframe_of(doc, part1), pivot_mode);
    doc.set_props(
        "Reparent Motor6D",
        vec![
            (motor_ref, ustr("Part0"), Variant::Ref(new_part0)),
            (motor_ref, ustr("C0"), Variant::CFrame(c0.to_cframe())),
            (motor_ref, ustr("C1"), Variant::CFrame(c1.to_cframe())),
        ],
        None,
    );
    let p0_name = doc
        .dom
        .get_by_ref(new_part0)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Part0".into());
    let p1_name = doc
        .dom
        .get_by_ref(part1)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Part1".into());
    Ok(format!("Moved {p1_name} under {p0_name}"))
}

/// Recomputes `C0`/`C1` for `motor_ref` to place its rotation pivot at `pivot_mode`
/// without moving `Part1` in world space.
pub fn set_motor_pivot(
    doc: &mut Document,
    motor_ref: Ref,
    pivot_mode: JointPivotMode,
) -> Result<String, String> {
    let (Some(p0), Some(p1)) = (
        ref_prop(doc, motor_ref, "Part0"),
        ref_prop(doc, motor_ref, "Part1"),
    ) else {
        return Err("Motor6D is missing Part0 or Part1.".into());
    };
    let (c0, c1) = compute_motor_frames(cframe_of(doc, p0), cframe_of(doc, p1), pivot_mode);
    doc.set_props(
        "Set Joint Pivot",
        vec![
            (motor_ref, ustr("C0"), Variant::CFrame(c0.to_cframe())),
            (motor_ref, ustr("C1"), Variant::CFrame(c1.to_cframe())),
        ],
        None,
    );
    let p1_name = doc
        .dom
        .get_by_ref(p1)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Joint".into());
    Ok(format!("Set {p1_name} pivot to {}", pivot_mode.label()))
}

/// Deletes a `Motor6D` joint in one undo step.
pub fn delete_motor6d(doc: &mut Document, motor_ref: Ref) -> Result<String, String> {
    let name = doc
        .dom
        .get_by_ref(motor_ref)
        .map(|i| i.name.clone())
        .ok_or_else(|| "Joint no longer exists.".to_string())?;
    doc.remove(&[motor_ref]);
    Ok(format!("Removed joint '{name}'"))
}

/// Binds all loose (unconnected) `BasePart`s inside `rig_model` to `parent_part`
/// with `Motor6D`s in one undo step.
pub fn bind_loose_parts(
    doc: &mut Document,
    rig_model: Ref,
    parent_part: Ref,
    pivot_mode: JointPivotMode,
) -> Result<usize, String> {
    let root_part = ref_prop(doc, rig_model, "PrimaryPart").or(Some(parent_part));
    let loose = find_loose_parts(doc, rig_model, root_part);
    if loose.is_empty() {
        return Ok(0);
    }
    let mark = doc.undo_len();
    let mut used = used_joint_names(doc, rig_model, None);
    let p0_cf = cframe_of(doc, parent_part);
    let mut count = 0usize;
    let mut unanchor = Vec::new();
    for part in loose {
        if part == parent_part {
            continue;
        }
        let orig = doc
            .dom
            .get_by_ref(part)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part".into());
        let final_name = if used.contains(&orig) {
            let next = unique_name(&orig, &used);
            doc.rename(part, &next);
            next
        } else {
            orig
        };
        used.insert(final_name.clone());
        let (c0, c1) = compute_motor_frames(p0_cf, cframe_of(doc, part), pivot_mode);
        insert_motor6d(
            doc,
            parent_part,
            &format!("{}Motor", sanitize_identifier(&final_name)),
            parent_part,
            part,
            c0,
            c1,
        );
        unanchor.push((part, ustr("Anchored"), Variant::Bool(false)));
        count += 1;
    }
    if !unanchor.is_empty() {
        doc.set_props("Unanchor Bound Parts", unanchor, None);
    }
    doc.squash_undo_since(mark, format!("Bind {count} Loose Parts to Rig"));
    Ok(count)
}

/// Auto-fixes common `validate_rig` issues (missing controller, duplicate part
/// names, anchored non-root parts, broken Motor6Ds) in a single undo step.
pub fn auto_fix_rig(doc: &mut Document, rig_model: Ref) -> Result<Vec<String>, String> {
    if !doc.exists(rig_model) {
        return Err("Rig no longer exists.".into());
    }
    let mark = doc.undo_len();
    let mut fixes = Vec::new();

    // 1. Ensure AnimationController / Animator
    let has_ctrl = doc.dom.get_by_ref(rig_model).is_some_and(|m| {
        m.children().iter().any(|&c| {
            matches!(
                doc.class_of(c).as_deref(),
                Some("Humanoid") | Some("AnimationController")
            )
        })
    });
    if !has_ctrl {
        ensure_animation_controller(doc, rig_model);
        fixes.push("Added AnimationController + Animator".into());
    }

    // 2. Remove broken Motor6Ds with missing Part0/Part1
    let broken: Vec<Ref> = collect_descendants(doc, rig_model)
        .into_iter()
        .filter(|&r| {
            doc.class_of(r).as_deref() == Some("Motor6D")
                && (ref_prop(doc, r, "Part0").is_none() || ref_prop(doc, r, "Part1").is_none())
        })
        .collect();
    if !broken.is_empty() {
        let n = broken.len();
        doc.remove(&broken);
        fixes.push(format!("Removed {n} broken Motor6D(s)"));
    }

    // 3. Deduplicate jointed part names
    let cache = rig::build_rig_cache(doc, rig_model);
    let root_part = cache.root_part_ref;
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_refs: HashSet<Ref> = HashSet::new();
    let mut renamed = 0usize;
    if let Some(rp) = root_part {
        if let Some(i) = doc.dom.get_by_ref(rp) {
            seen_names.insert(i.name.clone());
            seen_refs.insert(rp);
        }
    }
    for r in collect_descendants(doc, rig_model) {
        if doc.class_of(r).as_deref() != Some("Motor6D") {
            continue;
        }
        for key in ["Part0", "Part1"] {
            if let Some(p) = ref_prop(doc, r, key) {
                if !seen_refs.insert(p) {
                    continue;
                }
                let cur = doc
                    .dom
                    .get_by_ref(p)
                    .map(|i| i.name.clone())
                    .unwrap_or_default();
                if seen_names.contains(&cur) {
                    let next = unique_name(&cur, &seen_names);
                    doc.rename(p, &next);
                    seen_names.insert(next);
                    renamed += 1;
                } else {
                    seen_names.insert(cur);
                }
            }
        }
    }
    if renamed > 0 {
        fixes.push(format!("Renamed {renamed} duplicate part(s)"));
    }

    // 4. Unanchor non-root jointed parts
    let mut unanchor = Vec::new();
    for p in seen_refs {
        if Some(p) == root_part {
            continue;
        }
        if matches!(doc.prop(p, "Anchored"), Some(Variant::Bool(true))) {
            unanchor.push((p, ustr("Anchored"), Variant::Bool(false)));
        }
    }
    if !unanchor.is_empty() {
        let n = unanchor.len();
        doc.set_props("Unanchor Rig Parts", unanchor, None);
        fixes.push(format!("Unanchored {n} non-root part(s)"));
    }

    doc.squash_undo_since(mark, "Auto-Fix Rig Issues");
    Ok(fixes)
}

/// Generates a compact, ready-to-paste Luau snippet for games that dynamically
/// equip `Accessory` instances on player characters at runtime.
pub fn accessory_runtime_luau(accessories: &[RigAccessoryInfo]) -> String {
    let mut names: Vec<String> = accessories
        .iter()
        .filter(|a| matches!(a.status, AccessoryAnimStatus::Animated { .. }))
        .map(|a| format!("\t[\"{}\"] = \"{}\",", a.name.replace('"', "\\\""), a.handle_name.replace('"', "\\\"")))
        .collect();
    if names.is_empty() {
        names.push("\t-- [\"AccessoryName\"] = \"Handle\",".into());
    }
    let map = names.join("\n");
    format!(
        "-- Converts AccessoryWeld / RigidConstraint -> Motor6D at runtime so Animator drives equipped accessories.\n\
local ANIMATED_ACCESSORIES = {{\n\
{map}\n\
}}\n\
\n\
local function enableAccessoryAnimation(character: Model)\n\
\tlocal function convert(child: Instance)\n\
\t\tif not child:IsA(\"Accessory\") then return end\n\
\t\tlocal targetName = ANIMATED_ACCESSORIES[child.Name]\n\
\t\tif not targetName then return end\n\
\t\tlocal handle = child:FindFirstChild(\"Handle\") or child:FindFirstChild(targetName)\n\
\t\tif not (handle and handle:IsA(\"BasePart\")) then return end\n\
\t\tlocal bodyPart: BasePart?, c0: CFrame?, c1: CFrame?, oldJoint: Instance?\n\
\t\tlocal weld = handle:FindFirstChild(\"AccessoryWeld\")\n\
\t\tif weld and weld:IsA(\"Weld\") then\n\
\t\t\toldJoint = weld\n\
\t\t\tif weld.Part0 == handle then\n\
\t\t\t\tbodyPart, c0, c1 = weld.Part1, weld.C1, weld.C0\n\
\t\t\telse\n\
\t\t\t\tbodyPart, c0, c1 = weld.Part0, weld.C0, weld.C1\n\
\t\t\tend\n\
\t\telse\n\
\t\t\tlocal rc = handle:FindFirstChildWhichIsA(\"RigidConstraint\")\n\
\t\t\tif rc and rc.Attachment0 and rc.Attachment1 then\n\
\t\t\t\tlocal p0, p1 = rc.Attachment0.Parent, rc.Attachment1.Parent\n\
\t\t\t\tif p0 == handle and p1 and p1:IsA(\"BasePart\") then\n\
\t\t\t\t\toldJoint, bodyPart, c0, c1 = rc, p1, rc.Attachment1.CFrame, rc.Attachment0.CFrame\n\
\t\t\t\telseif p1 == handle and p0 and p0:IsA(\"BasePart\") then\n\
\t\t\t\t\toldJoint, bodyPart, c0, c1 = rc, p0, rc.Attachment0.CFrame, rc.Attachment1.CFrame\n\
\t\t\t\tend\n\
\t\t\tend\n\
\t\tend\n\
\t\tif not (bodyPart and c0 and c1 and oldJoint) then return end\n\
\t\tlocal motor = Instance.new(\"Motor6D\")\n\
\t\tmotor.Name = child.Name .. \"Motor\"\n\
\t\tmotor.Part0 = bodyPart\n\
\t\tmotor.Part1 = handle\n\
\t\tmotor.C0 = c0\n\
\t\tmotor.C1 = c1\n\
\t\toldJoint:Destroy()\n\
\t\thandle.Name = targetName\n\
\t\tmotor.Parent = handle\n\
\tend\n\
\tfor _, child in character:GetChildren() do convert(child) end\n\
\tcharacter.ChildAdded:Connect(convert)\n\
end\n"
    )
}
