//! Assemblies a client builds for itself (a game's display models: Place A's
//! lobby crew is a server-made avatar cloned into the client's menu scene,
//! its root anchored and moved by script). Studio's client simulates those;
//! here each frame places their parts from their joints, outward from the
//! anchored part: Part1 = Part0 · C0 · Transform · C1⁻¹ (and the inverse
//! when the anchored side is Part1). Parts the server also has are left
//! alone: server physics and replication own them.
//!
//! WeldConstraint and RigidConstraint hold their parts too (one assembly in
//! Studio): a WeldConstraint uses its latched `CFrame0` offset when active
//! (falling back to the offset its parts had when first seen here), a
//! RigidConstraint Attachment0 · Attachment1⁻¹. Without them a
//! Laser Tag view model's Trim pieces, welded to its animated Body, stayed in
//! the rest pose while the Body swung through Reload.

use std::collections::VecDeque;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{Instance, Ustr};
use rustudio_core::ukey;

use rustudio_core::doc::{self, Document};
use rustudio_core::math::Xform;

/// Joint classes that hold two parts by C0 / C1.
const JOINTS: [&str; 8] = ["Motor6D", "Weld", "Motor", "ManualWeld", "Snap", "Glue", "ManualGlue", "AnimationConstraint"];
/// Rigid constraints without C0 / C1 (see the module note).
const RIGID: [&str; 2] = ["WeldConstraint", "RigidConstraint"];

fn joint_class(class: &str) -> bool {
    JOINTS.contains(&class) || RIGID.contains(&class)
}

/// Edges are linked from each endpoint, in the rig's joint order, so a
/// traversal visits only the edges incident to the part it is posing.
struct RigEdge {
    parts: [Ref; 2],
    frames: [Xform; 2],
    next: [usize; 2],
}

/// One rig's pose's working buffers (one set per thread solving rigs).
#[derive(Default)]
struct PoseBufs {
    edges: Vec<RigEdge>,
    placed: rustc_hash::FxHashSet<Ref>,
    queue: VecDeque<(Ref, Xform)>,
}

/// A rig `pose_rigs_with` poses this frame: its model (its `RigStatic`),
/// root and the root's CFrame, and whether it was kept as posed
/// (RUSTUDIO_CJ_CHECK poses those too).
struct PoseJob {
    model: Ref,
    root: Ref,
    at: Xform,
    kept: bool,
}

#[derive(Default)]
struct RigPoseScratch {
    bufs: PoseBufs,
    jobs: Vec<PoseJob>,
    /// The rigs a frame's marks reached (`rig_marks`).
    hit: Vec<Ref>,
    writes: Vec<(Ref, Xform)>,
    /// Rig limbs whose `CFrame` changed during `pose_rigs_with`, fed into
    /// `solve_rest` so client-only assemblies welded to a limb update in the
    /// same pass even when only the rig root or a joint `Transform` was marked.
    rig_written: Vec<Ref>,
    /// Per write: from a rig kept as posed (RUSTUDIO_CJ_CHECK only).
    kept: Vec<bool>,
}

/// Places a rig's unanchored parts from `at` (its root's CFrame) outward
/// through its joints: each part Part1 = Part0 · C0 · Transform · C1⁻¹ (or
/// the inverse from the Part1 side), appended to `out` in traversal order.
/// Reads the document only.
fn pose_rig(cd: &Document, st: &RigStatic, root: Ref, at: Xform, bufs: &mut PoseBufs, out: &mut Vec<(Ref, Xform)>) {
    let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
    bufs.edges.clear();
    bufs.edges.extend(st.edges.iter().map(|e| {
        let t = cd.dom.get_by_ref(e.joint).map_or(ident, |joint| joint_transform(joint, ident));
        RigEdge { parts: e.parts, frames: [compose(&e.c0, &t), e.c1], next: e.next }
    }));
    bufs.placed.clear();
    bufs.placed.insert(root);
    bufs.queue.clear();
    bufs.queue.push_back((root, at));
    while let Some((p, at)) = bufs.queue.pop_front() {
        let mut link = *st.heads.get(&p).unwrap_or(&usize::MAX);
        while link != usize::MAX {
            let edge = &bufs.edges[link / 2];
            let side = link % 2;
            link = edge.next[side];
            let other_side = 1 - side;
            let other = edge.parts[other_side];
            // Anchored parts stay anchored for the whole read-only
            // traversal, so an already tested endpoint needs no revisit.
            if !bufs.placed.insert(other) || anchored(cd, other) {
                continue;
            }
            let xf = compose(&compose(&at, &edge.frames[side]), &edge.frames[other_side].inverse());
            bufs.queue.push_back((other, xf));
            out.push((other, xf));
        }
    }
}

/// The threads rigs are posed on when a frame poses at least
/// `mech::POSE_PARALLEL_MIN_RIGS` (fewer stay on the calling thread: waking
/// workers costs more than a few rigs' poses). None on wasm32.
fn pose_pool(rigs: usize) -> Option<&'static rapier3d::rayon::ThreadPool> {
    if cfg!(target_arch = "wasm32") || rigs < rustudio_core::mech::POSE_PARALLEL_MIN_RIGS {
        return None;
    }
    static POOL: std::sync::LazyLock<Option<rapier3d::rayon::ThreadPool>> = std::sync::LazyLock::new(|| {
        // (RUSTUDIO_POSE_THREADS=1 poses on the calling thread, for comparison.)
        let want = std::env::var("RUSTUDIO_POSE_THREADS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 0);
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get().min(want.unwrap_or(rustudio_core::mech::POSE_THREADS)));
        if threads == 1 {
            return None;
        }
        rapier3d::rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("rustudio-poses-{i}"))
            .build()
            .ok()
    });
    POOL.as_ref()
}

/// A rig's offset in the LOD's frame count (`lod_skips`), from its model,
/// so rigs posed every n frames spread over those frames.
fn stagger(model: Ref) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    model.hash(&mut h);
    h.finish()
}

/// RUSTUDIO_CJ_CHECK=1: rigs kept as posed are posed anyway and every part
/// that would have moved is counted (`cj_check_moved`) and printed; the
/// kept rigs' writes are still not applied.
fn check_kept() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_CJ_CHECK").is_some())
}

#[derive(Default)]
pub struct ClientJoints {
    doc_id: u64,
    /// The client-only joints under Workspace, kept up to date from the
    /// document's journal (a full scan of Place B's 116k instances on every
    /// tree change was 3 ms a frame).
    joints: HashSet<Ref>,
    /// Root parts of animated rigs (a Humanoid's HumanoidRootPart, an
    /// AnimationController model's PrimaryPart or `joints_root`) the server owns, found
    /// every 60 frames.
    rigs: Vec<Ref>,
    frame: u64,
    /// WeldConstraint → (Part0, Part1, Part0⁻¹ · Part1 when first seen).
    welds: HashMap<Ref, (Ref, Ref, Xform)>,
    /// Each posed rig's model → its joints (descendant order), kept until
    /// a tree change inside the model; and each listed joint → its model.
    /// (Walking 230 NPC models' descendants every frame was ~4 M
    /// instructions on the NPC test place.)
    rig_joints: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    joint_rig: rustc_hash::FxHashMap<Ref, Ref>,
    pose_scratch: RigPoseScratch,
    /// Rigs whose parts hold the pose `pose_rigs` last computed for them
    /// (model → root it was posed from, …): nothing it read has changed
    /// since, so posing them again would only find every part where it is. A large test place
    /// had ~1,400 rig joints re-read every frame for ~240 parts that moved.
    posed: rustc_hash::FxHashMap<Ref, Posed>,
    /// Everything a posed rig's pose was read from (its root, joints, their
    /// parts and attachments) → the (rig, pose) that read it; a journal mark
    /// on any of them poses those rigs again. An entry whose pose is no
    /// longer the rig's in `posed` is stale and skipped: dropping a rig
    /// leaves its entries (removing them walked every list it was in, long
    /// ones too: ~5 % of a large game's gameplay thread), and they are swept
    /// once they outnumber the live ones.
    read_by: rustc_hash::FxHashMap<Ref, Vec<(Ref, u64)>>,
    /// Entries in `read_by`, and how many of them are live.
    read_entries: usize,
    read_live: usize,
    last_pose: u64,
    /// Each rig's reads as its last tracked pose registered them in
    /// `read_by` (once each, in joint order), with that pose's number. A rig posed
    /// again with the same reads (most re-poses: a Transform changed, not a
    /// joint's parts) takes that number back: its entries are live again,
    /// with nothing pushed. A rig dirtied every few frames re-pushed its
    /// ~5 reads per joint each time, and the stale entries were swept
    /// over the whole map: a third of the rig posing in a large lobby.
    /// Dropped by a sweep (it removes the entries of poses not live).
    last_reads: rustc_hash::FxHashMap<Ref, (u64, Vec<Ref>)>,
    /// The Humanoids and AnimationControllers under Workspace: walked in
    /// document order when the document is new (or wholly changed), then
    /// kept from the tree changes that have one in them (`note_controller`).
    controllers: Vec<Ref>,
    controller_set: HashSet<Ref>,
    controllers_dirty: bool,
    /// A tree change had a HumanoidRootPart in it, or a PrimaryPart was
    /// written: the rigs' roots (`rig_roots`) are looked up again at the
    /// next pose instead of within 60 frames. A character whose root
    /// arrived after its Humanoid (or came back after streaming out) was
    /// left unposed until then: its limbs where the server last put them,
    /// up to 140 studs from its root for as long as a second after a
    /// respawn [measured: limb vs joint after the client's solve, three
    /// 90 s runs in a networked game].
    roots_dirty: bool,
    /// Per rig: whether its reads are tracked (`posed`), and how often it was
    /// dirty again by its next pose. A rig animating every frame (a test place's
    /// NPCs) gains nothing from tracking and pays for it; after a few dirty
    /// poses in a row it is posed untracked (every frame, as before) for a
    /// while, then tried again.
    tracks: rustc_hash::FxHashMap<Ref, RigTrack>,
    /// The camera the animation LOD measures distances and screen coverage
    /// from (`set_view`).
    view: Option<LodView>,
    /// Which LOD applies to the rigs posed here (`set_lod`).
    lod: Lod,
    /// The rig this peer simulates itself (`set_own_root`): never skipped.
    own_root: Option<Ref>,
    /// Rigs currently simulated as articulated multi-body ragdolls (`Ragdoll` / `Physics` /
    /// `PlatformStanding` with disabled rig joints) whose limbs are replicated from physics
    /// rather than rigidly posed by `Motor6D`s.
    articulated_rigs: HashSet<Ref>,
    /// Set when `articulated_rigs` changes so `solve()` never early-returns before
    /// re-posing a rig that just exited ragdoll.
    articulated_dirty: bool,
    /// Rigs that have been posed at least once (so LOD never leaves a distant rig in T-pose).
    posed_once: HashSet<Ref>,
    /// Joints and parts read by `solve_rest`: when no journal mark touches any
    /// of these (and no tree mark arrives), `solve_rest` is an O(1) no-op.
    rest_reads: HashSet<Ref>,
    rest_solved: bool,
    /// `solve_rest`'s joints as everything but their Transforms left them,
    /// in the order a rebuild would list them, and the pieces they join
    /// (parts joined to each other): kept until a tree change or a write to
    /// a joint that changes which parts it joins. A part's CFrame or a
    /// joint's Transform places that piece again; a joint's C0 or C1 reads
    /// that joint's frames again and places its piece. (A game's display
    /// cars: ~430 client joints, placed twice a frame because one car's
    /// wheels turned.)
    rest_static: Option<RestStatic>,
    /// Each rig's joints the same way (model → them), and what each rig's
    /// were read from → (model, how a mark on it matters). Animated rigs
    /// change only their Transforms: posing one read every joint's parts,
    /// C0 and C1 again (~600 joints a frame in a busy lobby).
    rig_static: rustc_hash::FxHashMap<Ref, RigStatic>,
    static_by: rustc_hash::FxHashMap<Ref, Vec<(Ref, StaticRead)>>,
}

/// A joint's members a pose reads afresh (`joint_transform`), or doesn't
/// read: a write to any other one can change its parts or frames.
fn posed_member(key: Ustr) -> bool {
    key == ukey!("Transform") || key == ukey!("CurrentAngle") || key == ukey!("DesiredAngle") || key == ukey!("MaxVelocity")
}

/// How a mark on something a `RigStatic` read matters: any write (an
/// attachment or a Bone between it and its part), any write but a pose
/// (`posed_member`) to a joint, or only a tree change (a part: its CFrame
/// isn't read, only its being there).
#[derive(Clone, Copy, PartialEq, Debug)]
enum StaticRead {
    Any,
    Joint,
    Part,
}

struct StaticEdge {
    joint: Ref,
    parts: [Ref; 2],
    c0: Xform,
    c1: Xform,
    next: [usize; 2],
}

/// A rig's joints without their Transforms (`pose_rigs_with`): its edges
/// (C0 and C1 of each joint with parts, linked from each endpoint) and the
/// reads a tracked pose registers, built from `root` in joint order exactly
/// as a pose reading everything would.
struct RigStatic {
    root: Ref,
    joints: usize,
    edges: Vec<StaticEdge>,
    heads: rustc_hash::FxHashMap<Ref, usize>,
    /// Root first, then each joint's reads, once each.
    reads: Vec<Ref>,
    /// What it was read from (`static_by`).
    keys: Vec<(Ref, StaticRead)>,
    /// Half the largest side of the box its parts fill in the rest pose
    /// (`rest_radius`): the sphere the animation LOD measures.
    radius: f32,
}

/// `solve_rest`'s joints without their Transforms: per joint with parts,
/// (joint, Part0, Part1, C0, C1, held through attachments), in the order
/// a full re-read lists them, and each part's joints; and the pieces they
/// make: each joint's edge, each part's and edge's piece, and each piece's
/// parts in `by_part`'s order (a piece placed alone is placed as when
/// every piece is: nothing joins it to another).
struct RestStatic {
    edges: Vec<(Ref, Ref, Ref, Xform, Xform, bool)>,
    by_part: HashMap<Ref, Vec<usize>>,
    joints: usize,
    edge_of: HashMap<Ref, usize>,
    part_piece: HashMap<Ref, u32>,
    edge_piece: Vec<u32>,
    piece_parts: Vec<Vec<Ref>>,
}

#[derive(Clone, Copy)]
struct Posed {
    root: Ref,
    /// Its `read_by` entries carry this number.
    pose: u64,
    /// How many entries it has there.
    reads: usize,
}

#[derive(Default, Clone, Copy)]
struct RigTrack {
    tracked: bool,
    dirty_streak: u8,
    untracked_until: u64,
}

/// Which distance LOD poses the rigs (`ClientJoints::set_lod`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Lod {
    /// Every rig every frame (fixed-step runs, the server's rigs: Roblox's
    /// server never throttles its Animators).
    #[default]
    Off,
    /// Roblox's animation LOD for rigs simulated elsewhere (`lod_stride`).
    Roblox,
    /// A multi-window Play's unfocused background client: 1/2 within 80
    /// studs, 1/6 beyond (estimated: background windows are not watched).
    Background,
}

/// The camera an animation LOD measures from (`ClientJoints::set_view`).
#[derive(Clone, Copy, Debug)]
pub struct LodView {
    pub pos: glam::Vec3,
    /// The camera's rotation (it looks along −Z, +Y up).
    pub rot: glam::Mat3,
    /// Vertical field of view, radians.
    pub fov_y: f32,
    /// Viewport height / width.
    pub aspect_hw: f32,
}

impl LodView {
    /// Whether a sphere is in the view's frustum (its near and four side
    /// planes; nothing is too far).
    fn sees(&self, center: glam::Vec3, radius: f32) -> bool {
        let p = self.rot.transpose() * (center - self.pos);
        let (sa, ca) = (self.fov_y * 0.5).sin_cos();
        let half_x = ((self.fov_y * 0.5).tan() / self.aspect_hw.max(1e-6)).atan();
        let (sb, cb) = half_x.sin_cos();
        let planes = [
            glam::Vec3::new(0.0, -ca, -sa),
            glam::Vec3::new(0.0, ca, -sa),
            glam::Vec3::new(-cb, 0.0, -sb),
            glam::Vec3::new(cb, 0.0, -sb),
        ];
        -p.z + radius >= rustudio_core::mech::NEAR && planes.iter().all(|n| n.dot(p) >= -radius)
    }

    /// The share of the screen a sphere covers, as Roblox's animation LOD
    /// estimates it: π r² · (height / width) / ((z² − r²) · tan²(fov / 2)),
    /// z its depth along the view, at most 1 [verified: matches Roblox].
    fn coverage(&self, center: glam::Vec3, radius: f32) -> f32 {
        let z = (center - self.pos).dot(-self.rot.z_axis);
        let r2 = radius * radius;
        let tan = (self.fov_y * 0.5).tan();
        let q = (z * z - r2) * tan * tan / r2;
        if q < 1e-6 {
            return 1.0;
        }
        (self.aspect_hw * std::f32::consts::PI / q).clamp(0.0, 1.0)
    }
}

/// How many frames apart a rig simulated elsewhere is posed under Roblox's
/// animation LOD (1: every frame) [verified: matches Roblox]:
/// - Its LOD proportion is its squared distance d² from the camera against
///   the LOD distances L0 and L1 (`mech::ANIM_LOD_DISTANCE`): d² / L0²
///   inside L0, else 1 + (d² − L0²) / (L1² − L0²).
/// - In the view, the smaller of that and its screen coverage c measured
///   the same way: v = 1/c − 1 against `mech::ANIM_LOD_INVERSE_VISIBILITY`.
///   Out of the view (beyond `mech::ANIM_LOD_OUTSIDE_VIEW_DIST2`) it is 2.
/// - Clamped to 0..3, a proportion p skips ⌊(p − 1) / 2 · 8⌋ frames
///   (`mech::ANIM_LOD_MAX_FRAMES_TO_SKIP`); fewer than 2 is every frame.
/// So a character in view is posed every frame to ~350 studs on a 16:9
/// screen, every 8th at the farthest; one out of view every 4th.
/// (Roblox also biases the proportion by up to ±3 when animation runs over
/// its time budget; that adjustment is not modelled: it is 0 here.)
pub fn lod_stride(view: &LodView, center: glam::Vec3, radius: f32) -> u64 {
    use rustudio_core::mech;
    let ramp = |x: f32, [l0, l1]: [f32; 2]| if x < l0 { x / l0 } else { 1.0 + (x - l0) / (l1 - l0) };
    let [l0, l1] = mech::ANIM_LOD_DISTANCE;
    let d2 = (center - view.pos).length_squared();
    let near = ramp(d2, [l0 * l0, l1 * l1]);
    let radius = radius.max(1e-3);
    let p = if !view.sees(center, radius) {
        if d2 > mech::ANIM_LOD_OUTSIDE_VIEW_DIST2 { 2.0 } else { near }
    } else {
        let v = 1.0 / view.coverage(center, radius) - 1.0;
        near.min(ramp(v, mech::ANIM_LOD_INVERSE_VISIBILITY))
    };
    let skip = ((p.clamp(0.0, 3.0) - 1.0) * 0.5 * mech::ANIM_LOD_MAX_FRAMES_TO_SKIP) as i64;
    if skip < 2 { 1 } else { skip as u64 }
}

/// Half the largest side of the box a rig's parts fill in the rest pose:
/// placed outward from its root by C0 · C1⁻¹ alone, as Roblox's LOD takes
/// half the largest side of the model's box. (From the rest pose, not the
/// parts' CFrames: a rig's limbs can be far from its root until its first
/// pose.)
fn rest_radius(cd: &Document, st: &RigStatic) -> f32 {
    let half = |p: Ref| match cd.prop_key(p, ukey!("Size")) {
        Some(Variant::Vector3(s)) => glam::Vec3::new(s.x, s.y, s.z) * 0.5,
        _ => glam::Vec3::ZERO,
    };
    let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
    let (mut lo, mut hi) = (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN));
    let mut placed: HashSet<Ref> = HashSet::default();
    let mut queue = VecDeque::from([(st.root, ident)]);
    placed.insert(st.root);
    while let Some((p, at)) = queue.pop_front() {
        let ext = glam::Mat3::from_cols(at.rot.x_axis.abs(), at.rot.y_axis.abs(), at.rot.z_axis.abs()) * half(p);
        lo = lo.min(at.pos - ext);
        hi = hi.max(at.pos + ext);
        let mut link = *st.heads.get(&p).unwrap_or(&usize::MAX);
        while link != usize::MAX {
            let edge = &st.edges[link / 2];
            let side = link % 2;
            link = edge.next[side];
            let other = edge.parts[1 - side];
            if !placed.insert(other) {
                continue;
            }
            let frames = [edge.c0, edge.c1];
            queue.push_back((other, compose(&compose(&at, &frames[side]), &frames[1 - side].inverse())));
        }
    }
    ((hi - lo).max_element() * 0.5).max(0.0)
}

fn is_joint(cd: &Document, r: Ref) -> bool {
    cd.dom
        .get_by_ref(r)
        .is_some_and(|i| joint_class(i.class.as_str()))
}

fn compose(a: &Xform, b: &Xform) -> Xform {
    Xform {
        pos: a.apply(b.pos),
        rot: a.rot * b.rot,
    }
}

fn cframe(d: &Document, r: Ref, k: Ustr) -> Option<Xform> {
    cframe_for(d.dom.get_by_ref(r)?, k)
}

fn cframe_for(i: &Instance, k: Ustr) -> Option<Xform> {
    match i.properties.get(&k) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    }
}

fn part_ref(d: &Document, j: Ref, k: Ustr) -> Option<Ref> {
    match d.dom.get_by_ref(j)?.properties.get(&k) {
        Some(Variant::Ref(r)) if r.is_some() && d.dom.get_by_ref(*r).is_some() => Some(*r),
        _ => None,
    }
}

fn anchored(d: &Document, p: Ref) -> bool {
    matches!(d.prop_key(p, ukey!("Anchored")), Some(Variant::Bool(true)))
}

/// Resolves an Attachment or Bone (including nested Attachments/Bones) to its
/// owning BasePart and frame in that part's local space.
fn attachment_in_part(cd: &Document, a: Ref) -> Option<(Ref, Xform)> {
    rustudio_core::attachment::in_part(cd, a, true)
}

fn is_identity(xf: &Xform) -> bool {
    xf.pos.length_squared() < 1e-12 && xf.rot.abs_diff_eq(glam::Mat3::IDENTITY, 1e-6)
}

/// Joint's Transform, falling back to `CurrentAngle` (rotation around local Z)
/// for `Motor` / `Motor6D` when `Transform` is identity.
fn joint_transform(joint: &Instance, ident: Xform) -> Xform {
    let t = cframe_for(joint, ukey!("Transform")).unwrap_or(ident);
    if matches!(joint.class.as_str(), "Motor" | "Motor6D") && is_identity(&t) {
        let angle = match joint.properties.get(&ukey!("CurrentAngle")) {
            Some(Variant::Float32(v)) if v.is_finite() => *v,
            Some(Variant::Float64(v)) if v.is_finite() => *v as f32,
            _ => 0.0,
        };
        if angle != 0.0 {
            return Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::from_rotation_z(angle) };
        }
    }
    t
}

fn is_rig_or_joint_mark(m: &doc::Mark) -> bool {
    match *m {
        doc::Mark::Tree(_) => true,
        doc::Mark::Prop(_, k) => matches!(
            k.as_str(),
            "CFrame"
                | "Transform"
                | "CurrentAngle"
                | "C0"
                | "C1"
                | "CFrame0"
                | "State"
                | "Part0"
                | "Part1"
                | "Attachment0"
                | "Attachment1"
                | "Enabled"
                | "Anchored"
                | "PrimaryPart"
        ),
    }
}

impl ClientJoints {
    /// The camera the next solves measure the animation LOD from.
    pub fn set_view(&mut self, view: Option<LodView>) {
        self.view = view;
    }

    /// Which distance LOD the rigs posed here get (`Lod`).
    pub fn set_lod(&mut self, lod: Lod) {
        self.lod = lod;
    }

    /// The root of the rig this peer simulates itself (its own character),
    /// which the LOD never skips: Roblox throttles only Animators whose
    /// root another peer simulates [verified: matches Roblox].
    pub fn set_own_root(&mut self, root: Option<Ref>) {
        self.own_root = root;
    }

    /// Rigs whose limbs are driven by articulated ragdoll physics (`Ragdoll` / `Physics`)
    /// rather than rigid `Motor6D` kinematics.
    pub fn set_articulated_rigs(&mut self, rigs: impl IntoIterator<Item = Ref>) {
        let rigs: HashSet<Ref> = rigs.into_iter().collect();
        if self.articulated_rigs == rigs {
            return;
        }
        let changed: Vec<Ref> = self.articulated_rigs.symmetric_difference(&rigs).copied().collect();
        self.articulated_rigs = rigs;
        self.articulated_dirty = true;
        for m in changed {
            self.unpose(m);
        }
    }

    /// Whether this frame skips posing a rig under the LOD (`Lod`), staggered
    /// across rigs by their model. A rig is posed the first time it is seen
    /// whatever the LOD (never left in its rest pose), and in full whenever
    /// it is posed.
    fn lod_skips(&mut self, model: Ref, root: Ref, at: glam::Vec3) -> bool {
        // (wasm32 runs the Roblox LOD whatever was asked: its frames are
        // short of time.)
        let lod = if cfg!(target_arch = "wasm32") && self.lod == Lod::Off { Lod::Roblox } else { self.lod };
        let Some(view) = self.view.filter(|_| lod != Lod::Off && self.own_root != Some(root)) else {
            return false;
        };
        if self.posed_once.insert(model) {
            return false;
        }
        let stride = match lod {
            Lod::Off => 1,
            Lod::Roblox => match self.rig_static.get(&model) {
                Some(st) => lod_stride(&view, at, st.radius),
                None => 1,
            },
            Lod::Background => {
                if (at - view.pos).length_squared() > 80.0 * 80.0 { 6 } else { 2 }
            }
        };
        stride > 1 && (self.frame + stagger(model)) % stride != 0
    }

    /// Places the client-only parts of `cd` (the client's DataModel) from
    /// their joints. `c2s` maps client instances the server also has.
    pub fn solve(&mut self, cd: &mut Document, c2s: &rustudio_core::RefMap) {
        // (Read first: pose_rigs keeps its rigs' joint lists by it. Its own
        // writes are CFrames, which only matter here as tree changes.)
        let marks = cd.marks_for(doc::Reader::ClientJoints);
        // Fast path: when called a second time in the same frame (e.g.
        // `p6d_client_joints` after `p6b_lua`) and no joint/rig/CFrame/tree
        // property changed since the last solve, skip re-posing untracked rigs.
        if let doc::Marks::Some(ref list) = marks {
            if cd.id == self.doc_id
                && self.frame > 0
                && !self.controllers_dirty
                && !self.articulated_dirty
                && self.rest_solved
                && !list.iter().any(is_rig_or_joint_mark)
            {
                return;
            }
        }
        self.articulated_dirty = false;
        {
            let _s = rustudio_core::bench::scope("cj_rig_marks");
            self.note_rig_trees(cd, &marks);
            self.rig_marks(cd, &marks);
        }
        {
            let _s = rustudio_core::bench::scope("cj_pose_rigs");
            self.pose_rigs_with(cd, |root, _model| c2s.contains_key(&root));
        }
        {
            let _s = rustudio_core::bench::scope("cj_solve_rest");
            let rig_written = std::mem::take(&mut self.pose_scratch.rig_written);
            self.solve_rest(cd, c2s, marks, &rig_written);
            self.pose_scratch.rig_written = rig_written;
        }
        // What this solve wrote is its own output, not news to it: only the
        // CFrames of the parts it placed (no tree changes), all already in
        // the poses it keeps (`posed`).
        cd.discard_marks_for(doc::Reader::ClientJoints);
    }

    /// Server-side rigs that physics / NPC humanoids do not pose themselves
    /// (AnimationController rigs and anchored Humanoid rigs): places their
    /// unanchored limbs from Motor6D / AnimationConstraint Transforms so
    /// server scripts read the animated Part.CFrames just like Studio.
    pub fn solve_server_rigs(
        &mut self,
        doc: &mut Document,
        skip_models: &rustc_hash::FxHashSet<Ref>,
    ) {
        let marks = doc.marks_for(doc::Reader::ServerJoints);
        self.note_rig_trees(doc, &marks);
        self.rig_marks(doc, &marks);
        self.pose_rigs_with(doc, |_root, model| !skip_models.contains(&model));
        self.doc_id = doc.id;
        doc.discard_marks_for(doc::Reader::ServerJoints);
    }

    fn note_rig_trees(&mut self, cd: &Document, marks: &doc::Marks) {
        if self.controllers_dirty {
            return;
        }
        match marks {
            doc::Marks::Some(list) => {
                let ws = cd.workspace();
                for m in list {
                    match *m {
                        doc::Mark::Tree(t) => {
                            // (A removed subtree is read from limbo.)
                            for r in cd.subtree(t) {
                                let Some(i) = cd.instance_any(r) else { continue };
                                if is_rig_controller(i.class.as_str()) {
                                    self.note_controller(cd, ws, r);
                                }
                                // A rig's root arriving or going (`rig_roots`).
                                self.roots_dirty |= i.name == "HumanoidRootPart";
                            }
                        }
                        doc::Mark::Prop(_, key) => self.roots_dirty |= key == ukey!("PrimaryPart"),
                    }
                }
            }
            doc::Marks::All => self.controllers_dirty = true,
        }
    }

    /// A Humanoid / AnimationController a tree change reached: listed while
    /// it is under Workspace, dropped when it left. (Walking all of
    /// Workspace again for each one that streamed in was ~15 ms a time in a
    /// large streamed game [measured: a recorded drive through a busy streamed
    /// map, the client's and the server's lists].) New ones are listed last.
    fn note_controller(&mut self, cd: &Document, ws: Option<Ref>, r: Ref) {
        let inside = ws.is_some_and(|ws| {
            let mut cur = cd.dom.get_by_ref(r).map(|i| i.parent());
            while let Some(p) = cur.filter(|p| p.is_some()) {
                if p == ws {
                    return true;
                }
                cur = cd.dom.get_by_ref(p).map(|i| i.parent());
            }
            false
        });
        if inside {
            if self.controller_set.insert(r) {
                self.controllers.push(r);
                self.roots_dirty = true;
            }
        } else if self.controller_set.remove(&r) {
            self.controllers.retain(|c| *c != r);
            self.roots_dirty = true;
        }
    }

    /// Drops a posed rig: its next frame poses it again. (Its `read_by`
    /// entries go stale.)
    fn unpose(&mut self, model: Ref) {
        if let Some(p) = self.posed.remove(&model) {
            self.read_live -= p.reads;
        }
    }

    /// Whether a `read_by` entry is the rig's current pose.
    fn live(posed: &rustc_hash::FxHashMap<Ref, Posed>, (model, pose): (Ref, u64)) -> bool {
        posed.get(&model).is_some_and(|p| p.pose == pose)
    }

    fn solve_rest(&mut self, cd: &mut Document, c2s: &rustudio_core::RefMap, marks: doc::Marks, rig_written: &[Ref]) {
        let ws = cd.find_child(cd.dom.root_ref(), "Workspace");
        // Under Workspace, or under a WorldModel (a ViewportFrame's world:
        // Studio solves joints and plays animations there, not elsewhere
        // in a ViewportFrame).
        let in_world = |cd: &Document, r: Ref| {
            let mut cur = r;
            while let Some(i) = cd.dom.get_by_ref(cur) {
                if Some(cur) == ws || i.class == "WorldModel" {
                    return true;
                }
                cur = i.parent();
            }
            false
        };
        let wanted = |cd: &Document, r: Ref| !c2s.contains_key(&r) && is_joint(cd, r) && in_world(cd, r);
        let mut rest_dirty = !self.rest_solved;
        // (whether the joints' structure may have changed: `rest_static`;
        // the kept structure's pieces to place again, and the joints whose
        // frames to read again)
        let mut structure = false;
        let mut pieces: Vec<u32> = Vec::new();
        let mut reframe: Vec<Ref> = Vec::new();
        match marks {
            doc::Marks::Some(marks) if cd.id == self.doc_id => {
                for m in marks {
                    match m {
                        doc::Mark::Tree(t) => {
                            // Only invalidate `rest_static` when this tree change
                            // actually alters `self.joints` or touches a tracked
                            // joint/part/attachment in `self.rest_reads` (skipping
                            // unrelated VFX/UI/sound/non-jointed subtrees).
                            let in_dom_or_limbo = cd.instance_any(t).is_some();
                            if !in_dom_or_limbo {
                                if self.joints.contains(&t)
                                    || self.rest_reads.contains(&t)
                                    || self.joints.iter().any(|j| !cd.exists(*j))
                                {
                                    rest_dirty = true;
                                    structure = true;
                                    self.joints.retain(|j| wanted(cd, *j));
                                }
                            } else {
                                for r in cd.subtree(t) {
                                    let changed = if wanted(cd, r) {
                                        self.joints.insert(r)
                                    } else {
                                        self.joints.remove(&r)
                                    };
                                    if changed
                                        || self.rest_reads.contains(&r)
                                        || cd.class_any(r).as_deref() == Some("Attachment")
                                    {
                                        rest_dirty = true;
                                        structure = true;
                                    }
                                }
                            }
                        }
                        doc::Mark::Prop(r, key) => {
                            if structure || !self.rest_reads.contains(&r) {
                                continue;
                            }
                            // (no kept structure: `rest_reads` is empty)
                            let Some(st) = self.rest_static.as_ref() else { continue };
                            if self.joints.contains(&r) {
                                match st.edge_of.get(&r) {
                                    Some(&i) => {
                                        if !posed_member(key) {
                                            reframe.push(r);
                                        }
                                        pieces.push(st.edge_piece[i]);
                                    }
                                    // (a joint joining no two parts: only
                                    // a write that can join them matters)
                                    None if !posed_member(key) => {
                                        rest_dirty = true;
                                        structure = true;
                                    }
                                    None => {}
                                }
                            } else {
                                match st.part_piece.get(&r) {
                                    Some(&p) => pieces.push(p),
                                    None => rest_dirty = true,
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                rest_dirty = true;
                structure = true;
                self.doc_id = cd.id;
                self.joints = cd
                    .dom
                    .descendants_of(cd.dom.root_ref())
                    .filter(|i| joint_class(i.class.as_str()))
                    .map(|i| i.referent())
                    .filter(|r| wanted(cd, *r))
                    .collect();
            }
        }
        if !structure && !rig_written.is_empty() {
            if let Some(st) = self.rest_static.as_ref() {
                for &r in rig_written {
                    if !self.rest_reads.contains(&r) {
                        continue;
                    }
                    match st.part_piece.get(&r) {
                        Some(&p) => pieces.push(p),
                        None => rest_dirty = true,
                    }
                }
            }
        }
        if structure {
            self.rest_static = None;
        }
        if self.welds.len() > self.joints.len() * 2 + 64 {
            self.welds.retain(|j, _| cd.dom.get_by_ref(*j).is_some());
        }
        if self.joints.is_empty() {
            self.rest_reads.clear();
            self.rest_static = None;
            self.rest_solved = true;
            return;
        }
        if !rest_dirty && pieces.is_empty() {
            return;
        }
        let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
        pieces.sort_unstable();
        pieces.dedup();
        // The kept structure, while the joints written other than their
        // pose and the attachment-held joints of the pieces placed (whose
        // frames are read through attachments: not in `rest_reads`) still
        // join the same parts; else listed again, and everything placed.
        let mut st = match self.rest_static.take() {
            Some(mut st) => {
                let only = (!rest_dirty).then_some(pieces.as_slice());
                if self.reframe_rest(cd, &mut st, &reframe) && self.refresh_rest_attachments(cd, &mut st, only) {
                    st
                } else {
                    rest_dirty = true;
                    self.rest_structure(cd)
                }
            }
            None => {
                rest_dirty = true;
                self.rest_structure(cd)
            }
        };
        // (whether edge `i` is in a piece placed)
        let placing = |all: bool, st: &RestStatic, i: usize| all || pieces.binary_search(&st.edge_piece[i]).is_ok();
        // (part0, part1, C0 · Transform, C1) of the pieces placed (the
        // others' are not read); a kept joint gone without a tree change
        // reaching here lists them again (a listing has only joints that
        // are there).
        let edges: Vec<(Ref, Ref, Xform, Xform)> = loop {
            let all = rest_dirty;
            let posed: Option<Vec<_>> = st
                .edges
                .iter()
                .enumerate()
                .map(|(i, &(j, p0, p1, c0, c1, _))| {
                    if !placing(all, &st, i) {
                        return Some((p0, p1, c0, c1));
                    }
                    let joint = cd.dom.get_by_ref(j)?;
                    Some((p0, p1, compose(&c0, &joint_transform(joint, ident)), c1))
                })
                .collect();
            match posed {
                Some(e) => break e,
                None => {
                    rest_dirty = true;
                    st = self.rest_structure(cd);
                }
            }
        };
        let posed_joints = if rest_dirty { st.joints } else { (0..st.edges.len()).filter(|&i| placing(false, &st, i)).count() };
        rustudio_core::bench::add("cj_joints", 0.0, posed_joints as u64);
        let by_part = &st.by_part;
        self.rest_solved = true;
        // Outward from each anchored part, and from each part the server
        // has (its place comes from the server's simulation and
        // replication; a client-only part welded to it rides along, as a
        // massless part welded into a server assembly does in Studio: a
        // game's aura clones and FakeHead accessories welded to the
        // character's limbs from a client script). Parts with neither in
        // their assembly would fall in Studio and are left where they are.
        // (`by_part` is the map a rebuild would make, in the same order;
        // a piece placed alone visits its parts in the order it would
        // among all of them.)
        let mut placed: HashMap<Ref, Xform> = HashMap::default();
        let mut queue: VecDeque<Ref> = VecDeque::new();
        let seeds: Box<dyn Iterator<Item = &Ref>> = if rest_dirty {
            Box::new(by_part.keys())
        } else {
            Box::new(pieces.iter().flat_map(|&p| st.piece_parts[p as usize].iter()))
        };
        for &p in seeds {
            if anchored(cd, p) || c2s.contains_key(&p) {
                if let Some(xf) = cframe(cd, p, ukey!("CFrame")) {
                    placed.insert(p, xf);
                    queue.push_back(p);
                }
            }
        }
        let mut moved: HashSet<Ref> = HashSet::default();
        while let Some(p) = queue.pop_front() {
            let at = placed[&p];
            for &i in by_part.get(&p).map(|v| v.as_slice()).unwrap_or(&[]) {
                let (p0, p1, c0t, c1) = edges[i];
                let (other, xf) = if p == p0 {
                    (p1, compose(&compose(&at, &c0t), &c1.inverse()))
                } else {
                    (p0, compose(&compose(&at, &c1), &c0t.inverse()))
                };
                if placed.contains_key(&other) || anchored(cd, other) || c2s.contains_key(&other) {
                    continue;
                }
                placed.insert(other, xf);
                queue.push_back(other);
                moved.insert(other);
            }
        }
        self.rest_static = Some(st);
        for p in moved {
            let xf = placed[&p];
            let old = cframe(cd, p, ukey!("CFrame"));
            let same = old.is_some_and(|o| {
                (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5)
            });
            if same {
                continue;
            }
            if let Some(inst) = cd.dom.get_by_ref_mut(p) {
                inst.properties
                    .insert(ukey!("CFrame"), Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(p, ukey!("CFrame"));
        }
    }

    /// Lists `solve_rest`'s joints with parts as a full re-read would: in
    /// `joints` order, with `rest_reads` (each joint, and the parts of each
    /// joint that has frames).
    fn rest_structure(&mut self, cd: &Document) -> RestStatic {
        self.rest_reads.clear();
        let mut st = RestStatic {
            edges: Vec::new(),
            by_part: HashMap::default(),
            joints: self.joints.len(),
            edge_of: HashMap::default(),
            part_piece: HashMap::default(),
            edge_piece: Vec::new(),
            piece_parts: Vec::new(),
        };
        let joints: Vec<Ref> = self.joints.iter().copied().collect();
        for j in joints {
            self.rest_reads.insert(j);
            let Some(joint) = cd.dom.get_by_ref(j) else { continue };
            let Some((p0, p1, c0, c1)) = self.frames(cd, joint) else {
                continue;
            };
            self.rest_reads.insert(p0);
            self.rest_reads.insert(p1);
            let is_part = |r: Ref| {
                cd.dom
                    .get_by_ref(r)
                    .is_some_and(|i| doc::is_a(&i.class, "BasePart"))
            };
            if p0 == p1 || !is_part(p0) || !is_part(p1) {
                continue;
            }
            let i = st.edges.len();
            let through_attachments = matches!(joint.class.as_str(), "AnimationConstraint" | "RigidConstraint");
            st.edges.push((j, p0, p1, c0, c1, through_attachments));
            st.edge_of.insert(j, i);
            st.by_part.entry(p0).or_default().push(i);
            st.by_part.entry(p1).or_default().push(i);
        }
        // The pieces: parts joined to each other.
        let mut stack: Vec<Ref> = Vec::new();
        for &start in st.by_part.keys() {
            if st.part_piece.contains_key(&start) {
                continue;
            }
            let piece = st.piece_parts.len() as u32;
            st.piece_parts.push(Vec::new());
            st.part_piece.insert(start, piece);
            stack.push(start);
            while let Some(p) = stack.pop() {
                for &i in &st.by_part[&p] {
                    let (_, p0, p1, ..) = st.edges[i];
                    for other in [p0, p1] {
                        if !st.part_piece.contains_key(&other) {
                            st.part_piece.insert(other, piece);
                            stack.push(other);
                        }
                    }
                }
            }
        }
        for &p in st.by_part.keys() {
            st.piece_parts[st.part_piece[&p] as usize].push(p);
        }
        st.edge_piece = st.edges.iter().map(|e| st.part_piece[&e.1]).collect();
        st
    }

    /// A kept listing's joints written other than their pose read their
    /// frames again (C0, C1); false when one no longer joins the same two
    /// parts (its Part0 or Part1, Enabled).
    fn reframe_rest(&mut self, cd: &Document, st: &mut RestStatic, joints: &[Ref]) -> bool {
        for j in joints {
            let Some(&i) = st.edge_of.get(j) else { return false };
            let Some(joint) = cd.dom.get_by_ref(*j) else { return false };
            let e = &mut st.edges[i];
            match self.frames(cd, joint) {
                Some((p0, p1, c0, c1)) if (p0, p1) == (e.1, e.2) => (e.3, e.4) = (c0, c1),
                _ => return false,
            }
        }
        true
    }

    /// A kept listing's joints held through attachments, in the pieces
    /// `only` lists (sorted) or all, read their frames again (an
    /// attachment's CFrame, a Bone's Transform between it and its part);
    /// false when one no longer joins the same two parts.
    fn refresh_rest_attachments(&mut self, cd: &Document, st: &mut RestStatic, only: Option<&[u32]>) -> bool {
        let RestStatic { edges, edge_piece, .. } = st;
        for (e, piece) in edges.iter_mut().zip(edge_piece.iter()).filter(|(e, _)| e.5) {
            if only.is_some_and(|o| o.binary_search(piece).is_err()) {
                continue;
            }
            let Some(joint) = cd.dom.get_by_ref(e.0) else { return false };
            match self.frames(cd, joint) {
                Some((p0, p1, c0, c1)) if (p0, p1) == (e.1, e.2) => (e.3, e.4) = (c0, c1),
                _ => return false,
            }
        }
        true
    }
}

impl ClientJoints {
    /// A joint's (Part0, Part1, C0, C1), or None when it is off or not
    /// between two parts.
    fn frames(&mut self, cd: &Document, joint: &Instance) -> Option<(Ref, Ref, Xform, Xform)> {
        let class = joint.class;
        let j = joint.referent();
        if !RIGID.contains(&class.as_str()) {
            let enabled = ukey!("Enabled");
            let disabled = match joint.properties.get(&enabled) {
                Some(v) => matches!(v, Variant::Bool(false)),
                None => matches!(cd.prop_key(j, enabled), Some(Variant::Bool(false))),
            };
            if disabled {
                return None;
            }
            if class == "AnimationConstraint" {
                if let (Some(a0), Some(a1)) = (part_ref(cd, j, ukey!("Attachment0")), part_ref(cd, j, ukey!("Attachment1"))) {
                    let ((p0, c0), (p1, c1)) = (attachment_in_part(cd, a0)?, attachment_in_part(cd, a1)?);
                    return Some((p0, p1, c0, c1));
                }
            }
            return rustudio_core::body::joint_frames_for(cd, joint);
        }
        if !rustudio_core::body::joint_enabled(cd, j) {
            if class == "WeldConstraint" {
                self.welds.remove(&j);
            }
            return None;
        }
        let ident = Xform::from_cframe(&rbx_dom_weak::types::CFrame::identity());
        if class == "RigidConstraint" {
            let (a0, a1) = (part_ref(cd, j, ukey!("Attachment0"))?, part_ref(cd, j, ukey!("Attachment1"))?);
            let ((p0, c0), (p1, c1)) = (attachment_in_part(cd, a0)?, attachment_in_part(cd, a1)?);
            return Some((p0, p1, c0, c1));
        }
        let (p0, p1) = rustudio_core::body::joint_parts(cd, j)?;
        if let Some(rel) = rustudio_core::body::weld_offset(cd, j) {
            self.welds.insert(j, (p0, p1, rel));
            return Some((p0, p1, rel, ident));
        }
        match self.welds.get(&j) {
            Some(&(a, b, rel)) if a == p0 && b == p1 => Some((p0, p1, rel, ident)),
            _ => {
                let rel = compose(&cframe(cd, p0, ukey!("CFrame"))?.inverse(), &cframe(cd, p1, ukey!("CFrame"))?);
                self.welds.insert(j, (p0, p1, rel));
                Some((p0, p1, rel, ident))
            }
        }
    }

    /// Drops the joint lists of rigs a tree change reached: something added
    /// or moved under the model (its ancestors), or a listed joint (or an
    /// ancestor of one) taken out or moved; and the `RigStatic`s a mark
    /// reached.
    fn rig_marks(&mut self, cd: &Document, marks: &doc::Marks) {
        let list = match marks {
            doc::Marks::Some(m) if cd.id == self.doc_id => m,
            _ => {
                self.rig_joints.clear();
                self.joint_rig.clear();
                self.posed.clear();
                self.posed_once.clear();
                self.read_by.clear();
                self.last_reads.clear();
                self.rig_static.clear();
                self.static_by.clear();
                (self.read_entries, self.read_live) = (0, 0);
                return;
            }
        };
        if self.rig_joints.is_empty() {
            return;
        }
        if !self.posed.is_empty() {
            let mut hit = std::mem::take(&mut self.pose_scratch.hit);
            for m in list {
                let (doc::Mark::Prop(r, _) | doc::Mark::Tree(r)) = *m;
                if let Some(entries) = self.read_by.get(&r) {
                    let posed = &self.posed;
                    hit.extend(entries.iter().filter(|e| Self::live(posed, **e)).map(|e| e.0));
                }
            }
            for model in hit.drain(..) {
                self.unpose(model);
            }
            self.pose_scratch.hit = hit;
        }
        let drop_rig = |me: &mut Self, model: Ref| {
            me.unpose(model);
            me.drop_static(model);
            if let Some(js) = me.rig_joints.remove(&model) {
                for j in js {
                    me.joint_rig.remove(&j);
                }
            }
        };
        let mut stale = std::mem::take(&mut self.pose_scratch.hit);
        for m in list {
            match *m {
                doc::Mark::Prop(r, key) => {
                    if let Some(entries) = self.static_by.get(&r) {
                        stale.extend(entries.iter().filter(|e| match e.1 {
                            StaticRead::Any => true,
                            StaticRead::Joint => !posed_member(key),
                            StaticRead::Part => false,
                        }).map(|e| e.0));
                    }
                }
                doc::Mark::Tree(t) => {
                    let mut cur = t;
                    while let Some(i) = cd.dom.get_by_ref(cur) {
                        if self.rig_joints.contains_key(&cur) {
                            drop_rig(self, cur);
                        }
                        cur = i.parent();
                    }
                    for r in cd.subtree(t) {
                        if let Some(model) = self.joint_rig.get(&r).copied() {
                            drop_rig(self, model);
                        }
                        if let Some(entries) = self.static_by.get(&r) {
                            stale.extend(entries.iter().map(|e| e.0));
                        }
                    }
                }
            }
        }
        for model in stale.drain(..) {
            self.drop_static(model);
        }
        self.pose_scratch.hit = stale;
        if self.rig_joints.len() > self.rigs.len() * 2 + 64 {
            let live: HashSet<Ref> = self.rigs.iter().filter_map(|r| cd.dom.get_by_ref(*r).map(|i| i.parent())).collect();
            let gone: Vec<Ref> = self.rig_joints.keys().copied().filter(|m| !live.contains(m)).collect();
            for m in gone {
                drop_rig(self, m);
            }
        }
    }

    /// Forgets a rig's `RigStatic` and what it was read from.
    fn drop_static(&mut self, model: Ref) {
        let Some(st) = self.rig_static.remove(&model) else { return };
        for (r, _) in st.keys {
            if let Some(entries) = self.static_by.get_mut(&r) {
                entries.retain(|e| e.0 != model);
                if entries.is_empty() {
                    self.static_by.remove(&r);
                }
            }
        }
    }

    /// A rig's `RigStatic`, read from `root` and its joints as a pose that
    /// reads everything would (the same edges, links and reads, in order).
    fn rig_structure(&mut self, cd: &Document, root: Ref, joints: &[Ref]) -> RigStatic {
        let mut st = RigStatic {
            root,
            joints: joints.len(),
            edges: Vec::new(),
            heads: rustc_hash::FxHashMap::default(),
            reads: vec![root],
            keys: Vec::new(),
            radius: 0.0,
        };
        for &j in joints {
            st.reads.push(j);
            st.keys.push((j, StaticRead::Joint));
            let Some(joint) = cd.dom.get_by_ref(j) else { continue };
            for k in [ukey!("Part0"), ukey!("Part1"), ukey!("Attachment0"), ukey!("Attachment1")] {
                if let Some(Variant::Ref(r)) = joint.properties.get(&k) {
                    if r.is_some() {
                        let through = k == ukey!("Attachment0") || k == ukey!("Attachment1");
                        st.reads.push(*r);
                        st.keys.push((*r, if through { StaticRead::Any } else { StaticRead::Part }));
                        // Track ancestor Attachments / Bones up to the owning BasePart.
                        if through {
                            let mut cur = cd.dom.get_by_ref(*r).map(|i| i.parent());
                            while let Some(anc) = cur.filter(|x| x.is_some()) {
                                let Some(ai) = cd.dom.get_by_ref(anc) else { break };
                                if doc::is_a(&ai.class, "BasePart") {
                                    break;
                                }
                                st.reads.push(anc);
                                st.keys.push((anc, StaticRead::Any));
                                cur = Some(ai.parent());
                            }
                        }
                    }
                }
            }
            let Some((p0, p1, c0, c1)) = self.frames(cd, joint) else {
                continue;
            };
            st.reads.extend([p0, p1]);
            st.keys.extend([(p0, StaticRead::Part), (p1, StaticRead::Part)]);
            st.edges.push(StaticEdge { joint: j, parts: [p0, p1], c0, c1, next: [usize::MAX; 2] });
        }
        // Of several joints between two parts, only the one that holds them
        // counts (`body::outranked_joint`), such as a Weld beside the
        // RootJoint.
        let ranks: Vec<u8> = st
            .edges
            .iter()
            .map(|e| cd.class_of(e.joint).map_or(u8::MAX, |c| rustudio_core::body::union_rank(c.as_str())))
            .collect();
        let mut best: HashMap<[Ref; 2], u8> = HashMap::default();
        for (e, &rank) in st.edges.iter().zip(&ranks) {
            let [a, b] = e.parts;
            let key = if best.contains_key(&[b, a]) { [b, a] } else { [a, b] };
            best.entry(key).and_modify(|r| *r = rank.min(*r)).or_insert(rank);
        }
        if best.len() < st.edges.len() {
            let mut ranks = ranks.iter();
            st.edges.retain(|e| {
                let [a, b] = e.parts;
                ranks.next() == best.get(&[a, b]).or_else(|| best.get(&[b, a]))
            });
        }
        for (edge_index, edge) in st.edges.iter_mut().enumerate().rev() {
            // Encoding the side in the link also handles joints authored
            // in reverse order. Keep one link for a self-joint.
            for side in 0..=usize::from(edge.parts[0] != edge.parts[1]) {
                edge.next[side] = st.heads.insert(edge.parts[side], edge_index * 2 + side).unwrap_or(usize::MAX);
            }
        }
        // Once each: a part is read by every joint at it (a torso by
        // several). In joint order, so the same rig reading the same
        // parts lists them alike (`last_reads`).
        let mut seen = HashSet::default();
        st.reads.retain(|r| seen.insert(*r));
        st.radius = rest_radius(cd, &st);
        st
    }

    /// `rig_structure` for a rig, with what it read registered (`static_by`).
    fn new_rig_structure(&mut self, cd: &Document, model: Ref, root: Ref) -> RigStatic {
        let _s = rustudio_core::bench::scope("cj_rig_structure");
        let joints = self.rig_joints.get(&model).cloned().unwrap_or_default();
        let st = self.rig_structure(cd, root, &joints);
        for &(r, kind) in &st.keys {
            let entries = self.static_by.entry(r).or_default();
            if !entries.contains(&(model, kind)) {
                entries.push((model, kind));
            }
        }
        st
    }
}

/// Whether two `RigStatic`s are the same structure (RUSTUDIO_CJ_CHECK).
fn same_structure(a: &RigStatic, b: &RigStatic) -> bool {
    a.root == b.root
        && a.joints == b.joints
        && a.reads == b.reads
        && a.heads == b.heads
        && a.edges.len() == b.edges.len()
        && a.edges.iter().zip(&b.edges).all(|(x, y)| {
            x.joint == y.joint
                && x.parts == y.parts
                && x.next == y.next
                && x.c0.pos == y.c0.pos
                && x.c0.rot == y.c0.rot
                && x.c1.pos == y.c1.pos
                && x.c1.rot == y.c1.rot
        })
}

impl ClientJoints {
    /// Server-owned rigs as the client sees them: each frame its own
    /// simulation poses them from their Motor6D.Transform (what the
    /// Animator wrote, replicated), outward from the root part the server
    /// moves. Studio animates NPCs on every peer; without this a server
    /// NPC's limbs stayed in the rest pose on the client.
    fn pose_rigs_with(&mut self, cd: &mut Document, include_rig: impl Fn(Ref, Ref) -> bool) {
        let lists = rustudio_core::bench::scope("cj_rig_lists");
        if self.controllers_dirty || self.roots_dirty || self.frame % 60 == 0 || cd.id != self.doc_id {
            // The controllers are kept from the tree changes that have one in
            // them (`note_rig_trees`); the roots are looked up again at once
            // when a root came or went, else every 60 frames (a full walk of
            // a large test place's client Workspace every 60 frames was ~2%
            // of the Play step).
            if self.controllers_dirty || cd.id != self.doc_id {
                self.controllers = rig_controllers(cd);
                self.controller_set = self.controllers.iter().copied().collect();
                self.controllers_dirty = false;
            } else if check_kept() {
                let live: HashSet<Ref> = self.controllers.iter().copied().filter(|c| cd.dom.get_by_ref(*c).is_some()).collect();
                let walked: HashSet<Ref> = rig_controllers(cd).into_iter().collect();
                if live != walked {
                    rustudio_core::bench::add("cj_check_controllers", 0.0, 1);
                    eprintln!("CJ_CHECK rig controllers differ from a walk at frame {}", self.frame);
                }
            }
            self.rigs = rig_roots(cd, &self.controllers);
            self.roots_dirty = false;
            if self.tracks.len() > self.rigs.len() * 2 + 64 {
                self.tracks.clear();
            }
        } else if check_kept() && self.rigs != rig_roots(cd, &self.controllers) {
            rustudio_core::bench::add("cj_check_roots", 0.0, 1);
            eprintln!("CJ_CHECK rig roots differ from a lookup at frame {}", self.frame);
        }
        drop(lists);
        self.frame += 1;
        let mut scratch = std::mem::take(&mut self.pose_scratch);
        scratch.rig_written.clear();
        let rigs = std::mem::take(&mut self.rigs);
        let (mut kept_count, mut joint_count) = (0u64, 0u64);
        let check = check_kept();
        for (rig_idx, &root) in rigs.iter().enumerate() {
            let Some(model) = cd.dom.get_by_ref(root).map(|i| i.parent()) else {
                continue;
            };
            if !include_rig(root, model) {
                continue;
            }
            if self.articulated_rigs.contains(&model) {
                self.unpose(model);
                continue;
            }
            // (A root left unparented when its character was destroyed:
            // the rig list is refreshed only every 60 frames.)
            if cd.dom.get_by_ref(model).is_none() {
                continue;
            }
            let Some(at) = cframe(cd, root, ukey!("CFrame")) else { continue };
            if self.lod_skips(model, root, at.pos) {
                continue;
            }
            let kept = self.posed.get(&model).map(|p| p.root) == Some(root);
            if kept {
                kept_count += 1;
                if let Some(t) = self.tracks.get_mut(&model) {
                    t.dirty_streak = 0;
                }
                if !check {
                    continue;
                }
            } else {
                self.unpose(model);
            }
            let track = !kept && {
                let frame = self.frame;
                let t = self.tracks.entry(model).or_default();
                if frame < t.untracked_until {
                    false
                } else {
                    if t.tracked {
                        t.dirty_streak = t.dirty_streak.saturating_add(1);
                    }
                    if t.dirty_streak >= 4 {
                        // Stagger expiry across rigs so animating NPCs don't
                        // re-track and trigger a full `read_by` sweep on one frame.
                        *t = RigTrack {
                            tracked: false,
                            dirty_streak: 0,
                            untracked_until: frame + 64 + (rig_idx as u64 % 32),
                        };
                        false
                    } else {
                        t.tracked = true;
                        true
                    }
                }
            };
            if !self.rig_joints.contains_key(&model) {
                let list: Vec<Ref> = cd
                    .dom
                    .descendants_of(model)
                    .filter(|i| joint_class(i.class.as_str()))
                    .map(|i| i.referent())
                    .collect();
                for &j in &list {
                    self.joint_rig.insert(j, model);
                }
                self.rig_joints.insert(model, list);
            }
            // Its joints without their Transforms, as kept (`RigStatic`)
            // or read now; then the Transforms. A kept joint gone without a
            // tree change reaching here reads them all again.
            let mut st = match self.rig_static.remove(&model) {
                Some(st) if st.root == root => {
                    if check {
                        let joints = self.rig_joints[&model].clone();
                        let fresh = self.rig_structure(cd, root, &joints);
                        if !same_structure(&st, &fresh) {
                            rustudio_core::bench::add("cj_check_static", 0.0, 1);
                            let name = cd.dom.get_by_ref(model).map(|i| i.name.clone()).unwrap_or_default();
                            eprintln!("CJ_CHECK kept joints of rig {name} {model:?} differ from a fresh read at frame {}", self.frame);
                        }
                    }
                    st
                }
                old => {
                    if let Some(old) = old {
                        self.rig_static.insert(model, old);
                        self.drop_static(model);
                    }
                    self.new_rig_structure(cd, model, root)
                }
            };
            if st.edges.iter().any(|e| cd.dom.get_by_ref(e.joint).is_none()) {
                self.rig_static.insert(model, st);
                self.drop_static(model);
                st = self.new_rig_structure(cd, model, root);
            }
            joint_count += st.joints as u64;
            if track {
                let reads = &st.reads;
                let revived = match self.last_reads.get(&model) {
                    Some((pose, last)) if last == reads => Some(*pose),
                    _ => None,
                };
                let pose = match revived {
                    // Its entries are still in `read_by` (no sweep since:
                    // a sweep drops `last_reads` of rigs not posed).
                    Some(pose) => pose,
                    None => {
                        self.last_pose += 1;
                        let pose = self.last_pose;
                        for &r in reads.iter() {
                            self.read_by.entry(r).or_default().push((model, pose));
                        }
                        self.read_entries += reads.len();
                        match self.last_reads.get_mut(&model) {
                            Some(e) => {
                                e.0 = pose;
                                e.1.clear();
                                e.1.extend_from_slice(reads);
                            }
                            None => {
                                self.last_reads.insert(model, (pose, reads.clone()));
                            }
                        }
                        pose
                    }
                };
                self.read_live += reads.len();
                if let Some(old) = self.posed.insert(model, Posed { root, pose, reads: reads.len() }) {
                    self.read_live -= old.reads;
                }
                if self.read_entries > self.read_live * 2 + 1024 {
                    let posed = &self.posed;
                    self.read_by.retain(|_, v| {
                        v.retain(|e| Self::live(posed, *e));
                        !v.is_empty()
                    });
                    self.last_reads.retain(|m, (pose, _)| Self::live(posed, (*m, *pose)));
                    self.read_entries = self.read_live;
                }
            }
            self.rig_static.insert(model, st);
            scratch.jobs.push(PoseJob { model, root, at, kept });
        }
        // Each rig's pose reads only the document (its structure, its
        // joints' Transforms, which parts are anchored) and nothing another
        // rig's pose writes (the writes land below, after every rig): the
        // rigs are solved apart, in parallel when there are enough, and
        // their writes kept in rig order, so the result is the serial one.
        let jobs = std::mem::take(&mut scratch.jobs);
        rustudio_core::bench::add("cj_rigs_posed", 0.0, jobs.len() as u64);
        {
            let _solve = rustudio_core::bench::scope("cj_rig_solve");
            let statics = &self.rig_static;
            let doc: &Document = cd;
            match pose_pool(jobs.len()) {
                Some(pool) => {
                    use rapier3d::rayon::prelude::*;
                    let solved: Vec<Vec<(Ref, Xform)>> = pool.install(|| {
                        jobs.par_iter()
                            .map_init(PoseBufs::default, |bufs, job| {
                                let mut out = Vec::new();
                                pose_rig(doc, &statics[&job.model], job.root, job.at, bufs, &mut out);
                                out
                            })
                            .collect()
                    });
                    for (job, out) in jobs.iter().zip(solved) {
                        if check {
                            scratch.kept.extend(std::iter::repeat_n(job.kept, out.len()));
                        }
                        scratch.writes.extend(out);
                    }
                }
                None => {
                    for job in &jobs {
                        let before = scratch.writes.len();
                        pose_rig(doc, &statics[&job.model], job.root, job.at, &mut scratch.bufs, &mut scratch.writes);
                        if check {
                            scratch.kept.extend(std::iter::repeat_n(job.kept, scratch.writes.len() - before));
                        }
                    }
                }
            }
        }
        scratch.jobs = jobs;
        scratch.jobs.clear();
        rustudio_core::bench::add("cj_rigs_kept", 0.0, kept_count);
        rustudio_core::bench::add("cj_rig_joints", 0.0, joint_count);
        rustudio_core::bench::add("cj_rig_writes", 0.0, scratch.writes.len() as u64);
        let _write = rustudio_core::bench::scope("cj_rig_write");
        let mut kept = std::mem::take(&mut scratch.kept).into_iter();
        for (p, xf) in scratch.writes.drain(..) {
            let cframe = ukey!("CFrame");
            let part = cd.dom.get_by_ref_mut(p);
            let same = part.as_deref().and_then(|i| cframe_for(i, cframe)).is_some_and(|o| {
                (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5)
            });
            if check && kept.next() == Some(true) {
                if !same {
                    rustudio_core::bench::add("cj_check_moved", 0.0, 1);
                    let name = cd.dom.get_by_ref(p).map(|i| i.name.clone()).unwrap_or_default();
                    eprintln!("CJ_CHECK kept rig part would move: {name} {p:?} frame {}", self.frame);
                }
                continue;
            }
            if same {
                continue;
            }
            if let Some(inst) = part {
                inst.properties.insert(cframe, Variant::CFrame(xf.to_cframe()));
            }
            cd.mark_prop(p, cframe);
            scratch.rig_written.push(p);
        }
        self.pose_scratch = scratch;
        self.rigs = rigs;
    }
}

fn is_rig_controller(class: &str) -> bool {
    class == "Humanoid" || class == "AnimationController"
}

/// The Humanoids and AnimationControllers under Workspace, in document order.
fn rig_controllers(cd: &Document) -> Vec<Ref> {
    let Some(ws) = cd.find_child(cd.dom.root_ref(), "Workspace") else {
        return Vec::new();
    };
    cd.dom.descendants_of(ws).filter(|i| is_rig_controller(i.class.as_str())).map(|i| i.referent()).collect()
}

/// Each controller's rig root (its model's HumanoidRootPart child, else the
/// model's PrimaryPart, else an AnimationController's `joints_root`), once
/// each, in the controllers' order.
fn rig_roots(cd: &Document, controllers: &[Ref]) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut seen: HashSet<Ref> = HashSet::default();
    for &c in controllers {
        let Some(i) = cd.dom.get_by_ref(c) else { continue };
        let model = i.parent();
        // (Its children only: a model without one, an AnimationController
        // rig's or a controller in Workspace itself, walked all its
        // descendants for each lookup.)
        let root = cd.dom.get_by_ref(model).and_then(|m| {
            m.children().iter().copied().find(|r| cd.dom.get_by_ref(*r).is_some_and(|p| p.name == "HumanoidRootPart"))
        });
        let root = root.or_else(|| part_ref(cd, model, ukey!("PrimaryPart")));
        let root = root.or_else(|| (i.class == "AnimationController").then(|| joints_root(cd, model)).flatten());
        if let Some(r) = root {
            if seen.insert(r) {
                out.push(r);
            }
        }
    }
    out
}

/// The part a model without a PrimaryPart is posed from: of its own parts
/// that a motor joins, an anchored one, else the first that no motor moves.
/// (Studio Play 2026-12-25: without a PrimaryPart, a part on a Motor6D to an
/// anchored one follows its animation on the server and the client.)
fn joints_root(cd: &Document, model: Ref) -> Option<Ref> {
    if cd.dom.get_by_ref(model).is_none_or(|m| m.class == "Workspace") {
        return None;
    }
    let end = |j: Ref, part: Ustr, attachment: Ustr| {
        part_ref(cd, j, part).or_else(|| attachment_in_part(cd, part_ref(cd, j, attachment)?).map(|(p, _)| p))
    };
    let (mut bases, mut moved) = (Vec::new(), HashSet::default());
    for j in cd.dom.descendants_of(model).filter(|i| matches!(i.class.as_str(), "Motor6D" | "Motor" | "AnimationConstraint")) {
        let ends = (
            end(j.referent(), ukey!("Part0"), ukey!("Attachment0")),
            end(j.referent(), ukey!("Part1"), ukey!("Attachment1")),
        );
        let (Some(p0), Some(p1)) = ends else { continue };
        bases.extend([p0, p1]);
        moved.insert(p1);
    }
    bases.retain(|p| cd.dom.get_by_ref(*p).is_some_and(|i| i.parent() == model));
    bases.iter().copied().find(|p| anchored(cd, *p)).or_else(|| bases.into_iter().find(|p| !moved.contains(p)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    fn at(x: f32, y: f32, z: f32) -> CFrame {
        CFrame::new(Vector3::new(x, y, z), Matrix3::identity())
    }

    /// An AnimationController prop whose model has no PrimaryPart: the part on
    /// its joint moves on the client and the server, from the anchored part or,
    /// with nothing anchored, from the one no motor moves.
    #[test]
    fn a_prop_without_a_primary_part_is_posed_from_its_joints_root() {
        for base_anchored in [true, false] {
            let mut d = Document::new_place();
            let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
            let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
            let moving = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 11.0, 0.0)));
            let base = d.dom.insert(
                model,
                InstanceBuilder::new("Part").with_property("Anchored", base_anchored).with_property("CFrame", at(0.0, 10.0, 0.0)),
            );
            let joints = d.dom.insert(model, InstanceBuilder::new("Folder"));
            d.dom.insert(
                joints,
                InstanceBuilder::new("Motor6D")
                    .with_property("Part0", base)
                    .with_property("Part1", moving)
                    .with_property("C0", at(0.0, 1.0, 0.0))
                    .with_property("C1", at(0.0, 0.0, 0.0))
                    .with_property("Transform", at(0.0, 2.0, 0.0)),
            );
            d.dom.insert(model, InstanceBuilder::new("AnimationController"));
            let y = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos.y;
            for server in [false, true] {
                d.dom.get_by_ref_mut(moving).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(0.0, 11.0, 0.0)));
                d.mark_all();
                if server {
                    ClientJoints::default().solve_server_rigs(&mut d, &Default::default());
                } else {
                    let c2s = replicated(&d);
                    ClientJoints::default().solve(&mut d, &c2s);
                }
                assert_eq!((y(&d, base), y(&d, moving)), (10.0, 13.0), "anchored {base_anchored}, server {server}");
            }
        }
    }

    /// A Laser Tag view model: anchored Root → Motor6D (animated) → Body,
    /// with a Trim held to Body by a WeldConstraint and a Sight by a
    /// RigidConstraint. Both follow Body's animated pose.
    #[test]
    fn rigid_constraints_follow_an_animated_part() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(0.0, 10.0, 0.0)),
        );
        let body = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 10.0, -1.0)));
        let trim = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 11.0, -1.0)));
        let sight = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        // Transform: 90° about X, so Body's +Y (where Trim sits) turns to +Z.
        let quarter = CFrame::new(
            Vector3::new(0.0, 0.0, 0.0),
            Matrix3 { x: Vector3::new(1.0, 0.0, 0.0), y: Vector3::new(0.0, 0.0, -1.0), z: Vector3::new(0.0, 1.0, 0.0) },
        );
        d.dom.insert(
            body,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", body)
                .with_property("C0", at(0.0, 0.0, -1.0))
                .with_property("C1", at(0.0, 0.0, 0.0))
                .with_property("Transform", quarter),
        );
        d.dom.insert(
            trim,
            InstanceBuilder::new("WeldConstraint").with_property("Part0", body).with_property("Part1", trim),
        );
        let a0 = d.dom.insert(body, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 2.0, 0.0)));
        let a1 = d.dom.insert(sight, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            sight,
            InstanceBuilder::new("RigidConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &Default::default());
        let pos = |p| cframe(&d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(body) - Vec3::new(0.0, 10.0, -1.0)).length() < 1e-4, "{:?}", pos(body));
        // Body's local +Y is world +Z after the quarter turn.
        assert!((pos(trim) - Vec3::new(0.0, 10.0, 0.0)).length() < 1e-4, "{:?}", pos(trim));
        assert!((pos(sight) - Vec3::new(0.0, 10.0, 1.0)).length() < 1e-4, "{:?}", pos(sight));
    }

    #[test]
    fn replicated_rig_follows_joint_transform_changes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let replicated = [root, limb, joint].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut joints = ClientJoints::default();
        joints.solve(&mut d, &replicated);
        assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(1.0, 5.0, 0.0));

        d.dom.get_by_ref_mut(joint).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(at(-2.0, 0.0, 0.0)));
        d.mark_prop(joint, ustr("Transform"));
        joints.solve(&mut d, &replicated);
        assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(2.0, 5.0, 0.0));
    }

    /// A Weld beside the RootJoint holds the torso at the root on the client
    /// too, whatever the RootJoint's Transform does (`body::outranked_joint`).
    /// Once the Weld is gone the RootJoint holds it again.
    #[test]
    fn a_weld_beside_the_root_joint_holds_the_torso() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let part = |name: &str| InstanceBuilder::new("Part").with_name(name).with_property("CFrame", at(0.0, 5.0, 0.0));
        let root = d.dom.insert(model, part("HumanoidRootPart"));
        let torso = d.dom.insert(model, part("Torso"));
        let motor = d.dom.insert(
            root,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", torso)
                .with_property("Transform", at(0.0, -2.0, 0.0)),
        );
        let replicated: rustudio_core::RefMap = [root, torso, motor].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut joints = ClientJoints::default();
        joints.solve(&mut d, &replicated);
        let torso_at = |d: &Document| cframe(d, torso, ukey!("CFrame")).unwrap().pos;
        assert_eq!(torso_at(&d), Vec3::new(0.0, 3.0, 0.0));

        let weld = d.dom.insert(root, InstanceBuilder::new("Weld").with_property("Part0", torso).with_property("Part1", root));
        d.mark_tree(weld);
        joints.solve(&mut d, &replicated);
        assert_eq!(torso_at(&d), Vec3::new(0.0, 5.0, 0.0));
        d.dom.get_by_ref_mut(motor).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(at(0.0, -1.0, 0.0)));
        d.mark_prop(motor, ustr("Transform"));
        joints.solve(&mut d, &replicated);
        assert_eq!(torso_at(&d), Vec3::new(0.0, 5.0, 0.0));

        d.dom.destroy(weld);
        d.mark_tree(weld);
        joints.solve(&mut d, &replicated);
        assert_eq!(torso_at(&d), Vec3::new(0.0, 4.0, 0.0));
    }

    /// A rig posed again with the same reads (a Transform changed) takes its
    /// last pose's `read_by` entries back instead of pushing new ones, and
    /// the next change to one of them still poses it again.
    #[test]
    fn reposed_rig_reuses_its_reads() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let replicated = [root, limb, joint].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut joints = ClientJoints::default();
        joints.solve(&mut d, &replicated);
        let entries = joints.read_entries;
        assert!(entries > 0);
        // (Four dirty poses in a row pose a rig untracked for a while: three
        // changes stay tracked.)
        for x in [2.0, 3.0, 4.0] {
            d.dom.get_by_ref_mut(joint).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(at(-x, 0.0, 0.0)));
            d.mark_prop(joint, ustr("Transform"));
            joints.solve(&mut d, &replicated);
            assert_eq!(cframe(&d, limb, ukey!("CFrame")).unwrap().pos, Vec3::new(x, 5.0, 0.0));
            assert_eq!(joints.read_entries, entries, "no new entries for the same reads");
            assert_eq!(joints.read_live, entries);
        }
    }

    /// A client script's aura part, welded to the character's (server-owned,
    /// unanchored) limb from a folder outside the character: it rides with
    /// the limb as the server moves it, like a massless part welded into a
    /// server assembly in Studio. The limb itself is never moved.
    #[test]
    fn client_parts_welded_to_a_server_part_ride_with_it() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let character = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let limb = d.dom.insert(character, InstanceBuilder::new("Part").with_property("CFrame", at(5.0, 3.0, 0.0)));
        let vfx = d.dom.insert(ws, InstanceBuilder::new("Folder"));
        let aura = d.dom.insert(vfx, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            aura,
            InstanceBuilder::new("Weld")
                .with_property("Part0", limb)
                .with_property("Part1", aura)
                .with_property("C0", at(0.0, 2.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        let replicated: rustudio_core::RefMap = [(character, character), (limb, limb)].into_iter().collect();
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &replicated);
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, aura) - Vec3::new(5.0, 5.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, aura));
        assert_eq!(pos(&d, limb), Vec3::new(5.0, 3.0, 0.0));
        // The server moved the limb (replication wrote its CFrame).
        d.dom.get_by_ref_mut(limb).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(25.0, 3.0, -4.0)));
        d.mark_prop(limb, ustr("CFrame"));
        cj.solve(&mut d, &replicated);
        assert!((pos(&d, aura) - Vec3::new(25.0, 5.0, -4.0)).length() < 1e-4, "{:?}", pos(&d, aura));
    }

    /// Two client-made pieces (an anchored root and a part welded to it,
    /// as a game's display cars): moving one root places that piece again
    /// and leaves the other as it is; a joint's C0 places its own piece;
    /// a weld that joins the two pieces is followed at once.
    #[test]
    fn only_the_changed_piece_is_placed_again() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let piece = |d: &mut Document, x: f32| {
            let root = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(x, 0.0, 0.0)));
            let body = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
            let weld = d.dom.insert(
                body,
                InstanceBuilder::new("Weld")
                    .with_property("Part0", root)
                    .with_property("Part1", body)
                    .with_property("C0", at(0.0, 2.0, 0.0))
                    .with_property("C1", at(0.0, 0.0, 0.0)),
            );
            (root, body, weld)
        };
        let (a_root, a_body, _) = piece(&mut d, 0.0);
        let (_, b_body, b_weld) = piece(&mut d, 100.0);
        d.mark_all();
        let mut cj = ClientJoints::default();
        let none = rustudio_core::RefMap::default();
        cj.solve(&mut d, &none);
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, a_body) - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-4);
        assert!((pos(&d, b_body) - Vec3::new(100.0, 2.0, 0.0)).length() < 1e-4);
        // B's body put somewhere else unseen: only a mark on B places it again.
        d.dom.get_by_ref_mut(b_body).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(-1.0, -1.0, -1.0)));
        d.dom.get_by_ref_mut(a_root).unwrap().properties.insert(ustr("CFrame"), Variant::CFrame(at(10.0, 0.0, 0.0)));
        d.mark_prop(a_root, ustr("CFrame"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, a_body) - Vec3::new(10.0, 2.0, 0.0)).length() < 1e-4);
        assert!((pos(&d, b_body) - Vec3::new(-1.0, -1.0, -1.0)).length() < 1e-4, "B was placed again");
        d.dom.get_by_ref_mut(b_weld).unwrap().properties.insert(ustr("C0"), Variant::CFrame(at(0.0, 3.0, 0.0)));
        d.mark_prop(b_weld, ustr("C0"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, b_body) - Vec3::new(100.0, 3.0, 0.0)).length() < 1e-4);
        // A part welded on to B's body joins B's piece: B's next change
        // carries it too.
        let c = d.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let c_weld = d.dom.insert(
            c,
            InstanceBuilder::new("Weld")
                .with_property("Part0", b_body)
                .with_property("Part1", c)
                .with_property("C0", at(1.0, 0.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        d.mark_tree(c);
        d.mark_tree(c_weld);
        cj.solve(&mut d, &none);
        assert!((pos(&d, c) - Vec3::new(101.0, 3.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, c));
        d.dom.get_by_ref_mut(b_weld).unwrap().properties.insert(ustr("C0"), Variant::CFrame(at(0.0, 4.0, 0.0)));
        d.mark_prop(b_weld, ustr("C0"));
        cj.solve(&mut d, &none);
        assert!((pos(&d, c) - Vec3::new(101.0, 4.0, 0.0)).length() < 1e-4, "{:?}", pos(&d, c));
        assert!((pos(&d, a_body) - Vec3::new(10.0, 2.0, 0.0)).length() < 1e-4);
    }

    /// An anchored root moved by script carries a client-made limb with it.
    #[test]
    fn limbs_follow_an_anchored_root() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.find_child(root, "Workspace").unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let hrp = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_property("Anchored", true)
                .with_property("CFrame", at(10.0, 3.0, 9000.0)),
        );
        let torso = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)),
        );
        let arm = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)),
        );
        d.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", hrp)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 1.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0)),
        );
        // Joined the other way round: the limb is Part0.
        d.dom.insert(
            arm,
            InstanceBuilder::new("Weld")
                .with_property("Part0", arm)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 0.5, 0.0))
                .with_property("C1", at(1.5, 0.0, 0.0)),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &Default::default());
        let pos = |p| cframe(&d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(torso) - Vec3::new(10.0, 4.0, 9000.0)).length() < 1e-4);
        assert!((pos(arm) - Vec3::new(11.5, 3.5, 9000.0)).length() < 1e-4);
        assert!((pos(hrp) - Vec3::new(10.0, 3.0, 9000.0)).length() < 1e-4);
    }

    /// A character whose root arrives after its Humanoid (a networked
    /// game's replication, a respawn, the root streaming back in) is posed
    /// from that root at once. It was left unposed until the rigs' roots
    /// were looked up again, within 60 frames: its limbs stayed where they
    /// had been made, up to 140 studs from its root.
    #[test]
    fn a_root_arriving_after_its_humanoid_poses_the_rig_at_once() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let humanoid = d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        d.mark_all();
        let mut cj = ClientJoints::default();
        let mut replicated: rustudio_core::RefMap = [(humanoid, humanoid)].into_iter().collect();
        cj.solve(&mut d, &replicated);
        cj.solve(&mut d, &replicated);
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, 100.0)),
        );
        let torso = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, -1.0, 0.0))
                .with_property("Transform", at(0.5, 0.0, 0.0)),
        );
        for r in [root, torso, joint] {
            replicated.insert(r, r);
        }
        d.mark_tree(root);
        d.mark_tree(torso);
        cj.solve(&mut d, &replicated);
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, torso) - Vec3::new(0.5, 4.0, 100.0)).length() < 1e-4, "torso at {:?}", pos(&d, torso));

        // A new root in place of the old one (the old one's rig is gone).
        d.dom.destroy(root);
        d.mark_tree(root);
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, -50.0)),
        );
        d.dom.get_by_ref_mut(joint).unwrap().properties.insert(ustr("Part0"), Variant::Ref(root));
        replicated.insert(root, root);
        d.mark_tree(root);
        d.mark_prop(joint, ustr("Part0"));
        cj.solve(&mut d, &replicated);
        assert!((pos(&d, torso) - Vec3::new(0.5, 4.0, -50.0)).length() < 1e-4, "torso at {:?}", pos(&d, torso));
    }

    /// A rig's kept joints (`RigStatic`) stay what a full read finds: a
    /// Transform poses it again from them, a C1 or an attachment written
    /// reads them again.
    #[test]
    fn kept_rig_joints_follow_joint_and_attachment_writes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let limb = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let hand = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            limb,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", limb)
                .with_property("Part1", root)
                .with_property("Transform", at(-1.0, 0.0, 0.0)),
        );
        let a0 = d.dom.insert(root, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 1.0, 0.0)));
        let a1 = d.dom.insert(hand, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let held = d.dom.insert(
            hand,
            InstanceBuilder::new("AnimationConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        let replicated = [root, limb, joint, held].into_iter().map(|r| (r, r)).collect();
        d.mark_all();
        let mut cj = ClientJoints::default();
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        let set = |d: &mut Document, r: Ref, k: &str, v: CFrame| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(k), Variant::CFrame(v));
            d.mark_prop(r, ustr(k));
        };
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(1.0, 5.0, 0.0));
        assert_eq!(pos(&d, hand), Vec3::new(0.0, 6.0, 0.0));
        set(&mut d, joint, "Transform", at(-2.0, 0.0, 0.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(2.0, 5.0, 0.0));
        // Part0 = Part1 · C1 · (C0 · Transform)⁻¹ from the root.
        set(&mut d, joint, "C1", at(0.0, 0.0, 1.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, limb), Vec3::new(2.0, 5.0, 1.0));
        set(&mut d, a0, "CFrame", at(0.0, 2.0, 0.0));
        cj.solve(&mut d, &replicated);
        assert_eq!(pos(&d, hand), Vec3::new(0.0, 7.0, 0.0));
        let joints = cj.rig_joints[&model].clone();
        let fresh = cj.rig_structure(&d, root, &joints);
        assert!(same_structure(cj.rig_static.get(&model).expect("kept"), &fresh));
    }

    /// The client's own joints keep their listing (`RestStatic`) while only
    /// poses and parts move, and list again for a joint's C0; an
    /// attachment's frame is read when something places them again, as
    /// when every joint was read again each time.
    #[test]
    fn kept_rest_joints_follow_c0_and_attachment_writes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(0.0, 10.0, 0.0)),
        );
        let body = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let sight = d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", at(0.0, 0.0, 0.0)));
        let joint = d.dom.insert(
            body,
            InstanceBuilder::new("Motor6D")
                .with_property("Part0", root)
                .with_property("Part1", body)
                .with_property("C0", at(0.0, 0.0, -1.0)),
        );
        let a0 = d.dom.insert(body, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 2.0, 0.0)));
        let a1 = d.dom.insert(sight, InstanceBuilder::new("Attachment").with_property("CFrame", at(0.0, 0.0, 0.0)));
        d.dom.insert(
            sight,
            InstanceBuilder::new("RigidConstraint").with_property("Attachment0", a0).with_property("Attachment1", a1),
        );
        d.mark_all();
        let mut cj = ClientJoints::default();
        let pos = |d: &Document, p| cframe(d, p, ukey!("CFrame")).unwrap().pos;
        let set = |d: &mut Document, r: Ref, k: &str, v: CFrame| {
            d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(k), Variant::CFrame(v));
            d.mark_prop(r, ustr(k));
        };
        let none = Default::default();
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(0.0, 10.0, -1.0));
        assert_eq!(pos(&d, sight), Vec3::new(0.0, 12.0, -1.0));
        set(&mut d, joint, "Transform", at(1.0, 0.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 10.0, -1.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -1.0));
        set(&mut d, joint, "C0", at(0.0, 0.0, -3.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 10.0, -3.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -3.0));
        // (an attachment isn't one of the reads that place them again)
        set(&mut d, a0, "CFrame", at(0.0, 4.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 12.0, -3.0));
        set(&mut d, root, "CFrame", at(0.0, 20.0, 0.0));
        cj.solve(&mut d, &none);
        assert_eq!(pos(&d, body), Vec3::new(1.0, 20.0, -3.0));
        assert_eq!(pos(&d, sight), Vec3::new(1.0, 24.0, -3.0));
    }

    fn turned(x: f32, y: f32, z: f32, yaw: f32, pitch: f32) -> CFrame {
        Xform { pos: Vec3::new(x, y, z), rot: glam::Mat3::from_rotation_y(yaw) * glam::Mat3::from_rotation_x(pitch) }.to_cframe()
    }

    /// A character the server simulates: Humanoid, HumanoidRootPart at
    /// `root_at`, a Torso and four limbs on Motor6Ds whose Transforms
    /// depend on `seed`, and an anchored part jointed to a limb (a pose
    /// never moves it). Returns its root, its joints and its parts.
    fn character(d: &mut Document, root_at: CFrame, seed: f32) -> (Ref, Vec<Ref>, Vec<Ref>) {
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let part = |d: &mut Document, name: &str, size: Vector3| {
            d.dom.insert(
                model,
                InstanceBuilder::new("Part").with_name(name).with_property("Size", size).with_property("CFrame", at(0.0, 0.0, 0.0)),
            )
        };
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                .with_property("CFrame", root_at),
        );
        let torso = part(d, "Torso", Vector3::new(2.0, 2.0, 1.0));
        let mut joints = Vec::new();
        let mut parts = vec![torso];
        let motor = |d: &mut Document, p0: Ref, p1: Ref, c0: CFrame, c1: CFrame, t: CFrame| {
            d.dom.insert(
                p1,
                InstanceBuilder::new("Motor6D")
                    .with_property("Part0", p0)
                    .with_property("Part1", p1)
                    .with_property("C0", c0)
                    .with_property("C1", c1)
                    .with_property("Transform", t),
            )
        };
        joints.push(motor(d, root, torso, at(0.0, 0.0, 0.0), at(0.0, 0.0, 0.0), turned(0.0, 0.0, 0.0, seed, 0.0)));
        for (i, (name, x, y)) in [("Left Arm", -1.5, 0.5), ("Right Arm", 1.5, 0.5), ("Left Leg", -0.5, -1.0), ("Right Leg", 0.5, -1.0)].into_iter().enumerate() {
            let limb = part(d, name, Vector3::new(1.0, 2.0, 1.0));
            let t = turned(0.0, 0.0, 0.0, 0.1 * i as f32, seed * (i as f32 + 1.0));
            joints.push(motor(d, torso, limb, at(x, y, 0.0), at(0.0, 1.0, 0.0), t));
            parts.push(limb);
        }
        let post = d.dom.insert(
            model,
            InstanceBuilder::new("Part").with_property("Anchored", true).with_property("CFrame", at(0.0, -50.0, 0.0)),
        );
        d.dom.insert(
            post,
            InstanceBuilder::new("Weld").with_property("Part0", parts[1]).with_property("Part1", post).with_property("C0", at(0.0, -1.0, 0.0)),
        );
        parts.push(post);
        (root, joints, parts)
    }

    fn replicated(d: &Document) -> rustudio_core::RefMap {
        d.dom.descendants_of(d.dom.root_ref()).map(|i| (i.referent(), i.referent())).collect()
    }

    /// Forty characters posed at once (on the pose threads) land exactly
    /// where each one posed alone (on the calling thread) puts it, bit for
    /// bit, frame after frame as their Transforms change.
    #[test]
    fn rigs_posed_in_parallel_match_a_serial_solve() {
        let count = 40;
        assert!(count >= rustudio_core::mech::POSE_PARALLEL_MIN_RIGS);
        let place = |i: usize| turned(i as f32 * 7.0, 3.0, -(i as f32) * 3.0, i as f32 * 0.3, 0.0);
        let mut all = Document::new_place();
        let rigs: Vec<_> = (0..count).map(|i| character(&mut all, place(i), i as f32 * 0.05)).collect();
        let mut alone: Vec<(Document, (Ref, Vec<Ref>, Vec<Ref>))> = (0..count)
            .map(|i| {
                let mut d = Document::new_place();
                let rig = character(&mut d, place(i), i as f32 * 0.05);
                (d, rig)
            })
            .collect();
        let all_map = replicated(&all);
        all.mark_all();
        let mut cj = ClientJoints::default();
        let mut alone_cj: Vec<ClientJoints> = (0..count).map(|_| ClientJoints::default()).collect();
        for frame in 0..6 {
            if frame > 0 {
                let t = turned(0.0, 0.0, 0.0, 0.2 * frame as f32, -0.1 * frame as f32);
                for (i, (_, joints, _)) in rigs.iter().enumerate() {
                    let j = joints[1 + i % 4];
                    all.dom.get_by_ref_mut(j).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(t));
                    all.mark_prop(j, ustr("Transform"));
                    let (d, (_, aj, _)) = &mut alone[i];
                    let j = aj[1 + i % 4];
                    d.dom.get_by_ref_mut(j).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(t));
                    d.mark_prop(j, ustr("Transform"));
                }
            }
            cj.solve(&mut all, &all_map);
            for (i, (d, (_, _, parts))) in alone.iter_mut().enumerate() {
                if frame == 0 {
                    d.mark_all();
                }
                let map = replicated(d);
                alone_cj[i].solve(d, &map);
                for (k, &p) in parts.iter().enumerate() {
                    let got = all.dom.get_by_ref(rigs[i].2[k]).unwrap().properties.get(&ustr("CFrame"));
                    let want = d.dom.get_by_ref(p).unwrap().properties.get(&ustr("CFrame"));
                    assert_eq!(got, want, "rig {i} part {k} frame {frame}");
                }
            }
        }
        // (the limbs moved: a pose happened)
        let limb = cframe(&all, rigs[0].2[1], ukey!("CFrame")).unwrap().pos;
        assert!(limb.length() > 1.0, "{limb:?}");
        // (the anchored part stayed)
        assert_eq!(cframe(&all, rigs[0].2[5], ukey!("CFrame")).unwrap().pos, Vec3::new(0.0, -50.0, 0.0));
    }

    fn view() -> LodView {
        LodView { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY, fov_y: 70f32.to_radians(), aspect_hw: 9.0 / 16.0 }
    }

    /// Roblox's animation LOD rates for a character-sized rig (radius 2.5)
    /// on a 16:9 screen at the default FieldOfView 70, the camera looking
    /// along −Z: in view it is posed every frame until its screen coverage
    /// drops (to ~350 studs), then every n-th frame up to every 8th; out of
    /// view every 4th, unless the camera is within √10 studs.
    #[test]
    fn lod_strides_follow_roblox() {
        let v = view();
        let ahead = |d: f32| lod_stride(&v, Vec3::new(0.0, 0.0, -d), 2.5);
        assert_eq!(ahead(50.0), 1);
        assert_eq!(ahead(150.0), 1);
        assert_eq!(ahead(300.0), 1);
        // 600 studs: coverage 6.3e-5 → 1/c − 1 ≈ 15,970 → proportion 2.66 → every 6th.
        assert_eq!(ahead(600.0), 6);
        assert_eq!(ahead(3000.0), 8);
        let behind = |d: f32| lod_stride(&v, Vec3::new(0.0, 0.0, d), 2.5);
        assert_eq!(behind(1.0), 1);
        assert_eq!(behind(50.0), 4);
        assert_eq!(behind(150.0), 4);
        // (beside the view's edge, out of it)
        assert_eq!(lod_stride(&v, Vec3::new(200.0, 0.0, -20.0), 2.5), 4);
        // A tiny rig in view is measured by distance: the LOD distances
        // 100 and 200 studs (squared ramp) — every 2nd frame at ~158,
        // every 4th at 200, every 8th from ~265.
        let small = |d: f32| lod_stride(&v, Vec3::new(0.0, 0.0, -d), 0.01);
        assert_eq!(small(100.0), 1);
        assert_eq!(small(170.0), 2);
        assert_eq!(small(201.0), 4);
        assert_eq!(small(300.0), 8);
    }

    /// A character out of view 50 studs behind the camera, its Transform
    /// changing every frame, is posed every 4th frame (after its first
    /// pose); the peer's own character is posed every frame wherever it is.
    #[test]
    fn far_rigs_are_posed_at_the_lod_rate() {
        let posed_frames = |own: bool| {
            let mut d = Document::new_place();
            let (root, joints, parts) = character(&mut d, at(0.0, 0.0, 50.0), 0.0);
            let map = replicated(&d);
            d.mark_all();
            let mut cj = ClientJoints::default();
            cj.set_lod(Lod::Roblox);
            cj.set_view(Some(view()));
            cj.set_own_root(own.then_some(root));
            cj.solve(&mut d, &map);
            let limb = |d: &Document| cframe(d, parts[1], ukey!("CFrame")).unwrap();
            let mut last = limb(&d);
            let mut posed = 0;
            for frame in 1..=16 {
                let t = turned(0.0, 0.0, 0.0, 0.0, 0.05 * frame as f32);
                d.dom.get_by_ref_mut(joints[1]).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(t));
                d.mark_prop(joints[1], ustr("Transform"));
                cj.solve(&mut d, &map);
                let now = limb(&d);
                if now.pos != last.pos || now.rot != last.rot {
                    posed += 1;
                }
                last = now;
            }
            posed
        };
        assert_eq!(posed_frames(false), 4);
        assert_eq!(posed_frames(true), 16);
    }

    /// A client-only accessory parented outside the character (in a Workspace
    /// Folder) and attached to a character limb via WeldConstraint must update
    /// in the same `solve()` call when only `HumanoidRootPart.CFrame` (e.g.
    /// sub-tick interpolation or shift-lock rotation) or a `Motor6D.Transform`
    /// is marked — even when the limb itself was not marked beforehand.
    #[test]
    fn external_weld_follows_rig_root_and_transform_changes() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let character = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let hum = d.dom.insert(character, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            character,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let torso = d.dom.insert(
            character,
            InstanceBuilder::new("Part")
                .with_name("UpperTorso")
                .with_property("CFrame", at(0.0, 6.0, 0.0)),
        );
        let waist = d.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", root)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 1.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0))
                .with_property("Transform", at(0.0, 0.0, 0.0)),
        );
        // Client-only folder & accessory outside the character model.
        let visuals = d.dom.insert(ws, InstanceBuilder::new("Folder").with_name("EquippedItemVisuals"));
        let acc_model = d.dom.insert(visuals, InstanceBuilder::new("Model").with_name("Necklace"));
        let handle = d.dom.insert(
            acc_model,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("CFrame", at(0.0, 6.5, -0.5)),
        );
        d.dom.insert(
            acc_model,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", torso)
                .with_property("Part1", handle),
        );
        let replicated: rustudio_core::RefMap =
            [character, hum, root, torso, waist].into_iter().map(|r| (r, r)).collect();
        d.mark_all();

        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &replicated);
        let pos = |doc: &Document, p| cframe(doc, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, torso) - Vec3::new(0.0, 6.0, 0.0)).length() < 1e-4);
        assert!((pos(&d, handle) - Vec3::new(0.0, 6.5, -0.5)).length() < 1e-4);

        // 1) Move ONLY HumanoidRootPart (UpperTorso is NOT marked).
        d.dom
            .get_by_ref_mut(root)
            .unwrap()
            .properties
            .insert(ustr("CFrame"), Variant::CFrame(at(10.0, 5.0, -3.0)));
        d.mark_prop(root, ustr("CFrame"));
        cj.solve(&mut d, &replicated);
        assert!(
            (pos(&d, torso) - Vec3::new(10.0, 6.0, -3.0)).length() < 1e-4,
            "torso did not follow root: {:?}",
            pos(&d, torso)
        );
        assert!(
            (pos(&d, handle) - Vec3::new(10.0, 6.5, -3.5)).length() < 1e-4,
            "external welded accessory trailed behind root move: {:?}",
            pos(&d, handle)
        );

        // 2) Rotate ONLY Waist.Transform by 90° around Y (neither root nor torso is marked).
        let rot_y90 = CFrame::new(
            Vector3::new(0.0, 0.0, 0.0),
            Matrix3 {
                x: Vector3::new(0.0, 0.0, -1.0),
                y: Vector3::new(0.0, 1.0, 0.0),
                z: Vector3::new(1.0, 0.0, 0.0),
            },
        );
        d.dom
            .get_by_ref_mut(waist)
            .unwrap()
            .properties
            .insert(ustr("Transform"), Variant::CFrame(rot_y90));
        d.mark_prop(waist, ustr("Transform"));
        cj.solve(&mut d, &replicated);
        // Matrix3 rows [(0,0,-1), (0,1,0), (1,0,0)] rotate local (0, +0.5, -0.5) to (+0.5, +0.5, 0) from torso (10, 6, -3).
        assert!(
            (pos(&d, handle) - Vec3::new(10.5, 6.5, -3.0)).length() < 1e-4,
            "external welded accessory did not follow Motor6D.Transform: {:?}",
            pos(&d, handle)
        );
    }

    /// When a script creates a `WeldConstraint` attached to an animated limb,
    /// `CFrame0` + `State` bit 2 are latched at activation time. If the rig's
    /// root or `Motor6D.Transform` updates before `ClientJoints::solve` first
    /// sees the weld, `pose_rigs_with` moves the limb before `solve_rest` runs,
    /// so `ClientJoints` must honor `CFrame0` instead of re-capturing a drifted
    /// `Part0⁻¹ · Part1`. Updating `CFrame0` later (e.g. via `Part.Position`)
    /// must also refresh the solved offset.
    #[test]
    fn weld_constraint_uses_latched_cframe0_when_limb_moves_before_first_solve() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let character = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let hum = d.dom.insert(character, InstanceBuilder::new("Humanoid"));
        let root = d.dom.insert(
            character,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", at(0.0, 5.0, 0.0)),
        );
        let torso = d.dom.insert(
            character,
            InstanceBuilder::new("Part")
                .with_name("UpperTorso")
                .with_property("CFrame", at(0.0, 6.0, 0.0)),
        );
        let waist = d.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_name("Waist")
                .with_property("Part0", root)
                .with_property("Part1", torso)
                .with_property("C0", at(0.0, 1.0, 0.0))
                .with_property("C1", at(0.0, 0.0, 0.0))
                .with_property("Transform", at(0.0, 0.0, 0.0)),
        );
        let replicated: rustudio_core::RefMap =
            [character, hum, root, torso, waist].into_iter().map(|r| (r, r)).collect();
        d.mark_all();

        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &replicated);

        // Script spawns an external welded accessory at localOffset = (0, 0.5, -0.8)
        // from torso (0, 6, 0), latching CFrame0 + State=3.
        let visuals = d.dom.insert(ws, InstanceBuilder::new("Folder").with_name("ExternalVisuals"));
        let handle = d.dom.insert(
            visuals,
            InstanceBuilder::new("Part")
                .with_name("Necklace")
                .with_property("CFrame", at(0.0, 6.5, -0.8)),
        );
        let weld = d.dom.insert(
            handle,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", torso)
                .with_property("Part1", handle)
                .with_property("CFrame0", at(0.0, 0.5, -0.8))
                .with_property("State", Variant::Int32(3)),
        );
        d.mark_tree(visuals);

        // Before ClientJoints::solve runs, Animator advances Waist.Transform
        // (tilting/shifting torso by 0.2 studs in X).
        d.dom
            .get_by_ref_mut(waist)
            .unwrap()
            .properties
            .insert(ustr("Transform"), Variant::CFrame(at(0.2, 0.0, 0.0)));
        d.mark_prop(waist, ustr("Transform"));

        cj.solve(&mut d, &replicated);
        let pos = |doc: &Document, p| cframe(doc, p, ukey!("CFrame")).unwrap().pos;
        assert!((pos(&d, torso) - Vec3::new(0.2, 6.0, 0.0)).length() < 1e-4);
        assert!(
            (pos(&d, handle) - Vec3::new(0.2, 6.5, -0.8)).length() < 1e-4,
            "weld drifted from latched CFrame0: {:?}",
            pos(&d, handle)
        );

        // Later updating CFrame0 (as Part.Position does) updates the solved pose.
        d.dom
            .get_by_ref_mut(weld)
            .unwrap()
            .properties
            .insert(ustr("CFrame0"), Variant::CFrame(at(0.0, 1.0, -0.4)));
        d.mark_prop(weld, ustr("CFrame0"));
        cj.solve(&mut d, &replicated);
        assert!(
            (pos(&d, handle) - Vec3::new(0.2, 7.0, -0.4)).length() < 1e-4,
            "updated CFrame0 did not take effect: {:?}",
            pos(&d, handle)
        );
    }

    #[test]
    fn solve_rest_skips_rebuild_on_unrelated_tree_mutations() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let anchor = d.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Anchor")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("CFrame", Variant::CFrame(at(10.0, 5.0, 0.0))),
        );
        let child = d.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Child")
                .with_property("Anchored", Variant::Bool(false)),
        );
        let _weld = d.dom.insert(
            anchor,
            InstanceBuilder::new("Weld")
                .with_property("Part0", Variant::Ref(anchor))
                .with_property("Part1", Variant::Ref(child))
                .with_property("C0", Variant::CFrame(at(0.0, 2.0, 0.0))),
        );
        let pos = |d: &Document, r: Ref| cframe(d, r, ukey!("CFrame")).unwrap().pos;
        let c2s = rustudio_core::RefMap::default();
        let mut cj = ClientJoints::default();
        d.mark_all();
        cj.solve(&mut d, &c2s);
        assert!((pos(&d, child) - Vec3::new(10.0, 7.0, 0.0)).length() < 1e-4);
        assert!(cj.rest_static.is_some());

        // Inserting and removing an unrelated VFX folder/part must keep `rest_static` intact.
        let vfx = d.dom.insert(ws, InstanceBuilder::new("Part").with_name("Vfx"));
        d.mark_tree(vfx);
        cj.solve(&mut d, &c2s);
        assert!(cj.rest_static.is_some(), "unrelated part creation must not drop rest_static");
        d.dom.destroy(vfx);
        d.mark_tree(vfx);
        cj.solve(&mut d, &c2s);
        assert!(cj.rest_static.is_some(), "unrelated part removal must not drop rest_static");

        // Moving the anchored part must still update the welded child immediately.
        d.set_prop_live(anchor, ustr("CFrame"), Variant::CFrame(at(20.0, 5.0, 0.0)));
        cj.solve(&mut d, &c2s);
        assert!((pos(&d, child) - Vec3::new(20.0, 7.0, 0.0)).length() < 1e-4);
    }

    /// Timing of 200 characters' poses with every limb's Transform changing
    /// each frame (run with --ignored --nocapture; RUSTUDIO_POSE_THREADS=1
    /// for the calling thread alone).
    #[test]
    #[ignore]
    fn pose_many_rigs_timing() {
        let mut d = Document::new_place();
        let rigs: Vec<_> = (0..200).map(|i| character(&mut d, turned(i as f32 * 5.0, 3.0, 0.0, 0.0, 0.0), i as f32 * 0.01)).collect();
        let map = replicated(&d);
        d.mark_all();
        let mut cj = ClientJoints::default();
        cj.solve(&mut d, &map);
        let mut times = Vec::new();
        for frame in 0..120 {
            let t = turned(0.0, 0.0, 0.0, 0.01 * frame as f32, 0.02 * frame as f32);
            for (_, joints, _) in &rigs {
                for &j in &joints[1..] {
                    d.dom.get_by_ref_mut(j).unwrap().properties.insert(ustr("Transform"), Variant::CFrame(t));
                    d.mark_prop(j, ustr("Transform"));
                }
            }
            let start = std::time::Instant::now();
            cj.solve(&mut d, &map);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        println!("200 rigs: mean {mean:.3} ms, p50 {:.3}, worst {:.3}", times[60], times[119]);
    }
}
