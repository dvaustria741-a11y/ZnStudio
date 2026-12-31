//! The Animator's tracks stepped natively (frame hook after PreAnimation,
//! anim.rs `animate`), as Studio's Animator::animatorOnStepped /
//! evaluateAndAccumulateAnimationTracks / AnimationTrack::accumulate do.
//!
//! What stays in Luau (library.luau, run once per load, not per frame):
//! finding and parsing an AnimationId's KeyframeSequence / CurveAnimation
//! (`__rs_anim_load`), and sampling CurveAnimation channels
//! (`__rs_anim_sample`, called per curve joint). KeyframeSequence poses,
//! weights, fades, priorities, events and Motor6D.Transform writes are here.
//!
//! Measured in Studio (probes a_order / a_fade, client and server):
//! - The step runs after the PreAnimation handlers, before Stepped, with the
//!   simulation dt; a track advances by dt on the step after Play.
//! - Marker / KeyframeReached handlers run inside the step, before the joints
//!   are written (they see the previous pose).
//! - A non-looped track reaching its end: Stopped, then DidLoop; it then
//!   fades out linearly over 0.3 s from its current weight, whatever Play's
//!   fadeTime was. Stop() fades over 0.1 s by default. Ended fires when the
//!   weight reaches 0; the Animator lets the track go a step later.
//! - Transform = position (weighted) · slerp(identity, rotation, used weight).
//!
//! Measured in Studio 0.744 (Laser Tag blaster probes,
//! ): Play() restarts at TimePosition 0 even
//! while the track plays (a blaster's Shoot:Play(0) every shot), fading from
//! the weight it has; a non-looped track at its end with Speed 0 has ended
//! too; Stop(0) on a playing track lets it go at once but WeightCurrent keeps
//! its value (the next Play fades from there, so a re-equipped Idle:Play()
//! snaps in); a curve clip's NamedKeyframeEvent markers are KeyframeReached
//! names; at a non-looped end the order is keyframes, Stopped, DidLoop.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use rustc_hash::FxHashSet;
use rustudio_core::doc::{Mark, Marks, Reader};

#[path = "anim_graph.rs"]
mod anim_graph;
use anim_graph::{Composition, GraphPlayback};
use crate::anim_replicate::GraphParams;

static EMPTY_USTR: OnceLock<Ustr> = OnceLock::new();
static ROOT_PART_USTR: OnceLock<Ustr> = OnceLock::new();
static TRANSFORM_KEY: OnceLock<Ustr> = OnceLock::new();

fn root_motion_key() -> JointName {
    (
        *EMPTY_USTR.get_or_init(|| ustr("")),
        *ROOT_PART_USTR.get_or_init(|| ustr("HumanoidRootPart")),
    )
}
#[cfg(target_arch = "wasm32")]
static CFRAME_KEY: OnceLock<Ustr> = OnceLock::new();

thread_local! {
    static CAM_POS: std::cell::Cell<Option<Vec3>> = const { std::cell::Cell::new(None) };
}

/// Updates the current thread's camera position so distant animated rigs can
/// reduce keyframe evaluation frequency on `wasm32` without cross-thread races.
pub fn set_camera_pos(pos: Vec3) {
    CAM_POS.with(|c| c.set(Some(pos)));
}

#[cfg(target_arch = "wasm32")]
fn camera_pos() -> Option<Vec3> {
    CAM_POS.with(|c| c.get())
}

use glam::{Mat3, Quat, Vec3};
use mlua::{Function, Lua, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, Ustr};

use rustudio_core::math::Xform;
use crate::runtime::*;

struct Key {
    t: f64,
    cf: Xform,
    rotation: Quat,
    style: Ustr,
    dir: Ustr,
}

#[derive(Clone, Copy)]
struct FloatKey {
    t: f64,
    mode: u8,
    v: f64,
    left: f64,
    right: f64,
    /// For KeyframeSequence `NumberPose` keys: exact `(EasingStyle, EasingDirection)`.
    /// `None` for CurveAnimation `FloatCurve` keys.
    pose_ease: Option<(Ustr, Ustr)>,
    packed: bool,
}
/// Studio ignores track contributions below 0.001 (measured: 0.0009 -> 0, 0.001 -> included).
const MIN_BLEND_WEIGHT: f64 = 0.001;

/// The name of Part0 and Part1, or the parent Bone and child Bone names.
type JointName = (Ustr, Ustr);
type KeyframeJoints = rustc_hash::FxHashMap<JointName, Vec<Key>>;

struct BoundJoint {
    name: JointName,
    instance: Ref,
    /// Flat clips carry only a target name. Keep their existing last-match rule.
    unqualified: bool,
}

impl BoundJoint {
    fn binding<'a>(&self, retargeter: Option<&'a Retargeter>) -> PoseBinding<'a> {
        let channel = retargeter.and_then(|r| r.channel(self.instance));
        PoseBinding {
            name: channel.map_or(self.name, |c| c.source),
            unqualified: self.unqualified,
            channel,
            retargeter,
        }
    }
}

/// Described rigs can bind a differently named source joint. Choose the
/// channel before sampling and apply its correction before blending.
struct PoseBinding<'a> {
    name: JointName,
    unqualified: bool,
    channel: Option<&'a super::anim_retarget::Channel>,
    retargeter: Option<&'a Retargeter>,
}

impl PoseBinding<'_> {
    fn sample<'a, T>(&self, name: JointName, channels: &'a rustc_hash::FxHashMap<JointName, T>) -> Option<&'a T> {
        channels.get(&name).or_else(|| {
            if self.unqualified {
                let empty = *EMPTY_USTR.get_or_init(|| ustr(""));
                channels.get(&(empty, name.1))
            } else {
                None
            }
        })
    }

    #[inline]
    fn evaluate<E>(&self, sample: impl Fn(JointName) -> Result<Option<Xform>, E>) -> Result<Option<Xform>, E> {
        let pose = sample(self.name)?;
        if let Some(c) = self.channel {
            return c.evaluate(pose, sample);
        }
        Ok(pose.map(|cf| {
            self.retargeter.map_or(cf, |r| r.apply(super::anim_retarget::label_of_part(&self.name.1), cf))
        }))
    }
}
type Retargeter = super::anim_retarget::Retargeter;

struct Frame {
    t: f64,
    /// Time returned by `GetTimeOfKeyframe` (NaN for packed 1-keyframe clips).
    lookup_t: f64,
    /// Whether this frame emits KeyframeReached / MarkerReached during playback.
    fire: bool,
    name: String,
    markers: Vec<(String, String)>,
}

pub struct Seq {
    /// Immutable AnimationGraphDefinition snapshot, shared by its tracks.
    graph: Option<Table>,
    /// Native keyframes can be sampled without the Lua VM.
    keys: Arc<KeyframeJoints>,
    /// CurveAnimation channels are Lua tables and stay on the VM thread.
    curves: rustc_hash::FxHashMap<JointName, Table>,
    /// CurveAnimation FaceControls FACS channels (control name -> FloatCurve keys).
    facs: Arc<rustc_hash::FxHashMap<Ustr, Vec<FloatKey>>>,
    frames: Arc<Vec<Frame>>,
    packed: bool,
    length: f64,
    looped: bool,
    priority: Value,
    /// A CurveAnimation (GetTimeOfKeyframe refuses it, as Studio does).
    curve: bool,
    /// The clip's authoring rig (its AnimationRigData), for retargeting.
    rig: Option<Arc<super::anim_retarget::Rig>>,
    /// True when the clip has a root-level `HumanoidRootPart` track (Weight > 0),
    /// enabling `Animator.RootMotion` / `Animator.RootMotionWeight`.
    has_root_motion: bool,
}

#[derive(Clone, Copy, Debug)]
struct RootMotionCache {
    start: Xform,
    end: Xform,
    last_time: f64,
    last_cf: Xform,
}

struct Track {
    me: Value,
    anim: Value,
    owner: Ref,
    rig: Ref,
    seq: Option<Rc<Seq>>,
    graph: Option<Box<GraphPlayback>>,
    pending: Option<String>,
    // Only tracks with overrides written before their asset arrived.
    resolve_parameters: Option<Function>,
    pending_graph: GraphParams,
    playing: bool,
    active: bool,
    ended: bool,
    end_pending: bool,
    start_at_end: bool,
    zero_weight_steps: u8,
    speed: f64,
    weight: f64,
    target: f64,
    fade: f64,
    fade_start: f64,
    fade_elapsed: f64,
    time: f64,
    prev_time: f64,
    rm_cache: Option<RootMotionCache>,
    looped: bool,
    looped_set: bool,
    priority: Value,
    priority_set: bool,
    /// Stop(0) let it go: not stepped, WeightCurrent kept .
    cut: bool,
    /// Position in the active list. Playing an already active track
    /// restarts it in place, even if a different track was loaded later.
    activation: u64,
    /// Bumped on every Play() / explicit TimePosition write for replication.
    play_gen: u64,
    /// Bumped on every Play() alone: a replicated copy plays again at each
    /// (anim_replicate), where a TimePosition write only moves its time.
    plays: u64,
    /// When Play() last made it active, in order among all tracks.
    played: Option<u64>,
    /// Speed and weight edits outside fixed binds will not run again on replay.
    external_edit: u32,
    /// True for tracks created by anim_replicate::sync (never echoed back).
    mirrored: bool,
    /// When mirrored onto the Server from a client's character Animator,
    /// the originating server Player ref so publish() forwards the slot to
    /// all OTHER clients without echoing back to the originator.
    origin_player: Option<Ref>,
}

impl Track {
    fn pose_source(&self) -> Option<(&Rc<Seq>, f64, f64)> {
        match &self.graph {
            Some(node) => node.primary(),
            None => Some((self.seq.as_ref()?, self.prev_time, self.time)),
        }
    }
}

#[derive(Default)]
pub struct Tracks {
    /// Present only during delayed client resimulation.
    replay: Option<FxHashSet<Ref>>,
    /// Load order (iteration order of the step).
    order: Vec<Ref>,
    activation_count: u64,
    all: rustc_hash::FxHashMap<Ref, Track>,
    seqs: rustc_hash::FxHashMap<String, Rc<Seq>>,
    /// Clip id → the Animator step it was first asked for in (`load`).
    first_asked: rustc_hash::FxHashMap<String, u64>,
    /// Rig → cached animation bindings, refreshed when its topology changes.
    animated: rustc_hash::FxHashMap<Ref, RigBindings>,
    /// Cached `has_joint(d, rig)` results keyed by rig, invalidated whenever
    /// the document's `tree_revision` changes.
    rig_has_joint: rustc_hash::FxHashMap<Ref, bool>,
    rig_has_joint_doc_id: u64,
    rig_has_joint_tree_rev: u64,
    /// The order in which rigs began posing.
    animated_order: Vec<Ref>,
    /// rig → the rig Studio builds from it for retargeting (None: not an R15
    /// Humanoid rig), kept while it animates.
    char_rigs: rustc_hash::FxHashMap<Ref, Option<Rc<super::anim_retarget::Rig>>>,
    /// (clip, rig) → its retargeter.
    retargeters: rustc_hash::FxHashMap<(usize, Ref), Rc<super::anim_retarget::Retargeter>>,
    /// Only active for described rigs, which depend on more than topology.
    rest_cursor: Option<u64>,
    /// Last written Transform and previous Transform per joint, plus dt, for ApplyJointVelocities.
    prev_transforms: rustc_hash::FxHashMap<Ref, (Xform, Xform, f64)>,
    /// Last evaluated `(RootMotion, RootMotionWeight)` per `Animator` instance.
    root_motion: rustc_hash::FxHashMap<Ref, (Xform, f32)>,
    #[cfg(target_arch = "wasm32")]
    posed_once: FxHashSet<Ref>,
    steps: u64,
    /// The step `load_ms` is for, and the time spent loading clips in it.
    load_step: u64,
    load_ms: f64,
    /// Activations so far (Track::played's counter).
    plays: u64,
    /// Reused per-frame scratch buffers for `step_filtered` (taken via
    /// `std::mem::take` so re-entrant `StepAnimations` calls stay isolated).
    scratch_order: Vec<Ref>,
    scratch_by_rig: Vec<(Ref, Vec<Ref>)>,
    scratch_track_vecs: Vec<Vec<Ref>>,
    scratch_rig_at: rustc_hash::FxHashMap<Ref, usize>,
    scratch_pose_tracks: Vec<PoseTrack>,
    scratch_rigs: Vec<(Rc<Vec<BoundJoint>>, Rc<Vec<Ref>>, std::ops::Range<usize>, f32)>,
    scratch_history: Vec<(Ref, Xform, Xform)>,
}

impl Tracks {
    fn retain_retargeters(&mut self, keep: impl Fn(Ref) -> bool) {
        self.retargeters.retain(|(_, r), _| keep(*r));
        if self.rest_cursor.is_some() && !self.retargeters.values().any(|r| r.described()) {
            self.rest_cursor = None;
        }
    }
}

struct RigBindings {
    joints: Rc<Vec<BoundJoint>>,
    face_controls: Rc<Vec<Ref>>,
    /// Representative root BasePart of the rig for distance-based animation LOD.
    root_part: Option<Ref>,
    /// Joint and Bone references, their ancestors inside the rig, and the
    /// endpoints that determine the binding names. A move out of the rig
    /// leaves no ancestry path back to it in the current document.
    dependencies: FxHashSet<Ref>,
}

fn tracks(lua: &Lua) -> mlua::AppDataRefMut<'_, Tracks> {
    // (One app-data lookup in the common case: this runs several times per
    // track per frame.)
    if let Some(t) = lua.app_data_mut::<Tracks>() {
        return t;
    }
    lua.set_app_data(Tracks::default());
    lua.app_data_mut::<Tracks>().expect("track state")
}

/// KeyframeSequence parsed directly on an asset worker thread (`Send`), so
/// loading an animation clip never transfers thousands of Pose instances into
/// the main WeakDom or allocates Lua tables for `__rs_kfs_parts` + `convert`.
#[derive(Clone)]
struct ParsedKfs {
    keys: Arc<KeyframeJoints>,
    facs: Arc<rustc_hash::FxHashMap<Ustr, Vec<FloatKey>>>,
    frames: Arc<Vec<Frame>>,
    packed: bool,
    length: f64,
    looped: bool,
    priority: Option<u32>,
    rig: Option<Arc<super::anim_retarget::Rig>>,
}

enum DecodedClip {
    Kfs(ParsedKfs),
    /// CurveAnimation (or non-KFS AnimationClip): falls back to the Lua loader.
    Other(rbx_dom_weak::WeakDom),
}

thread_local! {
    static PARSED_CLIPS: std::cell::RefCell<rustudio_core::asset_work::Jobs<Option<DecodedClip>>> =
        std::cell::RefCell::new(Default::default());
}

/// The clips used last, by asset id, for every DataModel of the process: a
/// Play's server and clients ask for the same default animations, and the next
/// Play for them again. It holds only what no VM changes (`Seq` has the rest).
#[derive(Default)]
struct ClipCache {
    /// (most recently used last)
    clips: Vec<(u64, ParsedKfs)>,
    keys: usize,
}

static CLIP_CACHE: std::sync::Mutex<ClipCache> = std::sync::Mutex::new(ClipCache { clips: Vec::new(), keys: 0 });

impl ParsedKfs {
    /// How many keys it holds: what its memory goes by.
    fn key_count(&self) -> usize {
        self.keys.values().map(Vec::len).sum::<usize>() + self.facs.values().map(Vec::len).sum::<usize>() + self.frames.len()
    }
}

impl ClipCache {
    fn get(&mut self, id: u64) -> Option<ParsedKfs> {
        let at = self.clips.iter().position(|(n, _)| *n == id)?;
        let clip = self.clips.remove(at);
        self.clips.push(clip);
        self.clips.last().map(|(_, p)| p.clone())
    }

    fn put(&mut self, id: u64, clip: ParsedKfs) {
        let count = clip.key_count();
        if count > rustudio_core::mech::ANIM_CLIP_CACHE_KEYS {
            return;
        }
        self.keys += count;
        if let Some(at) = self.clips.iter().position(|(n, _)| *n == id) {
            self.keys -= self.clips.remove(at).1.key_count();
        }
        self.clips.push((id, clip));
        while self.keys > rustudio_core::mech::ANIM_CLIP_CACHE_KEYS {
            self.keys -= self.clips.remove(0).1.key_count();
        }
    }
}

fn clip_cache() -> std::sync::MutexGuard<'static, ClipCache> {
    CLIP_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `decode_and_parse_clip`, unless a DataModel has parsed the asset already.
fn clip_of(id: u64, bytes: &[u8]) -> Option<DecodedClip> {
    if let Some(clip) = clip_cache().get(id) {
        return Some(DecodedClip::Kfs(clip));
    }
    let parsed = decode_and_parse_clip(bytes);
    if let Some(DecodedClip::Kfs(clip)) = &parsed {
        clip_cache().put(id, clip.clone());
    }
    parsed
}

fn numeric_asset_id(id: &str) -> Option<u64> {
    if id.contains("rbxtemp") {
        return None;
    }
    let s = id.trim_end();
    let start = s.bytes().rposition(|b| !b.is_ascii_digit()).map_or(0, |i| i + 1);
    if start >= s.len() {
        return None;
    }
    s[start..].parse().ok()
}

/// Adapted from `roblox-engine-emulator` (`src/animation/clip.rs`):
/// Check whether a KeyframeSequence qualifies for Studio's evenly-keyed packed
/// representation and pack keyframe times, 15-bit translations, and 15-bit
/// smallest-3 quaternions in place.
fn maybe_pack_kfs(
    frames: &mut Vec<Frame>,
    keys: &mut KeyframeJoints,
    facs: &mut rustc_hash::FxHashMap<Ustr, Vec<FloatKey>>,
    length: f64,
    numbers_linear: bool,
) -> bool {
    let count = frames.len();
    if count == 0 || !numbers_linear {
        return false;
    }
    let mut times: Vec<f32> = frames.iter().map(|f| f.t as f32).collect();
    times.sort_by(f32::total_cmp);
    let first_gap = times.get(1).map_or(0.0f32, |second| second - times[0]);
    let even_times = times
        .windows(2)
        .all(|pair| (pair[1] - pair[0] - first_gap).abs() <= first_gap * 0.1);
    if !even_times {
        return false;
    }
    if !keys.values().all(|list| list.len() == count && list.iter().all(|k| k.style.as_str() == "Linear")) {
        return false;
    }
    if !facs.values().all(|list| list.len() == count) {
        return false;
    }
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| (frames[a].t as f32).total_cmp(&(frames[b].t as f32)));
    let mut place = vec![0f32; count];
    for (index, &ordinal) in order.iter().enumerate() {
        place[ordinal] = index as f32;
    }
    let len_f32 = length as f32;
    if count > 1 {
        let step = len_f32 / (count - 1) as f32;
        let at = |ordinal: usize| (place[ordinal] * step) as f64;
        for list in keys.values_mut() {
            for (ordinal, k) in list.iter_mut().enumerate() {
                k.t = at(ordinal);
            }
        }
        for list in facs.values_mut() {
            for (ordinal, k) in list.iter_mut().enumerate() {
                k.t = at(ordinal);
                k.packed = true;
            }
        }
        for (ordinal, f) in frames.iter_mut().enumerate() {
            let nt = at(ordinal);
            f.t = nt;
            f.lookup_t = nt;
        }
    } else if let Some(only) = frames.first_mut() {
        // Packed single-keyframe sequence: GetTimeOfKeyframe returns nil (NaN),
        // while playback fires markers/name only if the keyframe is at t > 0.
        only.lookup_t = f64::NAN;
        only.fire = only.t > 0.0;
        for list in facs.values_mut() {
            for k in list.iter_mut() {
                k.packed = true;
            }
        }
    }
    const PACKED_TRANSLATION: f32 = 32767.0;
    const PACKED_ROTATION: f32 = 16383.0;
    let rot_step = std::f32::consts::SQRT_2 / (2.0 * PACKED_ROTATION);
    let packed_style = ustr("Packed");
    for list in keys.values_mut() {
        let most = list.iter().fold(0.0f32, |m, k| m.max(k.cf.pos.abs().max_element()));
        for k in list.iter_mut() {
            k.style = packed_style;
            if most > 0.0 {
                k.cf.pos = (k.cf.pos / most * PACKED_TRANSLATION).floor() * most / PACKED_TRANSLATION;
            }
            let mut q = k.rotation.to_array();
            let largest = (0..4).fold(0, |best, idx| if q[idx].abs() > q[best].abs() { idx } else { best });
            let sign = if q[largest] < 0.0 { -1.0f32 } else { 1.0f32 };
            let mut rest = 0.0f32;
            for idx in (0..4).filter(|&i| i != largest) {
                q[idx] = (q[idx] * sign / rot_step).trunc() * rot_step;
                rest += q[idx] * q[idx];
            }
            q[largest] = (1.0 - rest).max(0.0).sqrt();
            k.rotation = Quat::from_array(q);
            k.cf.rot = Mat3::from_quat(k.rotation);
        }
    }
    if count > 1 && len_f32 <= 0.0 {
        let first = order[0];
        for list in keys.values_mut() {
            let kept = std::mem::replace(
                &mut list[first],
                Key { t: 0.0, cf: super::anim_ik::ident(), rotation: Quat::IDENTITY, style: packed_style, dir: ustr("In") },
            );
            list.clear();
            list.push(kept);
        }
        for list in facs.values_mut() {
            let kept = list[first];
            list.clear();
            list.push(kept);
        }
        // Keep all frame entries at lookup_t = 0 so GetTimeOfKeyframe finds all names,
        // while only the first keyframe fires markers/KeyframeReached during playback.
        for (idx, f) in frames.iter_mut().enumerate() {
            f.fire = idx == first;
        }
    }
    true
}

fn parse_kfs_from_doc(d: &Document, kfs: Ref) -> ParsedKfs {
    let enum_name = |v: Option<Variant>, e: &str, dflt: &str| match v {
        Some(Variant::Enum(x)) => LEnumItem::from_value(e, x.to_u32())
            .map(|i| i.name)
            .unwrap_or_else(|| dflt.to_string()),
        _ => dflt.to_string(),
    };
    let num = |v: Option<Variant>, dflt: f64| match v {
        Some(Variant::Float32(f)) => f as f64,
        Some(Variant::Float64(f)) => f,
        Some(Variant::Int32(i)) => i as f64,
        _ => dflt,
    };
    fn walk(
        d: &Document,
        parent: Ref,
        parent_name: Ustr,
        t: f64,
        out: &mut KeyframeJoints,
        facs: &mut rustc_hash::FxHashMap<Ustr, Vec<FloatKey>>,
        numbers_linear: &mut bool,
        enum_name: &dyn Fn(Option<Variant>, &str, &str) -> String,
        num: &dyn Fn(Option<Variant>, f64) -> f64,
    ) {
        let Some(i) = d.dom.get_by_ref(parent) else { return };
        for &c in i.children() {
            let Some(ci) = d.dom.get_by_ref(c) else { continue };
            if doc::is_a(&ci.class, "NumberPose") {
                let style = enum_name(d.prop(c, "EasingStyle"), "PoseEasingStyle", "Linear");
                if style.as_str() != "Linear" {
                    *numbers_linear = false;
                }
                if num(d.prop(c, "Weight"), 1.0) > 0.0 {
                    let dir = enum_name(d.prop(c, "EasingDirection"), "PoseEasingDirection", "In");
                    let mode = match style.as_str() {
                        "Constant" => 0,
                        "Cubic" | "CubicV2" => 2,
                        _ => 1,
                    };
                    facs.entry(ustr(&ci.name)).or_default().push(FloatKey {
                        t,
                        mode,
                        v: num(d.prop(c, "Value"), 0.0),
                        left: 0.0,
                        right: 0.0,
                        pose_ease: Some((ustr(&style), ustr(&dir))),
                        packed: false,
                    });
                }
                walk(d, c, parent_name, t, out, facs, numbers_linear, enum_name, num);
                continue;
            }
            if ci.class == "Folder" {
                walk(d, c, parent_name, t, out, facs, numbers_linear, enum_name, num);
                continue;
            }
            if !doc::is_a(&ci.class, "Pose") {
                continue;
            }
            let cname = ustr(&ci.name);
            if num(d.prop(c, "Weight"), 1.0) > 0.0 {
                let cf = match d.prop(c, "CFrame") {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                    _ => super::anim_ik::ident(),
                };
                out.entry((parent_name, cname)).or_default().push(Key {
                    t,
                    cf,
                    rotation: Quat::from_mat3(&cf.rot),
                    style: enum_name(d.prop(c, "EasingStyle"), "PoseEasingStyle", "Linear").into(),
                    dir: enum_name(d.prop(c, "EasingDirection"), "PoseEasingDirection", "In").into(),
                });
            }
            walk(d, c, cname, t, out, facs, numbers_linear, enum_name, num);
        }
    }
    let mut keys = KeyframeJoints::default();
    let mut facs: rustc_hash::FxHashMap<Ustr, Vec<FloatKey>> = rustc_hash::FxHashMap::default();
    let mut frames = Vec::new();
    let mut length = 0.0f64;
    let mut numbers_linear = true;
    let empty = ustr("");
    let mut rig_ref = None;
    if let Some(ki) = d.dom.get_by_ref(kfs) {
        for &k in ki.children() {
            let Some(kk) = d.dom.get_by_ref(k) else { continue };
            if rig_ref.is_none() && kk.class == "AnimationRigData" {
                rig_ref = Some(k);
            }
            if !doc::is_a(&kk.class, "Keyframe") {
                continue;
            }
            let t = num(d.prop(k, "Time"), 0.0);
            if t > length {
                length = t;
            }
            walk(d, k, empty, t, &mut keys, &mut facs, &mut numbers_linear, &enum_name, &num);
            let markers = kk
                .children()
                .iter()
                .filter_map(|m| d.dom.get_by_ref(*m))
                .filter(|m| doc::is_a(&m.class, "KeyframeMarker"))
                .map(|m| {
                    let v = match d.prop(m.referent(), "Value") {
                        Some(Variant::String(s)) => s,
                        _ => String::new(),
                    };
                    (m.name.clone(), v)
                })
                .collect();
            frames.push(Frame { t, lookup_t: t, fire: true, name: kk.name.clone(), markers });
        }
    }
    let packed = maybe_pack_kfs(&mut frames, &mut keys, &mut facs, length, numbers_linear);
    for list in keys.values_mut() {
        list.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    for list in facs.values_mut() {
        list.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    frames.sort_by(|a, b| a.t.total_cmp(&b.t));
    let looped = matches!(d.prop(kfs, "Loop"), Some(Variant::Bool(true)));
    let priority = match d.prop(kfs, "Priority") {
        Some(Variant::Enum(e)) => Some(e.to_u32()),
        _ => None,
    };
    let rig = rig_ref.and_then(|r| super::anim_retarget::clip_rig(d, r));
    ParsedKfs {
        keys: Arc::new(keys),
        facs: Arc::new(facs),
        frames: Arc::new(frames),
        packed,
        length,
        looped,
        priority,
        rig: rig.map(Arc::new),
    }
}

fn decode_and_parse_clip(bytes: &[u8]) -> Option<DecodedClip> {
    let dom = rustudio_core::doc::Document::decode(bytes).ok()?;
    let d = Document::from_weak_dom(dom);
    let root = d.dom.root_ref();
    // Match `model:FindFirstChildWhichIsA("KeyframeSequence", true)` (DFS order).
    let kfs = d
        .dom
        .descendants_of(root)
        .skip(1)
        .find(|i| doc::is_a(&i.class, "KeyframeSequence"))
        .map(|i| i.referent());
    if let Some(kfs) = kfs {
        return Some(DecodedClip::Kfs(parse_kfs_from_doc(&d, kfs)));
    }
    Some(DecodedClip::Other(d.dom))
}

fn seq_from_parsed(lua: &Lua, p: ParsedKfs) -> mlua::Result<Seq> {
    let priority = match p.priority.and_then(|v| LEnumItem::from_value("AnimationPriority", v)) {
        Some(item) => Value::UserData(lua.create_userdata(item)?),
        None => Value::Nil,
    };
    let has_root_motion = p.keys.contains_key(&root_motion_key());
    Ok(Seq {
        graph: None,
        keys: p.keys,
        curves: Default::default(),
        facs: p.facs,
        frames: p.frames,
        packed: p.packed,
        length: p.length,
        looped: p.looped,
        priority,
        curve: false,
        rig: p.rig,
        has_root_motion,
    })
}

// ------------------------------------------------------------- sequences

fn xform_of(v: &Value) -> Option<Xform> {
    match v {
        Value::UserData(u) => crate::ltypes::cframe_of(u),
        _ => None,
    }
}

fn convert(lua: &Lua, t: &Table) -> mlua::Result<Seq> {
    let mut keyframes = KeyframeJoints::default();
    let mut curves = rustc_hash::FxHashMap::default();
    let jt: Table = t.get("joints")?;
    for pair in jt.pairs::<String, Table>() {
        let (parent, children) = pair?;
        for pair in children.pairs::<String, Table>() {
            let (name, list) = pair?;
            let name = (ustr(&parent), ustr(&name));
            if matches!(list.get::<Option<Table>>("curves"), Ok(Some(_))) {
                curves.insert(name, list);
                continue;
            }
            let mut keys = Vec::new();
            for k in list.sequence_values::<Table>() {
                let k = k?;
                let cf = xform_of(&k.get::<Value>("cf")?).unwrap_or_else(super::anim_ik::ident);
                keys.push(Key {
                    t: k.get("t")?,
                    cf,
                    rotation: Quat::from_mat3(&cf.rot),
                    style: ustr(&k.get::<Option<String>>("style")?.unwrap_or_else(|| "Linear".into())),
                    dir: ustr(&k.get::<Option<String>>("dir")?.unwrap_or_else(|| "In".into())),
                });
            }
            keyframes.insert(name, keys);
        }
    }
    let mut frames = Vec::new();
    for f in t.get::<Table>("frames")?.sequence_values::<Table>() {
        let f = f?;
        let mut markers = Vec::new();
        if let Ok(Some(ms)) = f.get::<Option<Table>>("markers") {
            for m in ms.sequence_values::<Table>() {
                let m = m?;
                markers.push((m.get::<String>(1)?, m.get::<Option<String>>(2)?.unwrap_or_default()));
            }
        }
        let ft: f64 = f.get("t")?;
        frames.push(Frame { t: ft, lookup_t: ft, fire: true, name: f.get::<Option<String>>("name")?.unwrap_or_default(), markers });
    }
    let mut facs = rustc_hash::FxHashMap::default();
    if let Ok(Some(ft)) = t.get::<Option<Table>>("facs") {
        for pair in ft.pairs::<String, Table>() {
            let (name, list) = pair?;
            let mut keys = Vec::new();
            for k in list.sequence_values::<Table>() {
                let k = k?;
                let pose_ease = match (k.get::<Option<String>>("style")?, k.get::<Option<String>>("dir")?) {
                    (Some(s), Some(d)) => Some((ustr(&s), ustr(&d))),
                    _ => None,
                };
                keys.push(FloatKey {
                    t: k.get("t")?,
                    mode: k.get::<Option<u8>>("mode")?.unwrap_or(1),
                    v: k.get::<Option<f64>>("v")?.unwrap_or(0.0),
                    left: k.get::<Option<f64>>("left")?.unwrap_or(0.0),
                    right: k.get::<Option<f64>>("right")?.unwrap_or(0.0),
                    pose_ease,
                    packed: false,
                });
            }
            if !keys.is_empty() {
                facs.insert(ustr(&name), keys);
            }
        }
    }
    let length = t.get::<Option<f64>>("length")?.unwrap_or(0.0);
    let curve = t.get::<Option<bool>>("curve")?.unwrap_or(false);
    let mut packed = false;
    if !curve {
        let numbers_linear = t.get::<Option<bool>>("numbers_linear")?.unwrap_or(true);
        packed = maybe_pack_kfs(&mut frames, &mut keyframes, &mut facs, length, numbers_linear);
        for list in keyframes.values_mut() {
            list.sort_by(|a, b| a.t.total_cmp(&b.t));
        }
        for list in facs.values_mut() {
            list.sort_by(|a, b| a.t.total_cmp(&b.t));
        }
        frames.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    let rig = match opt_inst(&t.get::<Value>("rig")?) {
        Some(r) => {
            let w = world(lua)?;
            super::anim_retarget::clip_rig(w.d(), r).map(Arc::new)
        }
        None => None,
    };
    let rk = root_motion_key();
    let has_root_motion = keyframes.contains_key(&rk) || curves.contains_key(&rk);
    Ok(Seq {
        graph: t.get("graph")?,
        rig,
        keys: Arc::new(keyframes),
        curves,
        facs: Arc::new(facs),
        frames: Arc::new(frames),
        packed,
        length,
        looped: t.get::<Option<bool>>("loop")?.unwrap_or(false),
        priority: t.get("priority")?,
        curve,
        has_root_motion,
    })
}

/// Parses a numeric asset id from the end of an AnimationId (matching `(%d+)%s*$`).
fn trailing_asset_id(id: &str) -> Option<u64> {
    if id.contains("rbxtemp") {
        return None;
    }
    let s = id.trim_end();
    let start = s
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    if start >= s.len() {
        return None;
    }
    s[start..].parse::<u64>().ok()
}

/// Fast-path native KeyframeSequence loader: decodes straight from the cached
/// asset bytes into a compact Rust `Seq` without inserting thousands of temporary
/// `Pose` instances into the DataModel or allocating thousands of Lua tables.
/// Returns `Ok(Some((Some(seq), false)))` when loaded, `Ok(Some((None, true)))`
/// while still downloading, or `Ok(None)` to fall back to Lua `__rs_anim_load`
/// (e.g. for CurveAnimations, registered clips, or unavailable-asset warnings).
fn try_load_kfs_native(lua: &Lua, id: &str) -> mlua::Result<Option<(Option<Rc<Seq>>, bool)>> {
    let Some(n) = trailing_asset_id(id) else {
        return Ok(None);
    };
    if let Ok(is_reg) = lua.globals().get::<Function>("__rs_anim_is_registered") {
        if is_reg.call::<bool>(id).unwrap_or(false) {
            return Ok(None);
        }
    }
    let bytes = match rustudio_core::assets::public_prefetch(n) {
        rustudio_core::assets::Fetch::Ready(b) => b,
        rustudio_core::assets::Fetch::Pending => return Ok(Some((None, true))),
        rustudio_core::assets::Fetch::Unavailable(_) => return Ok(None),
    };
    let Ok(dom) = rustudio_core::doc::Document::decode(&bytes) else {
        return Ok(None);
    };
    let tmp = rustudio_core::doc::Document::from_template_dom(dom, String::new());
    let kfs = tmp
        .dom
        .descendants()
        .find(|i| rustudio_core::doc::is_a(&i.class, "KeyframeSequence"))
        .map(|i| i.referent());
    let Some(kfs) = kfs else {
        return Ok(None);
    };

    let enum_name = |v: Option<Variant>, e: &str, dflt: &str| match v {
        Some(Variant::Enum(x)) => crate::ltypes::LEnumItem::from_value(e, x.to_u32())
            .map(|i| ustr(&i.name))
            .unwrap_or_else(|| ustr(dflt)),
        _ => ustr(dflt),
    };
    let num = |v: Option<Variant>, dflt: f64| match v {
        Some(Variant::Float32(f)) => f as f64,
        Some(Variant::Float64(f)) => f,
        Some(Variant::Int32(i)) => i as f64,
        _ => dflt,
    };

    let mut keys = KeyframeJoints::default();
    let mut facs: rustc_hash::FxHashMap<Ustr, Vec<FloatKey>> = Default::default();
    let mut frames = Vec::new();
    let mut length = 0.0f64;
    let mut numbers_linear = true;

    fn walk_poses(
        d: &rustudio_core::doc::Document,
        parent: Ref,
        parent_name: Ustr,
        t: f64,
        keys: &mut KeyframeJoints,
        facs: &mut rustc_hash::FxHashMap<Ustr, Vec<FloatKey>>,
        numbers_linear: &mut bool,
        enum_name: &dyn Fn(Option<Variant>, &str, &str) -> Ustr,
        num: &dyn Fn(Option<Variant>, f64) -> f64,
    ) {
        let Some(i) = d.dom.get_by_ref(parent) else { return };
        for &c in i.children() {
            let Some(ci) = d.dom.get_by_ref(c) else { continue };
            let cname = ustr(&ci.name);
            if rustudio_core::doc::is_a(&ci.class, "NumberPose") {
                let style = enum_name(d.prop(c, "EasingStyle"), "PoseEasingStyle", "Linear");
                if style.as_str() != "Linear" {
                    *numbers_linear = false;
                }
                if num(d.prop(c, "Weight"), 1.0) > 0.0 {
                    let val = num(d.prop(c, "Value"), 0.0);
                    let dir = enum_name(d.prop(c, "EasingDirection"), "PoseEasingDirection", "In");
                    let mode = match style.as_str() {
                        "Constant" => 0,
                        "Cubic" | "CubicV2" => 2,
                        _ => 1,
                    };
                    facs.entry(cname).or_default().push(FloatKey {
                        t,
                        mode,
                        v: val,
                        left: 0.0,
                        right: 0.0,
                        pose_ease: Some((style, dir)),
                        packed: false,
                    });
                }
                walk_poses(d, c, parent_name, t, keys, facs, numbers_linear, enum_name, num);
                continue;
            }
            if rustudio_core::doc::is_a(&ci.class, "Pose") {
                if num(d.prop(c, "Weight"), 1.0) > 0.0 {
                    let cf = match d.prop(c, "CFrame") {
                        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                        _ => super::anim_ik::ident(),
                    };
                    let style = enum_name(d.prop(c, "EasingStyle"), "PoseEasingStyle", "Linear");
                    let dir = enum_name(d.prop(c, "EasingDirection"), "PoseEasingDirection", "In");
                    keys.entry((parent_name, cname)).or_default().push(Key {
                        t,
                        cf,
                        rotation: Quat::from_mat3(&cf.rot),
                        style,
                        dir,
                    });
                }
                walk_poses(d, c, cname, t, keys, facs, numbers_linear, enum_name, num);
            } else if ci.class == "Folder" {
                walk_poses(d, c, parent_name, t, keys, facs, numbers_linear, enum_name, num);
            }
        }
    }

    if let Some(ki) = tmp.dom.get_by_ref(kfs) {
        for &k in ki.children() {
            let Some(kk) = tmp.dom.get_by_ref(k) else { continue };
            if !rustudio_core::doc::is_a(&kk.class, "Keyframe") {
                continue;
            }
            let t = num(tmp.prop(k, "Time"), 0.0);
            walk_poses(&tmp, k, ustr(""), t, &mut keys, &mut facs, &mut numbers_linear, &enum_name, &num);
            let markers = kk
                .children()
                .iter()
                .filter_map(|m| tmp.dom.get_by_ref(*m))
                .filter(|m| rustudio_core::doc::is_a(&m.class, "KeyframeMarker"))
                .map(|m| {
                    let v = match tmp.prop(m.referent(), "Value") {
                        Some(Variant::String(s)) => s,
                        _ => String::new(),
                    };
                    (m.name.clone(), v)
                })
                .collect();
            frames.push(Frame { t, lookup_t: t, fire: true, name: kk.name.clone(), markers });
            length = length.max(t);
        }
    }
    let packed = maybe_pack_kfs(&mut frames, &mut keys, &mut facs, length, numbers_linear);
    for list in keys.values_mut() {
        list.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    for list in facs.values_mut() {
        list.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    frames.sort_by(|a, b| a.t.total_cmp(&b.t));
    let looped = matches!(tmp.prop(kfs, "Loop"), Some(Variant::Bool(true)));
    let prio_item = match tmp.prop(kfs, "Priority") {
        Some(Variant::Enum(x)) => crate::ltypes::LEnumItem::from_value("AnimationPriority", x.to_u32()),
        _ => None,
    }
    .or_else(|| crate::ltypes::LEnumItem::from_name("AnimationPriority", "Idle"));
    let priority = match prio_item {
        Some(e) => crate::ltypes::enum_value(lua, e)?,
        None => Value::Nil,
    };
    let rig = tmp
        .dom
        .get_by_ref(kfs)
        .and_then(|ki| {
            ki.children()
                .iter()
                .copied()
                .find(|c| tmp.class_of(*c).is_some_and(|cl| rustudio_core::doc::is_a(&cl, "AnimationRigData")))
        })
        .and_then(|r| super::anim_retarget::clip_rig(&tmp, r).map(Arc::new));

    let has_root_motion = keys.contains_key(&root_motion_key());
    let s = Rc::new(Seq {
        graph: None,
        keys: Arc::new(keys),
        curves: rustc_hash::FxHashMap::default(),
        facs: Arc::new(facs),
        frames: Arc::new(frames),
        packed,
        length,
        looped,
        priority,
        curve: false,
        rig,
        has_root_motion,
    });
    tracks(lua).seqs.insert(id.to_string(), s.clone());
    Ok(Some((Some(s), false)))
}

/// The sequence for an id: (Some, _) loaded, (None, true) still
/// downloading, (None, false) unavailable. Clips loaded this Animator step
/// past `mech::ANIM_LOAD_BUDGET_MS` wait for the next one, still loading
/// as far as the track can tell (Roblox loads clips asynchronously: a
/// track's Length is 0 until its clip is in). A character arriving with
/// a dozen clips loaded them all in one frame.
fn load(lua: &Lua, id: &str) -> mlua::Result<(Option<Rc<Seq>>, bool)> {
    let budgeted = !rbx_dom_weak::deterministic() && !rustudio_core::assets::sync_decode();
    {
        let t = tracks(lua);
        if let Some(s) = t.seqs.get(id) {
            return Ok((Some(s.clone()), false));
        }
        if budgeted && t.load_step == t.steps && t.load_ms >= rustudio_core::mech::ANIM_LOAD_BUDGET_MS {
            return Ok((None, true));
        }
    }
    let asset = numeric_asset_id(id);
    let registered = asset.is_some()
        && lua
            .globals()
            .get::<Function>("__rs_anim_registered")
            .and_then(|f| f.call::<Value>(id))
            .is_ok_and(|v| !matches!(v, Value::Nil));
    // (an asset's clip first asked for arrives an Animator step or more
    // later: REE animation_writes "length at load 0 ... after a frame or
    // more true"; one an Animator outside the DataModel asks for does not
    // come: animation_stepping "rig outside length 0". A sequence registered
    // here, and an id no asset has, are at once.)
    if asset.is_some() && !registered {
        let mut t = tracks(lua);
        let steps = t.steps;
        match t.first_asked.get(id) {
            None => {
                t.first_asked.insert(id.to_string(), steps);
                return Ok((None, true));
            }
            Some(&at) if at == steps => return Ok((None, true)),
            Some(_) => {}
        }
    }
    let _s = rustudio_core::bench::scope("anim_seq_load");
    let started = rustudio_core::time::Instant::now();
    // Fast path for downloaded numeric animation assets: decode and parse
    // KeyframeSequences completely on the asset worker thread without copying
    // thousands of Pose instances into WeakDom or constructing Lua tables.
    if let Some(n) = asset {
        if !registered {
            let key = n.to_string();
            let mut parsed = clip_cache().get(n).map(|clip| Some(DecodedClip::Kfs(clip)));
            if parsed.is_some() {
                PARSED_CLIPS.with(|j| j.borrow_mut().forget(&key));
            } else {
                let (done, running) = PARSED_CLIPS.with(|j| {
                    let mut j = j.borrow_mut();
                    j.poll();
                    (j.take(&key), j.running(&key))
                });
                if running {
                    return Ok((None, true));
                }
                parsed = done;
            }
            if parsed.is_none() {
                match rustudio_core::assets::public_prefetch(n) {
                    rustudio_core::assets::Fetch::Pending if !rbx_dom_weak::deterministic() => return Ok((None, true)),
                    rustudio_core::assets::Fetch::Pending | rustudio_core::assets::Fetch::Unavailable(_) => {}
                    rustudio_core::assets::Fetch::Ready(bytes) if !budgeted => parsed = Some(clip_of(n, &bytes)),
                    rustudio_core::assets::Fetch::Ready(bytes) => {
                        PARSED_CLIPS.with(|j| j.borrow_mut().start(&key, move || clip_of(n, &bytes)));
                        return Ok((None, true));
                    }
                }
            }
            match parsed.flatten() {
                Some(DecodedClip::Kfs(p)) => {
                    let s = Rc::new(seq_from_parsed(lua, p)?);
                    let mut t = tracks(lua);
                    if t.load_step != t.steps {
                        t.load_step = t.steps;
                        t.load_ms = 0.0;
                    }
                    t.load_ms += started.elapsed().as_secs_f64() * 1000.0;
                    t.seqs.insert(id.to_string(), s.clone());
                    return Ok((Some(s), false));
                }
                Some(DecodedClip::Other(dom)) => super::stash_decoded_dom(n, dom),
                None => {}
            }
        }
    }
    if !rbx_dom_weak::deterministic() {
        if let Some(res) = try_load_kfs_native(lua, id)? {
            return Ok(res);
        }
    }
    let f: Function = lua.globals().get("__rs_anim_load")?;
    let (mut seq, mut still): (Value, bool) = f.call(id)?;
    {
        let mut t = tracks(lua);
        if t.load_step != t.steps {
            t.load_step = t.steps;
            t.load_ms = 0.0;
        }
        t.load_ms += started.elapsed().as_secs_f64() * 1000.0;
    }
    // RUSTUDIO_DETERMINISTIC=1 (test runs): wait for the asset (it arrives on a background
    // thread at wall-clock time), so a track starts on the same frame on every run.
    if rbx_dom_weak::deterministic() {
        let t0 = rustudio_core::time::Instant::now();
        while still && matches!(seq, Value::Nil) && t0.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            (seq, still) = f.call(id)?;
        }
    }
    let Value::Table(t) = seq else { return Ok((None, still)) };
    let s = Rc::new(convert(lua, &t)?);
    tracks(lua).seqs.insert(id.to_string(), s.clone());
    Ok((Some(s), false))
}

// --------------------------------------------------------------- poses

fn ease_in(style: &str, t: f64) -> f64 {
    use std::f64::consts::PI;
    match style {
        "Sine" => 1.0 - (t * PI / 2.0).cos(),
        "Cubic" => t * t * t,
        "Quart" => t.powi(4),
        "Quint" => t.powi(5),
        "Exponential" => {
            if t == 0.0 {
                0.0
            } else {
                2f64.powf(10.0 * (t - 1.0))
            }
        }
        "Circular" => 1.0 - (1.0 - t * t).max(0.0).sqrt(),
        "Back" => {
            let s = 1.70158;
            t * t * ((s + 1.0) * t - s)
        }
        // Pose easing keeps the textbook 0.3 period (measured, selftest/anim.rs).
        "Elastic" => {
            if t == 0.0 || t == 1.0 {
                return t;
            }
            -(2f64.powf(10.0 * (t - 1.0))) * ((t - 1.075) * (2.0 * PI) / 0.3).sin()
        }
        "Bounce" => {
            let mut u = 1.0 - t;
            let b = if u < 1.0 / 2.75 {
                7.5625 * u * u
            } else if u < 2.0 / 2.75 {
                u -= 1.5 / 2.75;
                7.5625 * u * u + 0.75
            } else if u < 2.5 / 2.75 {
                u -= 2.25 / 2.75;
                7.5625 * u * u + 0.9375
            } else {
                u -= 2.625 / 2.75;
                7.5625 * u * u + 0.984375
            };
            1.0 - b
        }
        "Linear" => t,
        _ => t * t,
    }
}

fn ease(a: f64, style: &str, dir: &str) -> f64 {
    let a = a.clamp(0.0, 1.0);
    if style == "Linear" {
        return a;
    }
    match dir {
        "In" => ease_in(style, a),
        "InOut" => {
            if a < 0.5 {
                ease_in(style, a * 2.0) / 2.0
            } else {
                1.0 - ease_in(style, (1.0 - a) * 2.0) / 2.0
            }
        }
        _ => 1.0 - ease_in(style, 1.0 - a),
    }
}

/// Studio 0.746 measurements: only legacy Cubic reverses In / Out.
fn pose_alpha(a: f64, style: &str, dir: &str) -> f64 {
    use std::f64::consts::PI;
    match style {
        "Constant" => {
            if dir == "In" || (dir == "InOut" && a >= 0.5) {
                1.0
            } else {
                0.0
            }
        }
        "Linear" => a,
        "Cubic" => ease(a, "Cubic", match dir {
            "In" => "Out",
            "Out" => "In",
            d => d,
        }),
        "CubicV2" => ease(a, "Cubic", dir),
        "Elastic" if dir == "InOut" => {
            if a == 0.0 || a == 1.0 {
                return a;
            }
            let t = a * 2.0 - 1.0;
            if t < 0.0 {
                -0.5 * 2f64.powf(10.0 * t) * ((t - 0.1125) * 2.0 * PI / 0.45).sin()
            } else {
                1.0 + 0.5 * 2f64.powf(-10.0 * t) * ((t - 0.1125) * 2.0 * PI / 0.45).sin()
            }
        }
        // Measured in Studio: Bounce InOut uses BounceIn on both halves
        // (0.5*BounceIn(2a) for a<0.5, 0.5 + 0.5*BounceIn(2a-1) for a>=0.5).
        "Bounce" if dir == "InOut" => {
            if a < 0.5 {
                ease_in("Bounce", a * 2.0) * 0.5
            } else {
                0.5 + ease_in("Bounce", (a - 0.5) * 2.0) * 0.5
            }
        }
        _ => ease(a, style, dir),
    }
}

/// Keyframe poses: Linear uses NLERP; eased styles (Cubic/CubicV2/Elastic/Bounce)
/// use unclamped SLERP so Elastic overshoots outside [0, 1] extrapolate along the arc
/// (measured against Studio on 150° rotations across all 18 style×dir pairs).
fn pose_lerp(a: &Key, b: &Key, t: f64, slerp: bool) -> Xform {
    let qa = a.rotation;
    let mut qb = b.rotation;
    if qa.dot(qb) < 0.0 {
        qb = -qb;
    }
    let tf = t as f32;
    let rot = if slerp {
        if (0.0..=1.0).contains(&tf) {
            Mat3::from_quat(qa.slerp(qb, tf))
        } else {
            let delta = (qa.conjugate() * qb).normalize();
            let (axis, angle) = delta.to_axis_angle();
            if angle.abs() < 1e-7 {
                Mat3::from_quat(qa.normalize())
            } else {
                let q = (qa * Quat::from_axis_angle(axis, (angle as f64 * t) as f32)).normalize();
                Mat3::from_quat(q)
            }
        }
    } else {
        let q = qa * (1.0 - tf) + qb * tf;
        if q.length() > 1e-8 { Mat3::from_quat(q.normalize()) } else { Mat3::IDENTITY }
    };
    Xform { pos: a.cf.pos + (b.cf.pos - a.cf.pos) * tf, rot }
}

fn sample_float_keys(keys: &[FloatKey], t: f64) -> f64 {
    let Some(first) = keys.first() else { return 0.0 };
    if t <= first.t {
        return first.v;
    }
    let last = keys.last().unwrap();
    if t >= last.t {
        return last.v;
    }
    let next = keys.partition_point(|k| k.t <= t);
    let b = &keys[next.min(keys.len() - 1)];
    let a = &keys[next.saturating_sub(1)];
    if b.t <= a.t {
        return b.v;
    }
    let dt = b.t - a.t;
    if let Some((style, dir)) = a.pose_ease {
        if a.packed {
            let u = (((t as f32) - (a.t as f32)) / (dt as f32)).clamp(0.0, 1.0);
            let alpha = pose_alpha(u as f64, style.as_str(), dir.as_str()) as f32;
            return ((a.v as f32) + ((b.v as f32) - (a.v as f32)) * alpha) as f64;
        }
        let u = (1.0 - (b.t - t) / dt).clamp(0.0, 1.0);
        let alpha = pose_alpha(u, style.as_str(), dir.as_str());
        return a.v + (b.v - a.v) * alpha;
    }
    if a.mode == 0 {
        return a.v;
    }
    let u = (t - a.t) / dt;
    if a.mode == 1 {
        return a.v + (b.v - a.v) * u;
    }
    let u2 = u * u;
    let u3 = u2 * u;
    (2.0 * u3 - 3.0 * u2 + 1.0) * a.v
        + (u3 - 2.0 * u2 + u) * dt * a.right
        + (-2.0 * u3 + 3.0 * u2) * b.v
        + (u3 - u2) * dt * b.left
}

fn sample_keys(list: &[Key], t: f64) -> Option<Xform> {
    let first = list.first()?;
    let packed = first.style.as_str() == "Packed";
    if t.is_nan() {
        return list.last().map(|k| k.cf);
    }
    if t < first.t {
        return if packed { Some(first.cf) } else { None };
    }
    // The clip loader sorts the keys by time. Exact hits use the last
    // key at that time (including duplicate keys at the first keyframe time).
    let next = list.partition_point(|key| key.t <= t);
    let Some(b) = list.get(next) else { return list.last().map(|k| k.cf) };
    let a = &list[next.saturating_sub(1)];
    if b.t <= a.t {
        return Some(b.cf);
    }
    let (at, bt, tf) = (a.t as f32, b.t as f32, t as f32);
    let span = bt - at;
    let u = if packed {
        ((tf - at) / span).clamp(0.0, 1.0) as f64
    } else {
        (1.0f32 - (bt - tf) / span).clamp(0.0, 1.0) as f64
    };
    let alpha = if packed {
        u
    } else {
        pose_alpha(u, a.style.as_str(), a.dir.as_str())
    };
    // Unpacked KeyframeSequences (including Linear) use SLERP; packed sequences use NLERP.
    let slerp = !packed && a.style.as_str() != "Constant";
    Some(pose_lerp(a, b, alpha, slerp))
}
fn rank(priority: &Value) -> i64 {
    match priority {
        Value::UserData(u) => match u.borrow::<LEnumItem>() {
            Ok(e) if e.name != "Core" => e.value as i64,
            _ => -1,
        },
        _ => -1,
    }
}

// --------------------------------------------------------------- events

fn fire(lua: &Lua, r: Ref, name: &str, args: Vec<Value>) -> mlua::Result<()> {
    world(lua)?.fire(r, name, args);
    signal_timing::flush_immediate(lua);
    Ok(())
}

fn fade_track(st: &mut Track, target: f64, duration: f64) {
    st.target = target;
    st.fade = duration.max(0.0);
    st.fade_start = st.weight;
    st.fade_elapsed = 0.0;
}

/// Studio: a non-looped track that runs out fades over 0.3 s (a_fade).
const END_FADE: f64 = 0.3;

// ----------------------------------------------------------------- step

/// One track's time / weight / events; returns whether it poses its rig.
/// Track `r`'s clip, if it is still on its way: in, once `load` has it.
fn take_arrival(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let pending = tracks(lua).all.get(&r).and_then(|st| st.pending.clone());
    if let Some(id) = pending {
        let (seq, still) = load(lua, &id)?;
        let mut resolve = None;
        let mut overrides = GraphParams::default();
        if let Some(st) = tracks(lua).all.get_mut(&r) {
            if let Some(seq) = &seq {
                st.seq = Some(seq.clone());
                st.graph = GraphPlayback::new(seq, &id);
                st.rm_cache = None;
                if !st.looped_set {
                    st.looped = seq.looped;
                }
                if !st.priority_set {
                    st.priority = seq.priority.clone();
                }
                if st.start_at_end {
                    st.time = seq.length;
                    st.start_at_end = false;
                }
            }
            if seq.is_some() || !still {
                st.pending = None;
                resolve = st.resolve_parameters.take();
                overrides = std::mem::take(&mut st.pending_graph);
            }
        }
        // Release the track map borrow before applying the validated
        // bindings. They must be live before the input's initial seek.
        if let Some(f) = resolve {
            // An idle track can finish loading before Play. Its st.me is
            // intentionally nil until active, so use the VM's weak cache.
            f.call::<()>(inst_value(lua, r)?)?;
        }
        if !overrides.is_empty() {
            receive_graph(lua, &inst_value(lua, r)?, &id, &overrides, None)?;
        }
    }
    Ok(())
}

fn step_track(lua: &Lua, r: Ref, dt: f64) -> mlua::Result<Option<Ref>> {
    take_arrival(lua, r)?;
    let inputs = {
        let t = tracks(lua);
        let Some(st) = t.all.get(&r) else { return Ok(None) };
        st.graph.as_ref().and_then(|node| node.pending_inputs())
    };
    if let Some(inputs) = inputs {
        // Each input resolves independently. Never recurse into another
        // graph or seek the other branch when a delayed source arrives.
        for (index, id) in inputs {
            let (source, still) = load(lua, &id)?;
            if still {
                continue;
            }
            let mut t = tracks(lua);
            let Some(st) = t.all.get_mut(&r) else { continue };
            let Some(node) = &mut st.graph else { continue };
            node.attach(index, &id, source, st.time);
        }
    }
    // Check deferred releases/cuts at the start of the step:
    // - Stop(0) (`st.cut`): drops immediately on the first step, keeping WeightCurrent and not zeroing joints.
    // - Smooth fade-out (`st.end_pending` set on the step weight reached 0): fires Ended and releases next step.
    enum ImmediateEnd {
        None,
        Cut,
        FadedOut,
    }
    let imm_end = {
        let mut t = tracks(lua);
        let Some(st) = t.all.get_mut(&r) else { return Ok(None) };
        if !st.active {
            return Ok(None);
        }
        if st.cut {
            st.cut = false;
            let fire_end = !st.ended;
            st.ended = true;
            if fire_end {
                ImmediateEnd::Cut
            } else {
                st.active = false;
                return Ok(None);
            }
        } else if st.end_pending && !st.playing {
            st.end_pending = false;
            let fire_end = !st.ended;
            st.ended = true;
            if fire_end {
                ImmediateEnd::FadedOut
            } else {
                st.active = false;
                return Ok(None);
            }
        } else {
            ImmediateEnd::None
        }
    };
    match imm_end {
        ImmediateEnd::Cut | ImmediateEnd::FadedOut => {
            let generation = tracks(lua).all.get(&r).map(|s| s.play_gen);
            fire(lua, r, "Ended", vec![])?;
            if let Some(st) = tracks(lua).all.get_mut(&r) {
                if Some(st.play_gen) == generation && !st.playing {
                    st.active = false;
                }
            }
            return Ok(None);
        }
        ImmediateEnd::None => {}
    }

    let mut graph_markers = Vec::new();
    // (frames crossed, loops, stopped_natural, stopped_zero_weight, ended_now, playback generation)
    let (crossed, loops, stopped_natural, stopped_zero_weight, ended_now, generation) = {
        let mut t = tracks(lua);
        let Some(st) = t.all.get_mut(&r) else { return Ok(None) };
        if !st.active {
            return Ok(None);
        }
        let length = st.seq.as_ref().map(|s| s.length).unwrap_or(0.0);
        let mut crossed: Vec<usize> = Vec::new();
        let mut loops = 0usize;
        let mut stopped_natural = false;
        let mut stopped_zero_weight = false;
        let mut ended_now = false;
        // A loaded clip of one keyframe (Length 0, a held pose such as a tool's
        // idle) plays like any other: Studio 0.747 (a playtest, a registered
        // one-keyframe KeyframeSequence on the character's Animator, Loop on or
        // off): WeightCurrent 0.542 at 0.054 s, 1 by 0.3 s, TimePosition 0.054,
        // 0.354, 1.358 (never wrapped), IsPlaying stays true, no Stopped or
        // Ended, the pose held. Stepped as a clip still loading, its weight
        // stayed 0 and it never posed the rig.
        if let Some(seq) = st.seq.clone() {
            let frames = &seq.frames;
            // Studio advances current fade BEFORE handling a natural end on this step
            // (so a non-looped end starts its 0.3s fade-out on the NEXT step, not this one).
            let was_zero = st.weight <= 0.0 && st.target <= 0.0;
            if st.fade > 0.0 {
                st.fade_elapsed += dt;
                let a = (st.fade_elapsed / st.fade).min(1.0);
                st.weight = st.fade_start + (st.target - st.fade_start) * a;
            } else {
                st.weight = st.target;
            }
            if st.playing && st.weight <= 0.0 && st.target <= 0.0 {
                if st.fade <= 0.0 {
                    // Play(0, 0, speed) or AdjustWeight(0, 0): stops immediately on this step.
                    st.playing = false;
                    st.ended = true;
                    stopped_zero_weight = true;
                    ended_now = true;
                } else {
                    // AdjustWeight(0, fade > 0): Studio stays playing for 2 steps at wc==0, then stops+ends.
                    if was_zero {
                        st.zero_weight_steps = st.zero_weight_steps.saturating_add(1);
                    } else {
                        st.zero_weight_steps = 0;
                    }
                    if st.zero_weight_steps >= 2 {
                        st.playing = false;
                        st.ended = true;
                        stopped_zero_weight = true;
                        ended_now = true;
                    }
                }
            } else {
                st.zero_weight_steps = 0;
            }
            if !stopped_zero_weight {
                // Studio accumulates TimePosition in f32 (even while fading out after
                // Stop(fade > 0) so looped clips keep moving smoothly during fade-out),
                // and fires markers/keyframes/DidLoop only while IsPlaying is true.
                st.prev_time = st.time;
                let before = st.time as f32;
                let step_dt = (dt as f32) * (st.speed as f32);
                if let Some(node) = &mut st.graph {
                    node.advance(step_dt as f64, st.playing.then_some(&mut graph_markers));
                }
                let after = (before + step_dt) as f64;
                let before_f64 = before as f64;
                let emit_events = st.playing;
                let events_fwd = |lo: f64, hi: f64, include_hi: bool, out: &mut Vec<usize>| {
                    if !emit_events || lo.is_nan() || hi.is_nan() || lo > hi {
                        return;
                    }
                    let first = frames.partition_point(|f| f.t < lo);
                    let end = frames.partition_point(|f| f.t < hi || (include_hi && f.t == hi));
                    out.extend(first..end);
                };
                let events_rev = |lo: f64, hi: f64, include_lo: bool, include_hi: bool, out: &mut Vec<usize>| {
                    if !emit_events || lo.is_nan() || hi.is_nan() || lo > hi {
                        return;
                    }
                    let first = frames.partition_point(|f| f.t < lo || (!include_lo && f.t == lo));
                    let end = frames.partition_point(|f| f.t < hi || (include_hi && f.t == hi));
                    out.extend((first..end).rev());
                };
                if length <= 0.0 {
                    st.time = after;
                    if st.speed >= 0.0 {
                        events_fwd(before_f64, st.time, false, &mut crossed);
                    } else {
                        events_rev(st.time, before_f64, true, false, &mut crossed);
                    }
                } else if st.looped {
                    if st.speed >= 0.0 {
                        let wraps = (after / length).floor().max(0.0) as i64;
                        let rem = after.rem_euclid(length);
                        st.time = rem;
                        let mut lo = before_f64;
                        for _ in 0..wraps {
                            events_fwd(lo, length, true, &mut crossed);
                            lo = 0.0;
                            if emit_events {
                                loops += 1;
                            }
                        }
                        if wraps > 0 {
                            // At a wrap boundary, include t == 0.0 (Start) even if rem == 0.0.
                            events_fwd(0.0, st.time, st.time == 0.0, &mut crossed);
                        } else {
                            events_fwd(lo, st.time, false, &mut crossed);
                        }
                    } else {
                        // Studio includes the departure and excludes the destination
                        // during reverse playback. Landing exactly at zero leaves
                        // both endpoint events for the next step, which wraps.
                        let wraps = (-(after / length).floor()).max(0.0) as i64;
                        let rem = after.rem_euclid(length);
                        st.time = if rem == 0.0 && wraps > 0 { length } else { rem };
                        let mut hi = before_f64;
                        for _ in 0..wraps {
                            events_rev(0.0, hi, true, true, &mut crossed);
                            hi = length;
                            if emit_events {
                                loops += 1;
                            }
                        }
                        events_rev(st.time, hi, false, true, &mut crossed);
                    }
                } else {
                    st.time = after.clamp(0.0, length);
                    if st.speed >= 0.0 {
                        let hit_end = after >= length;
                        events_fwd(before_f64, st.time, hit_end, &mut crossed);
                        if emit_events && hit_end {
                            stopped_natural = true;
                            loops += 1;
                        }
                    } else {
                        let hit_start = after <= 0.0;
                        events_rev(st.time, before_f64, true, false, &mut crossed);
                        if emit_events && hit_start {
                            stopped_natural = true;
                            loops += 1;
                        }
                    }
                }
                if st.weight <= 0.0 && !st.playing && !st.ended {
                    // Weight hit 0 during a smooth fade-out: fire Ended on the NEXT step.
                    st.end_pending = true;
                }
            }
        } else if !st.playing && st.fade <= 0.0 {
            st.weight = 0.0;
            if !st.ended {
                st.ended = true;
                ended_now = true;
            } else {
                st.active = false;
            }
        }
        (crossed, loops, stopped_natural, stopped_zero_weight, ended_now, st.play_gen)
    };
    // Immediate marker/keyframe handlers can restart the same track. An end
    // belonging to the old playback must not stop or release the new one.
    let same_generation = || tracks(lua).all.get(&r).is_some_and(|s| s.play_gen == generation);
    let fire_markers = |frame: &Frame| -> mlua::Result<()> {
        for (name, value) in &frame.markers {
            if !same_generation() {
                break;
            }
            fire(lua, r, &format!("MarkerReached:{name}"), vec![Value::String(lua.create_string(value)?)])?;
        }
        Ok(())
    };
    // Dispatch after releasing the mutable track borrow. Like the native
    // graph queue, forward only marker pairs, never the input keyframe names.
    for (source, i) in graph_markers {
        fire_markers(&source.frames[i])?;
    }
    if !crossed.is_empty() || loops > 0 || stopped_natural || stopped_zero_weight {
        let seq = tracks(lua).all.get(&r).and_then(|s| s.seq.clone());
        if let Some(seq) = seq {
            // Studio: markers, then named keyframes (while IsPlaying is still true!),
            // then (on natural end) flip IsPlaying=false + begin 0.3s fade-out,
            // then Stopped, then DidLoop.
            for &i in &crossed {
                if !seq.frames[i].fire {
                    continue;
                }
                fire_markers(&seq.frames[i])?;
            }
            for &i in &crossed {
                let f = &seq.frames[i];
                if f.fire && f.name != "Keyframe" && same_generation() {
                    fire(lua, r, "KeyframeReached", vec![Value::String(lua.create_string(&f.name)?)])?;
                }
            }
            if stopped_natural {
                let stopped = {
                    let mut state = tracks(lua);
                    if let Some(st) = state.all.get_mut(&r).filter(|s| s.play_gen == generation && s.playing) {
                        st.playing = false;
                        fade_track(st, 0.0, END_FADE);
                        true
                    } else {
                        false
                    }
                };
                if stopped {
                    fire(lua, r, "Stopped", vec![])?;
                }
            } else if stopped_zero_weight && same_generation() {
                fire(lua, r, "Stopped", vec![])?;
            }
            for _ in 0..loops {
                if !same_generation() {
                    break;
                }
                fire(lua, r, "DidLoop", vec![])?;
            }
        }
    }
    if ended_now && same_generation() {
        fire(lua, r, "Ended", vec![])?;
        if let Some(st) = tracks(lua).all.get_mut(&r) {
            if st.play_gen == generation && !st.playing {
                st.active = false;
            }
        }
    }
    let t = tracks(lua);
    let Some(st) = t.all.get(&r) else { return Ok(None) };
    if !st.active || st.seq.is_none() || st.cut || st.rig.is_none() {
        return Ok(None);
    }
    let rig = st.rig;
    drop(t);
    let w = world(lua)?;
    let d = w.d();
    if !d.dom.get_by_ref(rig).is_some_and(|i| i.parent().is_some()) {
        return Ok(None);
    }
    // In a ViewportFrame a track poses its rig only under a WorldModel
    // (Studio 0.747: a rig directly under the frame stays in its rest pose;
    // checks/viewport-frame-render/studio).
    let mut cur = rig;
    while let Some(i) = d.dom.get_by_ref(cur) {
        match i.class.as_str() {
            "WorldModel" => break,
            "ViewportFrame" => return Ok(None),
            _ => cur = i.parent(),
        }
    }
    Ok(Some(rig))
}

/// Workspace.Retargeting on: Enabled,
/// or Default while DFFlagWorkspaceAnimatorRetargetingEnabledDefault (on in
/// Studio 0.744); Disabled is off. A script's write lives in the stub
/// store, a place's saved value in the document.
/// Studio 0.750 also reads a boolean Workspace attribute once per
/// animation step. See checks/parity/animation-blending.md.
fn animation_settings(lua: &Lua) -> mlua::Result<(bool, bool)> {
    let (ws, legacy) = {
        let w = world(lua)?;
        let d = w.d();
        let Some(ws) = d.workspace() else { return Ok((false, false)) };
        let attributes = d.dom.get_by_ref(ws).and_then(|i| i.properties.get(&rustudio_core::ukey!("Attributes")));
        let legacy = matches!(attributes, Some(Variant::Attributes(a))
            if matches!(a.get("RbxLegacyAnimationBlending"), Some(Variant::Bool(true))));
        (ws, legacy)
    };
    let mut mode: Option<u32> = None;
    if let Ok(store) = lua.named_registry_value::<Table>("rs_stub_store") {
        if let Ok(Some(t)) = store.get::<Option<Table>>(format!("{ws:?}")) {
            if let Value::UserData(u) = t.get::<Value>("Retargeting")? {
                if let Ok(e) = u.borrow::<LEnumItem>() {
                    mode = Some(e.value);
                }
            }
        }
    }
    let mode = match mode {
        Some(m) => m,
        None => rustudio_render::scene::enum_u32(world(lua)?.d().prop(ws, "Retargeting")).unwrap_or(0),
    };
    Ok((mode == 2 || mode == 0, legacy))
}

/// The retargeter for a clip on a rig: the clip carries an AnimationRigData
/// and the rig is an R15 Humanoid character.
fn retargeter_for(lua: &Lua, seq: &Rc<Seq>, rig: Ref) -> mlua::Result<Option<Rc<super::anim_retarget::Retargeter>>> {
    let Some(src) = seq.rig.clone() else { return Ok(None) };
    let key = (Rc::as_ptr(seq) as usize, rig);
    if let Some(r) = tracks(lua).retargeters.get(&key) {
        return Ok(Some(r.clone()));
    }
    let known = tracks(lua).char_rigs.get(&rig).cloned();
    let tgt = match known {
        Some(t) => t,
        None => {
            let t = {
                let w = world(lua)?;
                let d = w.d();
                let humanoid = d.dom.get_by_ref(rig).and_then(|m| {
                    m.children().iter().copied().find(|c| d.class_of(*c).is_some_and(|k| k == "Humanoid"))
                });
                let r15 = humanoid.is_some_and(|h| rustudio_render::scene::enum_u32(d.prop(h, "RigType")) == Some(1));
                let root = d.dom.get_by_ref(rig).and_then(|m| {
                    m.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.name == "HumanoidRootPart"))
                });
                match (r15, root) {
                    (true, Some(root)) => Some(Rc::new(super::anim_retarget::build_character_rig(d, rig, root))),
                    _ => None,
                }
            };
            tracks(lua).char_rigs.insert(rig, t.clone());
            t
        }
    };
    let Some(tgt) = tgt else { return Ok(None) };
    let r = Rc::new(super::anim_retarget::initialize(&src, &tgt));
    let mut t = tracks(lua);
    if r.described() && t.rest_cursor.is_none() {
        t.rest_cursor = Some(world(lua)?.d().journal_end());
    }
    t.retargeters.insert(key, r.clone());
    Ok(Some(r))
}

fn joints_of(lua: &Lua, rig: Ref) -> mlua::Result<RigBindings> {
    let w = world(lua)?;
    let d = w.d();
    let mut out: Vec<BoundJoint> = Vec::new();
    let mut dependencies = FxHashSet::default();
    let note_hierarchy = |mut node, dependencies: &mut FxHashSet<Ref>| {
        while node != rig && dependencies.insert(node) {
            let Some(i) = d.dom.get_by_ref(node) else { break };
            node = i.parent();
        }
    };
    let mut nodes = Vec::new();
    let mut pending = VecDeque::from([rig]);
    while let Some(node) = pending.pop_front() {
        let Some(instance) = d.dom.get_by_ref(node) else { continue };
        // Studio's rig walk stops at the host of another
        // Humanoid/AnimationController or a nested Animator.
        let boundary = node != rig && instance.children().iter().any(|child| {
            d.class_of(*child).is_some_and(|class| {
                matches!(class.as_str(), "Animator" | "AnimationController" | "Humanoid")
            })
        });
        if boundary {
            note_hierarchy(node, &mut dependencies);
            dependencies.extend(instance.children().iter().copied());
            continue;
        }
        pending.extend(instance.children().iter().copied());
        nodes.push(instance);
    }
    let mut root_part: Option<Ref> = d.dom.get_by_ref(rig).and_then(|m| {
        if let Some(Variant::Ref(p)) = m.properties.get(&ustr("PrimaryPart")) {
            if p.is_some() {
                return Some(*p);
            }
        }
        m.children()
            .iter()
            .copied()
            .find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.name == "HumanoidRootPart"))
    });
    for i in &nodes {
        // AnimationConstraint: Studio's upgraded avatar joint (anim domain).
        if i.class != "Motor6D" && i.class != "AnimationConstraint" {
            continue;
        }
        note_hierarchy(i.referent(), &mut dependencies);
        // An AnimationConstraint's parts come from its attachments (its
        // Part0 / Part1 getters, anim.rs prop_get).
        if i.class == "AnimationConstraint" {
            for key in ["Attachment0", "Attachment1"] {
                if let Some(Variant::Ref(a)) = d.prop(i.referent(), key) {
                    note_hierarchy(a, &mut dependencies);
                }
            }
        }
        let Some((p0, p1, _, _)) = rustudio_core::body::joint_frames(d, i.referent()) else {
            continue;
        };
        if root_part.is_none() {
            root_part = Some(p0);
        }
        dependencies.extend([p0, p1]);
        let (Some(parent), Some(child)) = (d.dom.get_by_ref(p0), d.dom.get_by_ref(p1)) else {
            continue;
        };
        let name = (ustr(&parent.name), ustr(&child.name));
        let enabled = rustudio_core::body::joint_enabled(d, i.referent());
        if enabled {
            // If an enabled duplicate exists for this channel, drop any earlier disabled ones
            // while keeping all enabled Motor6Ds with the same endpoint names.
            out.retain(|b| b.name != name || rustudio_core::body::joint_enabled(d, b.instance));
            out.push(BoundJoint { name, instance: i.referent(), unqualified: true });
        } else if !out.iter().any(|b| b.name == name && rustudio_core::body::joint_enabled(d, b.instance)) {
            out.push(BoundJoint { name, instance: i.referent(), unqualified: true });
        }
    }
    // A skinned rig targets every Bone by (parent.Name, bone.Name), even when a
    // Motor6D shares the same endpoint names; flat CurveAnimations match by bone.Name.
    let mut face_controls = Vec::new();
    for i in nodes {
        if matches!(i.class.as_str(), "HumanoidRigDescription" | "Humanoid") {
            note_hierarchy(i.referent(), &mut dependencies);
            continue;
        }
        if i.class == "FaceControls" {
            note_hierarchy(i.referent(), &mut dependencies);
            face_controls.push(i.referent());
            continue;
        }
        if i.class != "Bone" {
            continue;
        }
        note_hierarchy(i.referent(), &mut dependencies);
        let parent = d.dom.get_by_ref(i.parent()).map_or("", |p| p.name.as_str());
        let name = (ustr(parent), ustr(&i.name));
        out.push(BoundJoint { name, instance: i.referent(), unqualified: true });
    }
    Ok(RigBindings { joints: Rc::new(out), face_controls: Rc::new(face_controls), root_part, dependencies })
}

fn dirty_bindings(lua: &Lua) -> mlua::Result<FxHashSet<Ref>> {
    let mut w = world(lua)?;
    let mut t = tracks(lua);
    if t.animated.is_empty() {
        // Establish a journal position before recording the first bindings.
        w.dm().discard_marks_for(Reader::AnimatorBindings);
        return Ok(FxHashSet::default());
    }
    let mut tree_marks: Vec<Ref> = Vec::new();
    let mut prop_marks: Vec<Ref> = Vec::new();
    thread_local!(static JOINT_KEYS: [Ustr; 5] =
        ["Part0", "Part1", "Attachment0", "Attachment1", "Enabled"].map(ustr));
    let [k_p0, k_p1, k_a0, k_a1, k_enabled] = JOINT_KEYS.with(|k| *k);
    if !w.dm().visit_marks_for(Reader::AnimatorBindings, |mark| match *mark {
        Mark::Tree(r) => tree_marks.push(r),
        Mark::Prop(r, key) if key == k_p0 || key == k_p1 || key == k_a0 || key == k_a1 || key == k_enabled => {
            prop_marks.push(r);
        }
        _ => {}
    }) {
        return Ok(t.animated.keys().copied().collect());
    }
    // The topology reader deliberately omits high-volume property
    // changes. Look at the existing general journal only for the lifetime
    // of a described rig. Ignore animation output and moving BaseParts.
    let d = w.d();
    if let Some(cursor) = &mut t.rest_cursor {
        let start = std::mem::replace(cursor, d.journal_end());
        let Some(marks) = d.marks_since(start) else {
            return Ok(t.animated.keys().copied().collect());
        };
        for &mark in marks {
            let Mark::Prop(r, key) = mark else { continue };
            let changed = match key.as_str() {
                "Transform" => false,
                "CFrame" => d.class_of(r).is_some_and(|c| matches!(c.as_str(), "Attachment" | "Bone")),
                "C0" | "C1" | "Name" | "HipHeight" | "Scale" => true,
                _ => d.class_of(r).is_some_and(|c| c == "HumanoidRigDescription"),
            };
            if changed {
                prop_marks.push(r);
            }
        }
    }
    if tree_marks.is_empty() && prop_marks.is_empty() {
        return Ok(FxHashSet::default());
    }
    let mut changed = FxHashSet::default();
    let mut dirty = FxHashSet::default();
    for r in tree_marks {
        changed.insert(r);
        let mut node = r;
        while let Some(i) = d.dom.get_by_ref(node) {
            if t.animated.contains_key(&node) {
                dirty.insert(node);
            }
            node = i.parent();
        }
    }
    changed.extend(prop_marks);
    if !changed.is_empty() {
        dirty.extend(t.animated.iter().filter_map(|(rig, bindings)| {
            (changed.contains(rig) || bindings.dependencies.iter().any(|r| changed.contains(r))).then_some(*rig)
        }));
    }
    Ok(dirty)
}

/// `scale` is the rig Model's scale (Model:GetScale()): "the Animator
/// instance will scale any joint offsets in an animation by the scale
/// factor of the Model the rig is rooted under" [verified: Roblox's Model
/// Scale API announcement, devforum 2205722; creator-docs Model.GetScale;
/// a game's viewmodel (ScaleFactor 0.042): its idle pose puts the
/// right hand within 0.2 studs of the pistol grip only with its offsets ×
/// 0.042, while unscaled the clavicle offset alone is 9 studs].
fn write_transforms_into_doc(
    d: &mut Document,
    key: Ustr,
    pose: impl IntoIterator<Item = (Ref, Xform)>,
    scale: f32,
    history: &mut Vec<(Ref, Xform, Xform)>,
) {
    for (motor, xf) in pose {
        let xf = Xform { pos: xf.pos * scale, rot: xf.rot };
        let Some(i) = d.dom.get_by_ref_mut(motor) else { continue };
        let has_parent = i.parent().is_some();
        let value = Variant::CFrame(xf.to_cframe());
        let (prev, changed) = match i.properties.get_mut(&key) {
            Some(slot) => {
                let prev = match slot {
                    Variant::CFrame(c) => Xform::from_cframe(c),
                    _ => super::anim_ik::ident(),
                };
                if has_parent && *slot != value {
                    *slot = value;
                    (prev, true)
                } else {
                    (prev, false)
                }
            }
            None => {
                if has_parent {
                    i.properties.insert(key, value);
                    (super::anim_ik::ident(), true)
                } else {
                    (super::anim_ik::ident(), false)
                }
            }
        };
        history.push((motor, prev, xf));
        if changed {
            d.mark_prop(motor, key);
        }
    }
}

fn write_transforms_with(
    lua: &Lua,
    dt: f64,
    pose: impl IntoIterator<Item = (Ref, Xform)>,
    scale: f32,
    history: &mut Vec<(Ref, Xform, Xform)>,
) -> mlua::Result<()> {
    // Transform goes to the engine's readers without firing Changed or
    // replicating. Apply each completed pose on the VM thread.
    history.clear();
    {
        let mut w = world(lua)?;
        let d = w.dm();
        let key = *TRANSFORM_KEY.get_or_init(|| rbx_dom_weak::ustr("Transform"));
        write_transforms_into_doc(d, key, pose, scale, history);
    }
    if !history.is_empty() && dt > 0.0 {
        let mut t = tracks(lua);
        for (m, prev, curr) in history.drain(..) {
            t.prev_transforms.insert(m, (prev, curr, dt));
        }
    } else {
        history.clear();
    }
    Ok(())
}

/// Last Animator Transform delta for a joint (prev, curr, dt), for ApplyJointVelocities.
pub fn last_joint_delta(lua: &Lua, joint: Ref) -> Option<(Xform, Xform, f64)> {
    tracks(lua).prev_transforms.get(&joint).copied()
}

/// Last evaluated `(RootMotion, RootMotionWeight)` for an `Animator`.
pub fn root_motion(lua: &Lua, animator: Ref) -> (Xform, f32) {
    tracks(lua)
        .root_motion
        .get(&animator)
        .copied()
        .unwrap_or((super::anim_ik::ident(), 0.0))
}

/// Blend scalar values (FACS FaceControls) in priority order with Roblox's weighted blend rules.
fn blend_scalar(samples: &mut [(i64, f64, f64)]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_by(|a, b| b.0.cmp(&a.0));
    let (mut remaining, mut acc) = (1.0f64, 0.0f64);
    for band in samples.chunk_by(|a, b| a.0 == b.0) {
        let total: f64 = band.iter().filter(|p| p.2 >= MIN_BLEND_WEIGHT).map(|p| p.2).sum();
        let take = total.min(remaining);
        if take > 0.0 {
            for (_, v, pw) in band {
                if *pw >= MIN_BLEND_WEIGHT {
                    acc += *v * (*pw * take / total);
                }
            }
            remaining -= take;
        }
    }
    Some(acc.clamp(0.0, 1.0))
}

fn write_facs(lua: &Lua, face_controls: &[Ref], tracks_list: &[PoseTrack]) -> mlua::Result<()> {
    if face_controls.is_empty()
        || tracks_list.iter().all(|t| t.seq.facs.is_empty())
        || world(lua).is_ok_and(|w| w.side == Side::Server)
    {
        return Ok(());
    }
    let mut keys = rustc_hash::FxHashSet::default();
    for tr in tracks_list {
        keys.extend(tr.seq.facs.keys().copied());
    }
    if keys.is_empty() {
        return Ok(());
    }
    let mut samples: Vec<(i64, f64, f64)> = Vec::with_capacity(tracks_list.len());
    let mut writes: Vec<(Ustr, f32)> = Vec::with_capacity(keys.len());
    for key in keys {
        samples.clear();
        let sample = |t: &PoseTrack| {
            Ok::<_, std::convert::Infallible>(t.seq.facs.get(&key).map(|keys| sample_float_keys(keys, t.time)))
        };
        for (tr, value) in composed(tracks_list, |t| t.composition, sample, Composition::scalar) {
            if let Ok(Some(v)) = value {
                samples.push((tr.rank, v, tr.weight));
            }
        }
        if let Some(v) = blend_scalar(&mut samples) {
            writes.push((key, v as f32));
        }
    }
    if writes.is_empty() {
        return Ok(());
    }
    let mut dirty_fcs = Vec::new();
    {
        let mut w = world(lua)?;
        let d = w.dm();
        for &fc in face_controls {
            let mut changed_keys = Vec::new();
            if let Some(i) = d.dom.get_by_ref_mut(fc) {
                for &(k, v) in &writes {
                    let val = Variant::Float32(v);
                    if i.properties.get(&k) != Some(&val) {
                        i.properties.insert(k, val);
                        changed_keys.push(k);
                    }
                }
            }
            if !changed_keys.is_empty() {
                for k in changed_keys {
                    d.mark_prop(fc, k);
                }
                dirty_fcs.push(fc);
            }
        }
    }
    if !dirty_fcs.is_empty() {
        if let Some(mut dirty) = lua.app_data_mut::<crate::runtime::domains::avatar::face::Dirty>() {
            dirty.0.extend(dirty_fcs);
        }
    }
    Ok(())
}

struct PoseTrack {
    seq: Rc<Seq>,
    weight: f64,
    rank: i64,
    time: f64,
    retargeter: Option<Rc<Retargeter>>,
    composition: Option<Composition>,
}

struct NativePoseTrack<'a> {
    keys: &'a KeyframeJoints,
    weight: f64,
    rank: i64,
    time: f64,
    retargeter: Option<&'a Retargeter>,
    composition: Option<Composition>,
}

// Each ordinary track occupies one slot. Binary graph operations consume
// their operands in child order and return one result at the outer track's
// priority and weight. Only nested graphs need the recursive sampler.
#[inline]
fn composed<'a, T, V, E>(
    tracks: &'a [T],
    op: impl Fn(&T) -> Option<Composition>,
    sample: impl Fn(&T) -> Result<Option<V>, E>,
    mix: impl Fn(Composition, Option<V>, Option<V>) -> Option<V>,
) -> impl Iterator<Item = (&'a T, Result<Option<V>, E>)> {
    fn branch<'a, T, V, E>(
        tracks: &mut std::slice::Iter<'a, T>,
        op: &impl Fn(&T) -> Option<Composition>,
        sample: &impl Fn(&T) -> Result<Option<V>, E>,
        mix: &impl Fn(Composition, Option<V>, Option<V>) -> Option<V>,
    ) -> Result<Option<V>, E> {
        let track = tracks.next().expect("compiled graph operand");
        match op(track) {
            Some(c) if c.nested => {
                let first = branch(tracks, op, sample, mix)?;
                let second = branch(tracks, op, sample, mix)?;
                Ok(mix(c, first, second))
            }
            Some(c) => Ok(mix(c, sample(track)?, sample(tracks.next().expect("paired clip"))?)),
            None => sample(track),
        }
    }

    let mut iter = tracks.iter();
    std::iter::from_fn(move || {
        let root = iter.as_slice().first()?;
        let result = match op(root) {
            Some(c) if c.nested => branch(&mut iter, &op, &sample, &mix),
            Some(c) => {
                iter.next();
                let second = iter.next().expect("paired clip");
                sample(root).and_then(|a| Ok(mix(c, a, sample(second)?)))
            }
            None => {
                iter.next();
                sample(root)
            }
        };
        Some((root, result))
    })
}

/// Blend the contributions in priority order, retaining load order within each
/// priority. Reuse the contribution storage across a rig's joints.
/// Measured in Studio: track weights < 0.001 are ignored; any remaining weight
/// `(1 - )` blends directly with the Identity quaternion (0, 0, 0, 1) in
/// the NLERP sum rather than post-slerping from Identity.
fn blend(poses: &mut [(i64, Xform, f64)], legacy: bool) -> Option<Xform> {
    let result = if legacy { blend_with_weight::<true>(poses) } else { blend_with_weight::<false>(poses) };
    result.map(|(xf, _)| xf)
}

fn blend_with_weight<const LEGACY: bool>(poses: &mut [(i64, Xform, f64)]) -> Option<(Xform, f64)> {
    if poses.is_empty() {
        return None;
    }
    poses.sort_by(|a, b| b.0.cmp(&a.0));
    let (mut remaining, mut used) = (1.0f64, 0.0f64);
    let mut position = Vec3::ZERO;
    let (mut vector, mut scalar) = (glam::DVec3::ZERO, 0.0f64);
    let mut reference: Option<(glam::DVec3, f64)> = None;
    for poses in poses.chunk_by(|a, b| a.0 == b.0) {
        let total: f64 = poses.iter().filter(|p| p.2 >= MIN_BLEND_WEIGHT).map(|p| p.2).sum();
        let take = total.min(remaining);
        if take > 0.0 {
            for (_, cf, pw) in poses {
                if *pw < MIN_BLEND_WEIGHT {
                    continue;
                }
                let w = pw * take / total;
                let q = Quat::from_mat3(&cf.rot);
                // Canonical (w ≥ 0) like an axis-angle round trip.
                let q = if q.w < 0.0 { -q } else { q };
                let mut v = glam::DVec3::new(q.x as f64, q.y as f64, q.z as f64);
                let mut s = q.w as f64;
                let refq = if LEGACY { (vector, scalar) } else { *reference.get_or_insert((v, s)) };
                if refq.0.dot(v) + refq.1 * s < 0.0 {
                    v = -v;
                    s = -s;
                }
                position += cf.pos * w as f32;
                // Studio clamps an overweight slot's
                // translation, retaining its rotation magnitude.
                let rotation_weight = if LEGACY { take * pw.max(1.0) } else { w };
                vector += v * rotation_weight;
                scalar += s * rotation_weight;
            }
            used += take;
            remaining -= take;
        }
    }
    if used <= 0.0 {
        return Some((super::anim_ik::ident(), 0.0));
    }
    let norm = (vector.dot(vector) + scalar * scalar).sqrt();
    let mut rot = if norm > 1e-8 {
        Quat::from_xyzw(
            (vector.x / norm) as f32,
            (vector.y / norm) as f32,
            (vector.z / norm) as f32,
            (scalar / norm) as f32,
        )
    } else {
        Quat::IDENTITY
    };
    // Remaining weight (1 - ) NLERPs the normalized blended quaternion with Identity.
    if used < 1.0 {
        let u = used as f32;
        if rot.w < 0.0 {
            rot = -rot;
        }
        let iv = glam::Vec3::new(rot.x * u, rot.y * u, rot.z * u);
        let iw = (1.0 - u) + rot.w * u;
        let inorm = (iv.length_squared() + iw * iw).sqrt();
        rot = if inorm > 1e-8 {
            Quat::from_xyzw(iv.x / inorm, iv.y / inorm, iv.z / inorm, iw / inorm)
        } else {
            Quat::IDENTITY
        };
    }
    Some((Xform { pos: position, rot: Mat3::from_quat(rot) }, used))
}

fn sample_root_channel(lua: &Lua, seq: &Seq, t: f64) -> mlua::Result<Option<Xform>> {
    let rk = root_motion_key();
    if let Some(curves) = seq.curves.get(&rk) {
        let f: Function = lua.globals().get("__rs_anim_sample")?;
        return Ok(xform_of(&f.call::<Value>((curves.clone(), t))?));
    }
    Ok(seq.keys.get(&rk).and_then(|keys| sample_keys(keys, t)))
}

/// Evaluates and blends `Animator.RootMotion` and `Animator.RootMotionWeight`
/// for one rig's active tracks when at least one track carries a root-level
/// `HumanoidRootPart` channel.
fn update_rig_root_motion(lua: &Lua, list: &[Ref], scale: f32) -> mlua::Result<()> {
    let mut by_owner: Vec<(Ref, Vec<(i64, Xform, f64)>)> = Vec::new();
    for &r in list {
        let (owner, seq, rank_v, weight, prev_time, curr_time, cached) = {
            let t = tracks(lua);
            let Some(st) = t.all.get(&r) else { continue };
            let Some((seq, prev, now)) = st.pose_source().filter(|(s, _, _)| s.has_root_motion) else { continue };
            if st.weight < MIN_BLEND_WEIGHT {
                continue;
            }
            (st.owner, seq.clone(), rank(&st.priority), st.weight, prev, now, st.rm_cache)
        };
        let mut cache = match cached {
            Some(c) => c,
            None => {
                let start = sample_root_channel(lua, &seq, 0.0)?.unwrap_or_else(super::anim_ik::ident);
                let end = sample_root_channel(lua, &seq, seq.length)?.unwrap_or(start);
                RootMotionCache { start, end, last_time: 0.0, last_cf: start }
            }
        };
        let prev_cf = if (prev_time - cache.last_time).abs() <= 1e-5 {
            cache.last_cf
        } else {
            sample_root_channel(lua, &seq, prev_time)?.unwrap_or_else(super::anim_ik::ident)
        };
        let mut p_prev = prev_cf.pos;
        let mut q_prev = Quat::from_mat3(&prev_cf.rot).normalize();
        if seq.length > 0.0 && (curr_time - prev_time).abs() > seq.length * 0.5 {
            let q_start = Quat::from_mat3(&cache.start.rot).normalize();
            let q_end = Quat::from_mat3(&cache.end.rot).normalize();
            if prev_time > curr_time {
                p_prev += cache.start.pos - cache.end.pos;
                q_prev = (q_start * q_end.conjugate() * q_prev).normalize();
            } else {
                p_prev += cache.end.pos - cache.start.pos;
                q_prev = (q_end * q_start.conjugate() * q_prev).normalize();
            }
        }
        let curr_cf = sample_root_channel(lua, &seq, curr_time)?.unwrap_or_else(super::anim_ik::ident);
        cache.last_time = curr_time;
        cache.last_cf = curr_cf;
        if let Some(st) = tracks(lua).all.get_mut(&r) {
            st.rm_cache = Some(cache);
        }
        let q_curr = Quat::from_mat3(&curr_cf.rot).normalize();
        let q_inv = q_prev.conjugate();
        let delta_pos = q_inv * (curr_cf.pos - p_prev);
        let delta_rot = (q_inv * q_curr).normalize();
        let delta = Xform { pos: delta_pos, rot: Mat3::from_quat(delta_rot) };
        if let Some((_, samples)) = by_owner.iter_mut().find(|(o, _)| *o == owner) {
            samples.push((rank_v, delta, weight));
        } else {
            by_owner.push((owner, vec![(rank_v, delta, weight)]));
        }
    }
    if by_owner.is_empty() {
        return Ok(());
    }
    let mut t = tracks(lua);
    for (owner, mut samples) in by_owner {
        if let Some((mut delta, used)) = blend_with_weight::<false>(&mut samples) {
            if used > 0.0 {
                delta.pos *= scale;
                t.root_motion.insert(owner, (delta, used as f32));
            }
        }
    }
    Ok(())
}

fn evaluate_native_with(
    joints: &[BoundJoint],
    tracks: &[NativePoseTrack<'_>],
    legacy: bool,
    contributions: &mut Vec<(i64, Xform, f64)>,
) -> Vec<(Ref, Xform)> {
    let mut pose = Vec::with_capacity(joints.len());
    for joint in joints {
        contributions.clear();
        let sample = |track: &NativePoseTrack| {
            let binding = joint.binding(track.retargeter);
            binding.evaluate(|name| {
                let cf = binding.sample(name, track.keys).and_then(|k| sample_keys(k, track.time));
                Ok::<_, std::convert::Infallible>(cf)
            })
        };
        for (track, value) in composed(tracks, |t| t.composition, sample, Composition::pose) {
            if let Ok(Some(cf)) = value {
                contributions.push((track.rank, cf, track.weight));
            }
        }
        if let Some(cf) = blend(contributions, legacy) {
            pose.push((joint.instance, cf));
        }
    }
    pose
}

// Animation slots are stepped again after an Aurora correction. Only
// store clock state, not Lua userdata or the shared decoded sequence.
#[derive(Clone, Debug)]
pub(crate) struct TrackClock {
    id: Ref,
    generation: u64,
    external_edit: u32,
    time: f64,
    speed: f64,
    weight: f64,
    target: f64,
    fade: f64,
    fade_start: f64,
    fade_elapsed: f64,
    zero_weight_steps: u8,
    playing: bool,
    root_motion: Option<Box<RootMotionCache>>,
    graph: Option<anim_graph::GraphClock>,
}

pub fn capture_clocks(lua: &Lua, snap: &mut crate::prediction::FrameSnapshot) {
    let Some(t) = lua.app_data_ref::<Tracks>() else { return };
    for &id in &t.order {
        let Some(s) = t.all.get(&id) else { continue };
        if !s.active || s.seq.is_none()
            || !(snap.instances.contains_key(&s.owner) || snap.instances.contains_key(&s.rig))
        {
            continue;
        }
        snap.animation.push(TrackClock {
            id,
            generation: s.play_gen,
            external_edit: s.external_edit,
            time: s.time,
            speed: s.speed,
            weight: s.weight,
            target: s.target,
            fade: s.fade,
            fade_start: s.fade_start,
            fade_elapsed: s.fade_elapsed,
            zero_weight_steps: s.zero_weight_steps,
            playing: s.playing,
            root_motion: s.rm_cache.map(Box::new),
            graph: s.graph.as_ref().map(|n| n.clock()),
        });
    }
}

/// Studio 0.750 restores speed, weight and fade before
/// stepping the slot again. Keep newer playback generations, stops and
/// edits from outside the two fixed binds, which replay cannot reproduce.
pub fn rewind_clocks(lua: &Lua, snap: &crate::prediction::FrameSnapshot) {
    let mut t = tracks(lua);
    let mut replay = FxHashSet::default();
    for clock in &snap.animation {
        let Some(s) = t.all.get_mut(&clock.id) else { continue };
        if !s.active || s.play_gen != clock.generation || s.playing != clock.playing
            || s.external_edit != clock.external_edit
        {
            continue;
        }
        s.time = clock.time;
        // step_track sets prev_time from time before sampling root motion.
        // Its prior value is never needed across a replay boundary.
        s.speed = clock.speed;
        s.weight = clock.weight;
        s.target = clock.target;
        s.fade = clock.fade;
        s.fade_start = clock.fade_start;
        s.fade_elapsed = clock.fade_elapsed;
        s.zero_weight_steps = clock.zero_weight_steps;
        s.rm_cache = clock.root_motion.as_deref().copied();
        if let (Some(node), Some(saved)) = (&mut s.graph, &clock.graph) {
            node.rewind(saved);
        }
        replay.insert(clock.id);
    }
    t.replay = Some(replay);
}

pub fn end_replay(lua: &Lua) {
    if let Some(mut t) = lua.app_data_mut::<Tracks>() {
        t.replay = None;
    }
}

/// The Animator step over every track, then each animated rig's joints.
pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    step_filtered(lua, None, dt)
}

/// Animator:StepAnimations(dt): steps only this Animator's tracks and poses its rig.
pub fn step_animator(lua: &Lua, animator: Ref, dt: f64) -> mlua::Result<()> {
    // Edit plugins can step an Animator without any intervening global
    // steps. Give each invocation one clip-loading budget. During Play
    // all Animators still draw from the same global frame allowance.
    if world(lua)?.mode == RunMode::Edit {
        tracks(lua).load_ms = 0.0;
    }
    step_filtered(lua, Some(animator), dt)
}

/// Whether `r` is inside the Workspace or a WorldModel.
fn under_world_root(d: &rustudio_core::doc::Document, r: Ref) -> bool {
    let mut cur = d.dom.get_by_ref(r).map_or_else(Ref::none, |i| i.parent());
    while let Some(i) = d.dom.get_by_ref(cur) {
        if matches!(i.class.as_str(), "Workspace" | "WorldModel") {
            return true;
        }
        cur = i.parent();
    }
    false
}

/// Whether `rig` holds a joint an Animator poses (a Motor6D or another
/// JointInstance, a Bone, an AnimationConstraint).
fn has_joint(d: &rustudio_core::doc::Document, rig: Ref) -> bool {
    d.dom.descendants_of(rig).any(|i| {
        matches!(i.class.as_str(), "Bone" | "AnimationConstraint") || rustudio_core::doc::is_a(i.class.as_str(), "JointInstance")
    })
}

fn step_filtered(lua: &Lua, only_owner: Option<Ref>, dt: f64) -> mlua::Result<()> {
    let _animator = rustudio_core::bench::scope("animator");
    let advance = rustudio_core::bench::scope("anim_tracks_advance");
    let (mut order, mut by_rig, mut track_vecs, mut rig_at, mut pose_tracks, mut rigs, mut history) = {
        let mut t = tracks(lua);
        if only_owner.is_none() && t.replay.as_ref().is_some_and(FxHashSet::is_empty) {
            return Ok(());
        }
        if only_owner.is_none() && t.replay.is_none() {
            t.steps += 1;
            if t.steps % 120 == 0 {
                // Tracks the collector freed (inactive and unreferenced).
                let alive: Vec<Ref> = {
                    let w = world(lua)?;
                    let d = w.d();
                    t.order.iter().copied().filter(|r| t.all.get(r).is_some_and(|s| s.active) || d.dom.get_by_ref(*r).is_some()).collect()
                };
                if alive.len() != t.all.len() {
                    let alive_set: FxHashSet<Ref> = alive.iter().copied().collect();
                    t.all.retain(|r, _| alive_set.contains(r));
                }
                t.order = alive;
            }
        }
        if dt > 0.0 {
            match only_owner {
                Some(owner) => {
                    t.root_motion.remove(&owner);
                }
                None if t.replay.is_some() => {
                    let Tracks { replay, all, root_motion, .. } = &mut *t;
                    for r in replay.iter().flatten() {
                        if let Some(s) = all.get(r) {
                            root_motion.remove(&s.owner);
                        }
                    }
                }
                None => t.root_motion.clear(),
            }
        }
        if t.order.is_empty() && t.animated.is_empty() {
            return Ok(());
        }
        let mut order = std::mem::take(&mut t.scratch_order);
        order.clear();
        match only_owner {
            Some(owner) => order.extend(t.order.iter().copied().filter(|r| t.all.get(r).is_some_and(|s| s.owner == owner))),
            None if t.replay.is_some() => {
                let replay = t.replay.as_ref().unwrap();
                order.extend(t.order.iter().copied().filter(|r| replay.contains(r)));
            }
            None => order.extend_from_slice(&t.order),
        }
        let mut by_rig = std::mem::take(&mut t.scratch_by_rig);
        by_rig.clear();
        let track_vecs = std::mem::take(&mut t.scratch_track_vecs);
        let mut rig_at = std::mem::take(&mut t.scratch_rig_at);
        rig_at.clear();
        let mut pose_tracks = std::mem::take(&mut t.scratch_pose_tracks);
        pose_tracks.clear();
        let mut rigs = std::mem::take(&mut t.scratch_rigs);
        rigs.clear();
        let mut history = std::mem::take(&mut t.scratch_history);
        history.clear();
        (order, by_rig, track_vecs, rig_at, pose_tracks, rigs, history)
    };
    // The engine steps an Animator only inside a world (the Workspace or a
    // WorldModel): one in ReplicatedStorage or out of the DataModel holds its
    // tracks where Play left them (REE tools/parity/expected/animation_stepping.txt).
    // Animator:StepAnimations steps its own wherever it is.
    let mut in_world: rustc_hash::FxHashMap<Ref, bool> = Default::default();
    // rig → tracks posing it, in step order.
    for &r in &order {
        if only_owner.is_none() {
            let (owner, rig) = tracks(lua).all.get(&r).map_or((Ref::none(), Ref::none()), |s| (s.owner, s.rig));
            let stepped = match in_world.get(&owner) {
                Some(&on) => on,
                None => {
                    // (nor one whose rig has no joint to pose: its tracks
                    // stay at 0 with no weight, REE animation_stepping
                    // "workspace no joints ... moved false ... weight 0")
                    let on = owner.is_none() || {
                        let w = world(lua)?;
                        let d = w.d();
                        if !under_world_root(d, owner) {
                            false
                        } else if rig.is_none() {
                            true
                        } else {
                            let mut t = tracks(lua);
                            if t.animated.get(&rig).is_some_and(|b| !b.joints.is_empty()) {
                                true
                            } else {
                                if t.rig_has_joint_doc_id != d.id || t.rig_has_joint_tree_rev != d.tree_revision {
                                    t.rig_has_joint.clear();
                                    t.rig_has_joint_doc_id = d.id;
                                    t.rig_has_joint_tree_rev = d.tree_revision;
                                }
                                *t.rig_has_joint.entry(rig).or_insert_with(|| has_joint(d, rig))
                            }
                        }
                    };
                    in_world.insert(owner, on);
                    on
                }
            };
            if !stepped {
                // (a track Stop(0) cut still lets go in a world, its rig
                // with no joint to pose: REE animation_stepping "workspace
                // no joints after stop false"; "outside ... after stop true")
                let cut = tracks(lua).all.get(&r).is_some_and(|s| s.cut && s.active);
                if cut && world(lua).is_ok_and(|w| under_world_root(w.d(), owner)) {
                    step_track(lua, r, dt)?;
                    continue;
                }
                // (its clip still comes while the Animator is in the
                // DataModel: REE animation_stepping "replicated storage
                // length 4.30000019 moved false")
                let waits = tracks(lua).all.get(&r).is_some_and(|s| s.pending.is_some());
                if waits && world(lua).is_ok_and(|w| w.d().is_ancestor(w.d().dom.root_ref(), owner)) {
                    take_arrival(lua, r)?;
                }
                continue;
            }
        }
        if let Some(rig) = step_track(lua, r, dt)? {
            match rig_at.get(&rig) {
                Some(&i) => by_rig[i].1.push(r),
                None => {
                    rig_at.insert(rig, by_rig.len());
                    let mut v = track_vecs.pop().unwrap_or_default();
                    v.clear();
                    v.push(r);
                    by_rig.push((rig, v));
                }
            }
        }
    }
    drop(advance);
    let _pose = rustudio_core::bench::scope("anim_tracks_pose");
    let dirty = if by_rig.is_empty() {
        FxHashSet::default()
    } else {
        dirty_bindings(lua)?
    };
    if !dirty.is_empty() {
        let mut t = tracks(lua);
        t.char_rigs.retain(|r, _| !dirty.contains(r));
        t.retain_retargeters(|r| !dirty.contains(&r));
    }
    let (retarget, legacy) = if by_rig.is_empty() { (false, false) } else { animation_settings(lua)? };
    rigs.reserve(by_rig.len());
    #[cfg(target_arch = "wasm32")]
    let (cam_pos, step_num) = if only_owner.is_none() {
        (camera_pos(), tracks(lua).steps)
    } else {
        (None, 0)
    };
    for (rig, list) in &mut by_rig {
        let cached = {
            let t = tracks(lua);
            t.animated.get(rig).map(|b| (b.joints.clone(), b.face_controls.clone(), b.root_part))
        };
        let (joints, face_controls, root_part) = match cached {
            Some(c) if !dirty.contains(rig) => c,
            previous => {
                let bindings = joints_of(lua, *rig)?;
                let out = (bindings.joints.clone(), bindings.face_controls.clone(), bindings.root_part);
                let mut state = tracks(lua);
                state.animated.insert(*rig, bindings);
                if previous.is_none() {
                    state.animated_order.push(*rig);
                }
                out
            }
        };
        #[cfg(target_arch = "wasm32")]
        {
            if let (Some(cam), Some(rp)) = (cam_pos, root_part) {
                let already_posed = tracks(lua).posed_once.contains(rig);
                if already_posed {
                    let dist_sq = {
                        let w = world(lua)?;
                        let d = w.d();
                        let cf_key = *CFRAME_KEY.get_or_init(|| ustr("CFrame"));
                        d.dom.get_by_ref(rp).and_then(|i| match i.properties.get(&cf_key) {
                            Some(Variant::CFrame(cf)) => {
                                let p = Vec3::new(cf.position.x, cf.position.y, cf.position.z);
                                Some(p.distance_squared(cam))
                            }
                            _ => None,
                        })
                    };
                    if let Some(d2) = dist_sq {
                        let stride: u64 = if d2 > 220.0 * 220.0 {
                            6
                        } else if d2 > 100.0 * 100.0 {
                            3
                        } else {
                            1
                        };
                        if stride > 1 {
                            use std::hash::{Hash, Hasher};
                            let mut h = rustc_hash::FxHasher::default();
                            rig.hash(&mut h);
                            if (step_num.wrapping_add(h.finish())) % stride != 0 {
                                continue;
                            }
                        }
                    }
                } else {
                    tracks(lua).posed_once.insert(*rig);
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = root_part;
        let tracks_start = pose_tracks.len();
        {
            let t = tracks(lua);
            // Studio applies one track at a time in reverse
            // activation order in legacy mode. Give each slot its own
            // rank within the priority so the per-joint mask still
            // determines which tracks consume the remaining weight.
            if legacy {
                list.sort_unstable_by_key(|r| t.all.get(r).map(|s| s.activation));
            }
            for (index, r) in list.iter().enumerate() {
                let Some(s) = t.all.get(r) else { continue };
                let priority = rank(&s.priority);
                let mut push = |seq: &Rc<Seq>, time, composition| pose_tracks.push(PoseTrack {
                    seq: seq.clone(),
                    weight: s.weight,
                    rank: if legacy { priority * list.len() as i64 + index as i64 } else { priority },
                    time,
                    retargeter: None,
                    composition,
                });
                if let Some(seq) = &s.seq {
                    if let Some(graph) = &s.graph {
                        graph.samples(seq, push);
                    } else {
                        push(seq, s.time, None);
                    }
                }
            }
        }
        let tracks_range = tracks_start..pose_tracks.len();
        if retarget {
            for track in &mut pose_tracks[tracks_range.clone()] {
                track.retargeter = retargeter_for(lua, &track.seq, *rig)?;
            }
        }
        let scale = {
            let w = world(lua)?;
            let d = w.d();
            match d.dom.get_by_ref(*rig) {
                Some(inst)
                    if inst.class == "Model"
                        || rustudio_core::doc::is_a(inst.class.as_str(), "Model") =>
                {
                    match inst.properties.get(&rustudio_core::ukey!("Scale")) {
                        Some(Variant::Float32(v)) => *v,
                        Some(Variant::Float64(v)) => *v as f32,
                        _ => 1.0,
                    }
                }
                _ => 1.0,
            }
        };
        if dt > 0.0 && pose_tracks[tracks_range.clone()].iter().any(|p| p.seq.has_root_motion) {
            update_rig_root_motion(lua, list, scale)?;
        }
        rigs.push((joints, face_controls, tracks_range, scale));
    }
    let keyframes_only = |tracks: &[PoseTrack]| tracks.iter().all(|t| t.seq.curves.is_empty());
    let native_count = rigs.iter().filter(|(_, _, range, _)| keyframes_only(&pose_tracks[range.clone()])).count();
    let mut worker_poses = if let Some(pool) = crate::rig::character_pool(native_count) {
        let mut native_tracks: Vec<NativePoseTrack<'_>> = Vec::with_capacity(pose_tracks.len());
        let mut inputs: Vec<(&[BoundJoint], std::ops::Range<usize>)> = Vec::with_capacity(native_count);
        for (joints, _, range, _) in &rigs {
            let slice = &pose_tracks[range.clone()];
            if !keyframes_only(slice) {
                continue;
            }
            let start = native_tracks.len();
            native_tracks.extend(slice.iter().map(|t| NativePoseTrack {
                keys: &t.seq.keys,
                weight: t.weight,
                rank: t.rank,
                time: t.time,
                retargeter: t.retargeter.as_deref(),
                composition: t.composition,
            }));
            inputs.push((joints.as_slice(), start..native_tracks.len()));
        }
        // The worker input contains only immutable keyframes and numeric
        // blend parameters. Lua callbacks, curves and writes stay ordered.
        use rapier3d::rayon::prelude::*;
        let _worker = rustudio_core::bench::scope("anim_keyframes_parallel");
        let native_tracks_ref = native_tracks.as_slice();
        let poses = pool.install(|| {
            inputs
                .into_par_iter()
                .map_init(Vec::new, |contributions, (joints, range)| {
                    evaluate_native_with(joints, &native_tracks_ref[range], legacy, contributions)
                })
                .collect::<Vec<_>>()
        });
        Some(poses.into_iter())
    } else {
        None
    };
    if native_count == rigs.len() && worker_poses.is_some() {
        history.clear();
        {
            let mut w = world(lua)?;
            let d = w.dm();
            let key = *TRANSFORM_KEY.get_or_init(|| rbx_dom_weak::ustr("Transform"));
            for (poses, (_, _, _, scale)) in worker_poses.take().unwrap().zip(&rigs) {
                write_transforms_into_doc(d, key, poses, *scale, &mut history);
            }
        }
        if !history.is_empty() && dt > 0.0 {
            let mut t = tracks(lua);
            for (m, prev, curr) in history.drain(..) {
                t.prev_transforms.insert(m, (prev, curr, dt));
            }
        } else {
            history.clear();
        }
        for (_, face_controls, range, _) in &rigs {
            if !face_controls.is_empty() {
                write_facs(lua, face_controls, &pose_tracks[range.clone()])?;
            }
        }
    } else {
        let mut contributions = Vec::new();
        let mut pose = Vec::new();
        for (joints, face_controls, range, scale) in &rigs {
            let track_slice = &pose_tracks[range.clone()];
            let native = keyframes_only(track_slice);
            if let Some(worker) = worker_poses.as_mut().filter(|_| native) {
                write_transforms_with(lua, dt, worker.next().expect("keyframe pose in rig order"), *scale, &mut history)?;
                if !face_controls.is_empty() {
                    write_facs(lua, face_controls, track_slice)?;
                }
                continue;
            }
            for joint in joints.iter() {
                contributions.clear();
                let sample = |track: &PoseTrack| -> mlua::Result<Option<Xform>> {
                    let binding = joint.binding(track.retargeter.as_deref());
                    binding.evaluate(|name| {
                        if let Some(curves) = binding.sample(name, &track.seq.curves) {
                            let f: Function = lua.globals().get("__rs_anim_sample")?;
                            Ok(xform_of(&f.call::<Value>((curves.clone(), track.time))?))
                        } else {
                            Ok(binding.sample(name, &track.seq.keys).and_then(|keys| sample_keys(keys, track.time)))
                        }
                    })
                };
                for (track, value) in composed(track_slice, |t| t.composition, sample, Composition::pose) {
                    if let Some(cf) = value? {
                        contributions.push((track.rank, cf, track.weight));
                    }
                }
                if let Some(cf) = blend(&mut contributions, legacy) {
                    if native {
                        pose.push((joint.instance, cf));
                    } else {
                        write_transforms_with(lua, dt, [(joint.instance, cf)], *scale, &mut history)?;
                    }
                }
            }
            if native {
                write_transforms_with(lua, dt, pose.drain(..), *scale, &mut history)?;
            }
            if !face_controls.is_empty() {
                write_facs(lua, face_controls, track_slice)?;
            }
        }
    }
    // Drop cached rig bindings once no active tracks remain (smooth fade-outs
    // already wrote Identity on the frame weight reached 0; Stop(0) keeps the
    // last pose in Studio, so we do not force-reset Transforms here).
    let mut t = tracks(lua);
    if only_owner.is_none() && t.replay.is_none() {
        let mut anim_order = std::mem::take(&mut t.animated_order);
        anim_order.retain(|r| {
            if rig_at.contains_key(r) {
                return true;
            }
            t.animated.remove(r);
            t.char_rigs.remove(r);
            t.retain_retargeters(|rig| rig != *r);
            #[cfg(target_arch = "wasm32")]
            t.posed_once.remove(r);
            false
        });
        t.animated_order = anim_order;
        // The Animator holds playing and fading tracks only: a released one is
        // the collector's once no script holds it.
        for st in t.all.values_mut() {
            if !st.active && !matches!(st.me, Value::Nil) {
                st.me = Value::Nil;
            }
        }
    }
    // Return scratch storage to `Tracks` (dropping any `Rc` references first).
    rigs.clear();
    pose_tracks.clear();
    for (_, mut v) in by_rig.drain(..) {
        v.clear();
        if track_vecs.len() < 512 && v.capacity() <= 64 {
            track_vecs.push(v);
        }
    }
    rig_at.clear();
    order.clear();
    history.clear();
    t.scratch_order = order;
    t.scratch_by_rig = by_rig;
    t.scratch_track_vecs = track_vecs;
    t.scratch_rig_at = rig_at;
    t.scratch_pose_tracks = pose_tracks;
    t.scratch_rigs = rigs;
    t.scratch_history = history;
    Ok(())
}

// ------------------------------------------------------------ replication

/// One active (playing or fading) track, for Animator replication
/// (crate::anim_replicate). Read-only view of the native state.
pub struct TrackRep {
    pub track: Ref,
    pub playable_graph: bool,
    pub owner: Ref,
    pub anim: Option<Ref>,
    pub playing: bool,
    pub speed: f64,
    pub target: f64,
    pub fade: f64,
    pub time: f64,
    pub looped: bool,
    /// The AnimationPriority's enum value (Idle 0 … Action4 5, Core 1000),
    /// as Animator replication carries it.
    pub priority: u32,
    pub play_gen: u64,
    pub plays: u64,
    pub mirrored: bool,
    pub origin_player: Option<Ref>,
}

/// The active tracks, in load order.
pub fn replicated_state(lua: &Lua) -> Vec<TrackRep> {
    let t = tracks(lua);
    t.order
        .iter()
        .filter_map(|r| t.all.get(r).map(|s| (*r, s)))
        .filter(|(_, s)| s.active)
        .map(|(r, s)| TrackRep {
            track: r,
            playable_graph: s.graph.is_some(),
            owner: s.owner,
            anim: opt_inst(&s.anim),
            playing: s.playing,
            speed: s.speed,
            target: s.target,
            fade: s.fade,
            time: s.time,
            looped: s.looped,
            priority: match &s.priority {
                Value::UserData(u) => u.borrow::<LEnumItem>().map(|e| e.value as u32).unwrap_or(1000),
                _ => 1000,
            },
            play_gen: s.play_gen,
            plays: s.plays,
            mirrored: s.mirrored,
            origin_player: s.origin_player,
        })
        .collect()
}

/// A replicated copy told to stop (anim_replicate): it stops as a script's
/// Stop does, and one another sender track already stopped fires Stopped
/// again (REE src/animation/mod.rs receive: two stopped in one frame fire it
/// twice on each client).
pub fn copy_stop(lua: &Lua, track: &Value, fade: f64) -> mlua::Result<()> {
    let Some(r) = me_ref(track) else { return Ok(()) };
    if tracks(lua).all.get(&r).is_some_and(|s| s.playing) {
        stop(lua, (track.clone(), Some(fade)))
    } else {
        fire(lua, r, "Stopped", vec![])
    }
}

/// Whether a track is playing.
pub fn is_playing(lua: &Lua, track: &Value) -> bool {
    me_ref(track).is_some_and(|r| tracks(lua).all.get(&r).is_some_and(|s| s.playing))
}

/// Marks a track created by anim_replicate::sync so it is never echoed back.
pub fn mark_mirrored(lua: &Lua, track: &Value) {
    if let Some(r) = me_ref(track) {
        if let Some(st) = tracks(lua).all.get_mut(&r) {
            st.mirrored = true;
        }
    }
}

/// Normalizes an animation asset id to its trailing numeric id when present so
/// `http://www.roblox.com/asset/?id=...` and `rbxassetid://...` compare equal.
pub fn anim_id_key(id: &str) -> &str {
    let trimmed = id.trim();
    let prefix = trimmed.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &trimmed[prefix.len()..];
    if !digits.is_empty() { digits } else { trimmed }
}

/// Whether `animator` already has a non-mirrored track (loaded or playing) for
/// `asset_id`. Used under Server Authority so client-predicted tracks (such as
/// `humanoidAnimateSAuth`) are not duplicated while server-only tracks (such as
/// carry/emote animations played solely on the server) still mirror to the
/// owning client.
pub fn has_local_track(lua: &Lua, animator: Ref, asset_id: &str) -> bool {
    let want = anim_id_key(asset_id);
    if want.is_empty() {
        return false;
    }
    let anim_refs: Vec<Ref> = {
        let t = tracks(lua);
        t.all
            .values()
            .filter(|s| s.owner == animator && !s.mirrored)
            .filter_map(|s| opt_inst(&s.anim))
            .collect()
    };
    if anim_refs.is_empty() {
        return false;
    }
    let Ok(w) = crate::runtime::world(lua) else { return false };
    anim_refs.into_iter().any(|a| {
        rustudio_render::scene::content_string(w.d().prop(a, "AnimationId"))
            .is_some_and(|id| anim_id_key(&id) == want)
    })
}

pub(crate) fn graph_snapshot(lua: &Lua, r: Ref, id: &str, now: f64) -> GraphParams {
    tracks(lua).all.get_mut(&r)
        .and_then(|st| st.graph.as_mut())
        .filter(|node| node.graph_id == id)
        .map(|node| node.updates.snapshot(now))
        .unwrap_or_default()
}

/// Only mirrored tracks of the matching graph can consume these overrides.
/// Defer the latest snapshot until the asset's authored keys are available.
pub(crate) fn receive_graph(
    lua: &Lua, me: &Value, id: &str, snapshot: &GraphParams, previous: Option<&GraphParams>,
) -> mlua::Result<()> {
    let Some(r) = me_ref(me) else { return Ok(()) };
    let defaults: Table = {
        let mut state = tracks(lua);
        let Some(st) = state.all.get_mut(&r).filter(|st| st.mirrored) else { return Ok(()) };
        if st.pending.as_deref() == Some(id) {
            st.pending_graph = snapshot.clone();
            return Ok(());
        }
        if !st.graph.as_ref().is_some_and(|node| node.graph_id == id) {
            return Ok(());
        }
        let Some(graph) = st.seq.as_ref().and_then(|s| s.graph.as_ref()) else { return Ok(()) };
        graph.raw_get("defaults")?
    };
    let Value::UserData(track) = me else { return Ok(()) };
    for (name, value) in snapshot.entries() {
        if previous.and_then(|p| p.get(name)) == Some(*value) {
            continue;
        }
        if let Some(v) = value.with_default(&defaults.raw_get(name.as_str())?) {
            mlua::ObjectLike::call_method::<()>(track, "SetParameter", (name.as_str(), v))?;
        }
    }
    Ok(())
}

/// Marks a server-side track mirrored from a client's character Animator so
/// `publish` forwards it to every other client without echoing back to `player`.
pub fn mark_mirrored_from_client(lua: &Lua, track: &Value, player: Ref) {
    if let Some(r) = me_ref(track) {
        if let Some(st) = tracks(lua).all.get_mut(&r) {
            st.mirrored = true;
            st.origin_player = Some(player);
        }
    }
}

// ------------------------------------------------------------------ API

fn me_ref(v: &Value) -> Option<Ref> {
    opt_inst(v)
}

fn new_track(lua: &Lua, (me, anim, owner, rig, id): (Value, Value, Value, Value, String)) -> mlua::Result<()> {
    let Some(r) = me_ref(&me) else { return Ok(()) };
    let (seq, pending) = load(lua, &id)?;
    let core = LEnumItem::from_name("AnimationPriority", "Core")
        .map(|e| crate::ltypes::enum_value(lua, e))
        .transpose()?
        .unwrap_or(Value::Nil);
    let id_for_dedup = id.clone();
    let st = Track {
        me: Value::Nil,
        anim,
        owner: me_ref(&owner).unwrap_or_else(Ref::none),
        rig: me_ref(&rig).unwrap_or_else(Ref::none),
        looped: seq.as_ref().is_some_and(|s| s.looped),
        priority: seq.as_ref().map(|s| s.priority.clone()).unwrap_or(core),
        graph: seq.as_deref().and_then(|s| GraphPlayback::new(s, &id)),
        seq,
        pending: pending.then_some(id),
        resolve_parameters: None,
        pending_graph: GraphParams::default(),
        playing: false,
        active: false,
        ended: false,
        end_pending: false,
        start_at_end: false,
        zero_weight_steps: 0,
        speed: 1.0,
        weight: 0.0,
        target: 0.0,
        fade: 0.1,
        fade_start: 0.0,
        fade_elapsed: 0.0,
        time: 0.0,
        prev_time: 0.0,
        rm_cache: None,
        looped_set: false,
        priority_set: false,
        cut: false,
        activation: 0,
        play_gen: 0,
        plays: 0,
        played: None,
        external_edit: 0,
        mirrored: false,
        origin_player: None,
    };
    let owner_ref = st.owner;
    let mut t = tracks(lua);
    t.all.insert(r, st);
    t.order.push(r);
    drop(t);
    // If a predicted client Animator just loaded a local track for an asset
    // that the server had already mirrored before the client caught up, drop
    // the mirrored copy so the Animator keeps a single set of tracks.
    let predicted_client = crate::runtime::world(lua).is_ok_and(|w| {
        w.side == crate::runtime::Side::Client
            && w.authority.server
            && w.predicted.on.contains(&owner_ref)
    });
    if predicted_client && !id_for_dedup.is_empty() {
        crate::anim_replicate::drop_mirrored_for(lua, owner_ref, &id_for_dedup);
    }
    Ok(())
}

/// Play: false when the Animator's track limit refuses it (the caller warns).
fn play(lua: &Lua, (me, fade, weight, speed): (Value, Option<f64>, Option<f64>, Option<f64>)) -> mlua::Result<(bool, Value, Value)> {
    let Some(r) = me_ref(&me) else { return Ok((true, Value::Nil, Value::Nil)) };
    let mut t = tracks(lua);
    let owner = match t.all.get(&r) {
        Some(st) => st.owner,
        None => return Ok((true, Value::Nil, Value::Nil)),
    };
    let count = t.all.values().filter(|s| s.active && s.owner == owner).count();
    let activating = t.all.get(&r).is_some_and(|s| !s.active);
    if activating {
        t.plays += 1;
    }
    let order = t.plays;
    t.activation_count = t.activation_count.wrapping_add(1);
    let activation = t.activation_count;
    let st = t.all.get_mut(&r).expect("track");
    let spd = speed.unwrap_or(1.0);
    // Studio restarts a playing track too; negative speed starts at Length.
    if spd < 0.0 {
        if let Some(seq) = &st.seq {
            st.time = seq.length;
            st.start_at_end = false;
        } else {
            st.time = 0.0;
            st.start_at_end = true;
        }
    } else {
        st.time = 0.0;
        st.start_at_end = false;
    }
    st.cut = false;
    if let Some(node) = &mut st.graph {
        node.seek(st.time);
    }
    st.playing = true;
    st.ended = false;
    st.end_pending = false;
    st.zero_weight_steps = 0;
    st.play_gen = st.play_gen.wrapping_add(1);
    st.plays = st.plays.wrapping_add(1);
    fade_track(st, weight.unwrap_or(1.0).max(0.0), fade.unwrap_or(0.1).max(0.0));
    if !st.active {
        // Studio's insertion checks count > the configured limit (257 slots).
        if count > 256 {
            let (anim, rig) = (st.anim.clone(), st.rig);
            drop(t);
            return Ok((false, anim, inst_value(lua, rig)?));
        }
        st.activation = activation;
        st.active = true;
        st.played = Some(order);
    }
    st.me = me.clone();
    st.speed = spd;
    drop(t);
    // AnimationPlayed fires on the Animator and on its Humanoid /
    // AnimationController.
    let parent = world(lua)?.d().dom.get_by_ref(owner).map(|i| i.parent()).unwrap_or_else(Ref::none);
    if parent.is_some() {
        fire(lua, owner, "AnimationPlayed", vec![me.clone()])?;
        fire(lua, parent, "AnimationPlayed", vec![me])?;
    }
    Ok((true, Value::Nil, Value::Nil))
}

fn stop(lua: &Lua, (me, fade): (Value, Option<f64>)) -> mlua::Result<()> {
    let Some(r) = me_ref(&me) else { return Ok(()) };
    let fire_it = {
        let mut t = tracks(lua);
        match t.all.get_mut(&r) {
            Some(st) if st.playing => {
                st.playing = false;
                st.end_pending = false;
                st.zero_weight_steps = 0;
                let fade = fade.unwrap_or(0.1);
                if fade <= 0.0 {
                    // Let go at once; WeightCurrent keeps its value .
                    st.cut = true;
                    st.target = 0.0;
                    st.fade = 0.0;
                } else {
                    fade_track(st, 0.0, fade);
                }
                true
            }
            _ => false,
        }
    };
    if fire_it {
        fire(lua, r, "Stopped", vec![])?;
    }
    Ok(())
}

fn adjust_speed(lua: &Lua, (me, speed): (Value, Option<f64>)) -> mlua::Result<()> {
    let Some(r) = me_ref(&me) else { return Ok(()) };
    if let Some(st) = tracks(lua).all.get_mut(&r) {
        let next = speed.unwrap_or(1.0);
        if st.speed != next && !crate::runtime::in_simulation() {
            st.external_edit = st.external_edit.wrapping_add(1);
        }
        st.speed = next;
    }
    Ok(())
}

fn adjust_weight(lua: &Lua, (me, weight, fade): (Value, Option<f64>, Option<f64>)) -> mlua::Result<()> {
    let Some(r) = me_ref(&me) else { return Ok(()) };
    if let Some(st) = tracks(lua).all.get_mut(&r) {
        if st.playing {
            let target = weight.unwrap_or(1.0).max(0.0);
            let fade = fade.unwrap_or(0.1).max(0.0);
            if (st.weight != target || st.target != target || st.fade != fade) && !crate::runtime::in_simulation() {
                st.external_edit = st.external_edit.wrapping_add(1);
            }
            st.zero_weight_steps = 0;
            fade_track(st, target, fade);
        }
    }
    Ok(())
}

/// AnimationTrack properties (runtime_ext reads them through `__rs_track_get`).
fn get(lua: &Lua, (me, key): (Value, String)) -> mlua::Result<Value> {
    let Some(r) = me_ref(&me) else { return Ok(Value::Nil) };
    let t = tracks(lua);
    let Some(st) = t.all.get(&r) else { return Ok(Value::Nil) };
    Ok(match key.as_str() {
        "Length" => Value::Number(st.seq.as_ref().map(|s| s.length).unwrap_or(0.0)),
        "TimePosition" => Value::Number(st.time),
        "IsPlaying" => Value::Boolean(st.playing),
        "Speed" => Value::Number(st.speed),
        "WeightCurrent" => Value::Number(st.weight),
        "WeightTarget" => Value::Number(st.target),
        "Looped" => Value::Boolean(st.looped),
        "Priority" => st.priority.clone(),
        "Animation" => st.anim.clone(),
        _ => Value::Nil,
    })
}

fn set(lua: &Lua, (me, key, value): (Value, String, Value)) -> mlua::Result<bool> {
    let Some(r) = me_ref(&me) else { return Ok(false) };
    let mut t = tracks(lua);
    let Some(st) = t.all.get_mut(&r) else { return Ok(false) };
    match key.as_str() {
        "Looped" => {
            st.looped = matches!(value, Value::Boolean(true));
            st.looped_set = true;
        }
        "Priority" => {
            st.priority = value;
            st.priority_set = true;
        }
        "TimePosition" => {
            let v = match value {
                Value::Number(n) => n,
                Value::Integer(i) => i as f64,
                Value::String(s) => s.to_str().ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0.0),
                _ => 0.0,
            };
            // In float32, as Studio stores it: a looped write wraps with the
            // clip's float length (4.3 on a 4.3 s clip reads 0, -0.3 reads 4),
            // an unlooped one clamps to it (REE tools/parity/expected/animation_writes.txt).
            st.time = match st.seq.as_ref() {
                // Preserve requested seek position while the KeyframeSequence is
                // still decoding so mirrored/replicated tracks don't reset to 0;
                // it reads back as written (REE animation_writes "set before
                // arrival ok -0.30000001192092896").
                None => v as f32 as f64,
                Some(seq) if seq.length <= 0.0 => v as f32 as f64,
                Some(seq) if st.looped => f64::from((v as f32).rem_euclid(seq.length as f32)),
                Some(seq) => f64::from((v as f32).clamp(0.0, seq.length as f32)),
            };
            st.start_at_end = false;
            if let Some(node) = &mut st.graph {
                node.seek(st.time);
            }
            st.play_gen = st.play_gen.wrapping_add(1);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// The tracks an Animator holds (playing or fading), in load order.
fn playing(lua: &Lua, owner: Value) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    let Some(o) = me_ref(&owner) else { return Ok(out) };
    let list: Vec<Ref> = {
        let t = tracks(lua);
        t.order.iter().copied().filter(|r| t.all.get(r).is_some_and(|s| s.active && s.owner == o)).collect()
    };
    for (i, r) in list.into_iter().enumerate() {
        out.raw_set(i + 1, inst_value(lua, r)?)?;
    }
    Ok(out)
}

/// A keyframe's time; `false` for a CurveAnimation, which Studio refuses.
fn keyframe_time(lua: &Lua, (me, name): (Value, String)) -> mlua::Result<Value> {
    let Some(r) = me_ref(&me) else { return Ok(Value::Nil) };
    let t = tracks(lua);
    let Some(st) = t.all.get(&r) else { return Ok(Value::Nil) };
    // (a clip not yet in has no keyframes to look up either: REE
    // animation_writes "time of keyframe before error Invalid operation")
    let Some(q) = st.seq.as_ref() else { return Ok(Value::Boolean(false)) };
    if q.curve {
        return Ok(Value::Boolean(false));
    }
    Ok(q.frames.iter().filter(|f| f.name == name && !f.lookup_t.is_nan()).map(|f| f.lookup_t).reduce(f64::min).map(Value::Number).unwrap_or(Value::Nil))
}

/// Animator:GetTrackByAnimationId: an active track of this Animator.
fn by_id(lua: &Lua, (owner, id): (Value, String)) -> mlua::Result<Value> {
    let Some(o) = me_ref(&owner) else { return Ok(Value::Nil) };
    // The Animator's active tracks, the first activated first (REE
    // tools/parity/expected/animation_members.txt: "playing"); a stopped
    // one leaves at the Animator's next step.
    let cands: Vec<(Ref, Value)> = {
        let t = tracks(lua);
        let mut found: Vec<(u64, Ref, Value)> = t
            .order
            .iter()
            .filter_map(|r| t.all.get(r).map(|s| (*r, s)))
            .filter(|(_, s)| s.owner == o && s.active)
            .map(|(r, s)| (s.played.unwrap_or(u64::MAX), r, s.anim.clone()))
            .collect();
        found.sort_by_key(|(order, _, _)| *order);
        found.into_iter().map(|(_, r, anim)| (r, anim)).collect()
    };
    for (r, anim) in cands {
        if let Some(a) = opt_inst(&anim) {
            if let Ok(Value::String(s)) = index(lua, a, "AnimationId") {
                if s.to_str()? == id.as_str() {
                    return inst_value(lua, r);
                }
            }
        }
    }
    Ok(Value::Nil)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    g.set("__rs_track_new", lua.create_function(new_track)?)?;
    g.set("__rs_anim_graph", lua.create_function(anim_graph::parameters)?)?;
    g.set("__rs_track_play", lua.create_function(play)?)?;
    g.set("__rs_track_stop", lua.create_function(stop)?)?;
    g.set("__rs_track_speed", lua.create_function(adjust_speed)?)?;
    g.set("__rs_track_weight", lua.create_function(adjust_weight)?)?;
    g.set("__rs_track_get", lua.create_function(get)?)?;
    g.set("__rs_track_set", lua.create_function(set)?)?;
    g.set("__rs_track_playing", lua.create_function(playing)?)?;
    g.set("__rs_track_keyframe_time", lua.create_function(keyframe_time)?)?;
    g.set("__rs_track_by_id", lua.create_function(by_id)?)?;
    g.set(
        "__rs_anim_forget",
        lua.create_function(|lua, id: String| {
            tracks(lua).seqs.remove(&id);
            Ok(())
        })?,
    )?;
    Ok(())
}

/// Exercise the asynchronous completion path without racing an asset worker.
/// Keep the clip in the VM cache so the next animation step resolves it.
#[cfg(test)]
pub(crate) fn defer_registered_clip(lua: &Lua, (track, id): (Value, String)) -> mlua::Result<()> {
    let mut state = tracks(lua);
    let st = state.all.get_mut(&me_ref(&track).unwrap()).unwrap();
    st.seq = None;
    st.graph = None;
    st.pending = Some(id);
    Ok(())
}

#[cfg(test)]
pub(super) fn test_clock_snapshot(lua: &Lua, animator: Value) -> mlua::Result<mlua::Function> {
    use crate::prediction::{FrameSnapshot, InstanceSnapshot};
    let mut frame = FrameSnapshot {
        frame: 0,
        instances: Default::default(),
        animation: vec![],
    };
    frame.instances.insert(
        me_ref(&animator).unwrap(),
        InstanceSnapshot {
            class: rustudio_core::ukey!("Animator"),
            props: Default::default(),
            attrs: Default::default(),
            physics: None,
        },
    );
    capture_clocks(lua, &mut frame);
    assert_eq!(frame.animation.len(), 1);
    lua.create_function(move |lua, ()| {
        rewind_clocks(lua, &frame);
        end_replay(lua);
        Ok(())
    })
}

#[cfg(test)]
#[path = "anim_legacy_blend_tests.rs"]
mod legacy_blend_tests;

#[cfg(test)]
#[path = "anim_over_tests.rs"]
mod over_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_edit_step_renews_clip_load_budget() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(rustudio_core::doc::Document::new_place(), RunMode::Edit));
        rt.bind_globals().unwrap();
        // Spend the preceding step's budget without timing a real decode.
        let budget = rustudio_core::mech::ANIM_LOAD_BUDGET_MS;
        tracks(&rt.lua).load_ms = budget;
        let chunk = rt.lua.load(r#"
            local rig = Instance.new("Model", workspace)
            local animator = Instance.new("Animator", Instance.new("AnimationController", rig))
            local seq = Instance.new("KeyframeSequence")
            Instance.new("Keyframe", seq).Time = 1
            local anim = Instance.new("Animation")
            anim.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(seq)
            local track = animator:LoadAnimation(anim)
            animator:StepAnimations(0)
            return track.Length
        "#).into_function().unwrap();
        let thread = rt.lua.create_thread(chunk).unwrap();
        security::set(&thread, security::PLUGIN_IDENT);
        assert_eq!(thread.resume::<f64>(()).unwrap(), 1.0);
        // During Play the global step still owns the shared frame budget.
        world(&rt.lua).unwrap().mode = RunMode::Play;
        tracks(&rt.lua).load_ms = budget;
        step_animator(&rt.lua, Ref::new(), 0.0).unwrap();
        assert_eq!(tracks(&rt.lua).load_ms, budget);
        rt.leave();
    }

    #[test]
    fn keyframe_search_keeps_duplicate_and_endpoint_semantics() {
        let make_key = |t, x| Key {
            t,
            cf: Xform { pos: Vec3::X * x, rot: Mat3::IDENTITY },
            rotation: Quat::IDENTITY,
            style: "Linear".into(),
            dir: "In".into(),
        };
        let keys = [
            make_key(0.0, 1.0), make_key(0.0, 2.0),
            make_key(1.0, 4.0), make_key(1.0, 6.0), make_key(2.0, 10.0),
        ];
        for (time, position) in [(0.0, 2.0), (0.5, 3.0), (1.0, 6.0), (1.5, 8.0), (3.0, 10.0)] {
            assert_eq!(sample_keys(&keys, time).unwrap().pos.x, position);
        }
    }

    #[test]
    fn replication_preserves_priority_enum_values_without_changing_blend_order() {
        let lua = Lua::new();
        // API dump: Core's value is 1000, but it blends below Idle (0).
        let priorities = [
            ("Core", 1000, -1),
            ("Idle", 0, 0),
            ("Movement", 1, 1),
            ("Action", 2, 2),
            ("Action2", 3, 3),
            ("Action3", 4, 4),
            ("Action4", 5, 5),
        ];
        for (name, wire_value, blend_rank) in priorities {
            let priority = crate::ltypes::enum_value(
                &lua,
                LEnumItem::from_name("AnimationPriority", name).expect("API enum"),
            )
            .unwrap();
            assert_eq!(rank(&priority), blend_rank, "{name} blending order");
            let r = Ref::new();
            let mut t = tracks(&lua);
            t.order.push(r);
            t.all.insert(
                r,
                Track {
                    me: Value::Nil,
                    anim: Value::Nil,
                    owner: Ref::none(),
                    rig: Ref::none(),
                    seq: None,
                    graph: None,
                    pending: None,
                    resolve_parameters: None,
                    pending_graph: GraphParams::default(),
                    playing: true,
                    active: true,
                    ended: false,
                    end_pending: false,
                    start_at_end: false,
                    zero_weight_steps: 0,
                    speed: 1.0,
                    weight: 1.0,
                    target: 1.0,
                    fade: 0.1,
                    fade_start: 1.0,
                    fade_elapsed: 0.0,
                    time: 0.0,
                    prev_time: 0.0,
                    rm_cache: None,
                    looped: false,
                    looped_set: false,
                    priority,
                    priority_set: true,
                    cut: false,
                    activation: 0,
                    play_gen: 0,
                    plays: 0,
                    played: None,
                    external_edit: 0,
                    mirrored: false,
                    origin_player: None,
                },
            );
            drop(t);
            let reps = replicated_state(&lua);
            assert_eq!(
                reps.last().unwrap().priority,
                wire_value,
                "{name} wire value"
            );
            assert_eq!(reps.len(), tracks(&lua).order.len());
        }
    }

    /// The cache hands every DataModel the same clip, and lets go of the one
    /// not used for longest when its keys are over the limit.
    #[test]
    fn the_clip_cache_shares_clips_and_stays_bounded() {
        let limit = rustudio_core::mech::ANIM_CLIP_CACHE_KEYS;
        let clip = |keys: usize| {
            let frame = |_| Frame { t: 0.0, lookup_t: 0.0, fire: true, name: String::new(), markers: Vec::new() };
            ParsedKfs {
                keys: Default::default(),
                facs: Default::default(),
                frames: Arc::new((0..keys).map(frame).collect()),
                packed: false,
                length: 0.0,
                looped: false,
                priority: None,
                rig: None,
            }
        };
        let mut cache = ClipCache::default();
        cache.put(1, clip(limit / 2));
        cache.put(2, clip(limit / 4));
        assert!(Arc::ptr_eq(&cache.get(1).unwrap().frames, &cache.get(1).unwrap().frames));
        cache.put(3, clip(limit / 2));
        assert!(cache.get(2).is_none(), "2 was used longest ago");
        assert!(cache.get(1).is_some() && cache.get(3).is_some());
        // (the same asset again takes no more room; one over the limit is not kept
        // and does not evict existing cached clips)
        cache.put(3, clip(limit / 2));
        assert_eq!((cache.clips.len(), cache.keys), (2, limit / 2 * 2));
        cache.put(4, clip(limit + 1));
        assert!(cache.get(4).is_none());
        assert_eq!((cache.clips.len(), cache.keys), (2, limit / 2 * 2));
    }

    #[test]
    fn native_kfs_parse_extracts_poses_markers_and_metadata() {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Vector3};
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let kfs = d.dom.insert(
            root,
            InstanceBuilder::new("KeyframeSequence")
                .with_property("Loop", Variant::Bool(true))
                .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
        );
        let kf0 = d.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe")
                .with_name("Start")
                .with_property("Time", Variant::Float32(0.0)),
        );
        let p_root = d.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("LowerTorso")
                .with_property("Weight", Variant::Float32(1.0))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()))),
        );
        d.dom.insert(
            p_root,
            InstanceBuilder::new("Pose")
                .with_name("UpperTorso")
                .with_property("Weight", Variant::Float32(0.0)), // zero weight skipped
        );
        let kf1 = d.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe")
                .with_name("Mid")
                .with_property("Time", Variant::Float32(0.5)),
        );
        d.dom.insert(
            kf1,
            InstanceBuilder::new("KeyframeMarker")
                .with_name("Footstep")
                .with_property("Value", Variant::String("Left".into())),
        );
        let p1 = d.dom.insert(
            kf1,
            InstanceBuilder::new("Pose")
                .with_name("LowerTorso")
                .with_property("Weight", Variant::Float32(1.0))
                .with_property("EasingStyle", Variant::Enum(Enum::from_u32(2)))
                .with_property("EasingDirection", Variant::Enum(Enum::from_u32(1)))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 2.0, 0.0), Matrix3::identity()))),
        );
        d.dom.insert(
            p1,
            InstanceBuilder::new("Pose")
                .with_name("UpperTorso")
                .with_property("Weight", Variant::Float32(1.0))
                .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(1.0, 0.0, 0.0), Matrix3::identity()))),
        );

        let parsed = parse_kfs_from_doc(&d, kfs);
        assert!(parsed.looped);
        assert_eq!(parsed.priority, Some(2));
        assert!((parsed.length - 0.5).abs() < 1e-6);
        assert_eq!(parsed.frames.len(), 2);
        assert_eq!(parsed.frames[1].name, "Mid");
        assert_eq!(parsed.frames[1].markers, vec![("Footstep".to_string(), "Left".to_string())]);
        let lt = &parsed.keys[&(ustr(""), ustr("LowerTorso"))];
        assert_eq!(lt.len(), 2);
        assert!((lt[0].cf.pos.y - 1.0).abs() < 1e-6);
        assert!((lt[1].cf.pos.y - 2.0).abs() < 1e-6);
        let ut = &parsed.keys[&(ustr("LowerTorso"), ustr("UpperTorso"))];
        assert_eq!(ut.len(), 1);
        assert!((ut[0].cf.pos.x - 1.0).abs() < 1e-6);
    }
}
