//! 1:1 3D Viewport Draggers, Joint/Bone Picking, and TransformHandles math
//! for Rustudio's native `AnimationClipEditor`.
//!
//! Derived from:
//! - `Components/InstanceSelector`
//! - `Components/Draggers/DraggerWrapper`
//! - `Components/Draggers/AnimationClipEditorDragger`
//! - `Util/DraggerSchema/getMouseTarget`
//! - `Util/DraggerSchema/SelectionInfo`
//! - `Util/DraggerSchema/TransformHandlesImplementation`

use std::collections::{BTreeSet, HashMap, HashSet};

use egui::{Color32, FontId, PointerButton, Pos2, Rect, Stroke, Vec2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::Ref;

use rustudio_core::doc::{self, Document};
use rustudio_core::math::{cf_inv, cf_mul, snap, Ray, Xform};
use rustudio_core::mech;
use rustudio_render::camera::Camera;
use rustudio_render::scene::Scene;

use crate::anim_editor::curves;
use crate::anim_editor::model::{KeyframeValue, Tick, TrackType};
use crate::anim_editor::state::{
    EditorState, PivotMode, PlayState, RigCache, RigJointKind, ToolMode,
};
use crate::anim_editor::{ik::r6, rig, rig_viz, selection};
use crate::viewport::{gizmo_color, gizmo_size, gizmo_thickness};

const HOVER_COLOR: Color32 = Color32::from_rgb(255, 214, 92);
const IDENTITY_XFORM: Xform = Xform {
    pos: Vec3::ZERO,
    rot: Mat3::IDENTITY,
};

/// Result returned from [`handle_viewport_interaction`] to the host viewport.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewportAction {
    /// Set when the user clicks a valid rig candidate (`InstanceSelector`).
    pub attach_rig: Option<Ref>,
    /// True if any joint/bone transform was modified this frame.
    pub pose_changed: bool,
    /// True when a new undo waypoint was pushed at drag start/commit.
    pub commit_waypoint: bool,
    /// True if the Animation Editor consumed pointer input (suppressing normal
    /// Studio part picking/marquee).
    pub consumed_pointer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GizmoHandle {
    pub(crate) tool: ToolMode,
    pub(crate) axis: usize,
    pub(crate) sign: f32,
}

#[derive(Debug, Clone)]
struct BoneDragSnapshot {
    parent_world: Xform,
    orig_bone_cframe: Xform,
    orig_transformed_world: Xform,
}

/// Distances are in studs or degrees. Snap each normal-speed segment relative
/// to its starting pose so releasing Shift preserves the fine adjustment.
#[derive(Debug, Clone, Default)]
pub(crate) struct DragAmount {
    last_raw: f32,
    raw_origin: f32,
    pose_origin: f32,
    applied: f32,
    precise: bool,
}

impl DragAmount {
    /// Project the cursor onto the original axis and snap relative to the grab.
    /// Keep the last distance if the camera ray is parallel to the axis.
    pub(crate) fn axis_distance(
        &mut self,
        parameter: Option<f32>,
        start: f32,
        increment: Option<f32>,
        shift: bool,
        plus: bool,
    ) -> f32 {
        let raw = parameter.map(|t| t - start).unwrap_or(self.last_raw);
        self.update(raw, increment, shift, plus)
    }

    fn update(&mut self, raw: f32, increment: Option<f32>, shift: bool, plus: bool) -> f32 {
        let precise = plus && shift;
        if precise != self.precise {
            self.raw_origin = self.last_raw;
            self.pose_origin = self.applied;
            self.precise = precise;
        }
        self.last_raw = raw;
        let delta = raw - self.raw_origin;
        self.applied = self.pose_origin + if precise {
            delta * 0.1
        } else if shift {
            // Legacy Clip Editor only bypasses snapping.
            delta
        } else {
            snap(delta, increment.unwrap_or_default())
        };
        self.applied
    }
}

#[derive(Debug, Clone)]
struct PlaneDrag {
    start: Pos2,
    scale: f32,
    right: Vec3,
    up: Vec3,
    x: DragAmount,
    y: DragAmount,
}

#[derive(Debug, Clone)]
struct KeyframeDragTarget {
    tick: Tick,
    motor_frames: HashMap<String, (Xform, Xform)>,
    orig_bone_snapshots: HashMap<String, BoneDragSnapshot>,
    /// Per-joint rotation pivot at `tick` when rotating per-keyframe instead of orbiting `drag.pivot`.
    rotate_pivots: HashMap<String, Xform>,
    joints: Vec<String>,
}

#[derive(Debug, Clone)]
struct ActiveGizmoDrag {
    plane: Option<PlaneDrag>,
    handle: GizmoHandle,
    pivot: Xform,
    /// Origins and axes at mouse-down, independent of subsequent pose updates.
    individual: HashMap<String, Xform>,
    start_param: f32,
    last_angle: f32,
    turned_rad: f32,
    center_px: Pos2,
    /// Freeze both ends so a selected parent cannot feed back into the next drag frame.
    motor_frames: HashMap<String, (Xform, Xform)>,
    /// Snapshotted `Bone.CFrame` + `Bone.TransformedWorldCFrame` for Bones.
    orig_bone_snapshots: HashMap<String, BoneDragSnapshot>,
    /// Multi-keyframe targets snapshotted at mouse-down in Clip Editor+ (empty for single-frame drag).
    keyframe_targets: Vec<KeyframeDragTarget>,
    /// Ordered joint/bone names being dragged.
    dragged_joints: Vec<String>,
    /// Snapshotted effector world CFrame when IK is enabled.
    orig_effector_world: Option<Xform>,
    /// Joint-local frames in rig units, baked into the clip only on release.
    ik_preview: Vec<(String, Xform)>,
    rig_root: Option<Ref>,
    tick: i32,
    amount: DragAmount,
}

fn drag_session_id() -> egui::Id {
    egui::Id::new("ace_viewport_dragger_session")
}

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (a + ab * t - p).length()
}

pub(crate) fn part_world_xform(doc: &Document, scene: &Scene, r: Ref) -> Option<Xform> {
    scene
        .get(r)
        .map(|sp| sp.xf)
        .or_else(|| doc::xform_of(doc, r))
}

/// Computes the exact 3D gizmo pivot `Xform` for a joint or bone, matching
/// `SelectionInfo:getBoundingBox()`:
/// - **Motor6D / AnimationConstraint**: `Part1.CFrame * C1` in Local space, or
///   `Xform { pos: (Part1.CFrame * C1).pos, rot: Mat3::IDENTITY }` in World space.
/// - **Bone**: `Bone.TransformedWorldCFrame` in Local space, or translation-only
///   in World space.
pub fn compute_joint_pivot(
    doc: &Document,
    scene: &Scene,
    rig: &RigCache,
    joint_name: &str,
    local_space: bool,
) -> Option<Xform> {
    if let Some(joint) = rig.joints_by_part.get(joint_name) {
        let world_cf = match joint.kind {
            RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                let part1_ref = joint.part1_ref?;
                let part1_xf = part_world_xform(doc, scene, part1_ref)?;
                cf_mul(&part1_xf, &joint.c1)
            }
            RigJointKind::Bone => rig_viz::bone_transformed_world_cframe(doc, joint.joint_ref),
        };
        return Some(if local_space {
            world_cf
        } else {
            Xform {
                pos: world_cf.pos,
                rot: Mat3::IDENTITY,
            }
        });
    }

    if let Some(&bone_ref) = rig.bone_map.get(joint_name) {
        let world_cf = rig_viz::bone_transformed_world_cframe(doc, bone_ref);
        return Some(if local_space {
            world_cf
        } else {
            Xform {
                pos: world_cf.pos,
                rot: Mat3::IDENTITY,
            }
        });
    }

    // Fallback for root part or unjointed part ref.
    let part_ref = *rig.part_refs.get(joint_name)?;
    let part_xf = part_world_xform(doc, scene, part_ref)?;
    Some(if local_space {
        part_xf
    } else {
        Xform {
            pos: part_xf.pos,
            rot: Mat3::IDENTITY,
        }
    })
}

fn r6_control(doc: &Document, state: &EditorState, name: &str) -> Option<Xform> {
    let rig = &state.rig_cache;
    let offset = r6::offset(doc, rig, &state.ik, name)?;
    let part = doc::xform_of(doc, *rig.part_refs.get(name)?)?;
    Some(Xform {
        pos: part.apply(offset),
        rot: if state.viewport_dragger.world_space { Mat3::IDENTITY } else { part.rot },
    })
}

fn selection_pivot(
    doc: &Document,
    scene: &Scene,
    state: &EditorState,
    names: &[String],
) -> Option<Xform> {
    let local = !state.viewport_dragger.world_space;
    if state.ik.enabled && r6::supported(&state.rig_cache) {
        if let Some(target) = r6_control(doc, state, names.last()?) {
            return Some(target);
        }
    }
    let mut pivots = names.iter().rev().filter_map(|name|
        compute_joint_pivot(doc, scene, &state.rig_cache, name, local)
    );
    // Local axes always follow the active joint. IK targets only that effector.
    let mut pivot = pivots.next()?;
    if !state.ik.enabled && matches!(state.viewport_dragger.pivot_mode,
        Some(PivotMode::Median | PivotMode::Individual)) {
        let mut count = 1;
        for other in pivots {
            pivot.pos += other.pos;
            count += 1;
        }
        pivot.pos /= count as f32;
    }
    Some(pivot)
}

fn rotation_delta(pivot: Xform, axis: usize, degrees: f32) -> Xform {
    let dir = pivot.rot.col(axis).normalize_or(Vec3::X);
    let rot = Mat3::from_axis_angle(dir, degrees.to_radians());
    Xform { pos: pivot.pos - rot * pivot.pos, rot }
}

// Descendants inherit a shared rotation from their selected ancestor via FK.
fn inherits_rotation(rig: &RigCache, selected: &HashSet<String>, name: &str) -> bool {
    let mut current = name;
    for _ in 0..rig.parent_map.len() {
        let Some(parent) = rig.parent_map.get(current) else { break };
        if selected.contains(parent) && (rig.joints_by_part.contains_key(parent) || rig.bone_map.contains_key(parent)) {
            return true;
        }
        current = parent;
    }
    false
}

/// Read-only evaluated rig pose at a specific tick (without mutating `Document`).
pub(crate) struct SampledRigPose {
    part_world: HashMap<Ref, Xform>,
    scaled_transforms: HashMap<String, Xform>,
}

/// Evaluates `state.animation_data` at `tick` into part world CFrames and scaled
/// joint/bone transforms without touching `doc`.
pub(crate) fn sample_rig_pose_at(
    state: &EditorState,
    doc: &Document,
    tick: Tick,
) -> SampledRigPose {
    let rig = &state.rig_cache;
    let scale = if rig.rig_scale.is_finite() && rig.rig_scale > 0.0 {
        rig.rig_scale
    } else {
        1.0
    };
    let mut raw_transforms = HashMap::new();
    let mut scaled_transforms = HashMap::new();
    if let Some(root) = state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
    {
        for (name, tr) in &root.tracks {
            if tr.track_type == TrackType::Facs {
                continue;
            }
            if !rig.joints_by_part.contains_key(name) && !rig.bone_map.contains_key(name) {
                continue;
            }
            if let Some(xf) = curves::evaluate_cframe_track(tr, tick) {
                scaled_transforms.insert(
                    name.clone(),
                    Xform {
                        pos: xf.pos * scale,
                        rot: xf.rot,
                    },
                );
                raw_transforms.insert(name.clone(), xf);
            }
        }
    }
    let world_by_name = rig::compute_rig_fk_world(doc, rig, None, &raw_transforms);
    let mut part_world = HashMap::with_capacity(world_by_name.len() + 1);
    if let (Some(rp), Some(rn)) = (rig.root_part_ref, rig.root_part_name.as_deref()) {
        if let Some(&xf) = world_by_name.get(rn) {
            part_world.insert(rp, xf);
        }
    }
    for (name, xf) in &world_by_name {
        if let Some(&r) = rig.part_refs.get(name) {
            part_world.insert(r, *xf);
        }
        if let Some(joint) = rig.joints_by_part.get(name) {
            if let Some(p1) = joint.part1_ref {
                part_world.insert(p1, *xf);
            }
        }
    }
    SampledRigPose {
        part_world,
        scaled_transforms,
    }
}

fn part_world_at(doc: &Document, rig: &RigCache, pose: &SampledRigPose, r: Ref) -> Xform {
    pose.part_world
        .get(&r)
        .copied()
        .or_else(|| rig.initial_part_cframes.get(&r).copied())
        .or_else(|| doc::xform_of(doc, r))
        .unwrap_or(IDENTITY_XFORM)
}

pub(crate) fn bone_world_at(
    doc: &Document,
    rig: &RigCache,
    pose: &SampledRigPose,
    bone_ref: Ref,
) -> Xform {
    let mut chain = Vec::new();
    let mut cur = bone_ref;
    let base_world = loop {
        let Some(inst) = doc.dom.get_by_ref(cur) else {
            break IDENTITY_XFORM;
        };
        if doc::is_a(&inst.class, "BasePart") {
            if inst.class == "Terrain" {
                break IDENTITY_XFORM;
            }
            break part_world_at(doc, rig, pose, cur);
        }
        if inst.class == "Bone" || doc::is_a(&inst.class, "Attachment") {
            chain.push((cur, inst.class == "Bone", inst.name.as_str()));
        }
        cur = inst.parent();
    };

    let mut world = base_world;
    for &(r, is_bone, name) in chain.iter().rev() {
        let local_cf = rig_viz::read_cframe_prop(doc, r, "CFrame");
        world = cf_mul(&world, &local_cf);
        if is_bone {
            let transform = pose
                .scaled_transforms
                .get(name)
                .copied()
                .unwrap_or(IDENTITY_XFORM);
            world = cf_mul(&world, &transform);
        }
    }
    world
}

pub(crate) fn bone_parent_world_at(
    doc: &Document,
    rig: &RigCache,
    pose: &SampledRigPose,
    bone_ref: Ref,
) -> Xform {
    let Some(inst) = doc.dom.get_by_ref(bone_ref) else {
        return IDENTITY_XFORM;
    };
    let mut up = inst.parent();
    while let Some(p) = doc.dom.get_by_ref(up) {
        if p.class == "Bone" || doc::is_a(&p.class, "Attachment") {
            return bone_world_at(doc, rig, pose, up);
        }
        if doc::is_a(&p.class, "BasePart") {
            if p.class == "Terrain" {
                return IDENTITY_XFORM;
            }
            return part_world_at(doc, rig, pose, up);
        }
        up = p.parent();
    }
    IDENTITY_XFORM
}

fn compute_joint_pivot_at(
    doc: &Document,
    rig: &RigCache,
    pose: &SampledRigPose,
    joint_name: &str,
    local_space: bool,
) -> Option<Xform> {
    if let Some(joint) = rig.joints_by_part.get(joint_name) {
        let world_cf = match joint.kind {
            RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                let part1_ref = joint.part1_ref?;
                let part1_xf = part_world_at(doc, rig, pose, part1_ref);
                cf_mul(&part1_xf, &joint.c1)
            }
            RigJointKind::Bone => bone_world_at(doc, rig, pose, joint.joint_ref),
        };
        return Some(if local_space {
            world_cf
        } else {
            Xform {
                pos: world_cf.pos,
                rot: Mat3::IDENTITY,
            }
        });
    }

    if let Some(&bone_ref) = rig.bone_map.get(joint_name) {
        let world_cf = bone_world_at(doc, rig, pose, bone_ref);
        return Some(if local_space {
            world_cf
        } else {
            Xform {
                pos: world_cf.pos,
                rot: Mat3::IDENTITY,
            }
        });
    }

    let part_ref = *rig.part_refs.get(joint_name)?;
    let part_xf = part_world_at(doc, rig, pose, part_ref);
    Some(if local_space {
        part_xf
    } else {
        Xform {
            pos: part_xf.pos,
            rot: Mat3::IDENTITY,
        }
    })
}

fn selection_pivot_at(
    doc: &Document,
    rig: &RigCache,
    pose: &SampledRigPose,
    names: &[String],
    local: bool,
    pivot_mode: Option<PivotMode>,
) -> Option<Xform> {
    let mut pivots = names
        .iter()
        .rev()
        .filter_map(|name| compute_joint_pivot_at(doc, rig, pose, name, local));
    let mut pivot = pivots.next()?;
    if matches!(pivot_mode, Some(PivotMode::Median | PivotMode::Individual)) {
        let mut count = 1;
        for other in pivots {
            pivot.pos += other.pos;
            count += 1;
        }
        pivot.pos /= count as f32;
    }
    Some(pivot)
}

/// Returns `true` if `joint_name` is attached directly to the static rig root
/// (e.g. `LowerTorso` in R15 or `Torso` in R6), meaning rotating it around a
/// cross-keyframe pivot moves the whole character without detaching a limb.
fn is_root_animated_joint(rig: &RigCache, doc: &Document, joint_name: &str) -> bool {
    if let Some(joint) = rig.joints_by_part.get(joint_name) {
        return match joint.kind {
            RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                joint.part0_ref.is_some() && joint.part0_ref == rig.root_part_ref
            }
            RigJointKind::Bone => {
                let Some(inst) = doc.dom.get_by_ref(joint.joint_ref) else {
                    return false;
                };
                doc.class_of(inst.parent()).as_deref() != Some("Bone")
            }
        };
    }
    if let Some(&bone_ref) = rig.bone_map.get(joint_name) {
        let Some(inst) = doc.dom.get_by_ref(bone_ref) else {
            return false;
        };
        return doc.class_of(inst.parent()).as_deref() != Some("Bone");
    }
    false
}

fn reference_tick(ticks: &[Tick], playhead: Tick) -> Tick {
    if ticks.contains(&playhead) {
        playhead
    } else {
        ticks
            .iter()
            .copied()
            .min_by_key(|&t| (t - playhead).abs())
            .unwrap_or(playhead)
    }
}

/// Resolves the active joint selection and (when in Clip Editor+ with 2+ distinct
/// selected ticks on those joints and IK off) the sorted ticks to edit together.
fn resolve_viewport_targets(doc: &Document, state: &EditorState) -> (Vec<String>, Vec<Tick>) {
    let plus = state.viewport_dragger.pivot_mode.is_some();
    let mut names = resolve_selected_joint_names(doc, state);
    if !plus || state.ik.enabled {
        return (names, Vec::new());
    }
    let all_sel_ticks = selection::all_selected_joint_ticks(state);
    if all_sel_ticks.len() < 2 {
        return (names, Vec::new());
    }
    if names.is_empty() {
        let kf_joints = selection::selected_keyframe_joint_names(state);
        let kf_set: HashSet<String> = kf_joints.iter().cloned().collect();
        names = kf_joints
            .into_iter()
            .filter(|n| !inherits_rotation(&state.rig_cache, &kf_set, n))
            .collect();
    }
    let mut target_ticks = BTreeSet::new();
    for name in &names {
        for t in selection::selected_joint_ticks(state, name) {
            target_ticks.insert(t);
        }
    }
    if target_ticks.len() >= 2 {
        (names, target_ticks.into_iter().collect())
    } else {
        (names, Vec::new())
    }
}

fn compute_active_gizmo_pivot(
    doc: &Document,
    scene: &Scene,
    state: &EditorState,
    names: &[String],
    multi_ticks: &[Tick],
) -> Option<Xform> {
    if multi_ticks.len() < 2 {
        return selection_pivot(doc, scene, state, names);
    }
    let local = !state.viewport_dragger.world_space;
    let pivot_mode = state.viewport_dragger.pivot_mode;
    let ref_tick = reference_tick(multi_ticks, state.playback.playhead);
    let ref_pose = sample_rig_pose_at(state, doc, ref_tick);
    let mut pivot = selection_pivot_at(doc, &state.rig_cache, &ref_pose, names, local, pivot_mode)?;

    let all_root = !names.is_empty()
        && names
            .iter()
            .all(|j| is_root_animated_joint(&state.rig_cache, doc, j));
    let use_cross_tick_median = state.viewport_dragger.tool == ToolMode::Rotate
        && all_root
        && matches!(pivot_mode, Some(PivotMode::Median | PivotMode::Individual));
    if use_cross_tick_median {
        let mut sum = Vec3::ZERO;
        let mut count = 0usize;
        for &t in multi_ticks {
            let pose = sample_rig_pose_at(state, doc, t);
            if let Some(p) =
                selection_pivot_at(doc, &state.rig_cache, &pose, names, local, pivot_mode)
            {
                sum += p.pos;
                count += 1;
            }
        }
        if count > 0 {
            pivot.pos = sum / count as f32;
        }
    }
    Some(pivot)
}

fn build_keyframe_drag_targets(
    doc: &Document,
    state: &EditorState,
    selected_names: &[String],
    multi_ticks: &[Tick],
    tool: ToolMode,
    local_space: bool,
) -> Vec<KeyframeDragTarget> {
    if multi_ticks.len() < 2 || state.ik.enabled {
        return Vec::new();
    }
    let pivot_mode = state.viewport_dragger.pivot_mode;
    let selected_set: HashSet<String> = selected_names.iter().cloned().collect();
    let mut dragged_joints = selected_names.to_vec();
    if dragged_joints.len() > 1
        && (tool == ToolMode::Move
            || matches!(pivot_mode, Some(PivotMode::Median | PivotMode::Active)))
    {
        dragged_joints.retain(|n| !inherits_rotation(&state.rig_cache, &selected_set, n));
    }

    let all_root = !dragged_joints.is_empty()
        && dragged_joints
            .iter()
            .all(|j| is_root_animated_joint(&state.rig_cache, doc, j));
    let orbit_across_ticks = tool == ToolMode::Rotate
        && all_root
        && matches!(pivot_mode, Some(PivotMode::Median | PivotMode::Active));

    let joint_tick_sets: HashMap<String, HashSet<Tick>> = dragged_joints
        .iter()
        .map(|name| {
            let ticks: HashSet<Tick> = selection::selected_joint_ticks(state, name)
                .into_iter()
                .collect();
            (name.clone(), ticks)
        })
        .collect();

    let mut targets = Vec::with_capacity(multi_ticks.len());
    for &tick in multi_ticks {
        let joints_at_tick: Vec<String> = dragged_joints
            .iter()
            .filter(|name| {
                joint_tick_sets
                    .get(*name)
                    .is_some_and(|set| set.contains(&tick))
            })
            .cloned()
            .collect();
        if joints_at_tick.is_empty() {
            continue;
        }
        let pose = sample_rig_pose_at(state, doc, tick);
        let mut motor_frames = HashMap::new();
        let mut orig_bone_snapshots = HashMap::new();
        for name in &joints_at_tick {
            if let Some(joint) = state.rig_cache.joints_by_part.get(name) {
                match joint.kind {
                    RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                        let (Some(p0_ref), Some(p1_ref)) = (joint.part0_ref, joint.part1_ref)
                        else {
                            continue;
                        };
                        let parent_world = if doc.class_of(p0_ref).as_deref() == Some("Bone") {
                            bone_world_at(doc, &state.rig_cache, &pose, p0_ref)
                        } else {
                            part_world_at(doc, &state.rig_cache, &pose, p0_ref)
                        };
                        let p1_world = part_world_at(doc, &state.rig_cache, &pose, p1_ref);
                        motor_frames.insert(name.clone(), (parent_world, p1_world));
                    }
                    RigJointKind::Bone => {
                        let orig_bone_cframe =
                            rig_viz::read_cframe_prop(doc, joint.joint_ref, "CFrame");
                        let orig_transformed_world =
                            bone_world_at(doc, &state.rig_cache, &pose, joint.joint_ref);
                        orig_bone_snapshots.insert(
                            name.clone(),
                            BoneDragSnapshot {
                                parent_world: bone_parent_world_at(
                                    doc,
                                    &state.rig_cache,
                                    &pose,
                                    joint.joint_ref,
                                ),
                                orig_bone_cframe,
                                orig_transformed_world,
                            },
                        );
                    }
                }
            } else if let Some(&bone_ref) = state.rig_cache.bone_map.get(name) {
                let orig_bone_cframe = rig_viz::read_cframe_prop(doc, bone_ref, "CFrame");
                let orig_transformed_world =
                    bone_world_at(doc, &state.rig_cache, &pose, bone_ref);
                orig_bone_snapshots.insert(
                    name.clone(),
                    BoneDragSnapshot {
                        parent_world: bone_parent_world_at(doc, &state.rig_cache, &pose, bone_ref),
                        orig_bone_cframe,
                        orig_transformed_world,
                    },
                );
            }
        }

        let mut rotate_pivots = HashMap::new();
        if tool == ToolMode::Rotate && !orbit_across_ticks {
            if pivot_mode == Some(PivotMode::Individual) || joints_at_tick.len() == 1 {
                for name in &joints_at_tick {
                    if let Some(origin) =
                        compute_joint_pivot_at(doc, &state.rig_cache, &pose, name, local_space)
                    {
                        rotate_pivots.insert(name.clone(), origin);
                    }
                }
            } else if let Some(frame_piv) = selection_pivot_at(
                doc,
                &state.rig_cache,
                &pose,
                &joints_at_tick,
                local_space,
                pivot_mode,
            ) {
                for name in &joints_at_tick {
                    rotate_pivots.insert(name.clone(), frame_piv);
                }
            }
        }

        targets.push(KeyframeDragTarget {
            tick,
            motor_frames,
            orig_bone_snapshots,
            rotate_pivots,
            joints: joints_at_tick,
        });
    }
    targets
}

fn apply_keyframe_drag_targets(
    state: &mut EditorState,
    targets: &[KeyframeDragTarget],
    handle: GizmoHandle,
    global_delta: Xform,
    applied_amount: f32,
) -> bool {
    let rig_scale = state.rig_cache.rig_scale;
    let mut changed = false;
    for target in targets {
        for j_name in &target.joints {
            let delta = target.rotate_pivots.get(j_name).map_or(global_delta, |&piv| {
                rotation_delta(piv, handle.axis, applied_amount)
            });
            if let Some(joint) = state.rig_cache.joints_by_part.get(j_name).cloned() {
                match joint.kind {
                    RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                        let Some(&(part0_world, orig_p1)) = target.motor_frames.get(j_name) else {
                            continue;
                        };
                        let new_tf = fk_motor6d_transform(
                            part0_world,
                            joint.c0,
                            orig_p1,
                            joint.c1,
                            delta,
                            rig_scale,
                        );
                        commit_joint_transform_at(state, j_name, target.tick, new_tf);
                        changed = true;
                    }
                    RigJointKind::Bone => {
                        let Some(snap_b) = target.orig_bone_snapshots.get(j_name).cloned() else {
                            continue;
                        };
                        let new_tf = fk_bone_transform(
                            snap_b.parent_world,
                            snap_b.orig_bone_cframe,
                            snap_b.orig_transformed_world,
                            delta,
                            rig_scale,
                        );
                        commit_joint_transform_at(state, j_name, target.tick, new_tf);
                        changed = true;
                    }
                }
            } else if state.rig_cache.bone_map.contains_key(j_name) {
                if let Some(snap_b) = target.orig_bone_snapshots.get(j_name).cloned() {
                    let new_tf = fk_bone_transform(
                        snap_b.parent_world,
                        snap_b.orig_bone_cframe,
                        snap_b.orig_transformed_world,
                        delta,
                        rig_scale,
                    );
                    commit_joint_transform_at(state, j_name, target.tick, new_tf);
                    changed = true;
                }
            }
        }
    }
    changed
}

fn is_descendant_of(doc: &Document, mut r: Ref, ancestor: Ref) -> bool {
    if r == ancestor {
        return true;
    }
    while let Some(inst) = doc.dom.get_by_ref(r) {
        let p = inst.parent();
        if p.is_none() {
            return false;
        }
        if p == ancestor {
            return true;
        }
        r = p;
    }
    false
}

/// Picks a rig joint or microbone under `ray`, matching
/// `Util/DraggerSchema/getMouseTarget`:
/// 1. Prioritizes `rig_viz::pick_bone_hit` when `visualize_bones` is enabled.
/// 2. Otherwise raycasts rig `BasePart`s excluding `rig.root_part_ref`,
///    accepting parts present in `rig.joints_by_part`.
pub fn pick_rig_joint(
    doc: &Document,
    scene: &Scene,
    rig: &RigCache,
    ray: &Ray,
    visualize_bones: bool,
) -> Option<String> {
    // 1. Microbone priority when VisualizeBones is enabled.
    if visualize_bones && !rig.bone_map.is_empty() {
        let bones = rig_viz::collect_bone_visuals(doc, rig);
        if let Some(bone_name) = rig_viz::pick_bone_hit(ray, &bones) {
            return Some(bone_name);
        }
    }

    // 2. Raycast rig BaseParts excluding root_part_ref, accepting parts in rig.joints_by_part.
    let mut best: Option<(f32, String)> = None;

    if !scene.parts.is_empty() {
        for (sp, b) in scene.parts.iter().zip(&scene.bounds) {
            if Some(sp.r) == rig.root_part_ref {
                continue;
            }
            let oc = b.truncate() - ray.origin;
            let along = oc.dot(ray.dir);
            if oc.length_squared() - along * along > b.w * b.w || along < -b.w {
                continue;
            }
            if let Some(root_ref) = rig.root_ref {
                if !is_descendant_of(doc, sp.r, root_ref) {
                    continue;
                }
            }
            let Some(inst) = doc.dom.get_by_ref(sp.r) else {
                continue;
            };
            if !rig.joints_by_part.contains_key(&inst.name) {
                continue;
            }
            if let Some((t, _)) = crate::viewport::ray_scene_part(doc, ray, sp) {
                if best.as_ref().is_none_or(|(bt, _)| t < *bt) {
                    best = Some((t, inst.name.clone()));
                }
            }
        }
    } else {
        // Fallback when Scene has not been built (e.g. headless unit tests).
        for (name, joint) in &rig.joints_by_part {
            let Some(part_ref) = joint.part1_ref else {
                continue;
            };
            if Some(part_ref) == rig.root_part_ref {
                continue;
            }
            let Some(xf) = doc::xform_of(doc, part_ref) else {
                continue;
            };
            let size = doc::vec3_of(doc.prop(part_ref, "Size")).unwrap_or(Vec3::ONE);
            if let Some(t) = ray.enter_obb(&xf, size) {
                if best.as_ref().is_none_or(|(bt, _)| t < *bt) {
                    best = Some((t, name.clone()));
                }
            }
        }
    }

    best.map(|(_, name)| name)
}

fn has_animation_controller(doc: &Document, model_ref: Ref) -> bool {
    let Some(inst) = doc.dom.get_by_ref(model_ref) else {
        return false;
    };
    inst.children().iter().any(|&c| {
        doc.class_of(c)
            .is_some_and(|cls| cls == "Humanoid" || cls == "AnimationController")
    })
}

/// Finds the outermost `Model` ancestor under `Workspace` that contains a
/// `Humanoid` or `AnimationController` and is not `current_rig`, matching
/// `Components/InstanceSelector`.
pub fn pick_rig_candidate(
    doc: &Document,
    scene: &Scene,
    ray: &Ray,
    current_rig: Option<Ref>,
) -> Option<Ref> {
    let ws = doc.workspace()?;
    let mut best_part: Option<(f32, Ref)> = None;

    for (sp, b) in scene.parts.iter().zip(&scene.bounds) {
        if sp.locked {
            continue;
        }
        let oc = b.truncate() - ray.origin;
        let along = oc.dot(ray.dir);
        if oc.length_squared() - along * along > b.w * b.w || along < -b.w {
            continue;
        }
        if let Some((t, _)) = crate::viewport::ray_scene_part(doc, ray, sp) {
            if best_part.as_ref().is_none_or(|(bt, _)| t < *bt) {
                best_part = Some((t, sp.r));
            }
        }
    }

    let hit_part = best_part?.1;

    // Walk up from hit_part to Workspace, keeping the outermost valid rig Model.
    let mut outermost_valid: Option<Ref> = None;
    let mut cur = hit_part;
    while let Some(inst) = doc.dom.get_by_ref(cur) {
        if cur == ws || cur == doc.dom.root_ref() {
            break;
        }
        if inst.class == "Model" && has_animation_controller(doc, cur) {
            outermost_valid = Some(cur);
        }
        let parent = inst.parent();
        if parent.is_none() {
            break;
        }
        cur = parent;
    }

    outermost_valid.filter(|&m| Some(m) != current_rig)
}

/// Exact FK Motor6D / AnimationConstraint matrix formula from
/// `TransformHandlesImplementation.applyWorldTransformToPart`:
/// `Transform = (Part0.CFrame * C0)^-1 * (globalDelta * (origPart1 * C1))`,
/// with `Transform.pos` divided by `rig_scale` (`Model:GetScale()`).
pub fn fk_motor6d_transform(
    part0_world: Xform,
    c0: Xform,
    orig_part1_world: Xform,
    c1: Xform,
    global_delta: Xform,
    rig_scale: f32,
) -> Xform {
    let part0_joint_world = cf_mul(&part0_world, &c0);
    let orig_part1_joint_world = cf_mul(&orig_part1_world, &c1);
    let target_part1_joint_world = cf_mul(&global_delta, &orig_part1_joint_world);
    let mut new_transform = cf_mul(&cf_inv(&part0_joint_world), &target_part1_joint_world);
    let scale = if rig_scale.abs() > 1e-6 {
        rig_scale
    } else {
        1.0
    };
    new_transform.pos /= scale;
    new_transform.orthonormalized()
}

/// Exact FK Bone matrix formula from
/// `TransformHandlesImplementation.applyWorldTransformToBone`:
/// `Transform = (parentWorld * origBoneCFrame)^-1 * (globalDelta * origBoneTransformedWorld)`,
/// with `Transform.pos` divided by `rig_scale` (`Model:GetScale()`).
pub fn fk_bone_transform(
    parent_world: Xform,
    orig_bone_cframe: Xform,
    orig_bone_transformed_world: Xform,
    global_delta: Xform,
    rig_scale: f32,
) -> Xform {
    let rest_world = cf_mul(&parent_world, &orig_bone_cframe);
    let target_world = cf_mul(&global_delta, &orig_bone_transformed_world);
    let mut new_transform = cf_mul(&cf_inv(&rest_world), &target_world);
    let scale = if rig_scale.abs() > 1e-6 {
        rig_scale
    } else {
        1.0
    };
    new_transform.pos /= scale;
    new_transform.orthonormalized()
}

/// Writes a normalized joint/bone `Transform` (`pos` already divided by
/// `rig.rig_scale`) into `state` at `tick` via `ops::value_changed`, matching
/// `DraggerWrapper.OnManipulateJoints`.
fn commit_joint_transform_at(
    state: &mut EditorState,
    joint_name: &str,
    tick: Tick,
    transform: Xform,
) {
    if state.read_only || state.playback.play_state != PlayState::Pause {
        return;
    }
    let path = vec![joint_name.to_string()];
    crate::anim_editor::ops::value_changed(
        state,
        "Root",
        &path,
        TrackType::CFrame,
        tick,
        KeyframeValue::CFrame(transform),
        false,
    );
}

fn commit_joint_transform(state: &mut EditorState, joint_name: &str, transform: Xform) {
    commit_joint_transform_at(state, joint_name, state.playback.playhead, transform);
}

/// Builds screen-space handle polylines for Move (3 axis arrows) or Rotate
/// (3 axis rings) centered at `pivot`.
pub(crate) fn build_gizmo_handles(
    rect: Rect,
    cam: &Camera,
    pivot: &Xform,
    tool: ToolMode,
) -> Vec<(GizmoHandle, Vec<Pos2>)> {
    let mut out = Vec::new();
    let origin = pivot.pos;
    let axes = pivot.rot;
    // In mobile split view the viewport extends behind the tool panel.
    // Scale the projected handles to the exposed pane, keeping the hit
    // tolerance and line thickness independent of the smaller radius.
    let mut size = gizmo_size();
    if rustudio_core::rustudio_settings::mobile_ui() && cam.ndc_offset != glam::Vec2::ZERO {
        let width = rect.width() * (1. - cam.ndc_offset.x.abs());
        let height = rect.height() * (1. - cam.ndc_offset.y.abs());
        size = size.min((0.28 * width.min(height)).max(48.) / mech::GIZMO_RING_PX);
    }
    let wpp = cam.world_per_px(rect, origin) * size;

    for axis in 0..3 {
        let dir = axes.col(axis);
        match tool {
            ToolMode::Move => {
                for sign in [1.0f32, -1.0] {
                    let base = origin + dir * sign * (24.0 * wpp);
                    let tip = base + dir * sign * (mech::GIZMO_ARROW_PX * 0.55 * wpp);
                    if let (Some(a), Some(b)) = (cam.project(rect, base), cam.project(rect, tip)) {
                        out.push((GizmoHandle { tool, axis, sign }, vec![a, b]));
                    }
                }
            }
            ToolMode::Rotate => {
                let radius = mech::GIZMO_RING_PX * wpp;
                let (u, v) = (axes.col((axis + 1) % 3), axes.col((axis + 2) % 3));
                let pts: Vec<Pos2> = (0..=96)
                    .filter_map(|i| {
                        let a = i as f32 / 96.0 * std::f32::consts::TAU;
                        cam.project(rect, origin + (u * a.cos() + v * a.sin()) * radius)
                    })
                    .collect();
                if pts.len() > 2 {
                    out.push((
                        GizmoHandle {
                            tool,
                            axis,
                            sign: 1.0,
                        },
                        pts,
                    ));
                }
            }
        }
    }

    out
}

pub(crate) fn hit_test_handles(handles: &[(GizmoHandle, Vec<Pos2>)], p: Pos2) -> Option<GizmoHandle> {
    let size = gizmo_size();
    let mut best: Option<(f32, GizmoHandle)> = None;
    for (h, pts) in handles {
        let d = match h.tool {
            ToolMode::Move if pts.len() >= 2 => {
                let head_tip = pts[1] + (pts[1] - pts[0]).normalized() * (16.0 * size);
                dist_to_segment(p, pts[0], head_tip)
            }
            _ => pts
                .windows(2)
                .map(|w| dist_to_segment(p, w[0], w[1]))
                .fold(f32::MAX, f32::min),
        };
        if d < mech::GIZMO_HIT_PX && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, *h));
        }
    }
    best.map(|(_, h)| h)
}

pub(crate) fn draw_gizmo_handles(
    painter: &egui::Painter,
    handles: &[(GizmoHandle, Vec<Pos2>)],
    hovered: Option<GizmoHandle>,
    active: Option<GizmoHandle>,
) {
    let size = gizmo_size();
    let thickness = gizmo_thickness();
    for (h, pts) in handles {
        let is_active = active == Some(*h);
        let is_hover = !is_active && hovered == Some(*h);
        let color = if is_active || is_hover {
            HOVER_COLOR
        } else {
            gizmo_color(h.axis)
        };
        let width = thickness * if is_active {
            7.0
        } else if is_hover {
            6.0
        } else {
            4.4
        };

        match h.tool {
            ToolMode::Move if pts.len() >= 2 => {
                let (a, b) = (pts[0], pts[1]);
                painter.line_segment([a, b], Stroke::new(width, color));
                let dir = (b - a).normalized();
                if dir.length_sq() > 0.5 {
                    let perp = Vec2::new(-dir.y, dir.x);
                    let tip = b + dir * (16.0 * size);
                    let left = b + (perp * 9.0 - dir * 4.0) * size;
                    let right = b - (perp * 9.0 + dir * 4.0) * size;
                    painter.add(egui::Shape::convex_polygon(
                        vec![tip, left, right],
                        color,
                        Stroke::NONE,
                    ));
                }
            }
            ToolMode::Rotate => {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(width, color)));
            }
            _ => {}
        }
    }
}

/// Draws the on-screen drag readout pill (e.g. `45.0°`, `1.25 studs`, or `45.0°  ·  3 keys`).
pub(crate) fn draw_drag_readout_pill(
    painter: &egui::Painter,
    rect: Rect,
    pivot_px: Option<Pos2>,
    tool: ToolMode,
    amount: f32,
    precise: bool,
    key_count: usize,
) {
    let mut text = match tool {
        ToolMode::Rotate if precise => format!("{amount:.2}°  ·  0.1×"),
        ToolMode::Move if precise => format!("{amount:.3} studs  ·  0.1×"),
        ToolMode::Rotate => format!("{amount:.1}°"),
        ToolMode::Move => format!("{amount:.2} studs"),
    };
    if key_count > 1 {
        text.push_str(&format!("  ·  {key_count} keys"));
    }
    let font = FontId::proportional(13.0);
    let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
    let pad = Vec2::new(8.0, 4.0);
    let size = galley.size() + pad * 2.0;

    let anchor = pivot_px
        .map(|p| p + Vec2::new(14.0, -size.y - 10.0))
        .unwrap_or_else(|| rect.min + Vec2::new(12.0, 12.0));
    let clamped = Pos2::new(
        anchor.x.clamp(
            rect.min.x + 6.0,
            (rect.max.x - size.x - 6.0).max(rect.min.x + 6.0),
        ),
        anchor.y.clamp(
            rect.min.y + 6.0,
            (rect.max.y - size.y - 6.0).max(rect.min.y + 6.0),
        ),
    );
    let pill_rect = Rect::from_min_size(clamped, size);
    painter.rect_filled(
        pill_rect,
        4.0,
        Color32::from_rgba_unmultiplied(24, 24, 28, 220),
    );
    painter.rect_stroke(
        pill_rect,
        4.0,
        Stroke::new(1.0, Color32::from_rgb(0, 162, 255)),
        egui::StrokeKind::Inside,
    );
    painter.galley(pill_rect.min + pad, galley, Color32::WHITE);
}

fn resolve_selected_joint_names(doc: &Document, state: &EditorState) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for path in &state.selected_tracks {
        if let Some(name) = path.first() {
            if seen.insert(name.clone()) {
                out.push(name.clone());
            }
        }
    }

    if out.is_empty() {
        for &r in &state.selected_track_instances {
            if let Some(inst) = doc.dom.get_by_ref(r) {
                if seen.insert(inst.name.clone()) {
                    out.push(inst.name.clone());
                }
            }
        }
    }

    out
}

fn select_joint_in_state(state: &mut EditorState, joint_name: &str, additive: bool) {
    let inst_ref = state
        .rig_cache
        .joints_by_part
        .get(joint_name)
        .and_then(|j| match j.kind {
            RigJointKind::Bone => Some(j.joint_ref),
            RigJointKind::Motor6D | RigJointKind::AnimationConstraint => j.part1_ref,
        })
        .or_else(|| state.rig_cache.bone_map.get(joint_name).copied())
        .or_else(|| state.rig_cache.part_refs.get(joint_name).copied());

    let path = vec![joint_name.to_string()];

    if additive {
        if let Some(pos) = state.selected_tracks.iter().position(|p| p == &path) {
            state.selected_tracks.remove(pos);
            if let Some(r) = inst_ref {
                state.selected_track_instances.retain(|&x| x != r);
            }
        } else {
            state.selected_tracks.push(path.clone());
            if let Some(r) = inst_ref {
                if !state.selected_track_instances.contains(&r) {
                    state.selected_track_instances.push(r);
                }
            }
            state.last_selected_path = Some(path);
        }
    } else {
        state.selected_tracks.clear();
        state.selected_track_instances.clear();
        state.selected_tracks.push(path.clone());
        if let Some(r) = inst_ref {
            state.selected_track_instances.push(r);
        }
        state.last_selected_path = Some(path);
    }
}

/// Main per-frame viewport interaction handler for the Animation Clip Editor.
///
/// Handles:
/// - Hover highlighting & click-picking of rig candidates (`InstanceSelector`)
/// - Hover highlighting & click-picking of rig joints/microbones (Ctrl/Shift multi-select)
/// - Move (3 axis arrows) and Rotate (3 axis rings) gizmo handles at the selected pivot
/// - Snapping (Shift disables snapping!)
/// - FK Motor6D / AnimationConstraint / Bone drags and IK drags via `ik::solve_ik_drag`
/// - Single undo waypoint on drag start/commit
/// - On-screen drag readout pill, microbone visualization, and selection boxes
#[allow(clippy::too_many_arguments)]
pub fn handle_viewport_interaction(
    ctx: &egui::Context,
    painter: &egui::Painter,
    rect: Rect,
    resp: &egui::Response,
    cam: &Camera,
    scene: &Scene,
    doc: &mut Document,
    state: &mut EditorState,
    snap_move: Option<f32>,
    snap_rotate_deg: Option<f32>,
) -> ViewportAction {
    let mut action = ViewportAction::default();

    let pointer_pos = ctx.input(|i| i.pointer.interact_pos());
    let primary_pressed = ctx.input(|i| i.pointer.button_pressed(PointerButton::Primary));
    let primary_down = ctx.input(|i| i.pointer.button_down(PointerButton::Primary));
    let primary_released = ctx.input(|i| i.pointer.button_released(PointerButton::Primary));
    let secondary_down = ctx.input(|i| i.pointer.button_down(PointerButton::Secondary));
    let modifiers = ctx.input(|i| i.modifiers);
    let cam_rotating = secondary_down || (modifiers.alt && resp.dragged_by(PointerButton::Primary));
    let touch_ui = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
    // Respect `resp.sense.interactive()` so clicks/drags on overlaying HUD bars,
    // the Animation Editor bottom sheet, or the mobile fly joystick never leak
    // through into the full-bleed 3D viewport behind them.
    let in_rect = resp.sense.interactive() && pointer_pos.is_some_and(|p| rect.contains(p));
    // On touch/Mobile UI, pick rigs/joints on clean tap (`clicked_by`) rather
    // than press-down so 1-finger camera look drags anywhere outside gizmo
    // handles never get stolen or accidentally deselect the current joint.
    let pick_trigger = if touch_ui {
        resp.clicked_by(PointerButton::Primary)
    } else {
        primary_pressed
    };
    let has_active_clip = state.animation_data.is_some() && state.rig_cache.root_ref.is_some();
    if has_active_clip {
        state.sync_selected_track_instances();
    }

    if has_active_clip && resp.hovered() && resp.sense.interactive() {
        action.pose_changed = super::shortcuts::handle(ctx, state, false);
    }

    let mut active_drag: Option<ActiveGizmoDrag> = ctx.data_mut(|d| d.get_temp(drag_session_id()));

    // ------------------------------------------------------------------------
    // 1. Collect bones & compute the selected gizmo pivot
    // ------------------------------------------------------------------------
    let (mut selected_names, mut multi_ticks) = resolve_viewport_targets(doc, state);
    let mut selected_set: HashSet<String> = selected_names.iter().cloned().collect();
    let local_space = !state.viewport_dragger.world_space;

    let bones = if has_active_clip && state.settings.visualize_bones {
        rig_viz::collect_bone_visuals(doc, &state.rig_cache)
    } else {
        Vec::new()
    };

    // R6 control centres are draggable in the camera plane, even when
    // the current tool is Rotate. The usual gizmo still handles axis edits.
    let r6_active = has_active_clip && state.ik.enabled && r6::supported(&state.rig_cache);
    let target_hit = if r6_active && in_rect && active_drag.is_none() && resp.contains_pointer() {
        pointer_pos.and_then(|p| {
            r6::CONTROLS.into_iter().filter_map(|name| {
                let center = cam.project(rect, r6_control(doc, state, name)?.pos)?;
                let d = p.distance(center);
                (d <= 10.0 * gizmo_size()).then_some((name, d))
            }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(name, _)| name)
        })
    } else {
        None
    };
    if let Some(name) = target_hit.filter(|_| primary_pressed) {
        select_joint_in_state(state, name, false);
        selected_names = vec![name.to_owned()];
        multi_ticks.clear();
        selected_set = selected_names.iter().cloned().collect();
        action.consumed_pointer = true;
    }

    let gizmo_pivot = if has_active_clip {
        compute_active_gizmo_pivot(doc, scene, state, &selected_names, &multi_ticks)
    } else {
        None
    };

    let mut handles = gizmo_pivot
        .as_ref()
        .map(|piv| build_gizmo_handles(rect, cam, piv, state.viewport_dragger.tool))
        .unwrap_or_default();

    let hovered_handle = if target_hit.is_some() {
        // Zero sign denotes the centre, independent of either axis arrow.
        Some(GizmoHandle { tool: ToolMode::Move, axis: 0, sign: 0.0 })
    } else if active_drag.is_none() && in_rect && !cam_rotating && (!primary_down || primary_pressed) {
        pointer_pos.and_then(|p| hit_test_handles(&handles, p))
    } else {
        None
    };

    // ------------------------------------------------------------------------
    // 2. Active gizmo drag update / end
    // ------------------------------------------------------------------------
    if let Some(mut drag) = active_drag.take() {
        action.consumed_pointer = true;

        let valid = has_active_clip && state.viewport_dragger.dragging
            && drag.rig_root == state.rig_cache.root_ref && drag.tick == state.playback.playhead
            && state.playback.play_state == PlayState::Pause && !state.read_only;
        if primary_down && valid {
            if let Some(p) = pointer_pos {
                let ray = cam.ray(rect, p);
                let plus = state.viewport_dragger.pivot_mode.is_some();
                let global_delta = match (drag.handle.tool, &mut drag.plane) {
                    (ToolMode::Move, Some(plane)) => {
                        let mouse = (p - plane.start) * plane.scale;
                        let x = plane.x.update(mouse.x, snap_move, modifiers.shift, plus);
                        let y = plane.y.update(-mouse.y, snap_move, modifiers.shift, plus);
                        let pos = plane.right * x + plane.up * y;
                        drag.amount.applied = pos.length();
                        drag.amount.precise = plane.x.precise;
                        Some(Xform { pos, rot: Mat3::IDENTITY })
                    }
                    (ToolMode::Move, None) => {
                        let dir = drag.pivot.rot.col(drag.handle.axis) * drag.handle.sign;
                        let d = drag.amount.axis_distance(
                            ray.closest_on_line(drag.pivot.pos, dir),
                            drag.start_param,
                            snap_move,
                            modifiers.shift,
                            plus,
                        );
                        Some(Xform {
                            pos: dir * d,
                            rot: Mat3::IDENTITY,
                        })
                    }
                    (ToolMode::Rotate, _) => {
                        let a = (p.y - drag.center_px.y).atan2(p.x - drag.center_px.x);
                        let pi = std::f32::consts::PI;
                        drag.turned_rad += (a - drag.last_angle + pi).rem_euclid(2.0 * pi) - pi;
                        drag.last_angle = a;

                        let axis = drag.pivot.rot.col(drag.handle.axis);
                        let facing = axis.dot(cam.pos - drag.pivot.pos) > 0.0;
                        let mut deg = drag.turned_rad.to_degrees();
                        if facing {
                            deg = -deg;
                        }
                        let snapped_deg = drag.amount.update(deg, snap_rotate_deg, modifiers.shift, plus);
                        Some(rotation_delta(drag.pivot, drag.handle.axis, snapped_deg))
                    }
                };

                if let Some(delta) = global_delta {
                    if !state.read_only
                        && state.playback.play_state == PlayState::Pause
                        && (drag.amount.applied.abs() > 1e-4 || state.viewport_dragger.has_drag_waypoint
                            || !drag.ik_preview.is_empty())
                    {
                        // Add ONE undo waypoint on the first actual move/rotate so
                        // clicking a gizmo handle without moving never pushes a no-op waypoint.
                        if !state.ik.enabled && !state.viewport_dragger.has_drag_waypoint {
                            state.add_waypoint();
                            state.viewport_dragger.has_drag_waypoint = true;
                            action.commit_waypoint = true;
                        }

                        let rig_scale = state.rig_cache.rig_scale;

                        if state.ik.enabled {
                            if let (Some(effector_name), Some(orig_eff)) =
                                (drag.dragged_joints.last(), drag.orig_effector_world)
                            {
                                let target_world = cf_mul(&delta, &orig_eff);
                                let solved = crate::anim_editor::ik::solve_ik_drag(
                                    doc,
                                    &state.rig_cache,
                                    &state.ik,
                                    effector_name,
                                    target_world,
                                    drag.handle.tool == ToolMode::Rotate,
                                );
                                if let Some(solved) = solved {
                                    drag.ik_preview = solved.joint_transforms;
                                    super::rig::preview_ik(doc, &state.rig_cache, &drag.ik_preview);
                                    ctx.request_repaint();
                                }
                            }
                        } else if !drag.keyframe_targets.is_empty() {
                            if apply_keyframe_drag_targets(
                                state,
                                &drag.keyframe_targets,
                                drag.handle,
                                delta,
                                drag.amount.applied,
                            ) {
                                drag.tick = state.playback.playhead;
                                action.pose_changed = true;
                                ctx.request_repaint();
                            }
                        } else {
                            // FK drag: Motor6D, AnimationConstraint, and Bone.
                            let joint_names = drag.dragged_joints.clone();
                            for j_name in joint_names {
                                let delta = drag.individual.get(&j_name).map_or(delta, |&origin| {
                                    rotation_delta(origin, drag.handle.axis, drag.amount.applied)
                                });
                                if let Some(joint) =
                                    state.rig_cache.joints_by_part.get(&j_name).cloned()
                                {
                                    match joint.kind {
                                        RigJointKind::Motor6D
                                        | RigJointKind::AnimationConstraint => {
                                            let Some(&(part0_world, orig_p1)) = drag.motor_frames.get(&j_name) else {
                                                continue;
                                            };
                                            let new_tf = fk_motor6d_transform(
                                                part0_world,
                                                joint.c0,
                                                orig_p1,
                                                joint.c1,
                                                delta,
                                                rig_scale,
                                            );
                                            commit_joint_transform(state, &j_name, new_tf);
                                            action.pose_changed = true;
                                        }
                                        RigJointKind::Bone => {
                                            let Some(snap_b) =
                                                drag.orig_bone_snapshots.get(&j_name).cloned()
                                            else {
                                                continue;
                                            };
                                            let new_tf = fk_bone_transform(
                                                snap_b.parent_world,
                                                snap_b.orig_bone_cframe,
                                                snap_b.orig_transformed_world,
                                                delta,
                                                rig_scale,
                                            );
                                            commit_joint_transform(state, &j_name, new_tf);
                                            action.pose_changed = true;
                                        }
                                    }
                                } else if state.rig_cache.bone_map.contains_key(&j_name) {
                                    if let Some(snap_b) =
                                        drag.orig_bone_snapshots.get(&j_name).cloned()
                                    {
                                        let new_tf = fk_bone_transform(
                                            snap_b.parent_world,
                                            snap_b.orig_bone_cframe,
                                            snap_b.orig_transformed_world,
                                            delta,
                                            rig_scale,
                                        );
                                        commit_joint_transform(state, &j_name, new_tf);
                                        action.pose_changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if valid && primary_down && !primary_released {
            active_drag = Some(drag);
        } else {
            if !drag.ik_preview.is_empty() {
                if valid && state.ik.enabled && primary_released {
                    state.add_waypoint();
                    action.commit_waypoint = true;
                    let scale = state.rig_cache.rig_scale;
                    for (name, mut xf) in drag.ik_preview {
                        if scale.is_finite() && scale > 0.0 {
                            xf.pos /= scale;
                        }
                        commit_joint_transform(state, &name, xf);
                    }
                }
                // Re-evaluate the clip also when a preview is cancelled.
                action.pose_changed = true;
            }
            state.viewport_dragger.dragging = false;
            state.viewport_dragger.has_drag_waypoint = false;
            state.viewport_dragger.drag_start_transforms.clear();
        }
    } else if in_rect && !cam_rotating && (resp.hovered() || primary_pressed) {
        // --------------------------------------------------------------------
        // 3. Not currently dragging: hover & click-picking / drag start
        // --------------------------------------------------------------------
        let Some(p) = pointer_pos else {
            ctx.data_mut(|d| d.remove::<ActiveGizmoDrag>(drag_session_id()));
            return action;
        };
        let ray = cam.ray(rect, p);

        // 3a. Starting a gizmo handle drag?
        if let (Some(handle), Some(pivot)) = (hovered_handle, gizmo_pivot) {
            if primary_pressed && !state.read_only && state.playback.play_state == PlayState::Pause
            {
                action.consumed_pointer = true;
                let plane = target_hit.map(|_| PlaneDrag {
                    start: p,
                    scale: cam.world_per_px(rect, pivot.pos),
                    right: cam.right(),
                    up: cam.up(),
                    x: DragAmount::default(),
                    y: DragAmount::default(),
                });
                let dir = pivot.rot.col(handle.axis) * handle.sign;
                let start_param = ray.closest_on_line(pivot.pos, dir).unwrap_or(0.0);
                let center_px = cam.project(rect, pivot.pos).unwrap_or(p);
                let last_angle = (p.y - center_px.y).atan2(p.x - center_px.x);

                let keyframe_targets = build_keyframe_drag_targets(
                    doc,
                    state,
                    &selected_names,
                    &multi_ticks,
                    handle.tool,
                    local_space,
                );

                let mut individual = HashMap::new();
                if keyframe_targets.is_empty()
                    && !state.ik.enabled
                    && handle.tool == ToolMode::Rotate
                    && selected_names.len() > 1
                {
                    match state.viewport_dragger.pivot_mode {
                        Some(PivotMode::Individual) => {
                            for name in &selected_names {
                                if let Some(origin) = compute_joint_pivot(doc, scene, &state.rig_cache, name, local_space) {
                                    individual.insert(name.clone(), origin);
                                }
                            }
                        }
                        Some(PivotMode::Median | PivotMode::Active) => {
                            selected_names.retain(|n| !inherits_rotation(&state.rig_cache, &selected_set, n));
                        }
                        None => {}
                    }
                }
                let mut motor_frames = HashMap::new();
                let mut orig_bone_snapshots = HashMap::new();
                state.viewport_dragger.drag_start_transforms.clear();

                if keyframe_targets.is_empty() {
                    for name in &selected_names {
                        if let Some(joint) = state.rig_cache.joints_by_part.get(name) {
                            match joint.kind {
                                RigJointKind::Motor6D | RigJointKind::AnimationConstraint => {
                                    if let Some(p1_ref) = joint.part1_ref {
                                        if let Some(xf) = part_world_xform(doc, scene, p1_ref) {
                                            let Some(parent) = joint.part0_ref else { continue };
                                            let parent_world = if doc.class_of(parent).as_deref() == Some("Bone") {
                                                rig_viz::bone_transformed_world_cframe(doc, parent)
                                            } else {
                                                part_world_xform(doc, scene, parent).unwrap_or(IDENTITY_XFORM)
                                            };
                                            motor_frames.insert(name.clone(), (parent_world, xf));
                                            state
                                                .viewport_dragger
                                                .drag_start_transforms
                                                .insert(name.clone(), xf);
                                        }
                                    }
                                }
                                RigJointKind::Bone => {
                                    let orig_bone_cframe =
                                        rig_viz::read_cframe_prop(doc, joint.joint_ref, "CFrame");
                                    let orig_transformed_world =
                                        rig_viz::bone_transformed_world_cframe(doc, joint.joint_ref);
                                    orig_bone_snapshots.insert(
                                        name.clone(),
                                        BoneDragSnapshot {
                                            parent_world: rig_viz::bone_parent_world_cframe(doc, joint.joint_ref),
                                            orig_bone_cframe,
                                            orig_transformed_world,
                                        },
                                    );
                                    state
                                        .viewport_dragger
                                        .drag_start_transforms
                                        .insert(name.clone(), orig_transformed_world);
                                }
                            }
                        } else if let Some(&bone_ref) = state.rig_cache.bone_map.get(name) {
                            let orig_bone_cframe = rig_viz::read_cframe_prop(doc, bone_ref, "CFrame");
                            let orig_transformed_world =
                                rig_viz::bone_transformed_world_cframe(doc, bone_ref);
                            orig_bone_snapshots.insert(
                                name.clone(),
                                BoneDragSnapshot {
                                    parent_world: rig_viz::bone_parent_world_cframe(doc, bone_ref),
                                    orig_bone_cframe,
                                    orig_transformed_world,
                                },
                            );
                            state
                                .viewport_dragger
                                .drag_start_transforms
                                .insert(name.clone(), orig_transformed_world);
                        }
                    }
                }

                let orig_effector_world = selected_names.last().and_then(|name| {
                    motor_frames.get(name).map(|&(_, child)| child).or_else(|| {
                        orig_bone_snapshots
                            .get(name)
                            .map(|b| b.orig_transformed_world)
                    })
                });

                // Defer pushing the undo waypoint until the first non-zero drag move
                // so a stationary click on a gizmo handle doesn't push a no-op waypoint.
                state.viewport_dragger.has_drag_waypoint = false;
                state.viewport_dragger.dragging = true;

                active_drag = Some(ActiveGizmoDrag {
                    plane,
                    handle,
                    pivot,
                    individual,
                    start_param,
                    last_angle,
                    turned_rad: 0.0,
                    center_px,
                    motor_frames,
                    orig_bone_snapshots,
                    keyframe_targets,
                    dragged_joints: selected_names.clone(),
                    orig_effector_world,
                    ik_preview: Vec::new(),
                    rig_root: state.rig_cache.root_ref,
                    tick: state.playback.playhead,
                    amount: DragAmount {
                        precise: modifiers.shift && state.viewport_dragger.pivot_mode.is_some(),
                        ..Default::default()
                    },
                });
            }
        } else {
            // 3b. Hover & click picking for rig candidates (`InstanceSelector`)
            // and rig joints/bones (`DraggerSchema.getMouseTarget`).
            let candidate_rig = pick_rig_candidate(doc, scene, &ray, state.rig_cache.root_ref);

            if let Some(cand_ref) = candidate_rig {
                // Hovering another valid rig Model (or any rig when no clip is active).
                rig_viz::draw_rig_hover_box(painter, rect, cam, scene, doc, cand_ref);
                state.viewport_dragger.hovered_part =
                    doc.dom.get_by_ref(cand_ref).map(|inst| inst.name.clone());

                if pick_trigger && !state.ik.is_selecting_target {
                    action.attach_rig = Some(cand_ref);
                    action.consumed_pointer = true;
                }
            } else if has_active_clip {
                let picked_joint = pick_rig_joint(
                    doc,
                    scene,
                    &state.rig_cache,
                    &ray,
                    state.settings.visualize_bones,
                );
                state.viewport_dragger.hovered_part = picked_joint.clone();

                if pick_trigger {
                    let additive = modifiers.ctrl || modifiers.command || modifiers.shift;
                    if let Some(joint_name) = picked_joint {
                        select_joint_in_state(state, &joint_name, additive);
                        // Refresh selected names & gizmo handles immediately on the click frame.
                        let (new_names, new_ticks) = resolve_viewport_targets(doc, state);
                        selected_names = new_names;
                        selected_set = selected_names.iter().cloned().collect();
                        if let Some(new_piv) = compute_active_gizmo_pivot(
                            doc,
                            scene,
                            state,
                            &selected_names,
                            &new_ticks,
                        ) {
                            handles = build_gizmo_handles(
                                rect,
                                cam,
                                &new_piv,
                                state.viewport_dragger.tool,
                            );
                        } else {
                            handles.clear();
                        }
                        ctx.request_repaint();
                        action.consumed_pointer = true;
                    } else if !additive {
                        state.selected_tracks.clear();
                        state.selected_track_instances.clear();
                        let (new_names, new_ticks) = resolve_viewport_targets(doc, state);
                        selected_names = new_names;
                        selected_set = selected_names.iter().cloned().collect();
                        if let Some(new_piv) = compute_active_gizmo_pivot(
                            doc,
                            scene,
                            state,
                            &selected_names,
                            &new_ticks,
                        ) {
                            handles = build_gizmo_handles(
                                rect,
                                cam,
                                &new_piv,
                                state.viewport_dragger.tool,
                            );
                        } else {
                            handles.clear();
                        }
                        ctx.request_repaint();
                        action.consumed_pointer = true;
                    }
                }
            } else {
                state.viewport_dragger.hovered_part = None;
            }
        }
    } else {
        state.viewport_dragger.hovered_part = None;
    }

    // ------------------------------------------------------------------------
    // 4. Render viewport overlays: SelectionBoxes, Microbones, Gizmos, HUD Pill
    // ------------------------------------------------------------------------
    let rig_opt = has_active_clip.then_some(&state.rig_cache);
    rig_viz::draw_selection_boxes(painter, rect, cam, scene, doc, rig_opt, state);

    if !bones.is_empty() {
        rig_viz::draw_bone_visualization(
            painter,
            rect,
            cam,
            &bones,
            &selected_set,
            state.viewport_dragger.hovered_part.as_deref(),
        );
    }

    if !handles.is_empty() {
        draw_gizmo_handles(
            painter,
            &handles,
            hovered_handle,
            active_drag.as_ref().map(|d| d.handle),
        );
    }

    if r6_active {
        for name in r6::CONTROLS {
            let Some(p) = r6_control(doc, state, name).and_then(|cf| cam.project(rect, cf.pos)) else {
                continue;
            };
            let hovered = target_hit == Some(name);
            let color = if hovered || selected_set.contains(name) {
                HOVER_COLOR
            } else {
                Color32::from_rgb(70, 220, 241)
            };
            let radius = 7.0 * gizmo_size();
            painter.circle(p, radius, Color32::from_black_alpha(180), Stroke::new(2.0, color));
            painter.circle_filled(p, radius * 0.4, color);
            if hovered {
                ctx.set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
    }

    if let Some(ref drag) = active_drag {
        let pivot_px = cam.project(rect, drag.pivot.pos);
        draw_drag_readout_pill(
            painter,
            rect,
            pivot_px,
            drag.handle.tool,
            drag.amount.applied,
            drag.amount.precise,
            drag.keyframe_targets.len(),
        );
        ctx.data_mut(|d| d.insert_temp(drag_session_id(), drag.clone()));
    } else {
        ctx.data_mut(|d| d.remove::<ActiveGizmoDrag>(drag_session_id()));
    }

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use crate::anim_editor::state::RigJointInfo;

    #[test]
    fn precision_drag_can_start_with_shift_and_reverse_direction() {
        let mut drag = DragAmount::default();
        let mut apply = |raw, shift| drag.update(raw, Some(15.0), shift, true);
        assert_eq!(apply(-30.0, true), -3.0);
        assert_eq!(apply(-30.0, false), -3.0);
        assert_eq!(apply(-16.0, false), 12.0);
        assert_eq!(apply(-16.0, true), 12.0);
        assert_eq!(apply(-6.0, true), 13.0);
        assert_eq!(apply(-6.0, false), 13.0);

        let mut legacy = DragAmount::default();
        assert_eq!(legacy.update(28.0, Some(15.0), true, false), 28.0);
        assert_eq!(legacy.update(28.0, Some(15.0), false, false), 30.0);
    }

    fn approx_vec3(a: Vec3, b: Vec3, eps: f32) {
        assert!(
            (a - b).length() <= eps,
            "expected {b:?}, got {a:?} (diff {})",
            (a - b).length()
        );
    }

    fn approx_xform(a: Xform, b: Xform, eps: f32) {
        approx_vec3(a.pos, b.pos, eps);
        approx_vec3(a.rot.x_axis, b.rot.x_axis, eps);
        approx_vec3(a.rot.y_axis, b.rot.y_axis, eps);
        approx_vec3(a.rot.z_axis, b.rot.z_axis, eps);
    }

    #[test]
    fn test_compute_joint_pivot_motor6d_and_bone_local_vs_world() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let model = dom.insert(ws, InstanceBuilder::new("Rig"));

        let part0_xf = Xform::from_orientation_deg(Vec3::new(1.0, 2.0, 3.0), Vec3::ZERO);
        let part1_xf =
            Xform::from_orientation_deg(Vec3::new(4.0, 5.0, 6.0), Vec3::new(0.0, 90.0, 0.0));
        let c1 = Xform::from_orientation_deg(Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 0.0, 45.0));

        let part0 = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("CFrame", part0_xf.to_cframe()),
        );
        let part1 = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Arm")
                .with_property("CFrame", part1_xf.to_cframe()),
        );
        let motor = dom.insert(part0, InstanceBuilder::new("Motor6D").with_name("Shoulder"));

        let bone_local =
            Xform::from_orientation_deg(Vec3::new(0.0, 2.0, 0.0), Vec3::new(30.0, 0.0, 0.0));
        let bone_tf =
            Xform::from_orientation_deg(Vec3::new(0.5, 0.0, 0.0), Vec3::new(0.0, 45.0, 0.0));
        let bone = dom.insert(
            part0,
            InstanceBuilder::new("Bone")
                .with_name("Spine")
                .with_property("CFrame", bone_local.to_cframe())
                .with_property("Transform", bone_tf.to_cframe()),
        );

        let doc = Document::from_play_dom(dom, "test".to_string());
        let scene = Scene::default();
        let mut rig = RigCache::default();
        rig.rig_scale = 1.0;
        rig.joints_by_part.insert(
            "Arm".to_string(),
            RigJointInfo {
                name: "Shoulder".to_string(),
                kind: RigJointKind::Motor6D,
                joint_ref: motor,
                part0_name: Some("Torso".to_string()),
                part1_name: "Arm".to_string(),
                part0_ref: Some(part0),
                part1_ref: Some(part1),
                c0: IDENTITY_XFORM,
                c1,
            },
        );
        rig.bone_map.insert("Spine".to_string(), bone);

        // Motor6D Local = Part1.CFrame * C1
        let expected_motor_local = cf_mul(&part1_xf, &c1);
        let got_motor_local = compute_joint_pivot(&doc, &scene, &rig, "Arm", true).unwrap();
        approx_xform(got_motor_local, expected_motor_local, 1e-4);

        // Motor6D World = translation-only at (Part1.CFrame * C1).pos
        let got_motor_world = compute_joint_pivot(&doc, &scene, &rig, "Arm", false).unwrap();
        approx_xform(
            got_motor_world,
            Xform {
                pos: expected_motor_local.pos,
                rot: Mat3::IDENTITY,
            },
            1e-4,
        );

        // Bone Local = parentWorld * Bone.CFrame * Bone.Transform
        let expected_bone_local = cf_mul(&cf_mul(&part0_xf, &bone_local), &bone_tf);
        let got_bone_local = compute_joint_pivot(&doc, &scene, &rig, "Spine", true).unwrap();
        approx_xform(got_bone_local, expected_bone_local, 1e-4);

        // Bone World = translation-only at TransformedWorldCFrame.pos
        let got_bone_world = compute_joint_pivot(&doc, &scene, &rig, "Spine", false).unwrap();
        approx_xform(
            got_bone_world,
            Xform {
                pos: expected_bone_local.pos,
                rot: Mat3::IDENTITY,
            },
            1e-4,
        );
    }

    #[test]
    fn test_fk_motor6d_matrix_formula() {
        let part0 =
            Xform::from_orientation_deg(Vec3::new(2.0, 3.0, 0.0), Vec3::new(0.0, 90.0, 0.0));
        let c0 = Xform::from_orientation_deg(Vec3::new(0.0, 1.0, 0.0), Vec3::ZERO);
        let c1 = Xform::from_orientation_deg(Vec3::new(0.0, -0.5, 0.0), Vec3::ZERO);

        // Start from an initial Transform of identity -> orig_part1 * c1 == part0 * c0.
        let orig_part1 = cf_mul(&cf_mul(&part0, &c0), &cf_inv(&c1));

        // Apply a 45-degree Y rotation around the joint pivot (part0 * c0).pos.
        let pivot = cf_mul(&part0, &c0).pos;
        let rot = Mat3::from_rotation_y(45.0_f32.to_radians());
        let global_delta = Xform {
            pos: pivot - rot * pivot,
            rot,
        };

        let tf = fk_motor6d_transform(part0, c0, orig_part1, c1, global_delta, 1.0);
        // Rotating around the joint pivot produces zero translation and +45° Y rotation.
        approx_vec3(tf.pos, Vec3::ZERO, 1e-4);
        approx_vec3(tf.rot.x_axis, rot.x_axis, 1e-4);
        approx_vec3(tf.rot.y_axis, rot.y_axis, 1e-4);
        approx_vec3(tf.rot.z_axis, rot.z_axis, 1e-4);
    }

    #[test]
    fn test_fk_bone_matrix_formula() {
        let parent_world =
            Xform::from_orientation_deg(Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 90.0, 0.0));
        let orig_bone_cf = Xform::from_orientation_deg(Vec3::new(0.0, 1.0, 0.0), Vec3::ZERO);
        let orig_transformed_world = cf_mul(&parent_world, &orig_bone_cf);

        // Pure world translation along +X by 2.0 studs.
        let global_delta = Xform {
            pos: Vec3::new(2.0, 0.0, 0.0),
            rot: Mat3::IDENTITY,
        };

        let tf = fk_bone_transform(
            parent_world,
            orig_bone_cf,
            orig_transformed_world,
            global_delta,
            1.0,
        );

        // Verify roundtrip: parent_world * orig_bone_cf * tf == global_delta * orig_transformed_world
        let reconstructed = cf_mul(&cf_mul(&parent_world, &orig_bone_cf), &tf);
        let expected = cf_mul(&global_delta, &orig_transformed_world);
        approx_xform(reconstructed, expected, 1e-4);
    }

    #[test]
    fn test_model_get_scale_division() {
        let parent = IDENTITY_XFORM;
        let c0 = IDENTITY_XFORM;
        let orig_part1 = IDENTITY_XFORM;
        let c1 = IDENTITY_XFORM;
        let global_delta = Xform {
            pos: Vec3::new(4.0, -6.0, 2.0),
            rot: Mat3::from_rotation_z(30.0_f32.to_radians()),
        };

        let tf_motor = fk_motor6d_transform(parent, c0, orig_part1, c1, global_delta, 2.0);
        approx_vec3(tf_motor.pos, Vec3::new(2.0, -3.0, 1.0), 1e-4);
        // Rotation is NOT scaled.
        approx_vec3(tf_motor.rot.x_axis, global_delta.rot.x_axis, 1e-4);

        let tf_bone = fk_bone_transform(parent, IDENTITY_XFORM, IDENTITY_XFORM, global_delta, 4.0);
        approx_vec3(tf_bone.pos, Vec3::new(1.0, -1.5, 0.5), 1e-4);
        approx_vec3(tf_bone.rot.y_axis, global_delta.rot.y_axis, 1e-4);
    }

    fn make_multi_kf_fixture() -> (Document, EditorState) {
        use crate::anim_editor::model::AnimationData;

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let model = dom.insert(ws, InstanceBuilder::new("Model").with_name("Rig"));

        let root_cf = Xform::from_orientation_deg(Vec3::new(0.0, 3.0, 0.0), Vec3::ZERO);
        let hrp = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", root_cf.to_cframe()),
        );
        let torso = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("LowerTorso")
                .with_property("CFrame", root_cf.to_cframe()),
        );
        let arm_cf = Xform::from_orientation_deg(Vec3::new(1.5, 4.0, 0.0), Vec3::ZERO);
        let arm = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("RightUpperArm")
                .with_property("CFrame", arm_cf.to_cframe()),
        );
        let root_joint = dom.insert(torso, InstanceBuilder::new("Motor6D").with_name("Root"));
        let shoulder = dom.insert(arm, InstanceBuilder::new("Motor6D").with_name("RightShoulder"));

        let doc = Document::from_play_dom(dom, "multi_kf".to_string());

        let mut state = EditorState::default();
        state.viewport_dragger.pivot_mode = Some(PivotMode::Median);
        state.rig_cache.root_ref = Some(model);
        state.rig_cache.root_part_ref = Some(hrp);
        state.rig_cache.root_part_name = Some("HumanoidRootPart".to_string());
        state.rig_cache.root_cframe = Some(root_cf);
        state.rig_cache.rig_scale = 1.0;
        state.rig_cache.hierarchy_order =
            vec!["LowerTorso".to_string(), "RightUpperArm".to_string()];
        state
            .rig_cache
            .parent_map
            .insert("LowerTorso".to_string(), "HumanoidRootPart".to_string());
        state
            .rig_cache
            .parent_map
            .insert("RightUpperArm".to_string(), "LowerTorso".to_string());
        state
            .rig_cache
            .part_refs
            .insert("HumanoidRootPart".to_string(), hrp);
        state
            .rig_cache
            .part_refs
            .insert("LowerTorso".to_string(), torso);
        state
            .rig_cache
            .part_refs
            .insert("RightUpperArm".to_string(), arm);

        state.rig_cache.joints_by_part.insert(
            "LowerTorso".to_string(),
            RigJointInfo {
                name: "Root".to_string(),
                kind: RigJointKind::Motor6D,
                joint_ref: root_joint,
                part0_name: Some("HumanoidRootPart".to_string()),
                part1_name: "LowerTorso".to_string(),
                part0_ref: Some(hrp),
                part1_ref: Some(torso),
                c0: IDENTITY_XFORM,
                c1: IDENTITY_XFORM,
            },
        );
        let shoulder_c0 = Xform::from_orientation_deg(Vec3::new(1.5, 1.0, 0.0), Vec3::ZERO);
        state.rig_cache.joints_by_part.insert(
            "RightUpperArm".to_string(),
            RigJointInfo {
                name: "RightShoulder".to_string(),
                kind: RigJointKind::Motor6D,
                joint_ref: shoulder,
                part0_name: Some("LowerTorso".to_string()),
                part1_name: "RightUpperArm".to_string(),
                part0_ref: Some(torso),
                part1_ref: Some(arm),
                c0: shoulder_c0,
                c1: IDENTITY_XFORM,
            },
        );

        let anim = AnimationData::new("MultiKf");
        state.animation_data = Some(anim);
        state.playback.editing_length = 2400;
        for (tick, z) in [(0, 0.0), (800, -4.0), (1600, -8.0), (2400, -12.0)] {
            let xf = Xform::from_orientation_deg(Vec3::new(0.0, 0.0, z), Vec3::ZERO);
            commit_joint_transform_at(&mut state, "LowerTorso", tick, xf);
        }
        for tick in [0, 800, 1600, 2400] {
            commit_joint_transform_at(&mut state, "RightUpperArm", tick, IDENTITY_XFORM);
        }

        (doc, state)
    }

    fn eval_joint(state: &EditorState, joint: &str, tick: Tick) -> Xform {
        let tr = state
            .animation_data
            .as_ref()
            .unwrap()
            .get_track("Root", &[joint.to_string()])
            .unwrap();
        curves::evaluate_cframe_track(tr, tick).unwrap()
    }

    #[test]
    fn multi_keyframe_move_translates_selected_ticks_and_preserves_unselected() {
        let (doc, mut state) = make_multi_kf_fixture();
        state.playback.playhead = 800;
        for t in [800, 1600, 2400] {
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], t, true);
        }

        // Even with selected_tracks empty, CE+ resolves LowerTorso and the 3 ticks.
        let (names, ticks) = resolve_viewport_targets(&doc, &state);
        assert_eq!(names, vec!["LowerTorso"]);
        assert_eq!(ticks, vec![800, 1600, 2400]);

        let targets = build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Move, false);
        assert_eq!(targets.len(), 3);

        let handle = GizmoHandle {
            tool: ToolMode::Move,
            axis: 1,
            sign: 1.0,
        };
        let delta = Xform {
            pos: Vec3::new(0.0, 2.0, 0.0),
            rot: Mat3::IDENTITY,
        };
        assert!(apply_keyframe_drag_targets(&mut state, &targets, handle, delta, 2.0));

        // Unselected tick 0 stays untouched; selected ticks all move +2 in Y.
        approx_vec3(eval_joint(&state, "LowerTorso", 0).pos, Vec3::new(0.0, 0.0, 0.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 800).pos, Vec3::new(0.0, 2.0, -4.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 1600).pos, Vec3::new(0.0, 2.0, -8.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 2400).pos, Vec3::new(0.0, 2.0, -12.0), 1e-4);

        // Legacy Clip Editor (pivot_mode = None) never enters multi-keyframe drag.
        state.viewport_dragger.pivot_mode = None;
        let (_, legacy_ticks) = resolve_viewport_targets(&doc, &state);
        assert!(legacy_ticks.is_empty());
    }

    #[test]
    fn multi_keyframe_rotate_root_median_active_and_individual() {
        let scene = Scene::default();
        let handle = GizmoHandle {
            tool: ToolMode::Rotate,
            axis: 1,
            sign: 1.0,
        };

        // 1. Median: orbits [0: (0,0,0), 800: (0,0,-4)] 90 deg Y around midpoint (0,3,-2).
        {
            let (doc, mut state) = make_multi_kf_fixture();
            state.viewport_dragger.tool = ToolMode::Rotate;
            state.viewport_dragger.world_space = true;
            state.viewport_dragger.pivot_mode = Some(PivotMode::Median);
            state.playback.playhead = 0;
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 0, true);
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 800, true);

            let (names, ticks) = resolve_viewport_targets(&doc, &state);
            let piv = compute_active_gizmo_pivot(&doc, &scene, &state, &names, &ticks).unwrap();
            approx_vec3(piv.pos, Vec3::new(0.0, 3.0, -2.0), 1e-4);

            let targets =
                build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Rotate, false);
            let delta = rotation_delta(piv, 1, 90.0);
            assert!(apply_keyframe_drag_targets(&mut state, &targets, handle, delta, 90.0));

            approx_vec3(eval_joint(&state, "LowerTorso", 0).pos, Vec3::new(2.0, 0.0, -2.0), 1e-4);
            approx_vec3(eval_joint(&state, "LowerTorso", 800).pos, Vec3::new(-2.0, 0.0, -2.0), 1e-4);
        }

        // 2. Active: pivots around playhead (t=0 at world (0,3,0)), swinging t=800 to (-4,0,0).
        {
            let (doc, mut state) = make_multi_kf_fixture();
            state.viewport_dragger.tool = ToolMode::Rotate;
            state.viewport_dragger.world_space = true;
            state.viewport_dragger.pivot_mode = Some(PivotMode::Active);
            state.playback.playhead = 0;
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 0, true);
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 800, true);

            let (names, ticks) = resolve_viewport_targets(&doc, &state);
            let piv = compute_active_gizmo_pivot(&doc, &scene, &state, &names, &ticks).unwrap();
            approx_vec3(piv.pos, Vec3::new(0.0, 3.0, 0.0), 1e-4);

            let targets =
                build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Rotate, false);
            let delta = rotation_delta(piv, 1, 90.0);
            assert!(apply_keyframe_drag_targets(&mut state, &targets, handle, delta, 90.0));

            approx_vec3(eval_joint(&state, "LowerTorso", 0).pos, Vec3::new(0.0, 0.0, 0.0), 1e-4);
            approx_vec3(eval_joint(&state, "LowerTorso", 800).pos, Vec3::new(-4.0, 0.0, 0.0), 1e-4);
        }

        // 3. Individual: rotates both keyframes 90 deg Y in place without shifting position.
        {
            let (doc, mut state) = make_multi_kf_fixture();
            state.viewport_dragger.tool = ToolMode::Rotate;
            state.viewport_dragger.world_space = true;
            state.viewport_dragger.pivot_mode = Some(PivotMode::Individual);
            state.playback.playhead = 0;
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 0, true);
            selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 800, true);

            let (names, ticks) = resolve_viewport_targets(&doc, &state);
            let piv = compute_active_gizmo_pivot(&doc, &scene, &state, &names, &ticks).unwrap();
            let targets =
                build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Rotate, false);
            let delta = rotation_delta(piv, 1, 90.0);
            assert!(apply_keyframe_drag_targets(&mut state, &targets, handle, delta, 90.0));

            let rot90 = Mat3::from_rotation_y(90.0_f32.to_radians());
            let tf0 = eval_joint(&state, "LowerTorso", 0);
            let tf1 = eval_joint(&state, "LowerTorso", 800);
            approx_vec3(tf0.pos, Vec3::new(0.0, 0.0, 0.0), 1e-4);
            approx_vec3(tf1.pos, Vec3::new(0.0, 0.0, -4.0), 1e-4);
            approx_vec3(tf0.rot.x_axis, rot90.x_axis, 1e-4);
            approx_vec3(tf1.rot.x_axis, rot90.x_axis, 1e-4);
        }
    }

    #[test]
    fn multi_keyframe_rotate_limb_stays_in_socket_when_torso_moves_and_turns() {
        let (doc, mut state) = make_multi_kf_fixture();
        // Turn LowerTorso 90 deg Y at tick 800 in addition to moving to z = -4.
        let turned_torso = Xform::from_orientation_deg(Vec3::new(0.0, 0.0, -4.0), Vec3::new(0.0, 90.0, 0.0));
        commit_joint_transform_at(&mut state, "LowerTorso", 800, turned_torso);

        state.viewport_dragger.tool = ToolMode::Rotate;
        state.viewport_dragger.world_space = false; // Local space
        state.viewport_dragger.pivot_mode = Some(PivotMode::Median);
        state.selected_tracks = vec![vec!["RightUpperArm".into()]];
        selection::select_keyframe(&mut state, "Root", &["RightUpperArm".into()], 0, true);
        selection::select_keyframe(&mut state, "Root", &["RightUpperArm".into()], 800, true);

        let (names, ticks) = resolve_viewport_targets(&doc, &state);
        assert_eq!(names, vec!["RightUpperArm"]);
        assert_eq!(ticks, vec![0, 800]);

        let targets =
            build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Rotate, true);
        let handle = GizmoHandle {
            tool: ToolMode::Rotate,
            axis: 0,
            sign: 1.0,
        };
        assert!(apply_keyframe_drag_targets(
            &mut state,
            &targets,
            handle,
            IDENTITY_XFORM,
            45.0,
        ));

        let expected_rot = Mat3::from_rotation_x(45.0_f32.to_radians());
        for tick in [0, 800] {
            let tf = eval_joint(&state, "RightUpperArm", tick);
            // Limb must stay anchored at its shoulder socket (zero translation drift).
            approx_vec3(tf.pos, Vec3::ZERO, 1e-4);
            approx_vec3(tf.rot.y_axis, expected_rot.y_axis, 1e-4);
            approx_vec3(tf.rot.z_axis, expected_rot.z_axis, 1e-4);
        }
    }

    #[test]
    fn multi_keyframe_move_in_curve_mode_undoes_in_one_step_and_targets_nearest_ghost() {
        let (doc, mut state) = make_multi_kf_fixture();
        crate::anim_editor::ops::promote_to_curves(&mut state);
        assert!(state.is_channel_animation());

        // Playhead is at 0 (not selected); select ticks 800 and 1600.
        state.playback.playhead = 0;
        selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 800, true);
        selection::select_keyframe(&mut state, "Root", &["LowerTorso".into()], 1600, true);

        let scene = Scene::default();
        state.viewport_dragger.tool = ToolMode::Move;
        let (names, ticks) = resolve_viewport_targets(&doc, &state);
        assert_eq!(ticks, vec![800, 1600]);

        // Gizmo sits on tick 800 (nearest selected ghost to playhead 0), at world (0, 3, -4).
        let piv = compute_active_gizmo_pivot(&doc, &scene, &state, &names, &ticks).unwrap();
        approx_vec3(piv.pos, Vec3::new(0.0, 3.0, -4.0), 1e-4);

        let targets = build_keyframe_drag_targets(&doc, &state, &names, &ticks, ToolMode::Move, false);
        state.add_waypoint();
        let handle = GizmoHandle {
            tool: ToolMode::Move,
            axis: 0,
            sign: 1.0,
        };
        let delta = Xform {
            pos: Vec3::new(3.0, 0.0, 0.0),
            rot: Mat3::IDENTITY,
        };
        assert!(apply_keyframe_drag_targets(&mut state, &targets, handle, delta, 3.0));

        approx_vec3(eval_joint(&state, "LowerTorso", 0).pos, Vec3::new(0.0, 0.0, 0.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 800).pos, Vec3::new(3.0, 0.0, -4.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 1600).pos, Vec3::new(3.0, 0.0, -8.0), 1e-4);
        // Selection survives editing so follow-up Rotate/Move works immediately.
        assert_eq!(selection::selected_joint_ticks(&state, "LowerTorso"), vec![800, 1600]);

        // Single undo reverts all modified keyframes at once.
        assert!(crate::anim_editor::history::undo(&mut state));
        approx_vec3(eval_joint(&state, "LowerTorso", 800).pos, Vec3::new(0.0, 0.0, -4.0), 1e-4);
        approx_vec3(eval_joint(&state, "LowerTorso", 1600).pos, Vec3::new(0.0, 0.0, -8.0), 1e-4);
    }
}
