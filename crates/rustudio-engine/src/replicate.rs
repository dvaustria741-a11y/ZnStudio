//! Server → client replication for Play, following Roblox's documented
//! model: everything except ServerStorage and ServerScriptService contents
//! and Cameras (with what they hold, `NEVER_REPLICATED`) replicates to the
//! client; property changes, creations, reparents and destroys stream over;
//! client changes stay on the client.

use std::collections::{HashMap, VecDeque};
use rustudio_core::time::{Duration, Instant};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, Ustr, WeakDom};

use rustudio_core::apply_budget::ApplyBudget;
use rustudio_core::doc::Document;
use crate::runtime::domains::media::playback;
use crate::runtime::{RemoteMsg, RepOp, Runtime};
use crate::replicate_streaming::{self, Streaming};

#[path = "replicate_peer.rs"]
mod peer;
pub use peer::Departure;

#[path = "replicate_arrival.rs"]
mod arrival;
pub use arrival::{place_arrives, services_of};

pub use crate::replicate_streaming::{
    enabled as streaming_enabled, pauses_at_join, sample_stream_pressure, SharedStreamingIndex,
    StreamRequest, StreamingIndex,
};

/// Services whose contents never reach the client.
pub const SERVER_ONLY: &[&str] = &["ServerStorage", "ServerScriptService"];

/// Classes that never replicate, and so neither does anything under them
/// (its parent never exists on the client). Each client makes its own
/// Workspace.CurrentCamera instead. [verified: Studio 0.747
/// `MegaReplicator::crashIfQueueingNoReplicateObject` aborts with "Queueing
/// never replicate instance!" when the class descriptor's flag word (
/// copied from the class's registration attributes) has neither bit 0x2 nor
/// 0x4; Camera registers 0x119 (neither), as ServerStorage 0x109 does, while
/// Folder, Part, Workspace, ViewportFrame and ObjectValue register 0x11b and
/// PlayerGui 0x105. API dump: Camera is tagged NotReplicated.]
pub const NEVER_REPLICATED: &[&str] = &["Camera"];

/// Containers directly under a `Player` that replicate ONLY to that owning
/// player, never to other clients (Roblox replication model: each client sees
/// other `Player` objects, their `leaderstats`, `Backpack`, `StarterGear`, and
/// `Character` in `Workspace`, but never another player's `PlayerGui` or
/// `PlayerScripts`).
pub const PLAYER_PRIVATE_CONTAINERS: &[&str] = &[
    "PlayerGui",
    "PlayerScripts",
];

/// Properties that never replicate: the client keeps its own value (a
/// server Camera would be unknown there anyway; a client works its
/// Player.Team out from TeamColor and Neutral). [verified: API dump tags
/// Workspace.CurrentCamera, ViewportFrame.CurrentCamera and Player.Team
/// NotReplicated] A joint's Transform stays on the side that wrote it: each
/// side's Animator poses its own rigs (REE src/loopback/replicate.rs
/// NOT_REPLICATED; tools/parity/expected/loopback/animation_replication.txt
/// "E RigS Motor6D transform identity true").
const NOT_REPLICATED_PROPS: &[(&str, &str)] = &[
    ("Workspace", "CurrentCamera"),
    ("ViewportFrame", "CurrentCamera"),
    ("Player", "Team"),
    ("BasePart", "LocalTransparencyModifier"),
    ("Motor6D", "Transform"),
    ("AnimationConstraint", "Transform"),
    ("Bone", "Transform"),
];

/// Services whose children replicate from server to client (adapted from
/// roblox-engine-emulator loopback/replicate.rs & probes/loopback/replicated_services.luau).
/// `ReplicatedFirst` replicates only at initial join, not after.
const REPLICATED_SERVICES: &[&str] = &[
    "Workspace",
    "ReplicatedStorage",
    "ReplicatedFirst",
    "Lighting",
    "Players",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "Teams",
    "SoundService",
    "Chat",
    "TextChatService",
    "LocalizationService",
    "MaterialService",
    "TestService",
    "InsertService",
    "MarketplaceService",
    "ProximityPromptService",
    "PolicyService",
    "RobloxReplicatedStorage",
    // (legacy unions' `CSGK…` meshes) [verified: Studio 0.750, a Folder put
    // in the server's CSGDictionaryService reached the client's]
    "CSGDictionaryService",
];

/// Whether a service's children replicate from server to client.
pub fn replicated_service(class: &str) -> bool {
    REPLICATED_SERVICES.contains(&class)
}

fn is_not_replicated_prop(class: &str, prop: &str) -> bool {
    NOT_REPLICATED_PROPS
        .iter()
        .any(|(base, p)| *p == prop && (*base == class || rustudio_core::doc::is_a(class, base)))
}

// ---------------------------------------------------------- CFrame wire encoding
// Adapted from roblox-engine-emulator (project/received.rs & loopback/wire.rs):
// CFrames crossing replication or remotes encode axis-aligned rotations via an
// orientation id and all other rotations as a 15-bit smallest-three quaternion.

type Rot = [[f32; 3]; 3];

fn unit_axis(rows: &Rot, column: usize) -> Option<(usize, f32)> {
    (0..3).find_map(|row| match rows[row][column] {
        1.0 => Some((row, 1.0)),
        -1.0 => Some((row, -1.0)),
        _ => None,
    })
}

fn from_axes(x: (usize, f32), y: (usize, f32)) -> Rot {
    let axis = |(index, sign): (usize, f32)| {
        let mut v = [0.0f32; 3];
        v[index] = sign;
        v
    };
    let (x, y) = (axis(x), axis(y));
    let z = [x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]];
    [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]]
}

fn quat_from_rot(r: &Rot) -> [f32; 4] {
    let trace = (r[0][0] + r[1][1]) + r[2][2];
    if trace > 0.0 {
        let s = (trace + 1.0).sqrt();
        let k = 0.5 / s;
        return [(r[2][1] - r[1][2]) * k, (r[0][2] - r[2][0]) * k, (r[1][0] - r[0][1]) * k, s * 0.5];
    }
    let i = if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        0
    } else if r[1][1] > r[2][2] {
        1
    } else {
        2
    };
    let (j, k3) = ((i + 1) % 3, (i + 2) % 3);
    let (first, second) = (j.min(k3), j.max(k3));
    let s = (((1.0 + r[i][i]) - r[first][first]) - r[second][second]).sqrt();
    let mut q = [0.0f32; 4];
    q[i] = s * 0.5;
    let k = 0.5 / s;
    q[3] = (r[k3][j] - r[j][k3]) * k;
    q[j] = (r[j][i] + r[i][j]) * k;
    q[k3] = (r[k3][i] + r[i][k3]) * k;
    q
}

fn rot_from_quat(q: [f32; 4]) -> Rot {
    let dot = (q[0] * q[0] + q[1] * q[1]) + (q[2] * q[2] + q[3] * q[3]);
    let k = 1.0 / dot.sqrt();
    let [x, y, z, w] = q.map(|c| c * k);
    let (x2, y2, z2) = (x + x, y + y, z + z);
    let (xx, xy, xz) = (x * x2, x * y2, x * z2);
    let (yy, yz, zz) = (y * y2, y * z2, z * z2);
    let (wx, wy, wz) = (w * x2, w * y2, w * z2);
    [[1.0 - (yy + zz), xy - wz, xz + wy], [xy + wz, 1.0 - (xx + zz), yz - wx], [xz - wy, yz + wx, 1.0 - (xx + yy)]]
}

fn replicated_rot(rows: Rot) -> Rot {
    if let (Some(x), Some(y)) = (unit_axis(&rows, 0), unit_axis(&rows, 1)) {
        return from_axes(x, y);
    }
    let q = quat_from_rot(&rows);
    let dot = (q[0] * q[0] + q[1] * q[1]) + (q[2] * q[2] + q[3] * q[3]);
    let k = 1.0 / dot.sqrt();
    let mut q = q.map(|v| v * k);
    let mut big = 0;
    for i in 1..4 {
        if q[i].abs() > q[big].abs() {
            big = i;
        }
    }
    if q[big] < 0.0 {
        q = q.map(|v| -v);
    }
    const STEPS: f32 = 16383.0;
    let scale = STEPS * std::f32::consts::SQRT_2;
    let mut out = [0.0f32; 4];
    let mut squares = 0.0f32;
    let mut first = true;
    for i in 0..4 {
        if i == big {
            continue;
        }
        let steps = (q[i] * scale + 0.5).floor();
        let steps = if steps.is_nan() { 0.0 } else { steps };
        out[i] = (steps / STEPS) * std::f32::consts::FRAC_1_SQRT_2;
        squares = if first { out[i] * out[i] } else { squares + out[i] * out[i] };
        first = false;
    }
    out[big] = (1.0 - squares).max(0.0).sqrt();
    rot_from_quat(out)
}

fn attribute_replicated_rot(rows: Rot) -> Rot {
    let axis = |column: usize| {
        let at = unit_axis(&rows, column)?;
        (0..3).all(|row| row == at.0 || rows[row][column] == 0.0).then_some(at)
    };
    match (axis(0), axis(1), axis(2)) {
        (Some(x), Some(y), Some(z)) if x.0 != y.0 && x.0 != z.0 && y.0 != z.0 => from_axes(x, y),
        _ => rows,
    }
}

/// Encodes a `CFrame` as it crosses the Roblox network wire (adapted from
/// `roblox-engine-emulator` `project/received.rs`).
pub fn replicated_cframe(cf: &rbx_dom_weak::types::CFrame, attribute: bool) -> rbx_dom_weak::types::CFrame {
    let o = &cf.orientation;
    let rows = [[o.x.x, o.x.y, o.x.z], [o.y.x, o.y.y, o.y.z], [o.z.x, o.z.y, o.z.z]];
    let out = if attribute { attribute_replicated_rot(rows) } else { replicated_rot(rows) };
    let row = |r: [f32; 3]| rbx_dom_weak::types::Vector3::new(r[0], r[1], r[2]);
    rbx_dom_weak::types::CFrame::new(cf.position, rbx_dom_weak::types::Matrix3::new(row(out[0]), row(out[1]), row(out[2])))
}

/// Applies wire encoding to a property `Variant` (CFrames and Attributes).
/// A CFrame is then stored as the client stores one a script writes there:
/// an Attachment's orthonormalized from its axes, a part's and a joint's
/// past their tolerances (REE src/loopback/wire.rs portable_property;
/// tools/parity/expected/loopback/cframe_wire.txt "Attachment").
fn wire_prop_variant(class: &str, prop: &str, v: Variant) -> Variant {
    match v {
        Variant::CFrame(cf) => {
            use rustudio_core::math::{cf32, Xform};
            let cf = replicated_cframe(&cf, false);
            let stored = if prop != "CFrame" && !matches!(prop, "C0" | "C1") {
                None
            } else if prop == "CFrame" && rustudio_core::doc::is_a(class, "Attachment") {
                Some(cf32::stored_attachment(Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::IDENTITY }, Xform::from_cframe(&cf)))
            } else if prop == "CFrame" && rustudio_core::doc::is_a(class, "BasePart") {
                Some(cf32::stored_part(Xform::from_cframe(&cf)))
            } else if prop != "CFrame" && rustudio_core::doc::is_a(class, "JointInstance") {
                Some(cf32::stored_joint(Xform::from_cframe(&cf)))
            } else {
                None
            };
            Variant::CFrame(stored.map_or(cf, |x| x.to_cframe()))
        }
        Variant::OptionalCFrame(Some(cf)) => Variant::OptionalCFrame(Some(replicated_cframe(&cf, false))),
        Variant::Attributes(mut attrs) => {
            let mut updates: Vec<(String, Variant)> = Vec::new();
            for (k, av) in attrs.iter() {
                if let Variant::CFrame(cf) = av {
                    updates.push((k.clone(), Variant::CFrame(replicated_cframe(cf, true))));
                }
            }
            for (k, av) in updates {
                attrs.insert(k, av);
            }
            Variant::Attributes(attrs)
        }
        other => other,
    }
}

/// Studio rounds underflows on the wire to signed zero.
#[inline]
fn flush_sub_f32(x: f32) -> f32 {
    if x != 0.0 && x.abs() < f32::MIN_POSITIVE { 0.0_f32.copysign(x) } else { x }
}

/// Applies Roblox wire encoding to remote arguments in place.
pub fn wire_xfer(args: &mut [crate::runtime::Xfer]) {
    for a in args.iter_mut() {
        match a {
            crate::runtime::Xfer::V3(v) => {
                v.x = flush_sub_f32(v.x);
                v.y = flush_sub_f32(v.y);
                v.z = flush_sub_f32(v.z);
            }
            crate::runtime::Xfer::V2(v) => {
                v.x = flush_sub_f32(v.x);
                v.y = flush_sub_f32(v.y);
            }
            crate::runtime::Xfer::CF(xf) => {
                xf.pos.x = flush_sub_f32(xf.pos.x);
                xf.pos.y = flush_sub_f32(xf.pos.y);
                xf.pos.z = flush_sub_f32(xf.pos.z);
                let x = xf.rot.x_axis;
                let y = xf.rot.y_axis;
                let z = xf.rot.z_axis;
                let rows = [[x.x, y.x, z.x], [x.y, y.y, z.y], [x.z, y.z, z.z]];
                let out = replicated_rot(rows);
                xf.rot = glam::Mat3::from_cols(
                    glam::Vec3::new(out[0][0], out[1][0], out[2][0]),
                    glam::Vec3::new(out[0][1], out[1][1], out[2][1]),
                    glam::Vec3::new(out[0][2], out[1][2], out[2][2]),
                );
            }
            crate::runtime::Xfer::Array(items) => {
                wire_xfer(items);
            }
            crate::runtime::Xfer::Dict(entries) => {
                for (_, v) in entries.iter_mut() {
                    wire_xfer(std::slice::from_mut(v));
                }
            }
            _ => {}
        }
    }
}
fn never_replicated(dom: &WeakDom, r: Ref) -> bool {
    dom.get_by_ref(r).is_some_and(|i| NEVER_REPLICATED.contains(&i.class.as_str()))
}

fn is_other_player_private(dom: &WeakDom, r: Ref, for_player: Option<Ref>) -> bool {
    let Some(for_player) = for_player else {
        return false;
    };
    let Some(i) = dom.get_by_ref(r) else {
        return false;
    };
    if !PLAYER_PRIVATE_CONTAINERS.contains(&i.class.as_str()) {
        return false;
    }
    let parent = i.parent();
    parent.is_some()
        && parent != for_player
        && dom.get_by_ref(parent).is_some_and(|p| p.class == "Player")
}

/// Deduplication key for queued per-instance updates (properties, attributes
/// and tags share separate namespaces so an attribute named "Name" never
/// collides with the property `Name`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RepKey {
    Prop(Ustr),
    Attr(Ustr),
    Tag(Ustr),
}

/// Server ↔ client instance pairs, and the changes on their way over.
#[derive(Default)]
pub struct RepMap {
    pub s2c: rustudio_core::RefMap,
    pub c2s: rustudio_core::RefMap,
    /// Server `Player` ref this replication channel belongs to (`None`
    /// before the player joins or in single-client tests that don't set one).
    /// Used to filter other players' private containers (`PlayerGui`,
    /// `PlayerScripts`, `StarterGear`, `Backpack`).
    pub for_player: Option<Ref>,
    /// True once this client's initial join snapshot has been delivered (after
    /// which `ReplicatedFirst` children no longer replicate).
    pub joined: bool,
    /// Server ↔ client pairs for instances currently hidden from this client
    /// (reparented to nil, ServerStorage, or another player's PlayerGui) so
    /// returning them to a replicated parent reuses the same client Instance.
    hidden: rustc_hash::FxHashMap<Ref, Ref>,
    hidden_client: rustc_hash::FxHashMap<Ref, Ref>,
    /// Previously shared instances referenced by remotes after a deletion.
    /// These ids are not in the active maps that pin instances during GC.
    retired: rustudio_core::RefMap,
    retired_client: rustudio_core::RefMap,
    /// Reliable calls already in flight may target a newly detached remote.
    detached_events: rustudio_core::RefMap,
    /// The server remotes with calls sent this frame, not yet delivered
    /// (set before each replication pass): a destroy of their copies only
    /// takes them out of the tree (`RepOp::Destroy` in `apply_op`).
    pub calls_in_flight: Vec<Ref>,
    /// Copies the client knows found below a new tree as it was copied:
    /// each comes back under its parent's copy once the tree is in place
    /// (`copy_subtree`, `restore_hidden`).
    reentering: Vec<(Ref, Ref)>,
    /// What each server destroy took below its instance, with the parents
    /// and in its lists' order (`World::destroyed_trees`).
    pub destroyed_trees: rustc_hash::FxHashMap<Ref, Vec<(Ref, Ref)>>,
    streaming: Option<Streaming>,
    host_stream: Option<Box<peer::Host>>,
    guest_stream: Option<Box<peer::Guest>>,
    /// Live server changes not yet applied to the client, oldest first.
    /// Always drains ahead of Workspace streaming arrivals so character motion,
    /// property edits, and reliable remotes never suffer head-of-line blocking.
    queue: VecDeque<Pending>,
    /// Urgent Workspace streaming arrivals (`StreamingMinRadius`, active
    /// `RequestStreamAroundAsync` calls, `GameplayPaused` recovery, persistent
    /// models), drained after `queue` and ahead of background `stream_queue`.
    stream_urgent: VecDeque<Pending>,
    /// Background `StreamingTargetRadius` Workspace streaming arrivals, drained
    /// within a tight per-tick streaming budget and paused under peer backpressure.
    stream_queue: VecDeque<Pending>,
    /// Ops enqueued so far across all lanes (monotonic sequence number).
    seq: u64,
    /// Prop / Attr / Tag / CFrame ops waiting in the queue (a newer one adds
    /// nothing: the value is read from the server when the op is applied).
    queued_props: rustc_hash::FxHashSet<(Ref, RepKey)>,
    /// Streaming arrival refs already waiting in `stream_urgent` / `stream_queue`
    /// (prevents repeated `update_streaming` steps from re-enqueuing duplicates).
    queued_arrivals: rustc_hash::FxHashSet<Ref>,
    /// Pause area already promoted from `stream_queue` into `stream_urgent`.
    promoted_pause_area: Option<([i32; 3], [i32; 3])>,
    /// True when the local in-process peer has unread `HostMsg::Update`s queued,
    /// pausing background `stream_queue` arrivals until the guest catches up.
    streaming_backpressure: bool,
    /// True on a Guest `RepMap` attached to a `StreamingEnabled` mirror so
    /// passive Workspace subtrees take `arrive()`'s direct-insertion fast path.
    guest_direct_streaming: bool,
    /// Server → client reliable remote calls waiting for the replication sent
    /// before them (and any simulated server→client lag).
    held: VecDeque<(u64, f64, RemoteMsg)>,
    /// Server → client unreliable remote calls held only by simulated lag
    /// (UnreliableRemoteEvent never stalls behind reliable replication backlog).
    unreliable_s2c_held: VecDeque<(f64, RemoteMsg)>,
    /// Client → server remote calls held by simulated client→server lag.
    c2s_held: VecDeque<(f64, RemoteMsg)>,
    /// Accumulated Play simulation time (seconds), advanced by `begin_frame`.
    sim_time: f64,
    /// Simulated server → client one-way latency (seconds).
    s2c_lag_s: f64,
    /// Simulated client → server one-way latency (seconds).
    c2s_lag_s: f64,
    /// Client Ref properties whose server target hasn't reached the client
    /// yet: server target -> (client instance, property).
    pending_refs: rustc_hash::FxHashMap<Ref, Vec<(Ref, String)>>,
    /// Targets that arrived since the last flush of `pending_refs`.
    arrived: Vec<Ref>,
    /// Client ObjectValues by the client copy their Value names: a copy the
    /// server's destroy takes leaves them reading nil (`forget_value_refs`).
    value_refs: rustc_hash::FxHashMap<Ref, Vec<Ref>>,
    /// Client Animator track slots that changed (crate::anim_replicate).
    anim_dirty: Vec<(Ref, usize)>,
    /// Server parts whose client copy the hand-over buffer moves (play.rs
    /// `handover_frame`, lane DEATH): their physics moves are not copied over.
    pub buffered: rustc_hash::FxHashSet<Ref>,
    /// The apply budget (Roblox's client packet budget,
    /// `rustudio_core::apply_budget`); whether frames are budgeted (a
    /// realtime run calls `begin_frame`); this frame's time until its step
    /// starts; the step's allowance once it has; this frame's replication
    /// time and items.
    budget: ApplyBudget,
    budgeting: bool,
    frame_dt: Option<f64>,
    frame_allowance: Option<Duration>,
    frame_used: Duration,
    frame_items: u32,
    /// A fixed allowance in place of the budget's (tests).
    frame_budget: Option<Duration>,
    /// Bumped by every link / unlink (readers caching a mapped set).
    revision: u64,
    /// Server Authority stitching (stitch.rs): the client's instances made
    /// in simulation callbacks by key (keys in the server's refs) with
    /// their frame, deferred client keys whose source wasn't linked yet
    /// (e.g. same-frame `Instance.new` followed by `Clone`), and the
    /// server's made ones' keys. Play fills both before each frame's
    /// replication (`add_stitch_keys`).
    stitch_client: HashMap<crate::stitch::StitchKey, (Ref, u64)>,
    stitch_client_deferred: Vec<(Ref, crate::stitch::StitchKey)>,
    stitch_server: HashMap<Ref, crate::stitch::StitchKey>,
    /// The server's model whose Humanoid came into the Workspace while it was
    /// this player's Character ("CharacterEntered"), until the client has it
    /// there too and its camera follows (`follow_entered`).
    entered_character: Option<Ref>,
}

/// One unit of replication work.
struct Pending {
    /// The op this came from (an attach carries its op's number).
    seq: u64,
    at: Instant,
    /// Earliest `RepMap::sim_time` at which this op may be applied (0.0 when no lag).
    deliver_at: f64,
    kind: PendingKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueLane {
    Live,
    StreamUrgent,
    StreamNormal,
}

enum PendingKind {
    Op(RepOp),
    /// Background or min-radius Workspace streaming arrival for server ref `r`.
    StreamArrive(Ref),
    /// A big new subtree arriving in pieces: the server children of `s`
    /// from index `next` on are still to come (Studio streams new
    /// instances over several packets, parents first).
    Attach { s: Ref, next: usize },
}
/// Instances per piece when a big new subtree streams over (about what a
/// few of Studio's packets carry); smaller subtrees arrive whole.
#[cfg(not(target_arch = "wasm32"))]
const PIECE: usize = 128;
#[cfg(target_arch = "wasm32")]
const PIECE: usize = 16;
/// Physics updates per borrow and replication deadline check.
const MOVE_BATCH: usize = 32;

impl RepMap {
    pub fn streaming(&self) -> bool {
        self.streaming.is_some()
    }

    pub fn set_streaming_spawn(&mut self, position: glam::Vec3) {
        if let Some(state) = &mut self.streaming {
            state.spawn_focus = Some(position);
        }
    }

    pub fn set_streaming_await_character(&mut self, await_character: bool) {
        if let Some(state) = &mut self.streaming {
            state.await_character = await_character;
        }
    }

    /// A remote player's memory warning applies only to this filtered view.
    pub fn set_guest_pressure(&mut self, low: bool) {
        if let Some(state) = &mut self.streaming {
            state.set_guest_pressure(low);
        }
    }

    /// Pauses background `StreamingTargetRadius` arrivals while an in-process
    /// local guest already has unread `HostMsg::Update` packets in flight.
    pub fn set_streaming_backpressure(&mut self, congested: bool) {
        self.streaming_backpressure = congested;
    }

    pub fn streaming_backpressure(&self) -> bool {
        self.streaming_backpressure
    }

    /// Enables `arrive()`'s passive Workspace direct-insertion fast path on a
    /// Guest `RepMap` whose server place uses `StreamingEnabled`.
    pub fn set_guest_direct_streaming(&mut self, on: bool) {
        self.guest_direct_streaming = on;
    }

    pub fn guest_direct_streaming(&self) -> bool {
        self.guest_direct_streaming
    }

    fn lane(&self, lane: QueueLane) -> &VecDeque<Pending> {
        match lane {
            QueueLane::Live => &self.queue,
            QueueLane::StreamUrgent => &self.stream_urgent,
            QueueLane::StreamNormal => &self.stream_queue,
        }
    }

    fn lane_mut(&mut self, lane: QueueLane) -> &mut VecDeque<Pending> {
        match lane {
            QueueLane::Live => &mut self.queue,
            QueueLane::StreamUrgent => &mut self.stream_urgent,
            QueueLane::StreamNormal => &mut self.stream_queue,
        }
    }

    pub fn streaming_collider_revision(&self) -> Option<u64> {
        self.streaming.as_ref().map(|s| s.collider_revision)
    }

    pub fn streaming_index(&self) -> Option<SharedStreamingIndex> {
        self.streaming.as_ref().map(Streaming::shared_index)
    }

    pub fn unstreamed_parts(&self) -> Vec<Ref> {
        self.streaming
            .as_ref()
            .map(|s| s.unstreamed_parts(&self.s2c))
            .unwrap_or_default()
    }

    pub fn clear_unstreamed_deltas(&mut self) {
        if let Some(state) = &mut self.streaming {
            state.clear_unstreamed_deltas();
        }
    }

    pub fn take_streaming_visibility_updates(&mut self) -> Option<(u64, bool, Vec<(Ref, bool)>)> {
        let state = self.streaming.as_mut()?;
        Some(state.take_unstreamed_updates(&self.s2c))
    }

    pub fn gameplay_paused(&self) -> bool {
        self.streaming.as_ref().is_some_and(|s| s.paused)
    }

    pub fn forget_collected_client(&mut self, freed: &[Ref]) {
        for c in freed {
            if let Some(s) = self.retired_client.remove(c) {
                self.retired.remove(&s);
                self.detached_events.remove(&s);
            }
            if let Some(s) = self.hidden_client.remove(c) {
                self.hidden.remove(&s);
                self.detached_events.remove(&s);
            }
        }
        if let Some(guest) = &mut self.guest_stream {
            guest.forget(freed);
        }
        if let Some(state) = &mut self.streaming {
            for c in freed {
                if let Some(s) = state.parked_client.remove(c) {
                    state.parked.remove(&s);
                }
            }
        }
    }

    pub fn forget_collected_server(&mut self, freed: &[Ref]) {
        for s in freed {
            if let Some(c) = self.retired.remove(s) {
                self.retired_client.remove(&c);
                self.detached_events.remove(s);
            }
        }
    }

    pub fn remote_client_ref(&self, s: Ref) -> Option<Ref> {
        self.s2c.get(&s).or_else(|| self.retired.get(&s)).copied()
    }

    pub fn remote_server_ref(&self, c: Ref) -> Option<Ref> {
        self.c2s.get(&c).or_else(|| self.retired_client.get(&c)).copied()
    }

    pub fn reliable_event_target(&self, s: Ref) -> Option<Ref> {
        self.s2c.get(&s).or_else(|| self.detached_events.get(&s)).copied()
    }

    fn allowed(&self, r: Ref) -> bool {
        self.streaming.as_ref().is_none_or(|s| s.allowed(r))
    }

    /// Changes each time a server ↔ client pair is made or dropped.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The frame's stitch keys: the server's made instances, and the
    /// client's (their sources mapped to the server's refs when already
    /// linked, or held in `stitch_client_deferred` to be resolved lazily
    /// once a same-frame parent/source stitches).
    pub fn add_stitch_keys(&mut self, server: Vec<(Ref, crate::stitch::StitchKey)>, client: Vec<(Ref, crate::stitch::StitchKey)>) {
        for (r, key) in server {
            self.stitch_server.insert(r, key);
        }
        for (c, key) in client {
            let frame = key.frame;
            match key.source.mapped(&self.c2s) {
                Some(source) => {
                    self.stitch_client.insert(crate::stitch::StitchKey { source, ..key }, (c, frame));
                }
                None => {
                    self.stitch_client_deferred.push((c, key));
                }
            }
        }
    }

    /// Resolves any deferred client stitch keys whose `Source` has now been
    /// linked in `c2s` (e.g. same-frame `Instance.new` followed by `Clone`).
    fn promote_deferred_stitches(&mut self) {
        if self.stitch_client_deferred.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for (c, key) in self.stitch_client_deferred.drain(..) {
            let frame = key.frame;
            if let Some(source) = key.source.mapped(&self.c2s) {
                self.stitch_client.insert(crate::stitch::StitchKey { source, ..key }, (c, frame));
            } else {
                remaining.push((c, key));
            }
        }
        self.stitch_client_deferred = remaining;
    }

    /// Drops any pending client stitch keys created at or after `frame`
    /// (called when rolling back speculative client frames).
    pub fn rollback_client_stitches(&mut self, frame: u64) {
        self.stitch_client.retain(|_, (_, f)| *f < frame);
        self.stitch_client_deferred.retain(|(_, k)| k.frame < frame);
    }

    /// After a frame's replication: once nothing older is still queued
    /// (budgeted replication can leave a server copy waiting),
    /// the client's made instances that found no server copy go (Studio
    /// 0.749: a client-only one is removed once the server's
    /// state for its frame arrives), and the server's keys that never
    /// arrived (an unparented instance) are forgotten. Returns the client
    /// instances to destroy.
    pub fn unmatched_stitches(&mut self) -> Vec<Ref> {
        self.unmatched_stitches_up_to(u64::MAX)
    }

    /// Expires unmatched client stitches created at `frame <= confirmed_frame`
    ///, leaving newer ahead-of-server speculative instances
    /// intact while latency > 0.
    pub fn unmatched_stitches_up_to(&mut self, confirmed_frame: u64) -> Vec<Ref> {
        if !self.queue.is_empty()
            || (self.stitch_client.is_empty()
                && self.stitch_client_deferred.is_empty()
                && self.stitch_server.is_empty())
        {
            return Vec::new();
        }
        self.stitch_server.retain(|_, k| k.frame > confirmed_frame);
        let mut gone = Vec::new();
        self.stitch_client.retain(|_, (c, f)| {
            if *f <= confirmed_frame {
                gone.push(*c);
                false
            } else {
                true
            }
        });
        self.stitch_client_deferred.retain(|(c, k)| {
            if k.frame <= confirmed_frame {
                gone.push(*c);
                false
            } else {
                true
            }
        });
        gone
    }

    /// Whether any stitch key is waiting (a new Play starts with none).
    pub fn stitches_pending(&self) -> bool {
        !self.stitch_client.is_empty()
            || !self.stitch_client_deferred.is_empty()
            || !self.stitch_server.is_empty()
    }

    /// Pairs a client's own instance with the server's copy made of it
    /// before that copy enters the server's tree (a player's RightGrip,
    /// which its client makes: runtime.rs `grip_arrived`), so that client
    /// is sent no copy and takes the server's later changes to its own (REE
    /// loopback/replicate.rs `adopt`). A client that no longer has its own
    /// takes nothing.
    pub fn adopt(&mut self, s: Ref, c: Ref) {
        self.link(s, c);
    }

    fn link(&mut self, s: Ref, c: Ref) {
        self.link_with_index(s, c, None);
    }

    fn link_with_index(&mut self, s: Ref, c: Ref, stream_idx: Option<&StreamingIndex>) {
        self.revision += 1;
        if let Some(host) = &mut self.host_stream {
            host.held.remove(&c);
        }
        self.s2c.insert(s, c);
        self.c2s.insert(c, s);
        if let Some(state) = &mut self.streaming {
            match stream_idx {
                Some(idx) => {
                    state.part_mapping_changed_with_index(idx, s);
                    state.on_mapped_with_index(idx, s);
                }
                None => {
                    state.part_mapping_changed(s);
                    state.on_mapped(s);
                }
            }
        }
        if self.pending_refs.contains_key(&s) {
            self.arrived.push(s);
        }
    }

    fn unlink_client(&mut self, c: Ref) -> Option<Ref> {
        self.revision += 1;
        let server = self.c2s.remove(&c);
        if let Some(s) = server {
            self.s2c.remove(&s);
            if let Some(state) = &mut self.streaming {
                state.part_mapping_changed(s);
            }
        }
        server
    }

    /// Sets symmetric simulated one-way network latency in seconds (RTT / 2).
    pub fn set_one_way_lag(&mut self, secs: f64) {
        self.set_network_lag(secs, secs);
    }

    /// Sets asymmetric simulated one-way network latency in seconds:
    /// `s2c_secs` (server → client) and `c2s_secs` (client → server).
    pub fn set_network_lag(&mut self, s2c_secs: f64, c2s_secs: f64) {
        self.s2c_lag_s = if s2c_secs.is_finite() && s2c_secs > 0.0 { s2c_secs } else { 0.0 };
        self.c2s_lag_s = if c2s_secs.is_finite() && c2s_secs > 0.0 { c2s_secs } else { 0.0 };
    }

    pub fn s2c_lag(&self) -> f64 {
        self.s2c_lag_s
    }

    pub fn c2s_lag(&self) -> f64 {
        self.c2s_lag_s
    }

    pub fn one_way_lag(&self) -> f64 {
        (self.s2c_lag_s + self.c2s_lag_s) * 0.5
    }

    /// Starts a frame's replication budget (`dt`: the frame's length). The
    /// last frame's step ends here, with what it left waiting; this frame's
    /// starts at its first apply with something queued, as Roblox steps on
    /// the packets already received.
    pub fn begin_frame(&mut self, dt: f64) {
        self.detached_events.clear();
        if dt.is_finite() && dt > 0.0 {
            self.sim_time += dt;
        }
        if self.frame_allowance.take().is_some() {
            self.budget.finish(self.frame_used, !self.queue.is_empty());
        }
        if let Some(idle) = self.frame_dt.take() {
            // (a frame that applied nothing: no step, its time goes on)
            self.budget.start(idle, 0, Duration::ZERO);
        }
        self.budgeting = true;
        self.frame_dt = Some(dt);
        self.frame_used = Duration::ZERO;
        self.frame_items = 0;
    }

    /// This frame's step's allowance for live replication ops, starting the step
    /// if it hasn't.
    fn frame_limit(&mut self) -> Duration {
        if let Some(dt) = self.frame_dt.take() {
            let oldest = self.queue.front().map_or(Duration::ZERO, |p| p.at.elapsed());
            let allowance = self.budget.start(dt, self.queue.len(), oldest);
            // On single-threaded wasm32, never let catch-up replication starve
            // the frame loop into an 80+ ms/frame (6 FPS) death spiral.
            #[cfg(target_arch = "wasm32")]
            let allowance = allowance.min(Duration::from_micros(if self.budget.catching_up() { 3500 } else { 3000 }));
            self.frame_allowance = Some(allowance);
        }
        self.frame_budget.or(self.frame_allowance).unwrap_or(Duration::MAX)
    }

    /// Per-tick time budget for Workspace streaming arrival lanes.
    /// Urgent (`StreamingMinRadius` / `GameplayPaused`) gets slightly more
    /// headroom so pauses clear immediately; background target-radius streaming
    /// stays tightly capped so a single server tick never floods the local
    /// client, physics, or render snapshot.
    fn stream_limit(&mut self, urgent: bool) -> Duration {
        if let Some(explicit) = self.frame_budget {
            return explicit;
        }
        let base = self.frame_limit();
        #[cfg(target_arch = "wasm32")]
        let cap = Duration::from_micros(if urgent { 3500 } else { 3000 });
        #[cfg(not(target_arch = "wasm32"))]
        let cap = Duration::from_micros(if urgent { 6000 } else { 3500 });
        base.min(cap)
    }

    /// Total server changes (live + streaming arrivals) waiting to reach the client.
    pub fn backlog(&self) -> usize {
        self.queue.len() + self.stream_urgent.len() + self.stream_queue.len()
    }

    /// Number of queued live (non-streaming) replication ops.
    pub fn live_backlog(&self) -> usize {
        self.queue.len()
    }

    /// Number of queued Workspace streaming arrivals (urgent + background).
    pub fn stream_backlog(&self) -> usize {
        self.stream_urgent.len() + self.stream_queue.len()
    }

    fn enqueue_stream_arrivals(&mut self, urgent: Vec<Ref>, normal: Vec<Ref>) {
        if urgent.is_empty() && normal.is_empty() {
            return;
        }
        let now = Instant::now();
        let deliver_at = if self.s2c_lag_s > 0.0 {
            self.sim_time + self.s2c_lag_s
        } else {
            0.0
        };
        for r in urgent {
            if self.queued_arrivals.insert(r) {
                self.seq += 1;
                self.stream_urgent.push_back(Pending {
                    seq: self.seq,
                    at: now,
                    deliver_at,
                    kind: PendingKind::StreamArrive(r),
                });
            }
        }
        for r in normal {
            if self.queued_arrivals.insert(r) {
                self.seq += 1;
                self.stream_queue.push_back(Pending {
                    seq: self.seq,
                    at: now,
                    deliver_at,
                    kind: PendingKind::StreamArrive(r),
                });
            }
        }
    }

    /// Promotes any already-queued background `stream_queue` arrivals that fall
    /// inside the current `GameplayPaused` required `pause_area` (plus their
    /// unmapped ancestor chain) to `stream_urgent` so `GameplayPaused` clears
    /// immediately instead of waiting behind stale target-radius arrivals.
    fn promote_pause_arrivals(&mut self, server: &Document) {
        let Some(state) = self.streaming.as_ref() else {
            return;
        };
        if !state.paused || self.stream_queue.is_empty() {
            return;
        }
        let area = state.pause_area();
        if self.promoted_pause_area == area && !self.stream_urgent.is_empty() {
            return;
        }
        self.promoted_pause_area = area;
        let missing = state.collect_pause_missing(server, &self.s2c);
        if missing.is_empty() {
            return;
        }
        let mut remaining = VecDeque::with_capacity(self.stream_queue.len());
        while let Some(item) = self.stream_queue.pop_front() {
            let is_urgent = match &item.kind {
                PendingKind::StreamArrive(r) => missing.contains(r),
                PendingKind::Attach { s, .. } => missing.contains(s),
                PendingKind::Op(_) => false,
            };
            if is_urgent {
                self.stream_urgent.push_back(item);
            } else {
                remaining.push_back(item);
            }
        }
        self.stream_queue = remaining;
    }

    fn enqueue(&mut self, ops: Vec<RepOp>) {
        let now = Instant::now();
        let cframe = ustr("CFrame");
        for op in ops {
            let key = match &op {
                RepOp::Prop(r, n) => Some((*r, RepKey::Prop(ustr(n)))),
                RepOp::Attr(r, n) => Some((*r, RepKey::Attr(ustr(n)))),
                RepOp::Tag(r, t) => Some((*r, RepKey::Tag(ustr(t)))),
                RepOp::Moved(r) => Some((*r, RepKey::Prop(cframe))),
                _ => None,
            };
            if let Some(k) = key {
                if !self.queued_props.insert(k) {
                    continue;
                }
            }
            self.seq += 1;
            let deliver_at = if self.s2c_lag_s > 0.0 {
                self.sim_time + self.s2c_lag_s
            } else {
                0.0
            };
            self.queue.push_back(Pending { seq: self.seq, at: now, deliver_at, kind: PendingKind::Op(op) });
        }
    }

    /// The client → server remote calls that may cross now (delayed by
    /// `c2s_lag_s` when simulated network latency is enabled).
    pub fn gate_client_remotes(&mut self, mut msgs: Vec<RemoteMsg>) -> Vec<RemoteMsg> {
        order_remote_batch(&mut msgs);
        if self.c2s_lag_s <= 0.0 && self.c2s_held.is_empty() {
            return msgs;
        }
        let deliver_at = self.sim_time + self.c2s_lag_s;
        for m in msgs {
            self.c2s_held.push_back((deliver_at, m));
        }
        let mut out = Vec::new();
        while let Some((at, _)) = self.c2s_held.front() {
            if *at > self.sim_time + 1e-9 {
                break;
            }
            out.push(self.c2s_held.pop_front().unwrap().1);
        }
        out
    }

    /// The server → client remote calls that may go now: reliable calls wait
    /// until the replication sent before them has been applied (and any
    /// simulated `s2c_lag_s`); `UnreliableRemoteEvent` calls obey `s2c_lag_s`
    /// without stalling behind reliable replication backlog.
    pub fn gate_remotes(&mut self, mut msgs: Vec<RemoteMsg>) -> Vec<RemoteMsg> {
        if self.s2c_lag_s <= 0.0
            && self.queue.is_empty()
            && self.held.is_empty()
            && self.unreliable_s2c_held.is_empty()
        {
            order_remote_batch(&mut msgs);
            return msgs;
        }
        let deliver_at = if self.s2c_lag_s > 0.0 {
            self.sim_time + self.s2c_lag_s
        } else {
            0.0
        };
        for m in msgs {
            if matches!(m.kind, crate::runtime::RemoteKind::UnreliableEvent) {
                self.unreliable_s2c_held.push_back((deliver_at, m));
            } else {
                self.held.push_back((self.seq, deliver_at, m));
            }
        }
        let first_waiting = self.queue.front().map(|p| p.seq);
        let mut out = Vec::new();
        while let Some((seq, at, _)) = self.held.front() {
            if first_waiting.is_some_and(|w| w <= *seq) || *at > self.sim_time + 1e-9 {
                break;
            }
            out.push(self.held.pop_front().unwrap().2);
        }
        while let Some((at, _)) = self.unreliable_s2c_held.front() {
            if *at > self.sim_time + 1e-9 {
                break;
            }
            out.push(self.unreliable_s2c_held.pop_front().unwrap().1);
        }
        out
    }
}

/// Studio delivers a frame's reliable calls in send order before the
/// unreliable tail. No ordering across separate packets is implied.
fn order_remote_batch(msgs: &mut [RemoteMsg]) {
    let unreliable = |m: &RemoteMsg| matches!(m.kind, crate::runtime::RemoteKind::UnreliableEvent);
    if let Some(first) = msgs.iter().position(unreliable) {
        msgs[first..].sort_by_key(unreliable);
    }
}

/// Whether a server instance is in a replicated part of the tree (ignoring
/// per-player container filtering).
pub fn replicated(server: &Document, r: Ref) -> bool {
    replicated_for(server, r, None)
}

/// Whether a server instance is in the replicated containers as a joining
/// client takes them (ReplicatedFirst too), for any player.
pub fn in_containers(server: &Document, r: Ref) -> bool {
    replicated_for_opts(server, r, None, true)
}

/// Whether a server instance is replicated to the client owning `for_player`
/// (`None` means no player-specific filtering).
pub fn replicated_for(server: &Document, r: Ref, for_player: Option<Ref>) -> bool {
    replicated_for_opts(server, r, for_player, false)
}

fn replicated_for_opts(server: &Document, r: Ref, for_player: Option<Ref>, initial_join: bool) -> bool {
    let root = server.dom.root_ref();
    if r == root {
        return true;
    }
    let mut cur = r;
    loop {
        let Some(i) = server.dom.get_by_ref(cur) else {
            return false;
        };
        if NEVER_REPLICATED.contains(&i.class.as_str()) {
            return false;
        }
        if is_other_player_private(&server.dom, cur, for_player) {
            return false;
        }
        let parent = i.parent();
        if parent.is_none() {
            return false;
        }
        if parent == root {
            let cls = i.class.as_str();
            if SERVER_ONLY.contains(&cls) {
                return false;
            }
            if cur == r {
                // Top-level service itself.
                return true;
            }
            if !initial_join && cls == "ReplicatedFirst" {
                return false;
            }
            return REPLICATED_SERVICES.contains(&cls);
        }
        cur = parent;
    }
}

fn builder_of(dom: &WeakDom, r: Ref, streaming: bool) -> Option<InstanceBuilder> {
    let i = dom.get_by_ref(r)?;
    let class = i.class.as_str();
    // Replacing SmoothGrid in a cloned PropMap would first copy the
    // entire server blob on write. Avoid that peak on wasm32 in particular.
    let mut props = if streaming && class == "Terrain" {
        let mut props = rbx_dom_weak::PropMap::with_capacity(i.properties.len());
        for (key, value) in &i.properties {
            if key.as_str() != "SmoothGrid" {
                props.insert(*key, value.clone());
            }
        }
        props.insert(ustr("SmoothGrid"), Variant::BinaryString(rustudio_core::terrain::Voxels::empty().encode().into()));
        props
    } else {
        i.properties.clone()
    };
    let mut strip: Vec<Ustr> = Vec::new();
    let mut wire_updates: Vec<(Ustr, Variant)> = Vec::new();
    for (k, v) in props.iter() {
        let ks = k.as_str();
        if is_not_replicated_prop(class, ks) {
            strip.push(*k);
            continue;
        }
        if matches!(v, Variant::CFrame(_) | Variant::OptionalCFrame(Some(_)) | Variant::Attributes(_)) {
            let wire_v = wire_prop_variant(class, ks, v.clone());
            if !rbx_dom_weak::same_variant(v, &wire_v) {
                wire_updates.push((*k, wire_v));
            }
        }
    }
    for k in strip {
        props.remove(&k);
    }
    for (k, v) in wire_updates {
        props.insert(k, v);
    }
    Some(InstanceBuilder::empty().with_class(i.class).with_name(i.name.clone()).with_prop_map(props))
}

/// A client's own instance of the server's `service`, without what is in it.
/// A server-only one never replicates, so nothing of it is told: no
/// attribute, tag or property.
fn service_of(server: &WeakDom, service: Ref) -> Option<InstanceBuilder> {
    let i = server.get_by_ref(service)?;
    if SERVER_ONLY.contains(&i.class.as_str()) {
        return Some(InstanceBuilder::new(i.class).with_name(i.name.clone()));
    }
    builder_of(server, service, false)
}

/// Copies a server subtree into the client DOM (parent `parent`, may be
/// none), recording the pairs. Returns the client root of the copy.
fn copy_subtree(
    src: &WeakDom,
    r: Ref,
    dst: &mut WeakDom,
    parent: Ref,
    map: &mut RepMap,
    created: &mut Vec<Ref>,
) -> Option<Ref> {
    copy_subtree_with_index(src, r, dst, parent, map, created, None)
}

fn copy_subtree_with_index(
    src: &WeakDom,
    r: Ref,
    dst: &mut WeakDom,
    parent: Ref,
    map: &mut RepMap,
    created: &mut Vec<Ref>,
    stream_idx: Option<&StreamingIndex>,
) -> Option<Ref> {
    let c = copy_one_with_index(src, r, dst, parent, map, created, stream_idx)?;
    // A stack, children pushed last-first: each parent gets its children in
    // the server's order.
    let mut queue: Vec<(Ref, Ref)> = src
        .get_by_ref(r)?
        .children()
        .iter()
        .rev()
        .map(|k| (*k, c))
        .collect();
    while let Some((s, cp)) = queue.pop() {
        if !map.hidden.is_empty() && map.hidden.contains_key(&s) {
            map.reentering.push((s, cp));
            continue;
        }
        let Some(cc) = copy_one_with_index(src, s, dst, cp, map, created, stream_idx) else {
            continue;
        };
        if let Some(i) = src.get_by_ref(s) {
            queue.extend(i.children().iter().rev().map(|k| (*k, cc)));
        }
    }
    Some(c)
}

fn copy_one_with_index(
    src: &WeakDom, r: Ref, dst: &mut WeakDom, parent: Ref, map: &mut RepMap,
    created: &mut Vec<Ref>,
    stream_idx: Option<&StreamingIndex>,
) -> Option<Ref> {
    if let Some(st) = map.streaming.as_ref() {
        let allowed = match stream_idx {
            Some(idx) => st.allowed_with_index(idx, r),
            None => st.allowed(r),
        };
        if !allowed || map.s2c.contains_key(&r) {
            return None;
        }
    }
    let i = src.get_by_ref(r)?;
    if NEVER_REPLICATED.contains(&i.class.as_str()) || is_other_player_private(src, r, map.for_player) {
        return None;
    }
    let retained = map.streaming.as_mut().and_then(|s| {
        let c = s.parked.remove(&r)?;
        s.parked_client.remove(&c);
        Some(c)
    }).or_else(|| map.guest_stream.as_mut()?.resume(r));
    let c = if let Some(c) = retained.filter(|c| dst.get_by_ref(*c).is_some()) {
        let children = dst.get_by_ref(c)?.children().to_vec();
        for child in children {
            // Parked server children that are no longer eligible may
            // need their own independent arrival later.
            let parked = map.streaming.as_ref().and_then(|s| s.parked_client.get(&child).copied())
                .or_else(|| map.guest_stream.as_ref()?.wire(child));
            let allowed = |sr| match (map.streaming.as_ref(), stream_idx) {
                (Some(st), Some(idx)) => st.allowed_with_index(idx, sr),
                (Some(st), None) => st.allowed(sr),
                (None, _) => true,
            };
            if parked.is_some_and(|sr| !allowed(sr) || src.get_by_ref(sr).is_none_or(|i| i.parent() != r)) {
                dst.transfer_within(child, Ref::none());
            }
        }
        let copy = dst.get_by_ref_mut(c)?;
        copy.name = i.name.clone();
        copy.properties = i.properties.clone();
        dst.transfer_within(c, parent);
        c
    } else {
        dst.insert(parent, builder_of(src, r, map.streaming())?)
    };
    map.link_with_index(r, c, stream_idx);
    if i.class == "ViewportFrame" {
        if let (Some(mirror), Some(copy)) = (camera_mirror(src, r), dst.get_by_ref_mut(c)) {
            copy.properties.extend(mirror);
        }
    }
    created.push(c);
    if i.class == "Animator" {
        if let Some(ci) = dst.get_by_ref(c) {
            let (drop_keys, slots) = animator_fixup(src, r, &ci.properties, map.for_player);
            if let Some(ci) = dst.get_by_ref_mut(c) {
                for key in drop_keys {
                    ci.properties.remove(&key);
                }
            }
            map.anim_dirty.extend(slots.into_iter().map(|slot| (c, slot)));
        }
    }
    Some(c)
}

/// An Animator copy's slot properties that stay on the server (the slot
/// origins, and slots this player itself originated) and the slots whose
/// AnimationId the client must start playing.
fn animator_fixup(
    src: &WeakDom,
    r: Ref,
    props: &rbx_dom_weak::PropMap,
    for_player: Option<Ref>,
) -> (Vec<Ustr>, Vec<usize>) {
    let mut drop_keys: Vec<Ustr> = Vec::new();
    for key in props.keys().copied() {
        let s = key.as_str();
        if crate::anim_replicate::is_slot_origin_prop(s).is_some() {
            drop_keys.push(key);
        } else if let Some(slot) = crate::anim_replicate::is_slot_prop(s) {
            if crate::anim_replicate::slot_origin(src, r, slot)
                .is_some_and(|origin| for_player == Some(origin))
            {
                drop_keys.push(key);
            }
        }
    }
    let slots = (0..crate::anim_replicate::SLOTS)
        .filter(|slot| {
            let id_key = ustr(&format!("AnimationId{slot}"));
            !drop_keys.contains(&id_key)
                && matches!(props.get(&id_key), Some(Variant::String(s)) if !s.is_empty())
        })
        .collect();
    (drop_keys, slots)
}

/// A ViewportFrame's `CameraCFrame` and `CameraFieldOfView` (radians), the
/// copy of its CurrentCamera's CFrame and vertical FieldOfView that Roblox
/// keeps on the frame and replicates in place of the camera (gui.rs
/// `vf_camera` has the evidence). None without a camera: the frame's own
/// values, if any, stand.
fn camera_mirror(dom: &WeakDom, vpf: Ref) -> Option<[(Ustr, Variant); 2]> {
    let Some(Variant::Ref(cam)) = dom.get_by_ref(vpf)?.properties.get(&ustr("CurrentCamera")) else {
        return None;
    };
    let cam = dom.get_by_ref(*cam)?;
    let Some(Variant::CFrame(cf)) = cam.properties.get(&ustr("CFrame")) else {
        return None;
    };
    let fov = match cam.properties.get(&ustr("FieldOfView")) {
        Some(Variant::Float32(f)) => *f,
        _ => 70.0,
    };
    Some([(ustr("CameraCFrame"), Variant::CFrame(*cf)), (ustr("CameraFieldOfView"), Variant::Float32(fov.to_radians()))])
}

/// Sends ViewportFrame `vpf`'s camera mirror (`camera_mirror`) to its
/// client copy, after its CurrentCamera, or that camera's CFrame or
/// FieldOfView, changed on the server. A frame left without a camera has
/// it reset to the identity CFrame and 70°, as Roblox does.
fn send_camera_mirror(server: &Document, client: &Runtime, map: &RepMap, vpf: Ref) {
    let Some(&c) = map.s2c.get(&vpf) else { return };
    let mirror = camera_mirror(&server.dom, vpf).unwrap_or([
        (ustr("CameraCFrame"), Variant::CFrame(rbx_dom_weak::types::CFrame::new(
            rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
            rbx_dom_weak::types::Matrix3::identity(),
        ))),
        (ustr("CameraFieldOfView"), Variant::Float32(70f32.to_radians())),
    ]);
    // (hidden properties: stored as they arrive, read by the frame's draw)
    if let Some(mut w) = client.world_mut() {
        if let Some(i) = w.dm().dom.get_by_ref_mut(c) {
            i.properties.extend(mirror);
        }
    }
}

/// Points Ref properties of freshly copied client instances at their client
/// counterparts. A target that is on its way (replicated, not there yet)
/// is nil until it arrives, as in Studio; one that never replicates stays nil.
fn remap_refs(server: Option<&Document>, dst: &mut WeakDom, created: &[Ref], map: &mut RepMap) {
    for c in created {
        if dst.get_by_ref(*c).is_none_or(|i| !i.properties.has_non_none_ref()) {
            continue;
        }
        let Some(i) = dst.get_by_ref_mut(*c) else {
            continue;
        };
        // (collected, then set: walking the values mutably would copy the
        // class's shared values into every instance)
        let mut changes = Vec::new();
        for (k, v) in i.properties.iter() {
            if let Variant::Ref(target) = v {
                let target = *target;
                let t = map.s2c.get(&target).copied().unwrap_or_else(Ref::none);
                if t.is_none() && target.is_some() && server.is_some_and(|s| replicated_for(s, target, map.for_player)) {
                    map.pending_refs.entry(target).or_default().push((*c, k.to_string()));
                }
                if t != target {
                    changes.push((*k, t));
                }
            }
        }
        for (k, t) in changes {
            i.properties.insert(k, Variant::Ref(t));
        }
    }
    // (an attribute holding an instance: `attribute_ref`)
    for c in created {
        let Some(i) = dst.get_by_ref_mut(*c) else { continue };
        let key = ustr("Attributes");
        let Some(Variant::Attributes(a)) = i.properties.get(&key) else { continue };
        if !a.iter().any(|(_, v)| matches!(v, Variant::Ref(_))) {
            continue;
        }
        let mut a = a.clone();
        let refs: Vec<(String, Ref)> = a
            .iter()
            .filter_map(|(k, v)| match v {
                Variant::Ref(t) => Some((k.clone(), *t)),
                _ => None,
            })
            .collect();
        for (k, t) in refs {
            a.insert(k, attribute_ref(map, t));
        }
        i.properties.insert(key, Variant::Attributes(a));
    }
}

/// An attribute holding an instance (read as an InstanceHandle) arrives as
/// the client's copy of it, else as none: one the client lacks (server-only,
/// parentless, made after) is never filled in later (REE
/// tools/parity/expected/loopback/remote_instance_handles.txt "attribute
/// JoinedHolder Shared InstanceHandle(Shared in Workspace)", "Loose
/// InstanceHandle(nil)").
fn attribute_ref(map: &RepMap, t: Ref) -> Variant {
    Variant::Ref(map.s2c.get(&t).copied().unwrap_or_else(Ref::none))
}

fn remap_value(server: &Document, c: Ref, name: &str, v: Variant, map: &mut RepMap) -> Variant {
    match v {
        Variant::Ref(t) => {
            let ct = map.s2c.get(&t).copied().unwrap_or_else(Ref::none);
            if ct.is_none() && t.is_some() && replicated_for(server, t, map.for_player) {
                map.pending_refs.entry(t).or_default().push((c, name.to_string()));
            }
            if ct.is_some() && name == "Value" {
                let holders = map.value_refs.entry(ct).or_default();
                if !holders.contains(&c) {
                    holders.push(c);
                }
            }
            Variant::Ref(ct)
        }
        other => other,
    }
}

/// The copies a server's destroy takes that the client moved out of the
/// tree go back to their server places first, between their server
/// siblings (their old parent hearing them leave), so the client's destroy
/// takes them in the server's order with the rest (REE tools/parity/
/// known-loopback.json replication_client_moved "direct events: Direct
/// Destroying, KeptDirect Destroying, ..."). Returns the client subtree the
/// destroy takes.
fn gather_moved(client: &Runtime, map: &RepMap, below: &[(Ref, Ref)], mut subtree: Vec<Ref>) -> Vec<Ref> {
    let inside: rustc_hash::FxHashSet<Ref> = subtree.iter().copied().collect();
    let mut moved: Vec<(Ref, Ref)> = Vec::new();
    for &(s, sp) in below {
        let (Some(&d), Some(&dp)) = (map.s2c.get(&s), map.s2c.get(&sp)) else { continue };
        if !inside.contains(&d) && (inside.contains(&dp) || moved.iter().any(|m| m.0 == dp)) {
            moved.push((d, dp));
        }
    }
    if moved.is_empty() {
        return subtree;
    }
    let mut parents: Vec<Ref> = Vec::new();
    for &(d, dp) in &moved {
        let old = client.world_mut().and_then(|w| w.d().dom.get_by_ref(d).map(|i| i.parent()));
        let Some(old) = old else { continue };
        if old == dp {
            continue;
        }
        if old.is_some() {
            let gone: Vec<Ref> = client.world_mut().map(|w| w.d().dom.descendants_of(d).map(|i| i.referent()).collect()).unwrap_or_default();
            let ancestors: Vec<Ref> = client
                .world_mut()
                .map(|w| w.d().dom.ancestors_of(old).map(|i| i.referent()).collect())
                .unwrap_or_default();
            for a in ancestors {
                for &g in &gone {
                    client.fire(a, "DescendantRemoving", vec![client.inst(g)]);
                }
            }
            client.fire(old, "ChildRemoved", vec![client.inst(d)]);
        }
        if let Some(mut w) = client.world_mut() {
            w.dm().dom.transfer_within(d, dp);
            subtree.extend(w.d().dom.descendants_of(d).map(|i| i.referent()));
        }
        if !parents.contains(&dp) {
            parents.push(dp);
        }
    }
    // (each touched list in the server's order, the client's own after)
    for dp in parents {
        let Some(sp) = map.c2s.get(&dp).copied() else { continue };
        let Some(mut w) = client.world_mut() else { continue };
        let Some(kids) = w.d().dom.get_by_ref(dp).map(|i| i.children().to_vec()) else { continue };
        let mut order: Vec<Ref> = below
            .iter()
            .filter(|&&(_, p)| p == sp)
            .filter_map(|&(s, _)| map.s2c.get(&s).copied())
            .filter(|d| kids.contains(d))
            .collect();
        let rest: Vec<Ref> = kids.iter().copied().filter(|k| !order.contains(k)).collect();
        order.extend(rest);
        for &k in kids.iter().rev() {
            w.dm().dom.transfer_within(k, Ref::none());
        }
        for k in order {
            w.dm().dom.transfer_within(k, dp);
        }
        w.dm().mark_tree(dp);
    }
    subtree
}

/// A client's ObjectValue reads nil once the server destroys the instance
/// it points at, with no Changed (the server's own keeps the destroyed
/// instance: REE tools/parity/known-loopback.json replicated_values
/// "client: rewritten ObjDoomed").
fn forget_value_refs(client: &Runtime, map: &mut RepMap, gone: &[Ref]) {
    if map.value_refs.is_empty() {
        return;
    }
    let Some(mut w) = client.world_mut() else { return };
    let key = ustr("Value");
    for d in gone {
        for holder in map.value_refs.remove(d).unwrap_or_default() {
            if let Some(i) = w.dm().dom.get_by_ref_mut(holder) {
                if i.properties.get(&key) == Some(&Variant::Ref(*d)) {
                    i.properties.insert(key, Variant::Ref(Ref::none()));
                }
            }
        }
    }
}

/// Sets the Ref properties that were waiting for instances that arrived.
fn flush_refs(server: &Document, client: &Runtime, map: &mut RepMap) {
    while let Some(s) = map.arrived.pop() {
        let Some(waiting) = map.pending_refs.remove(&s) else { continue };
        let Some(ct) = map.s2c.get(&s).copied() else { continue };
        for (c, name) in waiting {
            let Some(&owner) = map.c2s.get(&c) else { continue };
            if name == LATE_CHARACTER {
                // (one that was replaced while it waited changes nothing)
                if matches!(server.prop(owner, "Character"), Some(Variant::Ref(now)) if now == s) {
                    client.apply_sound_event(c, "CharacterWrite");
                    note_stale_gui(server, client, map, c);
                    client.apply_prop_arrived(c, "Character", Variant::Ref(ct));
                }
                continue;
            }
            client.apply_prop_arrived(c, &name, Variant::Ref(ct));
        }
    }
}

/// A joining client's lists in the order their children came into the
/// server's replicated containers (`ranks`, `World::note_rep_rank`): a list
/// the server reordered (out of a long one, its last child took the taken
/// one's place) comes in as it was filled. A child without a rank (there
/// from the start, made by the engine, the client's own) comes right after
/// the child before it (REE src/loopback/replicate.rs `rank_children`;
/// loopback/child_order "ready").
pub fn join_order(ranks: &rustc_hash::FxHashMap<Ref, u64>, server: &Document, client: &mut Document, map: &RepMap) {
    let parents: rustc_hash::FxHashSet<Ref> =
        ranks.keys().filter_map(|&r| server.dom.get_by_ref(r)).map(|i| i.parent()).collect();
    let mut keyed: Vec<(u64, Ref)> = Vec::new();
    for sp in parents {
        let Some(&cp) = map.s2c.get(&sp) else { continue };
        let Some(kids) = client.dom.get_by_ref(cp).map(|i| i.children()) else { continue };
        keyed.clear();
        let (mut key, mut sorted) = (0, true);
        for &c in kids {
            if let Some(&rank) = map.c2s.get(&c).and_then(|s| ranks.get(s)) {
                sorted &= rank > key;
                key = rank;
            }
            keyed.push((key, c));
        }
        if sorted {
            continue;
        }
        keyed.sort_by_key(|&(k, _)| k);
        // (all out from the last, so no removal moves another, then back in order)
        let kids = kids.to_vec();
        for &c in kids.iter().rev() {
            client.dom.transfer_within(c, Ref::none());
        }
        for &(_, c) in &keyed {
            client.dom.transfer_within(c, cp);
        }
        client.mark_tree(cp);
    }
}

/// The client's starting DataModel: a copy of the server's, with the
/// server-only services present but empty.
pub fn initial_client(server: &Document, title: String) -> (Document, RepMap) {
    initial_client_for(server, title, None)
}

/// Like [`initial_client`], but sets `map.for_player` before copying so a
/// late-joining client skips existing players' private containers
/// (`PlayerGui`, `Backpack`, `StarterGear`, `PlayerScripts`). Pass
/// `Some(Ref::none())` when the joining client's own `Player` has not been
/// created yet.
pub fn initial_client_for(
    server: &Document,
    title: String,
    for_player: Option<Ref>,
) -> (Document, RepMap) {
    initial_client_for_with_index(server, title, for_player, None)
}

/// Like [`initial_client_for`], reusing an already-built server-shared
/// [`StreamingIndex`] when `StreamingEnabled` is active.
pub fn initial_client_for_with_index(
    server: &Document,
    title: String,
    for_player: Option<Ref>,
    shared_index: Option<SharedStreamingIndex>,
) -> (Document, RepMap) {
    initial_copy(
        server,
        title,
        for_player,
        replicate_streaming::enabled(server),
        shared_index,
    )
}

/// A guest's starting client DataModel from its host-filtered `mirror`,
/// sharing the mirror's instances instead of copying them: the client DOM is
/// a copy-on-write clone in which every replicated instance keeps its mirror
/// ref (`s2c` and `c2s` are identities), so property maps stay shared until
/// either side writes one. The mirror has already passed the host's
/// per-player and streaming filters. What a client never takes is still
/// removed here (never-replicated classes, other players' private
/// containers, non-replicated properties, refs to instances it lacks), and
/// the client makes its own CurrentCamera and NetworkClient.
pub fn initial_streamed_client_cow(mirror: &mut Document, player: Ref) -> (Document, RepMap) {
    mirror.dom.share_properties();
    let mut dom = mirror.dom.clone();
    let mut map = RepMap::default();
    map.for_player = Some(player);
    map.guest_direct_streaming = replicate_streaming::enabled(mirror);
    map.s2c.reserve(dom.len());
    map.c2s.reserve(dom.len());

    let not_replicated_keys: Vec<Ustr> = {
        let mut keys: Vec<Ustr> = NOT_REPLICATED_PROPS.iter().map(|(_, p)| ustr(p)).collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    };
    let mut removed_roots: Vec<Ref> = Vec::new();
    let mut strip: Vec<(Ref, Ustr)> = Vec::new();
    let mut with_refs: Vec<Ref> = Vec::new();
    let mut animators: Vec<Ref> = Vec::new();
    let root = dom.root_ref();
    let mut stack = vec![root];
    while let Some(r) = stack.pop() {
        let Some(i) = dom.get_by_ref(r) else { continue };
        let class = i.class.as_str();
        if NEVER_REPLICATED.contains(&class) || is_other_player_private(&dom, r, Some(player)) {
            removed_roots.push(r);
            continue;
        }
        map.s2c.insert(r, r);
        map.c2s.insert(r, r);
        for key in &not_replicated_keys {
            if i.properties.get(key).is_some() && is_not_replicated_prop(class, key.as_str()) {
                strip.push((r, *key));
            }
        }
        if i.properties.has_non_none_ref()
            || matches!(i.properties.get(&ustr("Attributes")), Some(Variant::Attributes(_)))
        {
            with_refs.push(r);
        }
        if class == "Animator" {
            animators.push(r);
        }
        // Match `initial_copy`: keep server-only and non-replicated service
        // shells linked, but never inherit their children (e.g. a host
        // proxy's CoreGui stand-ins or ServerStorage / ServerScriptService).
        if i.parent() == root && (SERVER_ONLY.contains(&class) || !REPLICATED_SERVICES.contains(&class)) {
            removed_roots.extend(i.children().iter().copied());
            continue;
        }
        stack.extend(i.children().iter().rev().copied());
    }
    for r in removed_roots {
        dom.destroy(r);
    }
    for (r, key) in strip {
        if let Some(i) = dom.get_by_ref_mut(r) {
            i.properties.remove(&key);
        }
    }
    // A ref to an instance this client lacks reads nil, as on any arrival.
    let attributes_key = ustr("Attributes");
    for r in with_refs {
        let Some(i) = dom.get_by_ref(r) else { continue };
        let mut dangling: Vec<Ustr> = Vec::new();
        for (k, v) in i.properties.iter() {
            if let Variant::Ref(t) = v {
                if t.is_some() && !map.s2c.contains_key(t) {
                    dangling.push(*k);
                }
            }
        }
        let attrs = match i.properties.get(&attributes_key) {
            Some(Variant::Attributes(a))
                if a.iter().any(|(_, v)| matches!(v, Variant::Ref(t) if t.is_some() && !map.s2c.contains_key(t))) =>
            {
                let mut a = a.clone();
                let names: Vec<String> = a
                    .iter()
                    .filter_map(|(n, v)| match v {
                        Variant::Ref(t) if t.is_some() && !map.s2c.contains_key(t) => Some(n.clone()),
                        _ => None,
                    })
                    .collect();
                for name in names {
                    a.insert(name, Variant::Ref(Ref::none()));
                }
                Some(a)
            }
            _ => None,
        };
        if dangling.is_empty() && attrs.is_none() {
            continue;
        }
        if let Some(i) = dom.get_by_ref_mut(r) {
            for k in dangling {
                i.properties.insert(k, Variant::Ref(Ref::none()));
            }
            if let Some(a) = attrs {
                i.properties.insert(attributes_key, Variant::Attributes(a));
            }
        }
    }
    for r in animators {
        let Some(i) = dom.get_by_ref(r) else { continue };
        let (drop_keys, slots) = animator_fixup(&mirror.dom, r, &i.properties, Some(player));
        if !drop_keys.is_empty() {
            if let Some(i) = dom.get_by_ref_mut(r) {
                for key in drop_keys {
                    i.properties.remove(&key);
                }
            }
        }
        map.anim_dirty.extend(slots.into_iter().map(|slot| (r, slot)));
    }
    map.revision += 1;
    let mut doc = Document::from_play_dom(dom, mirror.title.clone());
    doc.ensure_current_camera();
    let root = doc.dom.root_ref();
    if doc.find_child(root, "NetworkClient").is_none() {
        let nc = doc
            .dom
            .insert(root, InstanceBuilder::new("NetworkClient").with_name("NetworkClient"));
        doc.mark_tree(nc);
    }
    doc.revision += 1;
    (doc, map)
}

fn initial_copy(
    server: &Document,
    title: String,
    for_player: Option<Ref>,
    streaming: bool,
    shared_index: Option<SharedStreamingIndex>,
) -> (Document, RepMap) {
    let mut map = RepMap::default();
    map.for_player = for_player;
    if streaming {
        let state = match shared_index {
            Some(index) => Streaming::with_index(index, server),
            None => Streaming::new(server),
        };
        map.streaming = Some(state);
    }
    let idx_handle = map.streaming_index();
    let idx_guard = idx_handle.as_ref().map(|i| i.lock().unwrap());
    let sroot = server.dom.root();
    let root_b = InstanceBuilder::empty()
        .with_class(sroot.class)
        .with_name(sroot.name.clone())
        .with_prop_map(sroot.properties.clone());
    let mut dom = WeakDom::new(root_b);
    let mut created = Vec::new();
    if !map.streaming() {
        let est = server.dom.len();
        dom.reserve(est);
        map.s2c.reserve(est);
        map.c2s.reserve(est);
        created.reserve(est);
    }
    let croot = dom.root_ref();
    map.link_with_index(sroot.referent(), croot, idx_guard.as_deref());
    for child in sroot.children().to_vec() {
        let class = server
            .dom
            .get_by_ref(child)
            .map(|i| i.class.to_string())
            .unwrap_or_default();
        if SERVER_ONLY.contains(&class.as_str()) || !REPLICATED_SERVICES.contains(&class.as_str()) {
            if let Some(b) = service_of(&server.dom, child) {
                let c = dom.insert(croot, b);
                map.link_with_index(child, c, idx_guard.as_deref());
            }
        } else {
            copy_subtree_with_index(
                &server.dom,
                child,
                &mut dom,
                croot,
                &mut map,
                &mut created,
                idx_guard.as_deref(),
            );
        }
    }
    drop(idx_guard);
    let source = map.streaming().then_some(server);
    remap_refs(source, &mut dom, &created, &mut map);
    let mut doc = Document::from_play_dom(dom, title);
    // The client's own Workspace.CurrentCamera, there before any of its
    // scripts or plugins run: a server's never arrives (`NEVER_REPLICATED`).
    // [user report: Studio's Play client has it as its plugins load, and
    // installed plugins index it then; verified: Studio 0.747
    // `Workspace::Workspace` makes the Camera that
    // `Workspace::replenishCamera` parents and sets current]
    doc.ensure_current_camera();
    // Roblox's client DataModel starts with a local NetworkClient service
    // (NotReplicated; creating it from game scripts requires Plugin capability).
    let root = doc.dom.root_ref();
    if doc.find_child(root, "NetworkClient").is_none() {
        let nc = doc
            .dom
            .insert(root, InstanceBuilder::new("NetworkClient").with_name("NetworkClient"));
        doc.mark_tree(nc);
    }
    doc.revision += 1;
    (doc, map)
}

/// Pairs the services the server's starting tree made after the client's
/// copy (`populate_starting_tree` runs for both sides once it is made) whose
/// children replicate: the client's own service of the class when it has
/// one, else a copy. What the server then puts in them reaches the client
/// (REE tools/parity/expected/loopback/replicated_services.txt: a Folder in
/// the server's Chat, TestService... arrives).
pub fn pair_starting_services(server: &Document, client: &mut Document, map: &mut RepMap) {
    let sroot = server.dom.root_ref();
    let croot = client.dom.root_ref();
    let Some(children) = server.dom.get_by_ref(sroot).map(|i| i.children().to_vec()) else {
        return;
    };
    let mut created = Vec::new();
    for s in children {
        if map.s2c.contains_key(&s) {
            continue;
        }
        let Some(class) = server.class_of(s) else { continue };
        if !REPLICATED_SERVICES.contains(&class.as_str()) {
            continue;
        }
        let own = client.dom.get_by_ref(croot).and_then(|i| {
            i.children().iter().copied().find(|&c| client.dom.get_by_ref(c).is_some_and(|ci| ci.class == class.as_str()))
        });
        match own {
            Some(c) if !map.c2s.contains_key(&c) => map.link(s, c),
            Some(_) => {}
            None => {
                if let Some(c) = copy_subtree(&server.dom, s, &mut client.dom, croot, map, &mut created) {
                    client.mark_tree(c);
                }
            }
        }
    }
    remap_refs(None, &mut client.dom, &created, map);
}

/// Updates Workspace interest before the normal ordered replication drain.
pub fn update_streaming(
    server: &Document, client: &Runtime, map: &mut RepMap, player: Ref,
    physics: Option<&rustudio_physics::physics::Physics>,
    ops: &mut Vec<RepOp>, requests: Vec<StreamRequest>,
) {
    update_streaming_batched(server, client, map, player, physics, ops, requests, None);
}

/// Like [`update_streaming`], accepting a server-tick `batch_id` so the shared
/// [`StreamingIndex`] processes each tick's `ops` at most once across all peers.
#[allow(clippy::too_many_arguments)]
pub fn update_streaming_batched(
    server: &Document, client: &Runtime, map: &mut RepMap, player: Ref,
    physics: Option<&rustudio_physics::physics::Physics>,
    ops: &mut Vec<RepOp>, mut requests: Vec<StreamRequest>,
    batch_id: Option<u64>,
) {
    let Some(state) = &mut map.streaming else { return };
    let Some(mut world) = client.world_mut() else { return };
    requests.extend(world.stream_requests.drain(..).map(|mut request| {
        request.player = map.c2s.get(&request.player).copied().unwrap_or_else(Ref::none);
        request
    }));
    let time = world.time;
    state.player = player;
    {
        let _sc = rustudio_core::bench::scope("rep_str_chg");
        state.changed_batched(server, batch_id, ops);
    }
    let changed = {
        let _sc = rustudio_core::bench::scope("rep_str_step");
        state.step(server, time, requests, &map.s2c, physics, Some((world.d(), &map.c2s)))
    };
    drop(world);
    let paused = state.paused;
    let terrain = state.terrain_stand_in.take();
    if changed {
        let mut departures = Vec::new();
        if let Some(mut w) = client.world_mut() {
            let d = w.dm();
            for s in std::mem::take(&mut state.departures) {
                let Some(&c) = map.s2c.get(&s) else { continue };
                let cp = d.dom.get_by_ref(c).map(|i| i.parent()).unwrap_or_else(Ref::none);
                if map.c2s.get(&cp).is_none_or(|p| state.allowed(*p)) {
                    departures.push(c);
                }
            }
        }
        if departures.len() >= 8 && client.stream_out_workspace_parts(&departures) {
            if let Some(host) = &mut map.host_stream {
                host.generation = host.generation.wrapping_add(1);
            }
            for c in departures {
                park_mapping(map, c);
            }
        } else {
            for c in departures {
                park(client, map, c);
            }
        }
        let (urgent, normal) = {
            let _sc = rustudio_core::bench::scope("rep_str_arr");
            map.streaming
                .as_mut()
                .unwrap()
                .take_arrivals_unseen(server, &map.s2c, &map.queued_arrivals)
        };
        map.enqueue_stream_arrivals(urgent, normal);
    }
    if let Some(stand_in) = terrain {
        let terrain = server.workspace().and_then(|ws| server.find_child(ws, "Terrain"));
        match terrain.and_then(|r| map.s2c.get(&r).copied()) {
            Some(c) => client.apply_prop(c, "SmoothGrid", Variant::BinaryString(stand_in.into())),
            // (the client's Terrain isn't there yet: it takes the grid once it is)
            None => {
                if let Some(state) = &mut map.streaming {
                    state.terrain_stand_in.get_or_insert(stand_in);
                }
            }
        }
    }
    if let Some(&c) = map.s2c.get(&player) {
        let value = Variant::Bool(paused);
        let changed = client.world_mut().is_some_and(|w| w.d().prop(c, "GameplayPaused").unwrap_or(Variant::Bool(false)) != value);
        if changed {
            client.apply_prop(c, "GameplayPaused", value);
        }
    }
}

fn park(client: &Runtime, map: &mut RepMap, root: Ref) {
    let subtree = client.world_mut().map(|mut w| w.dm().subtree(root)).unwrap_or_default();
    client.apply_parent(root, Ref::none());
    if let Some(host) = &mut map.host_stream {
        host.generation = host.generation.wrapping_add(1);
    }
    for c in subtree {
        park_mapping(map, c);
    }
}

fn park_mapping(map: &mut RepMap, c: Ref) {
    if let Some(&s) = map.c2s.get(&c) {
        map.unlink_client(c);
        let state = map.streaming.as_mut().unwrap();
        if let Some(host) = &mut map.host_stream {
            host.held.insert(c, host.generation);
            host.pending.push(c);
        }
        state.parked.insert(s, c);
        state.parked_client.insert(c, s);
    }
}

pub fn finish_streaming(server: &Document, client: &Runtime, map: &mut RepMap) {
    let Some(state) = &mut map.streaming else { return };
    let first_waiting = [
        map.queue.front().map(|p| p.seq),
        map.stream_urgent.front().map(|p| p.seq),
        map.stream_queue.front().map(|p| p.seq),
    ]
    .into_iter()
    .flatten()
    .min();
    let player = state.player;
    let was_paused = state.paused;
    if was_paused {
        state.refresh_pause_after_delivery(server, &map.s2c);
    }
    let now_paused = state.paused;
    let persistent_ready = state.finish_delivery(map.seq, first_waiting, &map.s2c);
    if was_paused && !now_paused {
        if let Some(&c) = map.s2c.get(&player) {
            let value = Variant::Bool(false);
            let changed = client
                .world_mut()
                .is_some_and(|w| w.d().prop(c, "GameplayPaused").unwrap_or(Variant::Bool(false)) != value);
            if changed {
                client.apply_prop(c, "GameplayPaused", value);
            }
        }
    }
    if persistent_ready {
        if let Some(ws) = server.workspace().and_then(|w| map.s2c.get(&w).copied()) {
            if let Some(mut w) = client.world_mut() {
                if let Some(peer) = &mut w.play_peer {
                    peer.persistent_loaded = true;
                }
            }
            client.fire(ws, "PersistentLoaded", Vec::new());
        }
    }
}

/// What a character spawn leaves in PlayerGui: a LayerCollector (ScreenGui,
/// BillboardGui, SurfaceGui) with ResetOnSpawn false. Everything else there
/// goes (measured in Studio Play, a script's Folder too).
pub fn kept_on_spawn(d: &Document, r: Ref) -> bool {
    d.class_of(r).is_some_and(|c| rustudio_core::doc::is_a(&c, "LayerCollector"))
        && matches!(d.prop(r, "ResetOnSpawn"), Some(Variant::Bool(false)))
}

/// StarterGui.ResetPlayerGuiOnSpawn. While it's off, only a player's first
/// spawn fills the PlayerGui. Later ones remove nothing from it and copy
/// nothing into it, on either side [measured in Studio Play 2026-12-22].
pub fn resets_player_gui(d: &Document) -> bool {
    !d.find_child(d.dom.root_ref(), "StarterGui")
        .is_some_and(|sg| matches!(d.prop(sg, "ResetPlayerGuiOnSpawn"), Some(Variant::Bool(false))))
}

/// The children of client `player`'s PlayerGui that its next reset removes:
/// everything a spawn doesn't keep, except what the server's PlayerGui also
/// holds. The server has reset its own by then, so those are the new copies
/// from StarterGui.
pub fn stale_player_gui(server: &Document, client: &Document, map: &RepMap, player: Ref) -> Vec<Ref> {
    let Some(gui) = client.find_child(player, "PlayerGui") else { return Vec::new() };
    let server_gui = map.c2s.get(&gui).copied();
    let children = client.dom.get_by_ref(gui).map(|i| i.children().to_vec()).unwrap_or_default();
    children
        .into_iter()
        .filter(|&c| {
            let on_server = map.c2s.get(&c).and_then(|s| server.dom.get_by_ref(*s)).map(|i| i.parent());
            !kept_on_spawn(client, c) && (on_server.is_none() || on_server != server_gui)
        })
        .collect()
}

/// Tells client `player`'s runtime what to remove when its next Character
/// arrives (`Runtime::apply_prop`).
fn note_stale_gui(server: &Document, client: &Runtime, map: &RepMap, player: Ref) {
    if let Some(mut w) = client.world_mut() {
        if w.local_player() == Some(player) {
            w.stale_gui = stale_player_gui(server, w.d(), map, player);
        }
    }
}

/// The name `RepMap::pending_refs` has for a Player.Character set by a script
/// while its model hasn't reached the client.
const LATE_CHARACTER: &str = "Character (written)";

/// Applies server changes to the client, all of them now (engine steps
/// that read the client copy right after, like a character spawn). The
/// client runtime must be entered (its World holds the client document) so
/// client scripts see Changed, ChildAdded and friends. Returns the client
/// instances created.
pub fn apply(server: &Document, client: &Runtime, map: &mut RepMap, ops: Vec<RepOp>) -> Vec<Ref> {
    map.enqueue(ops);
    drain(server, client, map, false, false, true)
}

/// Applies `ops` immediately ahead of any buffered streaming backlog, then
/// appends `deferred` streaming arrivals to the streaming lane for budgeted
/// delivery. Used when interactive Play spawns a character or resets PlayerGui
/// while `StreamingEnabled` has thousands of workspace parts queued: the
/// character arrives in <2 ms instead of blocking the frame to drain the map.
pub fn apply_immediate_with_deferred(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    ops: Vec<RepOp>,
    deferred: Vec<RepOp>,
) -> Vec<Ref> {
    let saved_queue = std::mem::take(&mut map.queue);
    map.enqueue(ops);
    let created = drain(server, client, map, false, false, false);
    map.queue = saved_queue;
    if !deferred.is_empty() {
        let mut stream_refs = Vec::new();
        let mut live_ops = Vec::new();
        for op in deferred {
            match op {
                RepOp::Parent(r) => stream_refs.push(r),
                other => live_ops.push(other),
            }
        }
        if !stream_refs.is_empty() {
            map.enqueue_stream_arrivals(Vec::new(), stream_refs);
        }
        if !live_ops.is_empty() {
            map.enqueue(live_ops);
        }
    }
    created
}

/// Applies server changes within this frame's budget (`RepMap::begin_frame`),
/// draining live simulation ops first and spending remaining streaming budget
/// on urgent (`StreamingMinRadius` / `GameplayPaused`) then background
/// (`StreamingTargetRadius`) Workspace streaming arrivals.
pub fn apply_budgeted(server: &Document, client: &Runtime, map: &mut RepMap, ops: Vec<RepOp>) -> Vec<Ref> {
    map.enqueue(ops);
    let realtime = client.world_mut().is_some_and(|w| w.realtime);
    let respect_lag = map.s2c_lag_s > 0.0;
    drain(server, client, map, realtime && map.budgeting, respect_lag, true)
}

fn drain(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    budgeted: bool,
    respect_lag: bool,
    include_streams: bool,
) -> Vec<Ref> {
    let mut created = Vec::new();
    let has_streams = include_streams && (!map.stream_urgent.is_empty() || !map.stream_queue.is_empty());
    if map.queue.is_empty() && !has_streams {
        return created;
    }
    let start = Instant::now();
    let used = map.frame_used;
    let mut seen_props = rustc_hash::FxHashSet::default();

    // 1. Live simulation lane: always drains first with zero head-of-line
    //    blocking behind Workspace streaming arrivals.
    if !map.queue.is_empty() {
        let live_limit = if budgeted { map.frame_limit() } else { Duration::MAX };
        drain_live_lane(
            server,
            client,
            map,
            budgeted,
            respect_lag,
            start,
            used,
            live_limit,
            &mut seen_props,
            &mut created,
        );
    }

    // 2. Streaming lanes: urgent (`StreamingMinRadius` / `GameplayPaused` /
    //    active `RequestStreamAroundAsync` / persistent) first, then background
    //    `StreamingTargetRadius` arrivals.
    if include_streams && (!map.stream_urgent.is_empty() || !map.stream_queue.is_empty()) {
        if map.gameplay_paused() && !map.stream_queue.is_empty() {
            map.promote_pause_arrivals(server);
        }
        if !map.stream_urgent.is_empty() {
            let urgent_limit = if budgeted { map.stream_limit(true) } else { Duration::MAX };
            drain_stream_lane(
                server,
                client,
                map,
                QueueLane::StreamUrgent,
                budgeted,
                respect_lag,
                start,
                used,
                urgent_limit,
                true,
                &mut created,
            );
        }
        if !map.stream_queue.is_empty() && !(budgeted && map.streaming_backpressure) {
            let bg_limit = if budgeted { map.stream_limit(false) } else { Duration::MAX };
            drain_stream_lane(
                server,
                client,
                map,
                QueueLane::StreamNormal,
                budgeted,
                respect_lag,
                start,
                used,
                bg_limit,
                false,
                &mut created,
            );
        }
    }

    follow_entered(server, client, map);

    let elapsed = start.elapsed();
    map.frame_used += elapsed;
    let is_proxy = client.world_mut().is_some_and(|w| w.play_peer.is_some());
    if is_proxy {
        // Host-side peer proxy only mirrors hidden Animator slot properties to
        // feed `Publisher::collect`; the Guest runs `anim_replicate::sync` and
        // steps its own AnimationTracks.
        map.anim_dirty.clear();
    } else {
        crate::anim_replicate::sync(&client.lua, std::mem::take(&mut map.anim_dirty));
    }
    seat_occupants(client, &created);
    note_server_humanoids(client, &created);
    // (a `CharacterWrite` belongs to this batch's Character change. Left
    // behind, it would fire CharacterAdded again for the next loaded character.
    // An immediate batch keeps those whose change is still in the queue.)
    if include_streams && map.queue.is_empty() {
        if let Some(mut w) = client.world_mut() {
            w.character_writes.clear();
        }
    }
    created
}

/// Moves the client's camera to `RepMap::entered_character` once the client has
/// it. That can be several frames later, for example in a model that is still
/// streaming in. One that is no longer the Character is dropped.
///
/// Runs before each op, for the one before it. An op can run handlers
/// (Immediate signals), and a subject that CharacterAdded sets has to stay.
fn follow_entered(server: &Document, client: &Runtime, map: &mut RepMap) {
    let (Some(s), Some(player)) = (map.entered_character, map.for_player) else { return };
    if server.prop(player, "Character") != Some(Variant::Ref(s)) {
        map.entered_character = None;
        return;
    }
    // (the client's Character is still to come)
    if map.queued_props.contains(&(player, RepKey::Prop(ustr("Character")))) {
        return;
    }
    let Some(&c) = map.s2c.get(&s) else { return };
    if crate::runtime::domains::world::camera::character_entered(&client.lua, c).unwrap_or(true) {
        map.entered_character = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_live_lane(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    budgeted: bool,
    respect_lag: bool,
    start: Instant,
    used: Duration,
    limit: Duration,
    seen_props: &mut rustc_hash::FxHashSet<(Ref, RepKey)>,
    created: &mut Vec<Ref>,
) {
    // At least one piece a frame, as Studio's job always takes a packet.
    // On wasm32, also cap items per frame so browsers with coarsened timers
    // cannot overrun a 4 ms budget into 20–90 ms stalls.
    let over = |map: &RepMap| {
        if !budgeted || map.frame_items == 0 {
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if map.frame_items >= 16 {
            return true;
        }
        used + start.elapsed() >= limit
    };
    let cframe = ustr("CFrame");
    while let Some(p) = map.queue.front() {
        if respect_lag && p.deliver_at > map.sim_time + 1e-9 {
            break;
        }
        if over(map) {
            break;
        }
        #[cfg(target_arch = "wasm32")]
        if budgeted && !created.is_empty() && created.len() >= 24 {
            break;
        }
        if matches!(p.kind, PendingKind::Op(RepOp::Moved(_))) {
            let _sc = rustudio_core::bench::scope("rep_moved");
            let mut world = client.world_mut();
            // Consecutive physics updates have no property callbacks. Keep
            // their place in the ordered queue and reuse one document borrow.
            let before = map.frame_items;
            // (Net stats once per batch: a lock and a clock read per part
            // were most of a moved part's cost.)
            let mut net_bytes = 0u64;
            for _ in 0..MOVE_BATCH {
                let Some(Pending { deliver_at, kind: PendingKind::Op(RepOp::Moved(r)), .. }) = map.queue.front() else {
                    break;
                };
                if respect_lag && *deliver_at > map.sim_time + 1e-9 {
                    break;
                }
                let r = *r;
                map.queue.pop_front();
                map.frame_items += 1;
                map.queued_props.remove(&(r, RepKey::Prop(cframe)));
                if map.buffered.contains(&r) || !seen_props.insert((r, RepKey::Prop(cframe))) {
                    continue;
                }
                let (Some(&target), Some(value)) = (
                    map.s2c.get(&r),
                    server.dom.get_by_ref(r).and_then(|i| i.properties.get(&cframe)),
                ) else {
                    continue;
                };
                // Studio physics replication:
                // physics updates are keyed and gated by the assembly's AssemblyRootPart;
                // if that root has not been replicated to this client (e.g. welded to a
                // high-RootPriority part inside a server-only Camera, Chrono CFrameLock),
                // native server->client physics CFrame replication is suppressed.
                let asm_root = crate::runtime::domains::world::part::with_graph(server, |g| g.root(server, r));
                if asm_root != r && !map.s2c.contains_key(&asm_root) {
                    continue;
                }
                net_bytes += 4 + 12 + 6 + 12 + 12;
                if let Some(w) = &mut world {
                    let d = w.dm();
                    if let Some(i) = d.dom.get_by_ref_mut(target) {
                        // Respect local client-side Anchored = true edits so
                        // anchoring a moving part in Client view freezes it.
                        let locally_anchored = matches!(
                            i.properties.get(&ustr("Anchored")),
                            Some(Variant::Bool(true))
                        );
                        let wire_val = match value {
                            Variant::CFrame(cf) => Variant::CFrame(replicated_cframe(cf, false)),
                            other => other.clone(),
                        };
                        if !locally_anchored && i.properties.get(&cframe) != Some(&wire_val) {
                            i.properties.insert(cframe, wire_val);
                            d.mark_prop(target, cframe);
                        }
                    }
                }
            }
            crate::runtime::domains::services::perf::net(true, true, net_bytes);
            rustudio_core::bench::add("rep_moved_parts", 0.0, u64::from(map.frame_items - before));
            continue;
        }
        follow_entered(server, client, map);
        let p = map.queue.pop_front().unwrap();
        map.frame_items += 1;
        let _sc = rustudio_core::bench::scope(match &p.kind {
            PendingKind::Op(RepOp::Parent(_) | RepOp::ParentTo(..)) | PendingKind::StreamArrive(_) => "rep_parent",
            PendingKind::Op(RepOp::Destroy(_)) => "rep_destroy",
            PendingKind::Op(_) => "rep_prop",
            PendingKind::Attach { .. } => "rep_attach",
        });
        let traced = rustudio_core::load_trace::on().then(|| (Instant::now(), match &p.kind {
            PendingKind::Op(RepOp::Parent(r) | RepOp::ParentTo(r, ..) | RepOp::Destroy(r))
            | PendingKind::StreamArrive(r) => *r,
            PendingKind::Attach { s, .. } => *s,
            _ => Ref::none(),
        }));
        match p.kind {
            PendingKind::Op(op) => {
                match &op {
                    RepOp::Prop(r, n) => {
                        map.queued_props.remove(&(*r, RepKey::Prop(ustr(n))));
                    }
                    RepOp::Attr(r, n) => {
                        map.queued_props.remove(&(*r, RepKey::Attr(ustr(n))));
                    }
                    RepOp::Tag(r, t) => {
                        map.queued_props.remove(&(*r, RepKey::Tag(ustr(t))));
                    }
                    RepOp::Parent(r) | RepOp::ParentTo(r, ..) | RepOp::Destroy(r) => {
                        map.queued_arrivals.remove(r);
                    }
                    _ => {}
                }
                apply_op(server, client, map, op, p.seq, budgeted, QueueLane::Live, seen_props, created);
            }
            PendingKind::StreamArrive(r) => {
                map.queued_arrivals.remove(&r);
                apply_stream_arrival(server, client, map, r, p.seq, budgeted, QueueLane::Live, created);
            }
            PendingKind::Attach { s, next } => {
                attach(server, client, map, s, next, p.seq, QueueLane::Live, &over, created);
            }
        }
        // RUSTUDIO_LOAD_TRACE: which instance a slow structural op was.
        if let Some((t0, r)) = traced.filter(|(t0, _)| t0.elapsed().as_secs_f64() > 0.02) {
            let (class, name) = server.dom.get_by_ref(r).map(|i| (i.class.to_string(), i.name.clone())).unwrap_or_default();
            rustudio_core::load_trace::mark(&format!(
                "slow rep op {:.1} ms: {class} {name:?} under {:?}, {} below",
                t0.elapsed().as_secs_f64() * 1000.0,
                server.dom.get_by_ref(r).and_then(|i| server.dom.get_by_ref(i.parent())).map(|p| p.name.clone()),
                server.dom.descendants_of(r).count().saturating_sub(1),
            ));
        }
        flush_refs(server, client, map);
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_stream_lane(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    lane: QueueLane,
    budgeted: bool,
    respect_lag: bool,
    start: Instant,
    used: Duration,
    limit: Duration,
    guarantee_one_urgent: bool,
    created: &mut Vec<Ref>,
) {
    let mut lane_work = 0u32;
    let explicit_zero = map.frame_budget == Some(Duration::ZERO);
    let over_lane = |map: &RepMap, lane_work: u32| {
        if !budgeted {
            return false;
        }
        if map.frame_items == 0 {
            return false;
        }
        if guarantee_one_urgent && lane_work == 0 && !explicit_zero {
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if map.frame_items >= 16 {
            return true;
        }
        used + start.elapsed() >= limit
    };
    while let Some(p) = map.lane(lane).front() {
        if respect_lag && p.deliver_at > map.sim_time + 1e-9 {
            break;
        }
        if over_lane(map, lane_work) {
            break;
        }
        #[cfg(target_arch = "wasm32")]
        if budgeted && !created.is_empty() && created.len() >= 24 {
            break;
        }
        follow_entered(server, client, map);
        let p = map.lane_mut(lane).pop_front().unwrap();
        match p.kind {
            PendingKind::StreamArrive(r) => {
                map.queued_arrivals.remove(&r);
                // Skip no-op arrivals (already mapped by a live op, destroyed,
                // or streamed back out) without consuming the tick's budget.
                if map.s2c.contains_key(&r) || !map.allowed(r) || server.dom.get_by_ref(r).is_none() {
                    continue;
                }
                map.frame_items += 1;
                lane_work += 1;
                let _sc = rustudio_core::bench::scope("rep_parent");
                apply_stream_arrival(server, client, map, r, p.seq, budgeted, lane, created);
            }
            PendingKind::Attach { s, next } => {
                map.frame_items += 1;
                lane_work += 1;
                let _sc = rustudio_core::bench::scope("rep_attach");
                let over = |m: &RepMap| over_lane(m, lane_work);
                attach(server, client, map, s, next, p.seq, lane, &over, created);
            }
            PendingKind::Op(_) => unreachable!("live ops never enter streaming lanes"),
        }
        flush_refs(server, client, map);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_stream_arrival(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    r: Ref,
    seq: u64,
    budgeted: bool,
    lane: QueueLane,
    created: &mut Vec<Ref>,
) {
    if !map.allowed(r) || map.s2c.contains_key(&r) {
        return;
    }
    let Some(inst) = server.dom.get_by_ref(r) else {
        return;
    };
    let sp = inst.parent();
    if !replicated_for_opts(server, r, map.for_player, !map.joined) {
        return;
    }
    let Some(cp) = map.s2c.get(&sp).copied() else {
        return;
    };
    arrive(server, client, map, r, cp, !budgeted, seq, lane, created);
}

/// A SeatWeld arriving under a Seat / VehicleSeat seats its humanoid on this
/// side at once, as each Roblox peer derives Occupant itself (the API dump
/// tags Seat.Occupant NotReplicated) from a Weld named SeatWeld added under
/// the seat whose Part1 is a humanoid's body part [verified: matches
/// Roblox; library.luau `__rs_seated`]. The server's remote calls sent
/// after the weld then find the seat filled: a game's vehicle script,
/// started by the server right
/// after it seats the driver, drives only `while seat.Occupant`, and read nil
/// there (the client's copy got Occupant a frame later) [verified: a
/// networked session].
fn seat_occupants(client: &Runtime, created: &[Ref]) {
    if created.is_empty() {
        return;
    }
    let seated: Vec<(Ref, Ref)> = {
        let Some(w) = client.world_mut() else { return };
        let d = w.d();
        created
            .iter()
            .filter_map(|&c| {
                let i = d.dom.get_by_ref(c)?;
                if i.name != "SeatWeld" || !rustudio_core::doc::is_a(&i.class, "Weld") {
                    return None;
                }
                let seat = i.parent();
                if !d.class_of(seat).is_some_and(|k| k == "Seat" || k == "VehicleSeat") {
                    return None;
                }
                let Some(Variant::Ref(part)) = d.prop(c, "Part1") else { return None };
                let model = d.dom.get_by_ref(part)?.parent();
                let humanoid = d.dom.get_by_ref(model)?.children().iter().copied().find(|k| d.class_of(*k).is_some_and(|k| k == "Humanoid"))?;
                Some((seat, humanoid))
            })
            .collect()
    };
    let name = |n: &str| client.lua.create_string(n).map(mlua::Value::String);
    for (seat, humanoid) in seated {
        if let (Ok(occupant), Ok(seat_part)) = (name("Occupant"), name("SeatPart")) {
            client.spawn_global("__rs_set_raw", vec![client.inst(seat), occupant, client.inst(humanoid)]);
            client.spawn_global("__rs_set_raw", vec![client.inst(humanoid), seat_part, client.inst(seat)]);
        }
    }
}

/// Humanoids the server made (replicated here), for the client's
/// ApplyDescription check (`World::server_humanoids`).
pub fn note_server_humanoids(client: &Runtime, created: &[Ref]) {
    if created.is_empty() {
        return;
    }
    let Some(mut w) = client.world_mut() else { return };
    let found: Vec<Ref> = created.iter().copied().filter(|&c| w.d().class_of(c).is_some_and(|k| k == "Humanoid")).collect();
    w.server_humanoids.extend(found);
}

/// Copies a server subtree to the client and parents it there, whole when
/// it is small or `whole`, else its root now and the rest in pieces.
#[allow(clippy::too_many_arguments)]
fn arrive(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    r: Ref,
    cp: Ref,
    whole: bool,
    seq: u64,
    lane: QueueLane,
    created: &mut Vec<Ref>,
) -> bool {
    // (a copy the client knows, coming back: `restore_hidden`)
    if map.hidden.contains_key(&r) && restore_hidden(server, client, map, r, cp, seq, lane, created) {
        return true;
    }
    // Server Authority: the client already made this instance in a
    // simulation callback (stitch.rs); the two become one.
    if stitch_arrive(server, client, map, r, cp, seq, lane) {
        return true;
    }
    // The client made its own PlayerGui as it joined (Roblox: the join's
    // Preloaded::loadFromBuffer runs Player::createPlayerGui on the local
    // player before ReplicatedFirst starts). The server's, when it arrives,
    // becomes that one: its children come in under it [estimate: how a
    // Roblox client reconciles the two was not found].
    let own = server.dom.get_by_ref(r).filter(|i| i.class == "PlayerGui").and_then(|_| {
        let w = client.world_mut()?;
        let d = w.d();
        d.dom.get_by_ref(cp)?.children().iter().copied().find(|k| {
            !map.c2s.contains_key(k) && d.dom.get_by_ref(*k).is_some_and(|i| i.class == "PlayerGui")
        })
    });
    if let Some(c) = own {
        map.link(r, c);
        map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s: r, next: 0 } });
        return true;
    }
    // Reconcile a replicated RightGrip Weld with any unmapped local RightGrip
    // the client's tool_grip already created for the same handle, preventing
    // duplicate welds on equipped tools.
    let own_grip = server
        .dom
        .get_by_ref(r)
        .filter(|i| i.name == "RightGrip" && rustudio_core::doc::is_a(&i.class, "Weld"))
        .and_then(|si| {
            let sp1 = match si.properties.get(&ustr("Part1")) {
                Some(Variant::Ref(p1)) => map.s2c.get(p1).copied(),
                _ => None,
            };
            let w = client.world_mut()?;
            let d = w.d();
            d.dom.get_by_ref(cp)?.children().iter().copied().find(|k| {
                !map.c2s.contains_key(k)
                    && d.dom.get_by_ref(*k).is_some_and(|ci| {
                        ci.name == "RightGrip"
                            && rustudio_core::doc::is_a(&ci.class, "Weld")
                            && sp1.is_none_or(|cp1| {
                                matches!(ci.properties.get(&ustr("Part1")), Some(Variant::Ref(p)) if *p == cp1)
                            })
                    })
            })
        });
    if let Some(c) = own_grip {
        map.link(r, c);
        if let Some(si) = server.dom.get_by_ref(r) {
            for k in ["C0", "C1", "Part0", "Part1"] {
                if let Some(v) = si.properties.get(&ustr(k)) {
                    let mapped = remap_value(server, c, k, v.clone(), map);
                    client.apply_prop(c, k, mapped);
                }
            }
        }
        return true;
    }
    let atomic = map.streaming.as_ref().is_some_and(|state| state.atomic(r))
        || atomic_player_subtree(server, r);
    let parked = map.streaming.as_ref().is_some_and(|state| state.parked.contains_key(&r))
        || map.guest_stream.as_ref().is_some_and(|g| g.contains(r));
    let big = !whole && !atomic && !parked && server.dom.descendants_of(r).nth(PIECE).is_some();
    let first_created = created.len();
    let (copy, attached) = {
        let _s = rustudio_core::bench::scope("rp_copy");
        let Some(mut w) = client.world_mut() else {
            return false;
        };
        // A fresh passive BasePart (with optional visual/data leaf children)
        // or small passive Folder/Model under Workspace has no client scripts,
        // tools, joints, sounds, humanoids, or custom collision groups. Put it
        // directly under `cp` and fire the exact same hierarchy signals after
        // remapping its properties, avoiding full set_parent_opts overhead.
        let direct_parent = w.d().workspace().is_some_and(|ws| {
            cp == ws
                || (w.d().dom.get_by_ref(cp).is_some_and(|p| matches!(p.class.as_str(), "Folder" | "Model"))
                    && w.d().is_ancestor(ws, cp))
        });
        let direct = (map.streaming() || map.guest_direct_streaming)
            && !parked
            && !big
            && direct_parent
            && is_passive_stream_subtree(&server.dom, r);
        let copy = {
            let _sc = rustudio_core::bench::scope("rep_arr_copy");
            if big {
                builder_of(&server.dom, r, map.streaming()).map(|b| {
                    let c = w.dm().dom.insert(Ref::none(), b);
                    map.link(r, c);
                    created.push(c);
                    c
                })
            } else {
                let parent = if direct { cp } else { Ref::none() };
                copy_subtree(&server.dom, r, &mut w.dm().dom, parent, map, created)
            }
        };
        let new_refs = &created[first_created..];
        {
            let _sc = rustudio_core::bench::scope("rep_arr_remap");
            remap_refs(Some(server), &mut w.dm().dom, new_refs, map);
        }
        w.structure_changed = true;
        if let Some(c) = copy.filter(|_| direct) {
            w.dm().mark_tree(c);
            // Direct insertion bypasses the normal reparent hook; register
            // every newly inserted BasePart in the spatial grid.
            for &part in new_refs {
                if w.d().dom.get_by_ref(part).is_some_and(|i| {
                    i.class != "Terrain" && rustudio_core::doc::is_a(&i.class, "BasePart")
                }) {
                    crate::spatial_grid::on_streamed_leaf(&client.lua, w.d(), part);
                }
            }
        }
        // A new instance: class, name, parent and every property.
        let bytes: u64 = new_refs
            .iter()
            .filter_map(|c| w.d().dom.get_by_ref(*c))
            .map(|i| 10 + i.name.len() as u64 + i.properties.values().map(|v| 2 + crate::runtime::domains::services::perf::value_bytes(v)).sum::<u64>())
            .sum();
        crate::runtime::domains::services::perf::net(true, false, bytes);
        (copy, direct)
    };
    if let Some(c) = copy {
        // Clear any stale playback state for freshly arrived copies before
        // parenting hooks or later Prop/Event ops in the same batch run.
        playback::copies_arrived(&client.lua, &created[first_created..]);
        if attached {
            let _sc = rustudio_core::bench::scope("rep_arr_notify");
            let descendants = created[first_created..].to_vec();
            client.notify_parent(c, Ref::none(), cp, descendants);
        } else {
            let _sc = rustudio_core::bench::scope("rep_arr_parent");
            client.apply_parent_replicated(c, cp);
        }
    }
    for (s, parent) in std::mem::take(&mut map.reentering) {
        restore_hidden(server, client, map, s, parent, seq, lane, created);
    }
    if big {
        map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s: r, next: 0 } });
    }
    true
}

/// Player UI (`PlayerGui`), tools (`Backpack`/`StarterGear`/`Tool`), and a
/// player's `Character` model must arrive whole rather than split mid-subtree
/// across budgeted frames: client scripts (`WaitForChild("AppUI")`,
/// `CharacterAdded`, `StarterCharacterScripts`) immediately index descendants
/// as soon as the root enters `PlayerGui` or `Workspace`.
fn atomic_player_subtree(server: &Document, r: Ref) -> bool {
    let Some(inst) = server.dom.get_by_ref(r) else {
        return false;
    };
    if rustudio_core::doc::is_a(&inst.class, "Tool")
        || matches!(inst.class.as_str(), "PlayerGui" | "Backpack" | "StarterGear")
    {
        return true;
    }
    let mut cur = inst.parent();
    while let Some(p) = server.dom.get_by_ref(cur) {
        if matches!(p.class.as_str(), "PlayerGui" | "Backpack" | "StarterGear") {
            return true;
        }
        cur = p.parent();
    }
    if inst.class == "Model" {
        let root = server.dom.root_ref();
        if let Some(players) = server.find_child(root, "Players") {
            if let Some(pi) = server.dom.get_by_ref(players) {
                let key = ustr("Character");
                for &child in pi.children() {
                    if let Some(p) = server.dom.get_by_ref(child) {
                        if p.class == "Player" && p.properties.get(&key) == Some(&Variant::Ref(r)) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Whether `r` in `dom` is a provably passive streamed subtree (BasePart with
/// purely visual/value leaf children, or a small Folder/Model of them) that
/// needs none of `set_parent_opts`'s tool, joint, weld, script, sound, or
/// custom-collision-group hooks when inserted directly under Workspace.
fn is_passive_stream_subtree(dom: &rbx_dom_weak::WeakDom, r: Ref) -> bool {
    const MAX_DIRECT_NODES: usize = 64;
    let cg_key = ustr("CollisionGroup");
    let has_custom_cg = |inst: &rbx_dom_weak::Instance| {
        matches!(
            inst.properties.get(&cg_key),
            Some(Variant::String(s)) if !s.is_empty() && s != rustudio_core::collision_groups::DEFAULT
        )
    };
    let is_passive_leaf = |class: &str| {
        matches!(
            class,
            "SurfaceAppearance"
                | "Decal"
                | "Texture"
                | "SpecialMesh"
                | "BlockMesh"
                | "CylinderMesh"
                | "Attachment"
                | "PointLight"
                | "SpotLight"
                | "SurfaceLight"
                | "SelectionBox"
                | "Highlight"
                | "StringValue"
                | "IntValue"
                | "NumberValue"
                | "BoolValue"
                | "Color3Value"
                | "Vector3Value"
                | "BrickColorValue"
                | "CFrameValue"
                | "ObjectValue"
        )
    };
    let Some(root) = dom.get_by_ref(r) else { return false };
    let root_cls = root.class.as_str();
    let root_is_part = root_cls != "Terrain" && rustudio_core::doc::is_a(root_cls, "BasePart");
    if root_is_part {
        if has_custom_cg(root) {
            return false;
        }
        if root.children().is_empty() {
            return true;
        }
        if root.children().len() >= MAX_DIRECT_NODES {
            return false;
        }
        return root.children().iter().all(|&ch| {
            dom.get_by_ref(ch)
                .is_some_and(|ci| ci.children().is_empty() && is_passive_leaf(ci.class.as_str()))
        });
    }
    if !matches!(root_cls, "Folder" | "Model") {
        return false;
    }
    let mut stack = vec![r];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        visited += 1;
        if visited > MAX_DIRECT_NODES {
            return false;
        }
        let Some(inst) = dom.get_by_ref(cur) else { return false };
        let cls = inst.class.as_str();
        if matches!(cls, "Folder" | "Model") {
            stack.extend_from_slice(inst.children());
        } else if cls != "Terrain" && rustudio_core::doc::is_a(cls, "BasePart") {
            if has_custom_cg(inst) {
                return false;
            }
            for &ch in inst.children() {
                visited += 1;
                if visited > MAX_DIRECT_NODES {
                    return false;
                }
                if !dom
                    .get_by_ref(ch)
                    .is_some_and(|ci| ci.children().is_empty() && is_passive_leaf(ci.class.as_str()))
                {
                    return false;
                }
            }
        } else if inst.children().is_empty() && is_passive_leaf(cls) {
            continue;
        } else {
            return false;
        }
    }
    true
}

/// A stitch arrival (Server Authority, stitch.rs): the server's
/// `r` has the key of an instance the client made in the same simulation
/// frame. The client's instance becomes `r`'s copy: linked, given the
/// server's properties (Refs mapped as on any arrival) and attributes,
/// parented under `cp`, its children paired by key as they arrive (an
/// Attach), and no longer "client made" for prediction. The client keeps
/// its own object (Studio 0.749).
fn stitch_arrive(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    r: Ref,
    cp: Ref,
    seq: u64,
    lane: QueueLane,
) -> bool {
    if map.stitch_server.is_empty() {
        return false;
    }
    map.promote_deferred_stitches();
    let Some(key) = map.stitch_server.remove(&r) else { return false };
    let Some(&(c, _)) = map.stitch_client.get(&key) else { return false };
    let Some(inst) = server.dom.get_by_ref(r) else { return false };
    let ok = client.world_mut().is_some_and(|w| {
        w.d().dom.get_by_ref(c).is_some_and(|ci| ci.class == inst.class) && !map.c2s.contains_key(&c)
    });
    if !ok {
        return false;
    }
    map.stitch_client.remove(&key);
    map.link(r, c);
    let attrs_key = ustr("Attributes");
    let tags_key = ustr("Tags");
    let props: Vec<(rbx_dom_weak::Ustr, Variant)> = inst
        .properties
        .iter()
        .filter(|(k, _)| **k != attrs_key && **k != tags_key)
        .map(|(k, v)| (*k, v.clone()))
        .collect();
    // 1. Reset any client-only non-default properties absent on the server.
    let stale_props: Vec<rbx_dom_weak::Ustr> = client
        .world_mut()
        .and_then(|w| {
            let ci = w.d().dom.get_by_ref(c)?;
            Some(
                ci.properties
                    .keys()
                    .copied()
                    .filter(|k| *k != attrs_key && *k != tags_key && !inst.properties.contains_key(k))
                    .collect(),
            )
        })
        .unwrap_or_default();
    for k in stale_props {
        client.reset_prop_default(c, k.as_str());
    }
    // 2. Apply server properties that differ on the client.
    let name = inst.name.clone();
    for (k, v) in props {
        let same = client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(c).and_then(|i| i.properties.get(&k)) == Some(&v));
        if same {
            continue;
        }
        let v = remap_value(server, c, k.as_str(), v, map);
        client.apply_prop(c, k.as_str(), v);
    }
    if client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(c).is_some_and(|i| i.name != name)) {
        client.apply_name(c, &name);
    }
    // 3. Reconcile Attributes: apply server attributes and clear any client-only
    //    speculative attributes absent on the server.
    let stale_attrs: Vec<String> = client
        .world_mut()
        .and_then(|w| {
            let Variant::Attributes(ca) = w.d().dom.get_by_ref(c)?.properties.get(&attrs_key)? else {
                return None;
            };
            let sa = match inst.properties.get(&attrs_key) {
                Some(Variant::Attributes(a)) => Some(a),
                _ => None,
            };
            Some(
                ca.iter()
                    .filter(|(k, _)| sa.is_none_or(|a| a.get(k.as_str()).is_none()))
                    .map(|(k, _)| k.clone())
                    .collect(),
            )
        })
        .unwrap_or_default();
    for k in stale_attrs {
        client.apply_attr(c, &k, None);
    }
    if let Some(Variant::Attributes(a)) = inst.properties.get(&attrs_key) {
        for (k, v) in a.iter() {
            client.apply_attr(c, k, Some(v.clone()));
        }
    }
    // 4. Reconcile CollectionService Tags.
    let client_tags: Vec<String> = client
        .world_mut()
        .and_then(|w| match w.d().dom.get_by_ref(c)?.properties.get(&tags_key) {
            Some(Variant::Tags(t)) => Some(t.iter().map(str::to_string).collect()),
            _ => None,
        })
        .unwrap_or_default();
    let server_tags: Vec<String> = match inst.properties.get(&tags_key) {
        Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    for t in &client_tags {
        if !server_tags.contains(t) {
            client.apply_tag(c, t, false);
        }
    }
    for t in &server_tags {
        if !client_tags.contains(t) {
            client.apply_tag(c, t, true);
        }
    }
    let parent = client.world_mut().and_then(|w| w.d().dom.get_by_ref(c).map(|i| i.parent()));
    if parent != Some(cp) {
        client.apply_parent_replicated(c, cp);
    }
    if let Some(mut w) = client.world_mut() {
        w.stitch.confirm_stitched(c);
        w.predicted.client_made.remove(&c);
    }
    if !inst.children().is_empty() {
        map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s: r, next: 0 } });
    }
    true
}

/// Brings over the server children of `s` from `next` on (each a whole
/// small subtree, or a big one's root followed by its own pieces, so the
/// client gets parents before children and siblings in order).
#[allow(clippy::too_many_arguments)]
fn attach(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    s: Ref,
    next: usize,
    seq: u64,
    lane: QueueLane,
    over: &dyn Fn(&RepMap) -> bool,
    created: &mut Vec<Ref>,
) {
    let Some(cs) = map.s2c.get(&s).copied() else { return };
    let kids: Vec<Ref> = match server.dom.get_by_ref(s) {
        Some(i) if replicated_for(server, s, map.for_player) => i.children().to_vec(),
        _ => return,
    };
    let mut k = next;
    let mut did = false;
    while k < kids.len() {
        let sc = kids[k];
        k += 1;
        if map.s2c.contains_key(&sc)
            || !map.allowed(sc)
            || never_replicated(&server.dom, sc)
            || is_other_player_private(&server.dom, sc, map.for_player)
        {
            continue;
        }
        if did && over(map) {
            k -= 1;
            break;
        }
        #[cfg(target_arch = "wasm32")]
        if did && created.len() >= 24 {
            k -= 1;
            break;
        }
        did = true;
        map.frame_items += 1;
        let len = map.lane(lane).len();
        arrive(server, client, map, sc, cs, false, seq, lane, created);
        if map.lane(lane).len() > len {
            // `sc` streams in pieces first; the rest of `s` comes after it.
            let piece = map.lane_mut(lane).pop_front();
            if k < kids.len() {
                map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s, next: k } });
            }
            if let Some(piece) = piece {
                map.lane_mut(lane).push_front(piece);
            }
            return;
        }
    }
    if k < kids.len() {
        map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s, next: k } });
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_op(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    op: RepOp,
    seq: u64,
    budgeted: bool,
    lane: QueueLane,
    seen_props: &mut rustc_hash::FxHashSet<(Ref, RepKey)>,
    created: &mut Vec<Ref>,
) {
    match op {
        RepOp::Prop(r, name) => {
            if name == "SmoothGrid" && map.streaming() && server.class_of(r).is_some_and(|c| c == "Terrain") {
                return;
            }
            if !seen_props.insert((r, RepKey::Prop(ustr(&name)))) {
                return;
            }
            // A server Camera's move reaches the client only as the
            // CameraCFrame of the frames showing it; a camera such a frame
            // shows sits inside it, here looked for among its ancestors.
            if (name == "CFrame" || name == "FieldOfView") && server.class_of(r).is_some_and(|k| k == "Camera") {
                let mut cur = server.dom.get_by_ref(r).map_or_else(Ref::none, |i| i.parent());
                while let Some(i) = server.dom.get_by_ref(cur) {
                    if i.class == "ViewportFrame" && i.properties.get(&ustr("CurrentCamera")) == Some(&Variant::Ref(r)) {
                        send_camera_mirror(server, client, map, cur);
                    }
                    cur = i.parent();
                }
                return;
            }
            let Some(c) = map.s2c.get(&r).copied() else {
                return;
            };
            if !replicated_for_opts(server, r, map.for_player, !map.joined) {
                return;
            }
            let class_str = server.class_of(r).unwrap_or_default();
            if is_not_replicated_prop(&class_str, &name) {
                if name == "CurrentCamera" && class_str == "ViewportFrame" {
                    send_camera_mirror(server, client, map, r);
                }
                return;
            }
            let Some(v) = server
                .dom
                .get_by_ref(r)
                .and_then(|i| i.properties.get(&rbx_dom_weak::ustr(&name)).cloned())
            else {
                return;
            };
            let v = wire_prop_variant(&class_str, &name, v);
            crate::runtime::domains::services::perf::net(true, false, crate::runtime::domains::services::perf::prop_bytes(&v));
            // A rule's tables (style_wire.rs): stored without Changed, then
            // the client's style tables follow them.
            if class_str == "StyleRule" && crate::runtime::domains::style_wire::is_table(&name) {
                if let Some(mut w) = client.world_mut() {
                    if let Some(i) = w.dm().dom.get_by_ref_mut(c) {
                        i.properties.insert(ustr(&name), v);
                    }
                }
                crate::runtime::domains::gui_input::style_rule_arrived(&client.lua, c);
                return;
            }
            // An Animator's track slot: stored without Changed (hidden,
            // NotScriptable), then the client's own tracks follow it.
            if crate::anim_replicate::is_slot_origin_prop(&name).is_some()
                && server.class_of(r).is_some_and(|k| k == "Animator")
            {
                return;
            }
            if let Some(slot) = crate::anim_replicate::is_slot_prop(&name) {
                if server.class_of(r).is_some_and(|k| k == "Animator") {
                    if crate::anim_replicate::slot_origin(&server.dom, r, slot)
                        .is_some_and(|origin| map.for_player == Some(origin))
                    {
                        // Originated from this client: never echo it back. If this
                        // slot previously held a server-started track on this client,
                        // clear it so that track stops cleanly.
                        let id_key = ustr(&format!("AnimationId{slot}"));
                        let had_track = client.world_mut().is_some_and(|mut w| {
                            let Some(i) = w.dm().dom.get_by_ref_mut(c) else { return false };
                            let non_empty = matches!(
                                i.properties.get(&id_key),
                                Some(Variant::String(s)) if !s.is_empty()
                            );
                            if non_empty {
                                i.properties.insert(id_key, Variant::String(String::new()));
                                if w.play_peer.is_some() {
                                    w.dm().mark_prop(c, id_key);
                                }
                            }
                            non_empty
                        });
                        if had_track {
                            map.anim_dirty.push((c, slot));
                        }
                        return;
                    }
                    if let Some(mut w) = client.world_mut() {
                        if let Some(i) = w.dm().dom.get_by_ref_mut(c) {
                            let key = ustr(&name);
                            i.properties.insert(key, v);
                            // The host's filtered replica feeds a change journal.
                            // Hidden slots bypass apply_prop and its usual marks.
                            if w.play_peer.is_some() {
                                w.dm().mark_prop(c, key);
                            }
                        }
                    }
                    map.anim_dirty.push((c, slot));
                    return;
                }
            }
            if name == "Character" && client.world_mut().is_some_and(|w| w.character_writes.contains(&c)) {
                // A script's new Character that the client doesn't have yet,
                // because it was set before it was parented. The client keeps
                // the old one until the model arrives, then gets
                // CharacterRemoving and CharacterAdded together [measured in
                // Studio Play 2026-12-22].
                if let Variant::Ref(t) = v {
                    if t.is_some() && !map.s2c.contains_key(&t) {
                        map.pending_refs.entry(t).or_default().push((c, LATE_CHARACTER.to_string()));
                        if let Some(mut w) = client.world_mut() {
                            w.character_writes.remove(&c);
                        }
                        return;
                    }
                }
                note_stale_gui(server, client, map, c);
            }
            let v = remap_value(server, c, &name, v, map);
            // (a value naming what the client lacks reads nil there: rewritten
            // from one it lacks to another, it changes nothing; REE loopback/
            // replicated_values "existing heard 28 changes", no ObjServerOnly)
            if let Variant::Ref(t) = v {
                let same = client.world_mut().is_some_and(|w| match w.d().prop(c, &name) {
                    Some(Variant::Ref(cur)) => cur == t,
                    None => t.is_none(),
                    _ => false,
                });
                if same {
                    return;
                }
            }
            client.apply_prop(c, &name, v);
        }
        RepOp::Attr(r, name) => {
            if !seen_props.insert((r, RepKey::Attr(ustr(&name)))) {
                return;
            }
            let Some(c) = map.s2c.get(&r).copied() else {
                return;
            };
            if !replicated_for_opts(server, r, map.for_player, !map.joined) {
                return;
            }
            let Some(inst) = server.dom.get_by_ref(r) else {
                return;
            };
            let val = match inst.properties.get(&ustr("Attributes")) {
                Some(Variant::Attributes(a)) => a.get(name.as_str()).cloned().map(|v| match v {
                    Variant::CFrame(cf) => Variant::CFrame(replicated_cframe(&cf, true)),
                    Variant::Ref(t) => attribute_ref(map, t),
                    other => other,
                }),
                _ => None,
            };
            let bytes = 6 + name.len() as u64 + val.as_ref().map_or(1, crate::runtime::domains::services::perf::value_bytes);
            crate::runtime::domains::services::perf::net(true, false, bytes);
            client.apply_attr(c, &name, val);
        }
        RepOp::Tag(r, tag) => {
            if !seen_props.insert((r, RepKey::Tag(ustr(&tag)))) {
                return;
            }
            let Some(c) = map.s2c.get(&r).copied() else {
                return;
            };
            if !replicated_for_opts(server, r, map.for_player, !map.joined) {
                return;
            }
            let Some(inst) = server.dom.get_by_ref(r) else {
                return;
            };
            let has = match inst.properties.get(&ustr("Tags")) {
                Some(Variant::Tags(t)) => t.iter().any(|s| s == tag),
                Some(Variant::BinaryString(b)) => rbx_dom_weak::types::Tags::decode(b.as_ref())
                    .is_ok_and(|t| t.iter().any(|s| s == tag)),
                _ => false,
            };
            crate::runtime::domains::services::perf::net(true, false, 6 + tag.len() as u64 + 1);
            client.apply_tag(c, &tag, has);
        }
        RepOp::Moved(_) => unreachable!("moves are applied in batches"),
        RepOp::Name(r) => {
            if !replicated_for_opts(server, r, map.for_player, !map.joined) {
                return;
            }
            if let (Some(c), Some(i)) = (map.s2c.get(&r).copied(), server.dom.get_by_ref(r)) {
                client.apply_name(c, &i.name);
                crate::runtime::domains::services::perf::net(true, false, 6 + i.name.len() as u64 + 2);
            }
        }
        RepOp::Persistence(_, _, _) | RepOp::ReplicationFocus(_, _, _) => {}
        RepOp::Particles(r, call) => {
            // (a networked guest gets this from its replica,
            // PlayPeer::particles. For a client in this process the viewport
            // shows the server's own particles, `effects::FrameIn::server`.)
            if let (Some(c), Some(mut w)) = (map.s2c.get(&r).copied(), client.world_mut()) {
                if w.play_peer.is_some() && replicated_for_opts(server, r, map.for_player, !map.joined) {
                    w.record(RepOp::Particles(c, call));
                }
            }
        }
        RepOp::Event(model, "CharacterEntered") => {
            // (not another player's, or one that a script has replaced since)
            if map.for_player.is_some_and(|p| server.prop(p, "Character") == Some(Variant::Ref(model))) {
                map.entered_character = Some(model);
            }
        }
        RepOp::Event(r, name) => {
            if !replicated_for_opts(server, r, map.for_player, !map.joined) {
                return;
            }
            if let Some(c) = map.s2c.get(&r).copied() {
                crate::runtime::domains::services::perf::net(true, false, 6 + name.len() as u64);
                if matches!(name, playback::PLAY | playback::STOP) {
                    let at = match server.prop(r, "TimePosition") {
                        Some(Variant::Float64(t)) => t,
                        _ => 0.0,
                    };
                    client.apply_playback(c, name, at);
                    return;
                }
                client.apply_sound_event(c, name);
            }
        }
        RepOp::Destroy(r) => {
            if let Some(state) = &mut map.streaming {
                if let Some(c) = state.parked.remove(&r) {
                    let subtree = client.world_mut().map(|mut w| w.dm().subtree(c)).unwrap_or_default();
                    if let Some(host) = &mut map.host_stream {
                        host.notices.push(Departure::Destroy(c));
                        host.held.remove(&c);
                        for id in &subtree {
                            host.held.remove(id);
                        }
                    }
                    client.apply_destroy(c);
                    state.parked_client.remove(&c);
                    for child in subtree {
                        if let Some(s) = state.parked_client.remove(&child) {
                            state.parked.remove(&s);
                        }
                    }
                    return;
                }
            }
            // One DeleteInstance item, however big the subtree; the client
            // takes its copy: one in the tree is destroyed as Destroy does
            // (Destroying, then each descendant's, the descendants detached:
            // REE tools/parity/expected/loopback/replication_hierarchy.txt
            // "destroyed"); one the client already holds out of the tree keeps
            // its Parent nil and what is in it (replication_client_moved.txt).
            // A remote call the server sent before the destroy goes first in
            // Roblox's one stream (remote_missing.txt "client got doomed"); here
            // the calls go after the frame's replication, so a copy with one
            // still to come is only taken out of the tree, its connections kept
            // for the call.
            let below = map.destroyed_trees.remove(&r);
            if let Some(hc) = map.hidden.remove(&r) {
                map.hidden_client.remove(&hc);
                map.retired.insert(r, hc);
                map.retired_client.insert(hc, r);
            }
            let Some(c) = map.s2c.get(&r).copied() else {
                return;
            };
            crate::runtime::domains::services::perf::net(true, false, 10);
            let mut subtree: Vec<Ref> = client
                .world_mut()
                .map(|mut w| w.dm().subtree(c))
                .unwrap_or_default();
            let in_tree = client
                .world_mut()
                .is_some_and(|w| w.d().dom.get_by_ref(c).is_some_and(|i| i.parent().is_some()));
            let called = |s: Ref| map.calls_in_flight.contains(&s) || map.held.iter().any(|h| h.2.inst == s);
            if in_tree && !subtree.iter().any(|d| map.c2s.get(d).is_some_and(|&s| called(s))) {
                if let Some(below) = below {
                    subtree = gather_moved(client, map, &below, subtree);
                }
                client.apply_destroy(c);
                forget_value_refs(client, map, &subtree);
            } else {
                client.apply_parent(c, Ref::none());
            }
            for d in subtree {
                if let Some(s) = map.unlink_client(d) {
                    map.retired.insert(s, d);
                    map.retired_client.insert(d, s);
                    if server.class_of(s).is_some_and(|k| k == "RemoteEvent") {
                        map.detached_events.insert(s, d);
                    }
                }
                if let Some(s) = map.hidden_client.remove(&d) {
                    map.hidden.remove(&s);
                }
            }
        }
        RepOp::Parent(r) => {
            let sp = server.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
            apply_parent_op(server, client, map, r, sp, None, seq, budgeted, lane, created);
        }
        RepOp::ParentTo(r, p, inside) => apply_parent_op(server, client, map, r, p, Some(inside), seq, budgeted, lane, created),
    }
}

/// A parked model keeps its descendants. If one moves to an unavailable
/// parent, unlink it from the old copy before a later Destroy can take it
/// with the old model. Keep the parked pairs for its eventual arrival.
fn detach_moved_parked(client: &Runtime, map: &mut RepMap, r: Ref, parent: Ref) {
    let Some(state) = &map.streaming else { return };
    let Some(&c) = state.parked.get(&r) else { return };
    let moved = client.world_mut().is_some_and(|w| {
        w.d().dom.get_by_ref(c)
            .and_then(|i| state.parked_client.get(&i.parent()))
            .is_some_and(|&old| old != parent)
    });
    if moved {
        if let Some(host) = &mut map.host_stream {
            host.notices.push(Departure::Detach(c));
        }
        client.apply_parent(c, Ref::none());
    }
}

/// A server instance's move under `sp`: `moved` is a script's move (whether
/// it put the instance in the replicated containers), each arriving in
/// order (REE loopback/replication_same_frame_moves); None, the place the
/// server has it in now.
#[allow(clippy::too_many_arguments)]
fn apply_parent_op(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    r: Ref,
    sp: Ref,
    moved: Option<bool>,
    seq: u64,
    budgeted: bool,
    lane: QueueLane,
    created: &mut Vec<Ref>,
) {
    if !map.allowed(r) {
        if let Some(&c) = map.s2c.get(&r) {
            park(client, map, c);
        } else {
            detach_moved_parked(client, map, r, sp);
        }
        return;
    }
    let now = server.dom.get_by_ref(r).map(|i| i.parent());
    let visible = now.is_some()
        && match moved {
            // (as the server has it now)
            None => replicated_for_opts(server, r, map.for_player, !map.joined),
            // (where this move put it: a later move in the frame
            // arrives after it)
            Some(inside) => {
                inside
                    && if now == Some(sp) {
                        replicated_for_opts(server, r, map.for_player, !map.joined)
                    } else {
                        server.class_of(r).is_some_and(|k| !NEVER_REPLICATED.contains(&k.as_str()))
                            && replicated_for_opts(server, sp, map.for_player, !map.joined)
                    }
            }
        };
    let cp = map.s2c.get(&sp).copied();
    match (visible, map.s2c.get(&r).copied(), cp) {
        // (an adopted copy whose client instance is gone: `RepMap::adopt`)
        (true, Some(c), Some(_)) if client.world_mut().is_some_and(|w| !w.d().exists(c)) => {}
        (true, Some(c), Some(cp)) => {
            if client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(c).is_some_and(|i| i.parent() == cp)) {
                return;
            }
            let _sc = rustudio_core::bench::scope("rep_reparent");
            crate::runtime::domains::services::perf::net(true, false, 10);
            client.apply_parent_replicated(c, cp)
        }
        (true, None, Some(cp)) => {
            // (the server's copy of the client's own grip: its client takes
            // it as the one it made, REE services/tools.rs `grip_arrived`)
            if let Some(c) = own_grip(server, client, map, r, cp) {
                map.link(r, c);
                return;
            }
            // Top-level DataModel service lazily created on server: link to
            // existing client service of the same class if already present.
            if sp == server.dom.root_ref() {
                if let Some(cls) = server.class_of(r) {
                    let existing = client.world_mut().and_then(|w| {
                        let d = w.d();
                        d.find_child(d.dom.root_ref(), &cls)
                    });
                    if let Some(existing_c) = existing {
                        map.link(r, existing_c);
                        crate::runtime::domains::services::note_replicated_service(&client.lua, existing_c);
                        if REPLICATED_SERVICES.contains(&cls.as_str()) && (!map.joined || cls != "ReplicatedFirst") {
                            map.lane_mut(lane).push_front(Pending { seq, at: Instant::now(), deliver_at: 0.0, kind: PendingKind::Attach { s: r, next: 0 } });
                        }
                        return;
                    }
                }
            }
            // Previously hidden instance returning to a replicated parent:
            // reuse the same client instance and reconcile its state.
            if restore_hidden(server, client, map, r, cp, seq, lane, created) {
                return;
            }
            // (a service whose children never replicate comes alone)
            if sp == server.dom.root_ref()
                && server.class_of(r).is_some_and(|k| !REPLICATED_SERVICES.contains(&k.as_str()))
            {
                let copy = client.world_mut().and_then(|mut w| {
                    let b = builder_of(&server.dom, r, false)?;
                    let c = w.dm().dom.insert(Ref::none(), b);
                    w.structure_changed = true;
                    Some(c)
                });
                if let Some(c) = copy {
                    map.link(r, c);
                    created.push(c);
                    playback::copies_arrived(&client.lua, &[c]);
                    client.apply_parent_replicated(c, cp);
                    crate::runtime::domains::services::note_replicated_service(&client.lua, c);
                }
                return;
            }
            // New to the client: copy it (unparented), then parent it
            // so events fire. A big one streams over in pieces.
            arrive(server, client, map, r, cp, !budgeted, seq, lane, created);
            if sp == server.dom.root_ref() {
                if let Some(&c) = map.s2c.get(&r) {
                    crate::runtime::domains::services::note_replicated_service(&client.lua, c);
                }
            }
        }
        (_, Some(c), _) => {
            // Left the replicated tree (unparented, moved to ServerStorage,
            // or moved into another player's PlayerGui). Keep the hidden
            // mapping if the server instance still exists so returning it
            // reuses the same client instance.
            let alive = server.dom.get_by_ref(r).is_some();
            client.apply_parent(c, Ref::none());
            let subtree: Vec<Ref> = client
                .world_mut()
                .map(|mut w| w.dm().subtree(c))
                .unwrap_or_default();
            for d in subtree {
                if let Some(sr) = map.unlink_client(d) {
                    if server.class_of(sr).is_some_and(|k| k == "RemoteEvent") {
                        map.detached_events.insert(sr, d);
                    }
                    if alive {
                        map.hidden.insert(sr, d);
                        map.hidden_client.insert(d, sr);
                    }
                }
            }
        }
        (_, None, _) => detach_moved_parked(client, map, r, sp),
    }
}

/// The client's own RightGrip that the server's new grip `r` arriving under
/// `cp` is a copy of: a Weld of that name in `cp` holding the same handle,
/// which the client made itself (no server instance is paired with it).
fn own_grip(server: &Document, client: &Runtime, map: &RepMap, r: Ref, cp: Ref) -> Option<Ref> {
    let si = server.dom.get_by_ref(r)?;
    if si.name != "RightGrip" || !rustudio_core::doc::is_a(&si.class, "Weld") {
        return None;
    }
    let Some(Variant::Ref(handle)) = si.properties.get(&ustr("Part1")) else { return None };
    let handle = *map.s2c.get(handle)?;
    let w = client.world_mut()?;
    let d = w.d();
    d.dom.get_by_ref(cp)?.children().iter().copied().find(|&c| {
        !map.c2s.contains_key(&c)
            && d.dom.get_by_ref(c).is_some_and(|i| {
                i.name == "RightGrip"
                    && rustudio_core::doc::is_a(&i.class, "Weld")
                    && matches!(i.properties.get(&ustr("Part1")), Some(Variant::Ref(p)) if *p == handle)
            })
    })
}

/// An instance the client has a copy of coming back into the containers
/// under `cp`, in the frame it left or later: the client takes the tree as
/// one it knows. Each instance from the top, in GetDescendants' order: its
/// copy's children leave it, it takes the server's values (a write made
/// while it was away heard before AncestryChanged: REE loopback/
/// clients_private "log value written,ancestry ReplicatedStorage"), it
/// enters under its parent, then its children as the server has them now
/// do the same in turn; one the client has no copy of (made while it was
/// out) arrives in its place, one the server took out meanwhile stays out,
/// and one moved elsewhere in the tree enters there (REE src/loopback/
/// replicate.rs `re_enter`; loopback/replication_reentry_tree).
#[allow(clippy::too_many_arguments)]
fn restore_hidden(
    server: &Document,
    client: &Runtime,
    map: &mut RepMap,
    r: Ref,
    cp: Ref,
    seq: u64,
    lane: QueueLane,
    created: &mut Vec<Ref>,
) -> bool {
    let Some(&c) = map.hidden.get(&r) else {
        return false;
    };
    let exists = |client: &Runtime, c: Ref| client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(c).is_some());
    if !exists(client, c) {
        map.hidden.remove(&r);
        map.hidden_client.remove(&c);
        return false;
    }
    // (every copy coming back is paired first, so the values that name
    // another of them find it)
    let mut stack = vec![r];
    while let Some(sr) = stack.pop() {
        if let Some(cr) = map.hidden.remove(&sr) {
            map.hidden_client.remove(&cr);
            if !exists(client, cr) {
                continue;
            }
            map.link(sr, cr);
        } else if sr != r && !map.s2c.contains_key(&sr) {
            continue;
        }
        if let Some(si) = server.dom.get_by_ref(sr) {
            stack.extend(si.children().iter().copied());
        }
    }
    let mut stack = vec![(r, cp)];
    while let Some((sr, pc)) = stack.pop() {
        let Some(cr) = map.s2c.get(&sr).copied() else {
            if replicated_for(server, sr, map.for_player) {
                arrive(server, client, map, sr, pc, true, seq, lane, created);
            }
            continue;
        };
        // its copy's children (the server's copies) leave it
        let kids: Vec<Ref> = client
            .world_mut()
            .and_then(|w| w.d().dom.get_by_ref(cr).map(|i| i.children().to_vec()))
            .unwrap_or_default()
            .into_iter()
            .filter(|k| map.c2s.contains_key(k) || map.hidden_client.contains_key(k))
            .collect();
        for k in kids {
            client.apply_parent(k, Ref::none());
        }
        take_values(server, client, map, sr, cr, sr == r);
        playback::copies_arrived(&client.lua, &[cr]);
        client.apply_parent_replicated(cr, pc);
        if let Some(si) = server.dom.get_by_ref(sr) {
            stack.extend(
                si.children()
                    .iter()
                    .rev()
                    .copied()
                    .filter(|ch| replicated_for(server, *ch, map.for_player))
                    .map(|ch| (ch, cr)),
            );
        }
    }
    true
}

/// The server's values of `sr` on its returning copy `cr` (`restore_hidden`).
fn take_values(server: &Document, client: &Runtime, map: &mut RepMap, sr: Ref, cr: Ref, top: bool) {
    let attrs_key = ustr("Attributes");
    let tags_key = ustr("Tags");
    let Some(si) = server.dom.get_by_ref(sr) else { return };
    if top {
        if let Some(Variant::Attributes(sa)) = si.properties.get(&attrs_key) {
            let mut enc = sa.clone();
            let mut updates: Vec<(String, Variant)> = Vec::new();
            for (k, v) in enc.iter() {
                if let Variant::CFrame(cf) = v {
                    updates.push((k.clone(), Variant::CFrame(replicated_cframe(cf, true))));
                }
            }
            for (k, v) in updates {
                enc.insert(k, v);
            }
            if let Some(mut w) = client.world_mut() {
                if let Some(ci) = w.dm().dom.get_by_ref_mut(cr) {
                    ci.properties.insert(attrs_key, Variant::Attributes(enc));
                }
            }
        }
    }
    let cls = si.class.as_str();
    if client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(cr).is_some_and(|ci| ci.name != si.name)) {
        client.apply_name(cr, &si.name);
    }
    let props: Vec<(Ustr, Variant)> = si
        .properties
        .iter()
        .filter(|(k, _)| **k != attrs_key && **k != tags_key && !is_not_replicated_prop(cls, k.as_str()))
        .map(|(k, v)| (*k, wire_prop_variant(cls, k.as_str(), v.clone())))
        .collect();
    for (k, v) in props {
        let v = remap_value(server, cr, k.as_str(), v, map);
        let same = client.world_mut().is_some_and(|w| w.d().dom.get_by_ref(cr).and_then(|ci| ci.properties.get(&k)) == Some(&v));
        if !same {
            client.apply_prop(cr, k.as_str(), v);
        }
    }
    if !top {
        if let Some(Variant::Attributes(sa)) = si.properties.get(&attrs_key) {
            for (k, v) in sa.iter() {
                let enc = match v {
                    Variant::CFrame(cf) => Variant::CFrame(replicated_cframe(cf, true)),
                    other => other.clone(),
                };
                let same = client.world_mut().is_some_and(|w| {
                    matches!(
                        w.d().dom.get_by_ref(cr).and_then(|ci| ci.properties.get(&attrs_key)),
                        Some(Variant::Attributes(ca)) if ca.get(k.as_str()) == Some(&enc)
                    )
                });
                if !same {
                    client.apply_attr(cr, k, Some(enc));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::runtime::{RunMode, Side, World};

    #[test]
    fn cow_guest_client_shares_instances_and_strips_what_a_client_never_takes() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        let mut mirror = Document::new_place();
        mirror.ensure_services();
        let root = mirror.dom.root_ref();
        let ws = mirror.workspace().unwrap();
        let players = mirror.find_child(root, "Players").unwrap();
        let player = mirror.dom.insert(players, InstanceBuilder::new("Player").with_name("Me"));
        let other = mirror.dom.insert(players, InstanceBuilder::new("Player").with_name("Other"));
        let other_gui = mirror.dom.insert(other, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let own_gui = mirror.dom.insert(player, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let server_cam = mirror.dom.insert(ws, InstanceBuilder::new("Camera").with_name("ServerCam"));
        let parts: Vec<Ref> = (0..32)
            .map(|i| {
                mirror.dom.insert(
                    ws,
                    InstanceBuilder::new("Part").with_property(
                        "CFrame",
                        CFrame::new(Vector3::new(i as f32, 0.0, 0.0), CFrame::identity().orientation),
                    ),
                )
            })
            .collect();
        let hidden_part = parts[0];
        mirror
            .dom
            .get_by_ref_mut(hidden_part)
            .unwrap()
            .properties
            .insert(ustr("LocalTransparencyModifier"), Variant::Float32(0.5));
        let value = mirror.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue")
                .with_property("Value", Variant::Ref(Ref::new())),
        );
        let to_part = mirror.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue").with_property("Value", Variant::Ref(parts[1])),
        );
        let to_cam = mirror.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue").with_property("Value", Variant::Ref(server_cam)),
        );
        mirror
            .dom
            .get_by_ref_mut(ws)
            .unwrap()
            .properties
            .insert(ustr("CurrentCamera"), Variant::Ref(server_cam));

        let (client, map) = initial_streamed_client_cow(&mut mirror, player);
        assert_ne!(client.id, mirror.id);
        // Identity pairs for everything the client takes.
        for r in [root, ws, players, player, own_gui, other, value, to_part, to_cam] {
            assert_eq!(map.s2c.get(&r), Some(&r));
            assert_eq!(map.c2s.get(&r), Some(&r));
            assert!(client.dom.get_by_ref(r).is_some());
        }
        // Never-replicated and other players' private containers are gone.
        for r in [server_cam, other_gui] {
            assert!(!map.s2c.contains_key(&r));
            assert!(client.dom.get_by_ref(r).is_none());
            assert!(mirror.dom.get_by_ref(r).is_some(), "the mirror keeps its own");
        }
        // The client's own CurrentCamera, never the server's.
        let cam = match client.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(c)) => c,
            other => panic!("client camera {other:?}"),
        };
        assert!(cam.is_some() && cam != server_cam && client.exists(cam) && !map.c2s.contains_key(&cam));
        assert!(client.find_child(client.dom.root_ref(), "NetworkClient").is_some());
        // Non-replicated properties and dangling refs.
        let props = |d: &Document, r: Ref| d.dom.get_by_ref(r).unwrap().properties.clone();
        assert!(props(&client, hidden_part).get(&ustr("LocalTransparencyModifier")).is_none());
        assert!(props(&mirror, hidden_part).get(&ustr("LocalTransparencyModifier")).is_some());
        assert_eq!(client.prop(value, "Value"), Some(Variant::Ref(Ref::none())));
        assert_eq!(client.prop(to_cam, "Value"), Some(Variant::Ref(Ref::none())));
        assert_eq!(client.prop(to_part, "Value"), Some(Variant::Ref(parts[1])));
        // Untouched instances keep sharing the mirror's property storage.
        for &p in &parts[1..] {
            let a = &mirror.dom.get_by_ref(p).unwrap().properties;
            let b = &client.dom.get_by_ref(p).unwrap().properties;
            assert!(a.ptr_eq(b), "part properties were copied");
        }
    }

    #[test]
    fn cow_guest_client_strips_non_replicated_service_children() {
        let mut mirror = Document::new_place();
        mirror.ensure_services();
        let root = mirror.dom.root_ref();
        let ws = mirror.workspace().unwrap();
        let rs = mirror.find_child(root, "ReplicatedStorage").unwrap();
        let players = mirror.find_child(root, "Players").unwrap();
        let player = mirror.dom.insert(players, InstanceBuilder::new("Player").with_name("Me"));
        let ws_part = mirror.dom.insert(ws, InstanceBuilder::new("Part").with_name("Floor"));
        let rs_folder = mirror.dom.insert(rs, InstanceBuilder::new("Folder").with_name("Shared"));

        // Non-replicated & server-only services holding children that must not
        // leak from a host proxy into a guest DataModel.
        let core_gui = mirror
            .find_child(root, "CoreGui")
            .unwrap_or_else(|| mirror.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui")));
        let standin_rg = mirror.dom.insert(
            core_gui,
            InstanceBuilder::new("ScreenGui")
                .with_name("RobloxGui")
                .with_property("DisplayOrder", Variant::Int32(100000)),
        );
        let standin_child = mirror
            .dom
            .insert(standin_rg, InstanceBuilder::new("Frame").with_name("ControlFrame"));
        let server_storage = mirror.find_child(root, "ServerStorage").unwrap();
        let secret_item = mirror
            .dom
            .insert(server_storage, InstanceBuilder::new("Folder").with_name("Secret"));
        let sss = mirror.find_child(root, "ServerScriptService").unwrap();
        let server_script = mirror
            .dom
            .insert(sss, InstanceBuilder::new("Script").with_name("ServerMain"));

        let (client, map) = initial_streamed_client_cow(&mut mirror, player);

        // Empty service shells stay present and linked.
        for svc in [core_gui, server_storage, sss] {
            assert_eq!(map.s2c.get(&svc), Some(&svc));
            assert_eq!(map.c2s.get(&svc), Some(&svc));
            assert!(client.dom.get_by_ref(svc).is_some());
            assert!(
                client.dom.get_by_ref(svc).unwrap().children().is_empty(),
                "non-replicated service children must be stripped"
            );
        }
        // Children of CoreGui / ServerStorage / ServerScriptService are stripped.
        for leaked in [standin_rg, standin_child, secret_item, server_script] {
            assert!(!map.s2c.contains_key(&leaked));
            assert!(!map.c2s.contains_key(&leaked));
            assert!(client.dom.get_by_ref(leaked).is_none());
            assert!(mirror.dom.get_by_ref(leaked).is_some(), "mirror keeps its own");
        }
        // Replicated services keep their children.
        for kept in [ws_part, rs_folder] {
            assert_eq!(map.s2c.get(&kept), Some(&kept));
            assert!(client.dom.get_by_ref(kept).is_some());
        }
    }


    /// A server and a client runtime over a fresh place, as Play pairs them.
    fn pair() -> (Runtime, Runtime, RepMap) {
        let sd = Document::new_place();
        let (cd, map) = initial_client(&sd, "c".into());
        let s = Runtime::new().unwrap();
        let mut sw = World::new(sd, RunMode::Run);
        sw.has_peer = true;
        s.enter(sw);
        s.bind_globals().unwrap();
        let c = Runtime::new().unwrap();
        let mut cw = World::new(cd, RunMode::Run);
        cw.side = Side::Client;
        cw.has_peer = true;
        cw.realtime = true;
        c.enter(cw);
        c.bind_globals().unwrap();
        (s, c, map)
    }

    fn ops(s: &Runtime) -> Vec<RepOp> {
        std::mem::take(&mut s.world_mut().unwrap().rep)
    }

    fn sync(s: &Runtime, c: &Runtime, map: &mut RepMap, budgeted: bool) {
        let o = ops(s);
        let w = s.world_mut().unwrap();
        if budgeted {
            apply_budgeted(w.d(), c, map, o);
        } else {
            apply(w.d(), c, map, o);
        }
        drop(w);
        c.dispatch();
    }

    /// A server's AudioPlayer is heard where the server is: Play and Stop, a
    /// TimePosition and an asset set later, a replay of one that ended, and a
    /// client that joins in the middle. The client's own Play stays its own.
    #[test]
    fn a_servers_audio_player_plays_on_its_clients() {
        use crate::runtime::domains::media::tests_store_tone;
        for (id, secs) in [("9900013001", 2.0), ("9900013002", 0.2)] {
            tests_store_tone(&format!("rbxassetid://{id}"), secs);
        }
        let (s, c, mut map) = pair();
        let mut run = |frames: usize, server: &str| {
            s.lua.load(server).exec().unwrap();
            for _ in 0..frames {
                s.step(1.0 / 60.0);
                sync(&s, &c, &mut map, false);
                c.step(1.0 / 60.0);
            }
        };
        let near = |rt: &Runtime, want: f64| {
            let (on, at): (bool, f64) = rt.lua.load("local p = workspace.P return p.IsPlaying, p.TimePosition").eval().unwrap();
            assert!(on && (at - want).abs() < 0.06, "playing {on} at {at}, wanted {want}");
        };
        let playing = |rt: &Runtime| rt.lua.load("return workspace.P.IsPlaying").eval::<bool>().unwrap();
        run(3, "p = Instance.new('AudioPlayer') p.Name = 'P' p.Asset = 'rbxassetid://9900013001' p.Parent = workspace");
        assert!(!playing(&c));
        c.lua.load("starts = 0 workspace.P:GetPropertyChangedSignal('IsPlaying'):Connect(function() if workspace.P.IsPlaying then starts += 1 end end)").exec().unwrap();
        run(12, "p:Play()");
        near(&c, 0.2);
        run(3, "p:Play()");
        near(&c, 0.25);
        assert_eq!(c.lua.load("return starts").eval::<i32>().unwrap(), 1, "one Play starts it once");
        run(3, "p.TimePosition = 1.5");
        near(&c, 1.55);
        run(3, "p:Stop()");
        assert!(!playing(&c));
        run(3, "p:Play()");
        near(&c, 1.6);
        // A client that joins now starts there too.
        let (doc, _) = initial_client(s.world_mut().unwrap().d(), "late".into());
        let late = Runtime::new().unwrap();
        let mut w = crate::runtime::World::new(doc, crate::runtime::RunMode::Play);
        w.side = crate::runtime::Side::Client;
        late.enter(w);
        late.bind_globals().unwrap();
        late.step(1.0 / 60.0);
        near(&late, 1.6);
        // Its own Play and Stop don't reach the server or the others.
        late.lua.load("workspace.P:Stop()").exec().unwrap();
        run(2, "");
        near(&s, 1.65);
        near(&c, 1.65);
        // A new asset replaces the loaded one, and plays again after its end
        // though the client's copy hasn't heard its last samples.
        run(2, "p:Stop() p.TimePosition = 0 p.Asset = 'rbxassetid://9900013002'");
        assert!((c.lua.load("return workspace.P.TimeLength").eval::<f64>().unwrap() - 0.2).abs() < 1e-6);
        run(3, "p:Play()");
        c.lua.load("workspace.P.TimePosition = 0").exec().unwrap();
        s.lua.load("p.Ended:Once(function() p:Play() end)").exec().unwrap();
        run(14, "");
        near(&s, 0.07);
        near(&c, 0.07);
    }

    /// The same for an AudioTextToSpeech, which each side has spoken itself.
    #[test]
    fn a_servers_text_to_speech_plays_on_its_clients() {
        use crate::speech::tests::{spoken, Signed};
        let server = rustudio_account::mock::MockServer::start(std::sync::Arc::new(|_| spoken())).unwrap();
        let _signed = Signed::at(Some(&server));
        let (s, c, mut map) = pair();
        let mut run = |frames: usize, code: &str| {
            s.lua.load(code).exec().unwrap();
            for _ in 0..frames {
                s.step(1.0 / 60.0);
                sync(&s, &c, &mut map, false);
                c.step(1.0 / 60.0);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let playing = |rt: &Runtime| rt.lua.load("return workspace.T.IsPlaying").eval::<bool>().unwrap();
        run(3, "t = Instance.new('AudioTextToSpeech') t.Name = 'T' t.Text = 'Hello' t.Looping = true t.Parent = workspace");
        assert!(!playing(&c));
        run(60, "t:Play()");
        assert!(playing(&s) && playing(&c));
        assert!(c.lua.load("return workspace.T.TimeLength == 0.5").eval::<bool>().unwrap());
        let (doc, _) = initial_client(s.world_mut().unwrap().d(), "late".into());
        let late = Runtime::new().unwrap();
        let mut w = crate::runtime::World::new(doc, crate::runtime::RunMode::Play);
        w.side = crate::runtime::Side::Client;
        late.enter(w);
        late.bind_globals().unwrap();
        assert!(playing(&late), "a client that joins now plays it too");
        run(3, "t:Pause()");
        assert!(!playing(&s) && !playing(&c));
        run(3, "t.TimePosition = 0.25");
        assert_eq!(c.lua.load("return workspace.T.TimePosition").eval::<f64>().unwrap(), 0.25);
    }

    #[test]
    fn retired_remote_arguments_are_weak_and_not_active_routes() {
        let (s, c, mut map) = pair();
        s.lua.load("local item = Instance.new('Folder', workspace); item.Name = 'SharedItem'").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let sr = {
            let w = s.world_mut().unwrap();
            w.d().find_named(w.d().dom.root_ref(), "SharedItem").unwrap()
        };
        let cr = map.s2c[&sr];
        s.lua.load("workspace.SharedItem:Destroy()").exec().unwrap();
        sync(&s, &c, &mut map, false);
        assert!(!map.s2c.contains_key(&sr) && !map.c2s.contains_key(&cr));
        assert_eq!(map.remote_server_ref(cr), Some(sr));
        assert_eq!(map.remote_client_ref(sr), Some(cr));
        map.forget_collected_client(&[cr]);
        assert_eq!(map.remote_server_ref(cr), None);
        assert_eq!(map.remote_client_ref(sr), None);
    }

    #[test]
    fn frame_remote_channels_keep_send_order_within_each_channel() {
        use crate::runtime::RemoteKind::{Event, UnreliableEvent};
        let mut map = RepMap::default();
        let msgs: Vec<_> = [UnreliableEvent, Event, UnreliableEvent, Event].into_iter()
            .map(|kind| RemoteMsg { inst: Ref::new(), target: None, kind, args: Vec::new() }).collect();
        let expected = [msgs[1].inst, msgs[3].inst, msgs[0].inst, msgs[2].inst];
        for batch in [map.gate_remotes(msgs.clone()), map.gate_client_remotes(msgs)] {
            assert!(batch.iter().map(|m| m.inst).eq(expected));
        }
    }

    #[test]
    fn replicated_service_children_are_visible_to_find_service() {
        let (s, c, mut map) = pair();
        s.lua.load("Instance.new('Folder', game:GetService('LocalizationService')).Name = 'Ready'").exec().unwrap();
        sync(&s, &c, &mut map, false);
        c.lua.load("assert(game:FindService('LocalizationService'):FindFirstChild('Ready'))").exec().unwrap();
    }

    /// A SeatWeld the server adds under a VehicleSeat fills the client's
    /// seat as it arrives, before the server's next remote call: a driver
    /// script the server starts right after seating reads `seat.Occupant`.
    #[test]
    fn a_replicated_seat_weld_fills_the_seat_on_arrival() {
        let (s, c, mut map) = pair();
        s.lua.load(r#"
            local car = Instance.new("Model") car.Name = "Car"
            local seat = Instance.new("VehicleSeat") seat.Name = "Seat" seat.Parent = car
            local ch = Instance.new("Model") ch.Name = "Ch"
            local root = Instance.new("Part") root.Name = "HumanoidRootPart" root.Parent = ch
            Instance.new("Humanoid").Parent = ch
            ch.Parent = workspace car.Parent = workspace
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        s.lua.load(r#"
            local w = Instance.new("Weld") w.Name = "SeatWeld"
            w.Part0 = workspace.Car.Seat w.Part1 = workspace.Ch.HumanoidRootPart
            w.Parent = workspace.Car.Seat
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let got: String = c.lua.load("return tostring(workspace.Car.Seat.Occupant) .. ' ' .. tostring(workspace.Ch.Humanoid.SeatPart)").eval().unwrap();
        assert_eq!(got, "Humanoid Seat");
    }

    #[test]
    fn batched_workspace_stream_out_preserves_survivors_and_signal_order() {
        let (_, client, _) = pair();
        client.lua.load(r#"
            for n = 1, 9 do
                local part = Instance.new("Part")
                part.Name = "StreamPart" .. n
                part.Anchored = true
                part.Parent = workspace
            end
            _G.departed = {}
            workspace.ChildRemoved:Connect(function(instance)
                table.insert(_G.departed, instance.Name .. ":" .. tostring(instance.Parent))
            end)
        "#).exec().unwrap();
        let refs = {
            let world = client.world_mut().unwrap();
            let doc = world.d();
            let workspace = doc.workspace().unwrap();
            (1..=9).map(|n| doc.find_named(workspace, &format!("StreamPart{n}")).unwrap()).collect::<Vec<_>>()
        };
        let removed = [refs[3], refs[1], refs[7], refs[4]];
        assert!(client.stream_out_workspace_parts(&removed));
        client.dispatch();
        let actual: String = client.lua.load(r#"
            local survivors = {}
            for _, instance in workspace:GetChildren() do
                if instance.Name:match("^StreamPart") then
                    table.insert(survivors, instance.Name)
                end
            end
            return table.concat(survivors, ",") .. "|" .. table.concat(_G.departed, ",")
        "#).eval().unwrap();
        assert_eq!(
            actual,
            "StreamPart1,StreamPart3,StreamPart6,StreamPart7,StreamPart9|StreamPart4:nil,StreamPart2:nil,StreamPart8:nil,StreamPart5:nil",
        );
    }

    fn streaming_probe(mode: &str) -> (Runtime, Runtime, RepMap, Ref) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../checks/streaming/places").join(format!("{mode}.rbxlx"));
        let mut sd = Document::open(&path).unwrap();
        sd.ensure_services();
        let ws = sd.workspace().unwrap();
        let model = sd.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        sd.dom.insert(model, InstanceBuilder::new("Part").with_name("HumanoidRootPart"));
        let players = sd.find_child(sd.dom.root_ref(), "Players").unwrap();
        let player = sd.dom.insert(players, InstanceBuilder::new("Player")
            .with_name("Tester").with_property("Character", Variant::Ref(model)));
        let (cd, map) = initial_client(&sd, "client".into());
        assert!(map.streaming());
        let mut sw = World::new(sd, RunMode::Play);
        sw.has_peer = true;
        let s = Runtime::new().unwrap();
        s.enter(sw);
        s.bind_globals().unwrap();
        let mut cw = World::new(cd, RunMode::Play);
        cw.side = Side::Client;
        cw.has_peer = true;
        let c = Runtime::new().unwrap();
        c.enter(cw);
        c.bind_globals().unwrap();
        (s, c, map, player)
    }

    fn stream_at(s: &Runtime, c: &Runtime, map: &mut RepMap, player: Ref, time: f64) {
        c.world_mut().unwrap().time = time;
        let mut ops = ops(s);
        let sw = s.world_mut().unwrap();
        update_streaming(sw.d(), c, map, player, None, &mut ops, Vec::new());
        apply(sw.d(), c, map, ops);
        finish_streaming(sw.d(), c, map);
        drop(sw);
        c.dispatch();
        c.step(1.0 / 60.0);
    }

    fn drain_weld_map(s: &Runtime, c: &Runtime, map: &mut RepMap, o: &mut Vec<RepOp>) {
        let mut frames = 0;
        loop {
            {
                let w = s.world_mut().unwrap();
                map.begin_frame(1.0 / 60.0);
                map.frame_budget = Some(Duration::from_millis(2));
                apply_budgeted(w.d(), c, map, std::mem::take(o));
            }
            c.dispatch();
            frames += 1;
            assert!(frames < 100_000, "replication backlog failed to drain");
            if map.backlog() == 0 {
                break;
            }
        }
    }

    /// A big welded model (every part welded to an anchored base, all
    /// siblings under one Model) streams over a budgeted client in pieces:
    /// each piece regroups the one growing assembly, which must stay
    /// linear in its size (it was quadratic while the member sort scanned
    /// the Model's children per joint), and ends
    /// as one assembly rooted at the base.
    #[test]
    fn welded_map_streams_in_without_quadratic_regroups() {
        let (s, c, mut map) = pair();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            local base = Instance.new('Part') base.Name = 'Base' base.Anchored = true base.Parent = m\n\
            for i = 1, 3000 do local p = Instance.new('Part') p.Name = 'P' .. i p.Position = Vector3.new(i, 0, 0)\n\
              local w = Instance.new(if i % 2 == 0 then 'Weld' else 'WeldConstraint')\n\
              if i % 2 == 0 then w.C0 = CFrame.new(i, 0, 0) end\n\
              w.Part0 = base w.Part1 = p w.Parent = p p.Parent = m end\n\
            m.Parent = workspace").exec().unwrap();
        let mut o = ops(&s);
        drain_weld_map(&s, &c, &mut map, &mut o);
        let joined: String = c.lua.load("local m = workspace.Map local n = 0\n\
            for _, p in m:GetChildren() do if p.AssemblyRootPart == m.Base then n += 1 end end\n\
            return n .. ' ' .. #m:GetChildren()").eval().unwrap();
        assert_eq!(joined, "3001 3001");
    }

    /// A map whose parts are welded to each other (a chain from an anchored
    /// base: no part is a leaf) streams in piece by piece, and each piece
    /// is posed against the parts already there, not by walking the map
    /// from its roots (which walked every part already there for each
    /// piece).
    #[test]
    fn chained_welded_map_poses_only_the_arriving_pieces() {
        let (s, c, mut map) = pair();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            local base = Instance.new('Part') base.Name = 'Base' base.Anchored = true base.Parent = m\n\
            local prev = base\n\
            for i = 1, 3000 do local p = Instance.new('Part') p.Name = 'P' .. i p.Position = Vector3.new(i, 0, 0)\n\
              local w = Instance.new('Weld') w.Part0 = prev w.Part1 = p w.C0 = prev.CFrame:Inverse() * p.CFrame w.Parent = p\n\
              p.Parent = m prev = p end\n\
            m.Parent = workspace").exec().unwrap();
        let mut o = ops(&s);
        rustudio_core::bench::take_sections();
        drain_weld_map(&s, &c, &mut map, &mut o);
        let walked: f64 = rustudio_core::bench::take_sections().iter().filter(|e| e.0 == "count: jp_walked").map(|e| e.1).sum();
        assert!(walked <= 2.0 * 3001.0, "{walked} parts walked to pose a 3001-part map");
        let last: String = c.lua.load("return tostring(workspace.Map.P3000.Position) .. ' ' .. workspace.Map.P3000.AssemblyRootPart.Name").eval().unwrap();
        assert_eq!(last, "3000, 0, 0 Base");
    }

    /// A map whose pieces are each welded to the two before them: every
    /// streamed piece joins the map on more than one side, and the
    /// sender's pose is used as is. Walking the joined assembly per piece
    /// was quadratic — a 4,500-part welded place walked 8M parts and froze
    /// one Play frame.
    #[test]
    fn a_map_welded_on_two_sides_per_piece_streams_without_reposing() {
        let (s, c, mut map) = pair();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            local base = Instance.new('Part') base.Name = 'Base' base.Anchored = true base.Parent = m\n\
            local prev1, prev2 = base, base\n\
            for i = 1, 3000 do local p = Instance.new('Part') p.Name = 'P' .. i p.Position = Vector3.new(i, 0, 0)\n\
              for _, prev in {prev1, prev2} do\n\
                local w = Instance.new('Weld') w.Part0 = prev w.Part1 = p w.C0 = prev.CFrame:Inverse() * p.CFrame w.Parent = p\n\
              end\n\
              p.Parent = m prev2 = prev1 prev1 = p end\n\
            m.Parent = workspace").exec().unwrap();
        let mut o = ops(&s);
        rustudio_core::bench::take_sections();
        drain_weld_map(&s, &c, &mut map, &mut o);
        let walked: f64 = rustudio_core::bench::take_sections().iter().filter(|e| e.0 == "count: jp_walked").map(|e| e.1).sum();
        assert!(walked < 10_000.0, "{walked} parts walked to pose a 3001-part two-sided map");
        let last: String = c.lua.load("return tostring(workspace.Map.P3000.Position) .. ' ' .. workspace.Map.P3000.AssemblyRootPart.Name").eval().unwrap();
        assert_eq!(last, "3000, 0, 0 Base");
    }

    /// A replicated part welded to a part the client moved itself (its
    /// own character's hand) is posed against the client's copy of it.
    #[test]
    fn arriving_weld_poses_against_the_clients_part() {
        let (s, c, mut map) = pair();
        s.lua.load("local h = Instance.new('Part') h.Name = 'Hand' h.Size = Vector3.new(4, 4, 4) h.Position = Vector3.new(0, 10, 0) h.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);
        c.lua.load("workspace.Hand.CFrame = CFrame.new(5, 10, 0)").exec().unwrap();
        s.lua.load("local a = Instance.new('Part') a.Name = 'Hat' a.Position = Vector3.new(0, 12, 0)\n\
            local w = Instance.new('Weld') w.Part0 = workspace.Hand w.Part1 = a w.C0 = CFrame.new(0, 2, 0) w.Parent = a\n\
            a.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let at: String = c.lua.load("return tostring(workspace.Hat.Position) .. ' ' .. tostring(workspace.Hand.Position)").eval().unwrap();
        assert_eq!(at, "5, 12, 0 5, 10, 0");
    }

    /// Welds arriving via replication for Parts already in Workspace at their
    /// welded CFrames (e.g. a map streaming Parts then Welds) do not walk the
    /// assembly on every weld.
    #[test]
    fn welds_arriving_for_already_posed_map_do_not_walk_it() {
        let (s, c, mut map) = pair();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            local base = Instance.new('Part') base.Name = 'Base' base.Anchored = true base.Parent = m\n\
            for i = 1, 400 do local p = Instance.new('Part') p.Name = 'P' .. i p.Position = Vector3.new(i, 0, 0) p.Parent = m end\n\
            m.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);
        // Now stream welds connecting the existing parts in a grid + chain.
        s.lua.load("local m = workspace.Map local prev = m.Base\n\
            for i = 1, 400 do local p = m['P' .. i]\n\
              local w = Instance.new('Weld') w.Part0 = prev w.Part1 = p w.C0 = prev.CFrame:Inverse() * p.CFrame w.Parent = p\n\
              if i > 1 then local w2 = Instance.new('Weld') w2.Part0 = m.Base w2.Part1 = p w2.C0 = m.Base.CFrame:Inverse() * p.CFrame w2.Parent = p end\n\
              prev = p end").exec().unwrap();
        let mut o = ops(&s);
        rustudio_core::bench::take_sections();
        drain_weld_map(&s, &c, &mut map, &mut o);
        let walked: f64 = rustudio_core::bench::take_sections().iter().filter(|e| e.0 == "count: jp_walked").map(|e| e.1).sum();
        assert_eq!(walked, 0.0, "{walked} parts walked for already-posed welds");
        let root: String = c.lua.load("return workspace.Map.P400.AssemblyRootPart.Name").eval().unwrap();
        assert_eq!(root, "Base");
    }

    #[test]
    fn streamed_leaves_enter_an_already_queried_grid() {
        let (server, client, mut map, player) = streaming_probe("grid");
        client.lua.load("workspace:Raycast(Vector3.zero, Vector3.yAxis)").exec().unwrap();
        server.lua.load(r#"
            for i = 1, 5 do
                local p = Instance.new("Part")
                p.Name = "Panel" .. i
                p.Anchored = true
                p.Size = Vector3.new(2, 6, 2)
                p.Position = Vector3.new(i * 4, 10, 0)
                p.Parent = workspace
            end
        "#).exec().unwrap();
        stream_at(&server, &client, &mut map, player, 1.0);
        client.lua.load(r#"
            local panels = {}
            for i = 1, 5 do panels[i] = workspace["Panel" .. i] end
            local params = RaycastParams.new()
            params.FilterType = Enum.RaycastFilterType.Include
            local origin, direction = Vector3.new(12, 10, 3), -3 * Vector3.zAxis
            params.FilterDescendantsInstances = {panels[3]}
            local direct = workspace:Raycast(origin, direction, params)
            assert(direct and direct.Instance == panels[3])
            params.FilterDescendantsInstances = panels
            local hit = workspace:Raycast(origin, direction, params)
            assert(hit and hit.Instance == direct.Instance and hit.Normal == Vector3.zAxis)
            local nearby = workspace:GetPartBoundsInBox(panels[3].CFrame, Vector3.one)
            assert(table.find(nearby, panels[3]))
        "#).exec().unwrap();
    }

    #[test]
    fn fresh_streamed_leaf_has_parent_and_properties_when_signaled() {
        let (server, client, mut map, player) = streaming_probe("grid");
        client.lua.load(r#"
            _G.leafEvents = {}
            local function observe(event, part)
                if part.Name == "FixtureLeaf" then
                    table.insert(_G.leafEvents, event .. ":" .. tostring(part.Parent == workspace)
                        .. ":" .. tostring(part.Anchored))
                end
            end
            workspace.ChildAdded:Connect(function(part) observe("child", part) end)
            workspace.DescendantAdded:Connect(function(part) observe("descendant", part) end)
        "#).exec().unwrap();
        server.lua.load(r#"
            local part = Instance.new("Part")
            part.Name = "FixtureLeaf"
            part.Anchored = true
            part.Parent = workspace
        "#).exec().unwrap();
        stream_at(&server, &client, &mut map, player, 1.0);
        let events: String = client.lua.load("return table.concat(_G.leafEvents, ',')").eval().unwrap();
        // DescendantAdded is queued before ChildAdded (Studio, REE hierarchy).
        assert_eq!(events, "descendant:true:true,child:true:true");
    }

    #[test]
    fn streaming_focus_events_models_terrain_and_persistence() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        c.lua.load(r#"
            assert(workspace:GetStreamingEnabled())
            assert(workspace.Always and not workspace:FindFirstChild("Ring32"))
            assert(not workspace:FindFirstChild("DefaultDistant"))
            assert(not workspace:FindFirstChild("NonatomicDistant"))
            _G.events = {}
            workspace.ChildAdded:Connect(function(i) _G.events[i.Name] = true end)
            workspace.DescendantRemoving:Connect(function(i)
                if i.Name == "Ring32" then _G.removed = true end
            end)
        "#).exec().unwrap();
        s.lua.load(r#"
            workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)
            workspace.Terrain:FillBlock(CFrame.new(16,46,0), Vector3.new(8,8,8), Enum.Material.Grass)
            workspace.Terrain:FillBlock(CFrame.new(1024,46,0), Vector3.new(8,8,8), Enum.Material.Grass)
        "#).exec().unwrap();
        crate::runtime::ext::flush_terrain(&s.lua);
        stream_at(&s, &c, &mut map, player, 0.05);
        stream_at(&s, &c, &mut map, player, 0.25);
        c.lua.load(r#"
            assert(_G.events.Ring32 and workspace.Ring32.Ring32Gui)
            assert(workspace:FindFirstChild("Ring192") and not workspace:FindFirstChild("Ring256"))
            assert(workspace.Atomic.AtomicNear and workspace.Atomic.AtomicFar)
            assert(workspace.PersistentDistant.PersistentRemote)
            assert(not workspace.Default:FindFirstChild("DefaultFar"))
            assert(not workspace.Nonatomic:FindFirstChild("NonatomicFar"))
            _G.original = workspace.Ring32
            _G.hasTerrain = function(x)
                local _, v = workspace.Terrain:ReadVoxels(Region3.new(Vector3.new(x,44,0),Vector3.new(x+4,48,4)),4)
                return v[1][1][1] > 0
            end
            assert(_G.hasTerrain(16) and not _G.hasTerrain(1024))
        "#).exec().unwrap();

        s.lua.load(r#"
            local player = game.Players.Tester
            workspace.PerPlayerDistant:AddPersistentPlayer(player)
            assert(workspace.PerPlayerDistant:GetPersistentPlayers()[1] == player)
            player.ReplicationFocus = workspace.Focus
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 1.0);
        stream_at(&s, &c, &mut map, player, 6.2);
        c.lua.load(r#"
            assert(_G.removed and _G.original.Parent == nil)
            assert(workspace.FocusNeighbor and workspace.Character.HumanoidRootPart)
            assert(workspace.PerPlayerDistant.PerPlayerRemote)
            assert(not workspace:FindFirstChild("Atomic"))
        "#).exec().unwrap();
        s.lua.load(r#"
            local player = game.Players.Tester
            workspace.PerPlayerDistant:RemovePersistentPlayer(player)
            assert(#workspace.PerPlayerDistant:GetPersistentPlayers() == 0)
            player.ReplicationFocus = nil
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 7.0);
        c.lua.load(r#"
            assert(not workspace:FindFirstChild("PerPlayerDistant"))
            assert(workspace.Ring32 == _G.original and workspace.Ring32.Ring32Gui)
            assert(workspace.PersistentDistant.PersistentRemote)
        "#).exec().unwrap();
    }

    #[test]
    fn streaming_server_terrain_is_private_until_delivery_and_handles_clear() {
        use rustudio_core::{terrain::Voxels, terrain_store};
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        let fill = |material: &str| {
            s.lua.load(format!(r#"
                workspace.Terrain:FillBlock(CFrame.new(18,46,2), Vector3.new(4,4,4), Enum.Material.{material})
            "#)).exec().unwrap();
            crate::runtime::ext::flush_terrain(&s.lua);
        };
        let grid = |rt: &Runtime| {
            let w = rt.world_mut().unwrap();
            let raw = Voxels::smooth_grid_bytes(&w.d().dom).unwrap().unwrap();
            terrain_store::resolve(raw).unwrap().unwrap()
        };
        fill("Grass");
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        let server = grid(&s);
        let client = grid(&c);
        assert_ne!(server.id(), client.id());
        let first = server.stand_in();
        let grass = server.read(Voxels::encode);
        assert_eq!(client.read(Voxels::encode), grass);
        fill("Grass");
        assert_eq!(grid(&s).stand_in(), first);
        fill("Rock");
        assert_eq!(grid(&s).id(), server.id());
        let rock = server.read(Voxels::encode);
        assert_ne!(rock, grass);
        assert_eq!(client.read(Voxels::encode), grass);
        stream_at(&s, &c, &mut map, player, 0.7);
        assert_eq!(client.read(Voxels::encode), rock);
        s.lua.load("workspace.Terrain:Clear()").exec().unwrap();
        crate::runtime::ext::flush_terrain(&s.lua);
        assert_eq!(server.read(Voxels::count), 0);
        assert_eq!(client.read(Voxels::encode), rock);
        stream_at(&s, &c, &mut map, player, 1.0);
        assert_eq!(client.read(Voxels::count), 0);
    }

    #[test]
    fn streaming_join_only_filters_terrain_once() {
        use rustudio_core::terrain::Voxels;
        let (s, _, _, player) = streaming_probe("opportunistic");
        s.lua.load(r#"
            workspace.Terrain:FillBlock(CFrame.new(1024,46,0), Vector3.new(8,8,8), Enum.Material.Grass)
        "#).exec().unwrap();
        crate::runtime::ext::flush_terrain(&s.lua);
        let sw = s.world_mut().unwrap();
        let source = sw.d();
        let (local, local_map) = initial_client(source, "local".into());
        let mut mirror = Document::from_play_dom(source.dom.clone(), "remote".into());
        let (remote, remote_map) = initial_streamed_client_cow(&mut mirror, player);
        assert!(local_map.streaming() && !remote_map.streaming());
        let count = |d: &Document| Voxels::from_dom(&d.dom).unwrap().unwrap().count();
        assert!(count(source) > 0);
        assert_eq!(count(&local), 0);
        assert_eq!(count(&remote), count(source));
    }

    #[test]
    fn streaming_extra_foci_follow_parts_and_leave_the_primary_focus_intact() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load(r#"
            workspace.Character.HumanoidRootPart.Position = Vector3.new(0, 55, 0)
            workspace.Terrain:FillBlock(CFrame.new(-1480, 46, 0), Vector3.new(8,8,8), Enum.Material.Grass)
        "#).exec().unwrap();
        crate::runtime::ext::flush_terrain(&s.lua);
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        c.lua.load(r#"
            _G.focusTerrain = function()
                local _, v = workspace.Terrain:ReadVoxels(Region3.new(
                    Vector3.new(-1480,44,0), Vector3.new(-1476,48,4)), 4)
                return v[1][1][1] > 0
            end
            assert(workspace.Ring32 and not workspace:FindFirstChild("FocusNeighbor"))
            assert(not _G.focusTerrain())
            for _, method in {"AddReplicationFocus", "RemoveReplicationFocus"} do
                local p = game.Players.Tester
                local ok, msg = pcall(p[method], p, workspace.Ring32)
                assert(not ok and string.find(msg, method .. " should not be called on clients", 1, true), msg)
            end
        "#).exec().unwrap();
        s.lua.load(r#"
            local p = game.Players.Tester
            local ok, msg = pcall(function() p:AddReplicationFocus(workspace.Always) end)
            assert(not ok and string.find(msg, "Invalid replication focus", 1, true), msg)
            ok, msg = pcall(function() p:AddReplicationFocus(Instance.new("Part")) end)
            assert(not ok and string.find(msg, "Replication focus must be under Workspace", 1, true), msg)
            p:AddReplicationFocus(workspace.Focus)
            p:AddReplicationFocus(workspace.Focus)
            p:AddReplicationFocus(workspace.Ring768)
            assert(p.ReplicationFocus == nil)
        "#).exec().unwrap();
        // Server operations are fanned out to every RepMap.
        let other = Ref::new();
        let ws = s.world_mut().unwrap().d().workspace().unwrap();
        let remote = s.world_mut().unwrap().d().find_named(ws, "Ring1536").unwrap();
        s.world_mut().unwrap().rep.push(RepOp::ReplicationFocus(other, remote, true));
        stream_at(&s, &c, &mut map, player, 0.41);
        assert!(!map.gameplay_paused());
        c.lua.load(r#"
            assert(workspace.Ring32 and workspace.FocusNeighbor and workspace.Ring768)
            assert(_G.focusTerrain() and not workspace:FindFirstChild("Ring1536"))
        "#).exec().unwrap();
        s.lua.load(r#"
            local p = game.Players.Tester
            p:RemoveReplicationFocus(workspace.Focus)
            workspace.Ring768.Position = Vector3.new(1536, 55, 0)
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.42);
        c.lua.load("assert(workspace.Ring1536 and workspace.FocusNeighbor and _G.focusTerrain())").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 6.0);
        c.lua.load(r#"
            assert(workspace.Ring32 and workspace.Ring1536)
            assert(not workspace:FindFirstChild("FocusNeighbor") and not _G.focusTerrain())
        "#).exec().unwrap();
        s.lua.load("workspace.Ring768:Destroy()").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 6.1);
        stream_at(&s, &c, &mut map, player, 12.0);
        c.lua.load("assert(workspace.Ring32 and not workspace:FindFirstChild('Ring1536'))").exec().unwrap();
    }

    #[test]
    fn streaming_removed_replication_focus_unloads_promptly_while_movement_keeps_grace() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0, 55, 0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        s.lua.load("game.Players.Tester:AddReplicationFocus(workspace.Focus)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.5);
        c.lua.load("assert(workspace:FindFirstChild('Focus') and workspace:FindFirstChild('FocusNeighbor') and workspace:FindFirstChild('Ring32'))").exec().unwrap();
        s.lua.load("game.Players.Tester:RemoveReplicationFocus(workspace.Focus)").exec().unwrap();
        // Present at removal frame (t=0.000), unloaded by the 0.25s follow-up check.
        stream_at(&s, &c, &mut map, player, 0.51);
        c.lua.load("assert(workspace:FindFirstChild('Focus') and workspace:FindFirstChild('FocusNeighbor') and workspace:FindFirstChild('Ring32'))").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.76);
        c.lua.load("assert(not workspace:FindFirstChild('Focus') and not workspace:FindFirstChild('FocusNeighbor') and workspace:FindFirstChild('Ring32'))").exec().unwrap();
        // Primary focus movement retains the 5s stream-out grace.
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(768, 55, 0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 1.0);
        stream_at(&s, &c, &mut map, player, 3.0);
        c.lua.load("assert(workspace:FindFirstChild('Ring32') and workspace:FindFirstChild('Ring768'))").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 6.2);
        c.lua.load("assert(not workspace:FindFirstChild('Ring32') and workspace:FindFirstChild('Ring768'))").exec().unwrap();
    }

    #[test]
    fn streaming_pause_tracks_delivery_of_the_focus_region_only() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        assert!(!map.gameplay_paused());
        map.set_one_way_lag(0.5);
        let tick = |map: &mut RepMap, time, dt| {
            map.begin_frame(dt);
            c.world_mut().unwrap().time = time;
            let mut changes = ops(&s);
            let sw = s.world_mut().unwrap();
            update_streaming(sw.d(), &c, map, player, None, &mut changes, Vec::new());
            apply_budgeted(sw.d(), &c, map, changes);
            finish_streaming(sw.d(), &c, map);
        };
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(768,55,0)").exec().unwrap();
        tick(&mut map, 1.0, 0.0);
        tick(&mut map, 1.3, 0.3);
        assert!(map.gameplay_paused());
        c.lua.load("assert(game.Players.Tester.GameplayPaused and not workspace:FindFirstChild('Ring768'))").exec().unwrap();
        s.lua.load("workspace.Always.Value = 'later'").exec().unwrap();
        tick(&mut map, 1.5, 0.2);
        tick(&mut map, 1.51, 0.01);
        assert!(map.backlog() > 0 && !map.gameplay_paused());
        c.lua.load("assert(workspace.Ring768 and not game.Players.Tester.GameplayPaused)").exec().unwrap();
        // Returning during grace is already loaded. A new explicit focus
        // remains unresolved until the client gets that part.
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        tick(&mut map, 1.52, 0.01);
        assert!(!map.gameplay_paused());
        s.lua.load("game.Players.Tester.ReplicationFocus = workspace.Focus").exec().unwrap();
        tick(&mut map, 1.53, 0.01);
        assert!(!map.gameplay_paused());
        tick(&mut map, 2.1, 0.57);
        tick(&mut map, 2.11, 0.01);
        assert!(!map.gameplay_paused());
        s.lua.load("workspace.Focus.Position = Vector3.new(1536,55,0)").exec().unwrap();
        tick(&mut map, 2.12, 0.01);
        assert!(map.gameplay_paused());
    }

    #[test]
    fn streaming_default_retains_loaded_parts_and_requests_load_minimum_region() {
        let (s, c, mut map, player) = streaming_probe("default");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        c.lua.load(r#"
            assert(workspace.DefaultDistant and #workspace.DefaultDistant:GetChildren() == 0)
            assert(workspace.Ring32 and not workspace:FindFirstChild("Ring1024"))
        "#).exec().unwrap();
        s.lua.load(r#"
            task.spawn(function()
                game.Players.Tester:RequestStreamAroundAsync(Vector3.new(1024,55,0), 2)
                _G.request_done = true
            end)
        "#).exec().unwrap();
        let mut changes = ops(&s);
        let mut sw = s.world_mut().unwrap();
        let requests = std::mem::take(&mut sw.stream_requests);
        assert_eq!(requests.len(), 1);
        update_streaming(sw.d(), &c, &mut map, player, None, &mut changes, requests);
        apply(sw.d(), &c, &mut map, changes);
        finish_streaming(sw.d(), &c, &mut map);
        drop(sw);
        s.step(1.0 / 60.0);
        c.lua.load("assert(workspace.Ring1024 and workspace.DefaultDistant.DefaultRemote)").exec().unwrap();
        assert!(s.lua.load("return _G.request_done == true").eval::<bool>().unwrap());
        s.lua.load("game.Players.Tester.ReplicationFocus = workspace.Focus").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 20.0);
        c.lua.load("assert(workspace.Ring32 and workspace.Ring1024 and workspace.FocusNeighbor)").exec().unwrap();
    }

    fn lagged_stream_tick<'a>(s: &'a Runtime, c: &'a Runtime, player: Ref) -> impl Fn(&mut RepMap, f64, f64) + 'a {
        move |map, time, dt| {
            map.begin_frame(dt);
            c.world_mut().unwrap().time = time;
            let mut changes = ops(s);
            let mut sw = s.world_mut().unwrap();
            let requests = std::mem::take(&mut sw.stream_requests);
            update_streaming(sw.d(), c, map, player, None, &mut changes, requests);
            apply_budgeted(sw.d(), c, map, changes);
            finish_streaming(sw.d(), c, map);
            drop(sw);
            s.step(1.0 / 60.0);
            c.step(1.0 / 60.0);
        }
    }

    #[test]
    fn streaming_moved_parked_subtree_survives_old_model_deletion() {
        move_parked_subtree(false);
        move_parked_subtree(true);
    }

    fn move_parked_subtree(refocus_immediately: bool) {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load(r#"
            workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)
            local old = workspace.PerPlayerDistant
            local item = old.PerPlayerRemote
            local sibling = item:Clone()
            sibling.Name = "Sibling"
            sibling.Parent = old
            Instance.new("Attachment", item)
            old:AddPersistentPlayer(game.Players.Tester)
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        c.lua.load(r#"
            local old = workspace.PerPlayerDistant
            _G.item = old.PerPlayerRemote
            _G.attachment = _G.item.Attachment
            _G.item.Destroying:Connect(function() _G.destroyed = true end)
            _G.attachment.Destroying:Connect(function() _G.destroyed = true end)
            assert(old.Sibling and not workspace:FindFirstChild("AtomicDistant"))
        "#).exec().unwrap();
        map.set_one_way_lag(0.5);
        let tick = lagged_stream_tick(&s, &c, player);
        s.lua.load("workspace.PerPlayerDistant:RemovePersistentPlayer(game.Players.Tester)").exec().unwrap();
        tick(&mut map, 1.0, 0.0);
        c.lua.load("assert(_G.item.Parent.Parent == nil)").exec().unwrap();
        s.lua.load(r#"
            local old = workspace.PerPlayerDistant
            old.PerPlayerRemote.Parent = workspace.AtomicDistant
            old:Destroy()
        "#).exec().unwrap();
        let refocus = "game.Players.Tester:AddReplicationFocus(workspace.AtomicDistant.AtomicRemote)";
        if refocus_immediately {
            // The destination is allowed but awaits its own arrival.
            s.lua.load(refocus).exec().unwrap();
        }
        tick(&mut map, 1.5, 0.5);
        c.lua.load("assert(_G.item.Parent and not _G.destroyed)").exec().unwrap();
        tick(&mut map, 2.0, 0.5);
        c.lua.load("assert(not _G.destroyed and _G.attachment.Parent == _G.item)").exec().unwrap();
        if !refocus_immediately {
            c.lua.load("assert(not workspace:FindFirstChild('AtomicDistant'))").exec().unwrap();
            s.lua.load(refocus).exec().unwrap();
            tick(&mut map, 2.5, 0.5);
            tick(&mut map, 3.0, 0.5);
        }
        c.lua.load(r#"
            local item = workspace.AtomicDistant.PerPlayerRemote
            assert(item == _G.item and item.Attachment == _G.attachment)
            assert(not _G.destroyed and not workspace:FindFirstChild("PerPlayerDistant"))
        "#).exec().unwrap();
        let state = map.streaming.as_ref().unwrap();
        assert!(state.parked.is_empty() && state.parked_client.is_empty());
    }

    #[test]
    fn streaming_persistent_loaded_fires_once_with_a_busy_queue() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        c.lua.load(r#"
            _G.loaded = 0
            workspace.PersistentLoaded:Connect(function() _G.loaded += 1 end)
        "#).exec().unwrap();
        map.set_one_way_lag(0.5);
        let tick = lagged_stream_tick(&s, &c, player);
        tick(&mut map, 0.1, 0.0);
        tick(&mut map, 0.4, 0.3);
        s.lua.load("workspace.Always.Value = 'later'").exec().unwrap();
        tick(&mut map, 0.65, 0.25);
        c.lua.load("assert(_G.loaded == 0)").exec().unwrap();
        tick(&mut map, 0.9, 0.25);
        assert!(map.backlog() > 0);
        c.lua.load("assert(_G.loaded == 1 and workspace.PersistentDistant and workspace.Always.Value ~= 'later')").exec().unwrap();
        tick(&mut map, 1.15, 0.25);
        c.lua.load("assert(_G.loaded == 1 and workspace.Always.Value == 'later')").exec().unwrap();
    }

    #[test]
    fn streaming_disconnect_releases_a_waiter_and_rejects_new_requests() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        map.set_one_way_lag(1.0);
        s.lua.load(r#"
            _G.player = game.Players.Tester
            task.spawn(function()
                _G.player:RequestStreamAroundAsync(Vector3.new(1024,55,0))
                _G.resumed = true
            end)
        "#).exec().unwrap();
        lagged_stream_tick(&s, &c, player)(&mut map, 0.1, 0.);
        s.lua.load("assert(not _G.resumed)").exec().unwrap();
        drop(map);
        s.step(1.0 / 60.0);
        s.lua.load(r#"
            assert(_G.resumed)
            _G.player.Parent = nil
            local ok, err = pcall(function()
                _G.player:RequestStreamAroundAsync(Vector3.zero)
            end)
            assert(not ok and err:find("Player is disconnecting", 1, true))
        "#).exec().unwrap();
        assert!(s.world_mut().unwrap().stream_requests.is_empty());
    }

    #[test]
    fn streaming_timeout_does_not_cancel_an_unbounded_call_to_the_same_region() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        map.set_one_way_lag(0.5);
        let tick = lagged_stream_tick(&s, &c, player);
        c.lua.load(r#"
            local pos = Vector3.new(768,55,0)
            for _, timeout in {0, 0.05} do
                task.spawn(function()
                    game.Players.Tester:RequestStreamAroundAsync(pos, timeout)
                    _G[timeout] = true
                end)
            end
        "#).exec().unwrap();
        tick(&mut map, 1.0, 0.0);
        tick(&mut map, 1.25, 0.25);
        c.lua.load("assert(_G[0.05] and not _G[0] and not workspace:FindFirstChild('Ring768'))").exec().unwrap();
        tick(&mut map, 1.5, 0.25);
        c.lua.load("assert(_G[0] and workspace.Ring768)").exec().unwrap();
    }

    #[test]
    fn streaming_requests_finish_in_delivery_order_with_a_busy_queue() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        map.set_one_way_lag(0.5);
        let tick = lagged_stream_tick(&s, &c, player);
        s.lua.load(r#"
            task.spawn(function()
                game.Players.Tester:RequestStreamAroundAsync(Vector3.new(768,55,0), 2)
                _G.done = true
            end)
        "#).exec().unwrap();
        tick(&mut map, 1.0, 0.0);
        c.lua.load(r#"
            task.spawn(function()
                game.Players.Tester:RequestStreamAroundAsync(Vector3.new(1024,55,0), 2)
                _G.done = true
            end)
        "#).exec().unwrap();
        tick(&mut map, 1.25, 0.25);
        s.lua.load("assert(not _G.done)").exec().unwrap();
        c.lua.load("assert(not _G.done and not workspace:FindFirstChild('Ring768'))").exec().unwrap();
        s.lua.load("workspace.Always.Value = 'later'").exec().unwrap();
        tick(&mut map, 1.5, 0.25);
        c.lua.load("assert(workspace.Ring768 and not _G.done and not workspace:FindFirstChild('Ring1024'))").exec().unwrap();
        s.lua.load("assert(_G.done)").exec().unwrap();
        tick(&mut map, 1.75, 0.25);
        assert!(map.backlog() > 0);
        c.lua.load("assert(workspace.Ring1024 and _G.done and workspace.Always.Value ~= 'later')").exec().unwrap();
    }

    #[test]
    fn client_stream_request_and_unanchored_assembly() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load(r#"
            workspace.Character.HumanoidRootPart.Position = Vector3.new(0,55,0)
            local a = Instance.new("Part")
            a.Name = "WeldedNear"
            a.Position = Vector3.new(12,55,0)
            a.Parent = workspace
            local b = Instance.new("Part")
            b.Name = "WeldedFar"
            b.Position = Vector3.new(2000,55,0)
            b.Parent = workspace
            local weld = Instance.new("WeldConstraint")
            weld.Part0, weld.Part1 = a, b
            weld.Parent = a
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.05);
        stream_at(&s, &c, &mut map, player, 0.25);
        c.lua.load(r#"
            assert(workspace.WeldedNear and workspace.WeldedFar)
            assert(workspace.WeldedNear.WeldConstraint.Part1 == workspace.WeldedFar)
            assert(not workspace:FindFirstChild("Ring1024"))
            task.spawn(function()
                game.Players.Tester:RequestStreamAroundAsync(Vector3.new(1024,55,0), 2)
                _G.client_request_done = true
            end)
        "#).exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.4);
        c.lua.load("assert(_G.client_request_done and workspace.Ring1024)").exec().unwrap();
    }

    fn names(d: &Document, r: Ref) -> Vec<String> {
        d.dom.descendants_of(r).skip(1).map(|i| i.name.clone()).collect()
    }

    /// A server Destroy reaches the client as one op (Studio's
    /// DeleteInstance item), and the client destroys its copy: Destroying,
    /// the descendants detached and locked (REE
    /// tools/parity/expected/loopback/replication_hierarchy.txt "destroyed"),
    /// while a CollectionService removed handler still finds its children.
    #[test]
    fn destroy_replicates_as_one_op() {
        let (s, c, mut map) = pair();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            for i = 1, 300 do local p = Instance.new('Part') p.Name = 'P' .. i\n\
            local a = Instance.new('Attachment') a.Parent = p p.Parent = m end\n\
            game:GetService('CollectionService'):AddTag(m, 'Vehicle')\n\
            m.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);
        c.lua.load("_G.log = {} local m = workspace:FindFirstChild('Map')\n\
            m.Destroying:Connect(function() table.insert(_G.log, 'destroying') end)\n\
            game:GetService('CollectionService'):GetInstanceRemovedSignal('Vehicle'):Connect(function(x)\n\
              table.insert(_G.log, 'removed:' .. tostring(x:FindFirstChild('P7') ~= nil)) end)\n\
            _G.m = m _G.p = m:FindFirstChild('P7')").exec().unwrap();
        s.lua.load("workspace.Map:Destroy()").exec().unwrap();
        let o = ops(&s);
        assert_eq!(o.iter().filter(|x| matches!(x, RepOp::Destroy(_))).count(), 1, "{o:?}");
        assert!(o.len() <= 2, "one Destroy and the root's Parent, not one per descendant: {}", o.len());
        {
            let w = s.world_mut().unwrap();
            apply(w.d(), &c, &mut map, o);
        }
        c.dispatch();
        c.step(1.0 / 60.0);
        let out: Vec<String> = c.lua.load("local p = _G.p\n\
            return table.concat(_G.log, ',') .. '|' .. tostring(_G.m.Parent) .. '|' .. tostring(p.Parent) ..\n\
            '|' .. #_G.m:GetChildren() .. '|' .. #p:GetChildren() .. '|' ..\n\
            tostring(pcall(function() p.Parent = workspace end))").eval::<String>().map(|x| vec![x]).unwrap();
        assert_eq!(out[0], "destroying,removed:true|nil|nil|0|0|false");
        let w = c.world_mut().unwrap();
        assert!(w.d().find_named(w.d().workspace().unwrap(), "Map").is_none());
        assert_eq!(map.c2s.len(), map.s2c.len());
    }

    /// A big new subtree streams over a budgeted client in pieces, parents
    /// before children and siblings in order, ending identical to the
    /// server's; a Ref to a part that comes later is set when it arrives;
    /// a remote fired after it waits until it is all there.
    #[test]
    fn big_subtree_arrives_in_order_over_frames() {
        let (s, c, mut map) = pair();
        c.lua.load("_G.seen = {} workspace.DescendantAdded:Connect(function(d) table.insert(_G.seen, d.Name) end)").exec().unwrap();
        s.lua.load("local m = Instance.new('Model') m.Name = 'Map'\n\
            for i = 1, 60 do local f = Instance.new('Folder') f.Name = 'F' .. i\n\
              for j = 1, 40 do local p = Instance.new('Part') p.Name = 'P' .. i .. '_' .. j p.Parent = f end\n\
              f.Parent = m end\n\
            m.PrimaryPart = m.F60.P60_40\n\
            m.Parent = workspace").exec().unwrap();
        let o = ops(&s);
        let mut frames = 0;
        {
            let w = s.world_mut().unwrap();
            map.begin_frame(1.0 / 60.0);
            // (A small budget, so the test doesn't depend on machine speed.)
            map.frame_budget = Some(Duration::from_micros(300));
            apply_budgeted(w.d(), &c, &mut map, o);
        }
        c.dispatch();
        assert!(map.backlog() > 0, "2461 instances don't fit a 0.3 ms budget");
        let msg = RemoteMsg { inst: Ref::none(), target: None, kind: crate::runtime::RemoteKind::Event, args: vec![] };
        assert!(map.gate_remotes(vec![msg]).is_empty(), "a remote waits for the replication before it");
        while map.backlog() > 0 && frames < 10_000 {
            frames += 1;
            let w = s.world_mut().unwrap();
            map.begin_frame(1.0 / 60.0);
            map.frame_budget = Some(Duration::from_micros(300));
            apply_budgeted(w.d(), &c, &mut map, vec![]);
            drop(w);
            c.dispatch();
        }
        assert!(frames > 1, "{frames}");
        assert_eq!(map.gate_remotes(vec![]).len(), 1, "the remote goes once all of it arrived");
        let (sn, sm) = {
            let w = s.world_mut().unwrap();
            let m = w.d().find_named(w.d().workspace().unwrap(), "Map").unwrap();
            (names(w.d(), m), m)
        };
        let cm = map.s2c[&sm];
        let w = c.world_mut().unwrap();
        let mut cn = names(w.d(), cm);
        let mut sn2 = sn.clone();
        assert_eq!(w.d().dom.get_by_ref(cm).unwrap().children().len(), 60);
        // Same tree (breadth-first names), same child order everywhere.
        assert_eq!(cn.len(), sn2.len());
        assert_eq!(cn, sn2);
        cn.sort();
        sn2.sort();
        assert_eq!(cn, sn2);
        let pp = match w.d().prop(cm, "PrimaryPart") {
            Some(Variant::Ref(r)) => r,
            other => panic!("PrimaryPart {other:?}"),
        };
        assert_eq!(w.d().dom.get_by_ref(pp).map(|i| i.name.as_str()), Some("P60_40"));
        drop(w);
        // DescendantAdded saw each parent before its children.
        let order: String = c.lua.load("local pos = {} for i, n in _G.seen do pos[n] = i end\n\
            for i = 1, 60 do local f = pos['F' .. i] if not f then return 'missing F' .. i end\n\
              for j = 1, 40 do local p = pos['P' .. i .. '_' .. j] if not p or p < f then return 'bad P' .. i .. '_' .. j end end end\n\
            return 'ok ' .. #_G.seen").eval().unwrap();
        assert_eq!(order, "ok 2461");
        let _ = sn;
    }

    /// Large PlayerGui ScreenGuis (e.g. a 2,600-instance AppUI cloned on
    /// `Player.Character = model`) and Player.Character models must arrive
    /// whole even under a tight realtime budget so client `WaitForChild`
    /// listeners never observe a half-replicated UI or rig.
    #[test]
    fn player_gui_and_character_subtrees_arrive_atomically_when_budgeted() {
        let (s, c, mut map) = pair();
        let player_ref = {
            let mut w = s.world_mut().unwrap();
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("P1"));
            let pg = d.dom.insert(p, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
            w.record(RepOp::Parent(p));
            w.record(RepOp::Parent(pg));
            p
        };
        map.for_player = Some(player_ref);
        sync(&s, &c, &mut map, false);

        s.lua
            .load(
                r#"
                local p = game:GetService("Players").P1
                local pg = p.PlayerGui
                local app = Instance.new("ScreenGui")
                app.Name = "AppUI"
                local left = Instance.new("Frame")
                left.Name = "Left"
                for i = 1, 200 do
                    local f = Instance.new("Frame")
                    f.Name = "Item" .. i
                    f.Parent = left
                end
                local scroll = Instance.new("ScrollingFrame")
                scroll.Name = "Scroll"
                scroll.Parent = left
                left.Parent = app
                local loadout = Instance.new("Frame")
                loadout.Name = "Loadout"
                loadout.Parent = app
                app.Parent = pg

                local ch = Instance.new("Model")
                ch.Name = "P1"
                for i = 1, 200 do
                    local a = Instance.new("Attachment")
                    a.Name = "Att" .. i
                    a.Parent = ch
                end
                local tail = Instance.new("Part")
                tail.Name = "TailPart"
                tail.Parent = ch
                ch.Parent = workspace
                p.Character = ch
                "#,
            )
            .exec()
            .unwrap();

        let o = ops(&s);
        let mut first = Some(o);
        let (mut saw_app, mut saw_char) = (false, false);
        for _ in 0..2_000 {
            {
                let w = s.world_mut().unwrap();
                map.begin_frame(1.0 / 60.0);
                map.frame_budget = Some(Duration::ZERO);
                apply_budgeted(w.d(), &c, &mut map, first.take().unwrap_or_default());
            }
            c.dispatch();
            let (app_present, app_complete, char_present, char_complete): (bool, bool, bool, bool) = c
                .lua
                .load(
                    r#"
                    local pg = game:GetService("Players").P1.PlayerGui
                    local app = pg:FindFirstChild("AppUI")
                    local app_ok = app ~= nil
                        and app:FindFirstChild("Left") ~= nil
                        and app.Left:FindFirstChild("Scroll") ~= nil
                        and app:FindFirstChild("Loadout") ~= nil
                    local ch = workspace:FindFirstChild("P1")
                    local ch_ok = ch ~= nil and ch:FindFirstChild("TailPart") ~= nil
                    return app ~= nil, app_ok, ch ~= nil, ch_ok
                    "#,
                )
                .eval()
                .unwrap();
            assert!(!app_present || app_complete, "AppUI arrived half-built under budgeted replication");
            assert!(!char_present || char_complete, "Player.Character arrived half-built under budgeted replication");
            saw_app |= app_complete;
            saw_char |= char_complete;
            if saw_app && saw_char && map.backlog() == 0 {
                break;
            }
        }
        assert!(saw_app, "AppUI never arrived");
        assert!(saw_char, "Player.Character never arrived");
    }

    /// The camera is on a character a script sets by the time a client script
    /// can see it, also when its arrival used up the frame's budget, or it
    /// came in a folder that takes several frames.
    #[test]
    fn camera_follows_a_character_in_the_frame_it_arrives() {
        camera_follows_on_arrival("m.Parent = workspace");
        camera_follows_on_arrival(
            "local f = Instance.new('Folder') m.Parent = f
            for i = 1, 600 do Instance.new('Folder').Parent = f end
            f.Parent = workspace",
        );
    }

    /// A subject that a CharacterAdded handler sets stays, also when a later
    /// change in the same batch runs the handler (Immediate signals).
    #[test]
    fn camera_keeps_the_subject_a_character_added_handler_sets() {
        let (s, c, mut map) = pair_with_player();
        s.lua.load("Instance.new('Part', workspace).Name = 'Doomed'").exec().unwrap();
        sync(&s, &c, &mut map, false);
        c.world_mut().unwrap().signal_mode = crate::runtime::signal_timing::SignalMode::Immediate;
        c.lua
            .load(
                "workspace.Doomed.AncestryChanged:Connect(function() end)
                game:GetService('Players').LocalPlayer.CharacterAdded:Connect(function(m)
                    _G.seen = workspace.CurrentCamera.CameraSubject == m.Humanoid
                    workspace.CurrentCamera.CameraSubject = workspace.Pointer
                end)",
            )
            .exec()
            .unwrap();
        s.lua
            .load(
                "local m = Instance.new('Model') Instance.new('Humanoid').Parent = m
                game:GetService('Players').P1.Character = m
                m.Parent = workspace
                workspace.Doomed:Destroy()",
            )
            .exec()
            .unwrap();
        sync(&s, &c, &mut map, false);
        let (seen, subject): (Option<bool>, String) =
            c.lua.load("return _G.seen, tostring(workspace.CurrentCamera.CameraSubject)").eval().unwrap();
        assert_eq!((seen, subject.as_str()), (Some(true), "Pointer"));
    }

    /// `pair`, with a Part "Pointer" and the client's own Player "P1".
    fn pair_with_player() -> (Runtime, Runtime, RepMap) {
        let (s, c, mut map) = pair();
        s.lua.load("Instance.new('Part', workspace).Name = 'Pointer'").exec().unwrap();
        let player = {
            let mut w = s.world_mut().unwrap();
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            let p = d.dom.insert(players, InstanceBuilder::new("Player").with_name("P1"));
            w.record(RepOp::Parent(p));
            p
        };
        map.for_player = Some(player);
        sync(&s, &c, &mut map, false);
        {
            let mut w = c.world_mut().unwrap();
            let d = w.dm();
            let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
            d.set_prop_live(players, ustr("LocalPlayer"), Variant::Ref(map.s2c[&player]));
        }
        (s, c, map)
    }

    fn camera_follows_on_arrival(parenting: &str) {
        let (s, c, mut map) = pair_with_player();
        c.lua
            .load("local cam = workspace.CurrentCamera cam.CameraSubject = workspace.Pointer cam.CameraType = Enum.CameraType.Custom")
            .exec()
            .unwrap();
        s.lua
            .load(format!(
                "local m = Instance.new('Model')
                for i = 1, 40 do Instance.new('Part').Parent = m end
                Instance.new('Humanoid').Parent = m
                game:GetService('Players').P1.Character = m
                {parenting}",
            ))
            .exec()
            .unwrap();
        let mut first = Some(ops(&s));
        for _ in 0..100 {
            {
                let w = s.world_mut().unwrap();
                map.begin_frame(1.0 / 60.0);
                map.frame_budget = Some(Duration::ZERO);
                apply_budgeted(w.d(), &c, &mut map, first.take().unwrap_or_default());
            }
            c.dispatch();
            let arrived: bool = c
                .lua
                .load(
                    "local m = game:GetService('Players').LocalPlayer.Character
                    local subject = workspace.CurrentCamera.CameraSubject
                    assert(not m or subject == m.Humanoid, 'the camera is still on ' .. tostring(subject))
                    return m ~= nil",
                )
                .eval()
                .unwrap();
            if arrived {
                return;
            }
        }
        panic!("the character never arrived");
    }

    #[test]
    fn motion_batch_respects_handover_budget_and_remote_order() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};

        let (s, c, mut map) = pair();
        let mut server = s.world_mut().unwrap();
        let d = server.dm();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let value = |x| Variant::CFrame(CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity()));
        let parts: Vec<_> = (0..40).map(|_| {
            d.dom.insert(model, InstanceBuilder::new("Part").with_property("CFrame", value(0.0)))
        }).collect();
        apply(d, &c, &mut map, vec![RepOp::Parent(model)]);
        for &part in &parts {
            d.dom.get_by_ref_mut(part).unwrap().properties.insert(ustr("CFrame"), value(10.0));
        }
        map.buffered.insert(parts[0]);
        let moves = parts.iter().copied().chain([parts[35]]).map(RepOp::Moved).collect();
        map.begin_frame(1.0 / 60.0);
        map.frame_budget = Some(Duration::ZERO);
        apply_budgeted(d, &c, &mut map, moves);
        assert_eq!(map.backlog(), parts.len() - MOVE_BATCH);
        {
            let client = c.world_mut().unwrap();
            let read = |i: usize| client.d().prop(map.s2c[&parts[i]], "CFrame");
            assert_eq!(read(0), Some(value(0.0)));
            assert_eq!(read(1), Some(value(10.0)));
            assert_eq!(read(35), Some(value(0.0)));
        }
        let remote = RemoteMsg { inst: Ref::none(), target: None, kind: crate::runtime::RemoteKind::Event, args: vec![] };
        assert!(map.gate_remotes(vec![remote]).is_empty());

        d.dom.get_by_ref_mut(parts[35]).unwrap().properties.insert(ustr("CFrame"), value(20.0));
        apply(d, &c, &mut map, vec![]);
        assert_eq!(map.backlog(), 0);
        assert_eq!(map.gate_remotes(vec![]).len(), 1);
        let client = c.world_mut().unwrap();
        assert_eq!(client.d().prop(map.s2c[&parts[35]], "CFrame"), Some(value(20.0)));
    }

    #[test]
    fn server_only_services_stay_empty() {
        let mut s = Document::new_place();
        let root = s.dom.root_ref();
        let ss = s.find_child(root, "ServerStorage").unwrap();
        s.dom
            .insert(ss, InstanceBuilder::new("Folder").with_name("Secret"));
        let (c, map) = initial_client(&s, "c".into());
        let css = c.find_child(c.dom.root_ref(), "ServerStorage").unwrap();
        assert!(c.dom.get_by_ref(css).unwrap().children().is_empty());
        assert_eq!(c.count_class("BasePart"), s.count_class("BasePart"));
        assert!(map.s2c.contains_key(&s.workspace().unwrap()));
    }

    /// The client's children come in the server's order, at every depth
    /// (round 26: Place B Newer's Fast Travel list was upside down).
    #[test]
    fn client_keeps_child_order() {
        let mut s = Document::new_place();
        let ws = s.workspace().unwrap();
        let names = ["Desert", "Forest", "Snow", "Spawn", "Mushroom"];
        let mut f = InstanceBuilder::new("Folder").with_name("List");
        for n in names {
            f = f.with_child(
                InstanceBuilder::new("Folder")
                    .with_name(n)
                    .with_child(InstanceBuilder::new("Folder").with_name(format!("{n}1")))
                    .with_child(InstanceBuilder::new("Folder").with_name(format!("{n}2"))),
            );
        }
        let list = s.dom.insert(ws, f);
        let (c, map) = initial_client(&s, "c".into());
        let kids = |r: Ref| -> Vec<String> {
            c.dom.get_by_ref(r).unwrap().children().iter()
                .map(|k| c.dom.get_by_ref(*k).unwrap().name.clone())
                .collect()
        };
        let clist = map.s2c[&list];
        assert_eq!(kids(clist), names);
        let first = c.dom.get_by_ref(clist).unwrap().children()[0];
        assert_eq!(kids(first), ["Desert1", "Desert2"]);
    }

    /// A PlayerGui the client made itself on joining stays the one: the
    /// server's, arriving later, brings its children into it, no second
    /// PlayerGui appears and scripts holding the client's keep a working one.
    #[test]
    fn server_player_gui_arrives_as_the_clients_own() {
        let (s, c, mut map) = pair();
        s.lua.load("local f = Instance.new('Folder') f.Name = 'Me' f.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let (sme, cme) = {
            let w = s.world_mut().unwrap();
            let sme = w.d().find_named(w.d().workspace().unwrap(), "Me").unwrap();
            (sme, map.s2c[&sme])
        };
        let own = c.world_mut().unwrap().dm().dom.insert(cme, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        {
            let mut w = s.world_mut().unwrap();
            let g = w.dm().dom.insert(sme, InstanceBuilder::new("PlayerGui").with_name("PlayerGui")
                .with_child(InstanceBuilder::new("ScreenGui").with_name("Hud")));
            w.record(RepOp::Parent(g));
        }
        sync(&s, &c, &mut map, false);
        let w = c.world_mut().unwrap();
        let d = w.d();
        let guis: Vec<Ref> = d.dom.get_by_ref(cme).unwrap().children().iter().copied()
            .filter(|k| d.dom.get_by_ref(*k).is_some_and(|i| i.class == "PlayerGui")).collect();
        assert_eq!(guis, vec![own], "one PlayerGui, the client's");
        assert!(d.find_child(own, "ScreenGui").is_some(), "the server's children came into it");
    }

    /// Attributes replicate one name at a time: client-local attributes
    /// survive server sets and clears, a server write to the same name wins,
    /// and a newly replicated instance still arrives with all its attributes.
    #[test]
    fn attributes_replicate_per_name_without_wiping_client_locals() {
        let (s, c, mut map) = pair();
        s.lua.load(
            "local p = Instance.new('Part'); p.Name = 'Target'; p.Parent = workspace",
        ).exec().unwrap();
        sync(&s, &c, &mut map, false);

        // Client sets local attributes and listens for AttributeChanged.
        c.lua.load(r#"
            local p = workspace:FindFirstChild("Target")
            p:SetAttribute("LocalFly", true)
            p:SetAttribute("Shared", "client")
            _G.changed = {}
            _G.fly_hits = 0
            p.AttributeChanged:Connect(function(k) table.insert(_G.changed, k) end)
            p:GetAttributeChangedSignal("LocalFly"):Connect(function() _G.fly_hits += 1 end)
        "#).exec().unwrap();

        // 1. Server sets different attributes: client-local ones survive.
        s.lua.load(r#"
            local p = workspace.Target
            p:SetAttribute("AimPitch", 1)
            p:SetAttribute("Keep", "srv")
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local p = workspace.Target
            table.sort(_G.changed)
            local out = table.concat({
                tostring(p:GetAttribute("LocalFly")),
                tostring(p:GetAttribute("Shared")),
                tostring(p:GetAttribute("AimPitch")),
                tostring(p:GetAttribute("Keep")),
                tostring(_G.fly_hits),
                table.concat(_G.changed, ","),
            }, "|")
            _G.changed = {}
            return out
        "#).eval().unwrap();
        assert_eq!(res, "true|client|1|srv|0|AimPitch,Keep");

        // 2. Server clears one attribute to nil: only that name is removed.
        s.lua.load("workspace.Target:SetAttribute('AimPitch', nil)").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local p = workspace.Target
            local out = table.concat({
                tostring(p:GetAttribute("LocalFly")),
                tostring(p:GetAttribute("Shared")),
                tostring(p:GetAttribute("AimPitch")),
                tostring(p:GetAttribute("Keep")),
                tostring(_G.fly_hits),
                table.concat(_G.changed, ","),
            }, "|")
            _G.changed = {}
            return out
        "#).eval().unwrap();
        assert_eq!(res, "true|client|nil|srv|0|AimPitch");

        // 3. Server writes a name the client also set locally: server wins.
        s.lua.load("workspace.Target:SetAttribute('Shared', 'server')").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local p = workspace.Target
            local out = table.concat({
                tostring(p:GetAttribute("LocalFly")),
                tostring(p:GetAttribute("Shared")),
                tostring(p:GetAttribute("Keep")),
                tostring(_G.fly_hits),
                table.concat(_G.changed, ","),
            }, "|")
            _G.changed = {}
            return out
        "#).eval().unwrap();
        assert_eq!(res, "true|server|srv|0|Shared");

        // 4. Server sets an attribute named after a real property in the same
        //    frame as that property: neither deduplicates the other.
        s.lua.load(r#"
            local p = workspace.Target
            p.Transparency = 0.5
            p:SetAttribute("Transparency", 99)
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local p = workspace.Target
            return tostring(p.Transparency) .. "|" .. tostring(p:GetAttribute("Transparency")) .. "|" .. tostring(p:GetAttribute("LocalFly"))
        "#).eval().unwrap();
        assert_eq!(res, "0.5|99|true");

        // 5. Initial replication of a new instance carries all of its attributes.
        s.lua.load(r#"
            local fresh = Instance.new("Folder")
            fresh.Name = "Fresh"
            fresh:SetAttribute("A", 1)
            fresh:SetAttribute("B", "two")
            fresh:SetAttribute("C", true)
            fresh.Parent = workspace
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local f = workspace:FindFirstChild("Fresh")
            return table.concat({
                tostring(f:GetAttribute("A")),
                tostring(f:GetAttribute("B")),
                tostring(f:GetAttribute("C")),
            }, "|")
        "#).eval().unwrap();
        assert_eq!(res, "1|two|true");
    }

    /// A string attribute holding raw bytes (`buffer.tostring` output, a
    /// game's packed CFrame) reaches the client byte for byte, so the
    /// client's `buffer.fromstring` reads what the server wrote.
    #[test]
    fn binary_string_attributes_replicate_byte_exact() {
        let (s, c, mut map) = pair();
        s.lua.load(r#"
            local p = Instance.new("Part")
            p.Name = "Packed"
            local b = buffer.create(96)
            for i = 0, 11 do buffer.writef64(b, i * 8, i - 5.25) end
            p:SetAttribute("Orientation", buffer.tostring(b))
            p.Parent = workspace
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local s = workspace.Packed:GetAttribute("Orientation")
            local b = buffer.fromstring(s)
            local out = { tostring(#s) }
            for i = 0, 11 do table.insert(out, tostring(buffer.readf64(b, i * 8))) end
            return table.concat(out, ",")
        "#).eval().unwrap();
        assert_eq!(res, "96,-5.25,-4.25,-3.25,-2.25,-1.25,-0.25,0.75,1.75,2.75,3.75,4.75,5.75");
    }

    /// CollectionService tags replicate per tag: client-local tags survive
    /// server AddTag / RemoveTag, and signals + GetTagged stay in sync.
    #[test]
    fn tags_replicate_per_tag_without_wiping_client_locals() {
        let (s, c, mut map) = pair();
        s.lua.load("local p = Instance.new('Part'); p.Name = 'Tagged'; p.Parent = workspace").exec().unwrap();
        sync(&s, &c, &mut map, false);

        c.lua.load(r#"
            local CS = game:GetService("CollectionService")
            local p = workspace:FindFirstChild("Tagged")
            p:AddTag("ClientOnly")
            _G.added = 0
            _G.removed = 0
            CS:GetInstanceAddedSignal("ServerTag"):Connect(function() _G.added += 1 end)
            CS:GetInstanceRemovedSignal("ServerTag"):Connect(function() _G.removed += 1 end)
        "#).exec().unwrap();

        s.lua.load("workspace.Tagged:AddTag('ServerTag'); workspace.Tagged:AddTag('KeepTag')").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local CS = game:GetService("CollectionService")
            local p = workspace.Tagged
            return table.concat({
                tostring(p:HasTag("ClientOnly")),
                tostring(p:HasTag("ServerTag")),
                tostring(p:HasTag("KeepTag")),
                tostring(#CS:GetTagged("ServerTag")),
                tostring(_G.added),
                tostring(_G.removed),
            }, "|")
        "#).eval().unwrap();
        assert_eq!(res, "true|true|true|1|1|0");

        s.lua.load("workspace.Tagged:RemoveTag('ServerTag')").exec().unwrap();
        sync(&s, &c, &mut map, false);
        let res: String = c.lua.load(r#"
            local CS = game:GetService("CollectionService")
            local p = workspace.Tagged
            return table.concat({
                tostring(p:HasTag("ClientOnly")),
                tostring(p:HasTag("ServerTag")),
                tostring(p:HasTag("KeepTag")),
                tostring(#CS:GetTagged("ServerTag")),
                tostring(_G.added),
                tostring(_G.removed),
            }, "|")
        "#).eval().unwrap();
        assert_eq!(res, "true|false|true|0|1|1");
    }

    /// Where Cameras named `name` (and Parts named `name .. "Part"`) are
    /// on one side, as "Parent.Name" paths ("" when none).
    fn camera_paths(rt: &Runtime, name: &str) -> String {
        rt.lua.load(format!(r#"
            local out = {{}}
            for _, d in game:GetDescendants() do
                if (d:IsA("Camera") and d.Name == "{name}") or d.Name == "{name}Part" then
                    table.insert(out, d.Parent.Name .. "." .. d.Name)
                end
            end
            table.sort(out)
            return table.concat(out, ",")
        "#)).eval().unwrap()
    }

    /// A server Camera never reaches the client, nor what it holds: not in
    /// the join copy, not created later, not reparented into a replicated
    /// container (`NEVER_REPLICATED`) [user report; verified: Studio 0.747
    /// Camera class descriptor flags].
    #[test]
    fn server_cameras_never_reach_the_client() {
        let mut sd = Document::new_place();
        sd.ensure_services();
        let root = sd.dom.root_ref();
        let ws = sd.workspace().unwrap();
        let rs = sd.find_child(root, "ReplicatedStorage").unwrap();
        for parent in [ws, rs] {
            let cam = sd.dom.insert(parent, InstanceBuilder::new("Camera").with_name("Joined"));
            sd.dom.insert(cam, InstanceBuilder::new("Part").with_name("JoinedPart"));
        }
        // The server's own Workspace.Camera stays on the server too.
        let server_cam = match sd.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(c)) if sd.exists(c) => c,
            _ => {
                let c = sd.dom.insert(ws, InstanceBuilder::new("Camera").with_name("Camera"));
                sd.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("CurrentCamera"), Variant::Ref(c));
                c
            }
        };
        let (cd, mut map) = initial_client(&sd, "c".into());
        assert!(!map.s2c.contains_key(&server_cam));
        // Its one Camera is its own, made with it and current there.
        let cams: Vec<Ref> = cd.dom.descendants_of(cd.dom.root_ref()).filter(|i| i.class == "Camera").map(|i| i.referent()).collect();
        assert_eq!(cams.len(), 1, "the join copy holds only the client's own Camera");
        assert!(!map.c2s.contains_key(&cams[0]));
        assert_eq!(cd.prop(cd.workspace().unwrap(), "CurrentCamera"), Some(Variant::Ref(cams[0])));
        let s = Runtime::new().unwrap();
        let mut sw = World::new(sd, RunMode::Run);
        sw.has_peer = true;
        s.enter(sw);
        s.bind_globals().unwrap();
        let c = Runtime::new().unwrap();
        let mut cw = World::new(cd, RunMode::Run);
        cw.side = Side::Client;
        cw.has_peer = true;
        c.enter(cw);
        c.bind_globals().unwrap();
        assert_eq!(camera_paths(&s, "Joined"), "Joined.JoinedPart,Joined.JoinedPart,ReplicatedStorage.Joined,Workspace.Joined");
        assert_eq!(camera_paths(&c, "Joined"), "");

        s.lua.load(r#"
            for _, parent in {workspace, game:GetService("ReplicatedStorage")} do
                local cam = Instance.new("Camera")
                cam.Name = "Made"
                local p = Instance.new("Part")
                p.Name = "MadePart"
                p.Parent = cam
                cam.Parent = parent
            end
            local moved = Instance.new("Camera")
            moved.Name = "Moved"
            local p = Instance.new("Part")
            p.Name = "MovedPart"
            p.Parent = moved
            moved.Parent = game:GetService("ServerStorage")
            local out = Instance.new("Part")
            out.Name = "LeavesPart"
            out.Parent = workspace
        "#).exec().unwrap();
        sync(&s, &c, &mut map, true);
        assert_eq!(camera_paths(&c, "Made"), "");
        assert_eq!(camera_paths(&c, "Leaves"), "Workspace.LeavesPart");

        // Into a replicated container, and a replicated Part into a Camera.
        s.lua.load(r#"
            game:GetService("ServerStorage").Moved.Parent = workspace
            workspace.LeavesPart.Parent = workspace.Made
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        assert_eq!(camera_paths(&s, "Moved"), "Moved.MovedPart,Workspace.Moved");
        assert_eq!(camera_paths(&c, "Moved"), "");
        assert_eq!(camera_paths(&c, "Leaves"), "");
        let cameras: i64 = c.lua.load(r#"
            local n = 0
            for _, d in game:GetDescendants() do if d:IsA("Camera") then n += 1 end end
            return n
        "#).eval().unwrap();
        assert_eq!(cameras, 1, "only the client's own");
    }

    /// A server Camera is unknown on the client, so what points at it reads
    /// nil there: a ViewportFrame's CurrentCamera (NotReplicated besides:
    /// the client's own choice survives the server's) and an ObjectValue
    /// [user report; estimate for ObjectValue: an unknown referent is nil,
    /// as `remap_refs` does for every never-replicated target].
    #[test]
    fn references_to_server_cameras_read_nil_on_the_client() {
        let (s, c, mut map) = pair();
        s.lua.load(r#"
            local rs = game:GetService("ReplicatedStorage")
            local gui = Instance.new("ScreenGui")
            gui.Name = "Gui"
            local vf = Instance.new("ViewportFrame")
            vf.Name = "View"
            local cam = Instance.new("Camera")
            cam.Parent = vf
            vf.CurrentCamera = cam
            vf.Parent = gui
            local ov = Instance.new("ObjectValue")
            ov.Name = "Points"
            ov.Value = cam
            ov.Parent = rs
            gui.Parent = rs
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let got: String = c.lua.load(r#"
            local rs = game:GetService("ReplicatedStorage")
            return tostring(rs.Gui.View.CurrentCamera) .. "|" .. tostring(rs.Points.Value) .. "|" .. #rs.Gui.View:GetChildren()
        "#).eval().unwrap();
        assert_eq!(got, "nil|nil|0");

        // Later changes: the ObjectValue stays nil, and the client's own
        // ViewportFrame camera is kept.
        c.lua.load(r#"
            local vf = game:GetService("ReplicatedStorage").Gui.View
            local mine = Instance.new("Camera")
            mine.Name = "Mine"
            mine.Parent = vf
            vf.CurrentCamera = mine
        "#).exec().unwrap();
        s.lua.load(r#"
            local rs = game:GetService("ReplicatedStorage")
            local other = Instance.new("Camera")
            other.Parent = workspace
            rs.Gui.View.CurrentCamera = other
            rs.Points.Value = other
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let got: String = c.lua.load(r#"
            local rs = game:GetService("ReplicatedStorage")
            return tostring(rs.Gui.View.CurrentCamera) .. "|" .. tostring(rs.Points.Value)
        "#).eval().unwrap();
        assert_eq!(got, "Mine|nil");
    }

    /// What a server ViewportFrame's camera shows reaches the client as the
    /// frame's CameraCFrame and CameraFieldOfView (radians), kept up as the
    /// camera moves and reset when the frame loses it (gui.rs `vf_camera`).
    #[test]
    fn server_viewport_frame_cameras_arrive_as_the_frames_view() {
        let (s, c, mut map) = pair();
        s.lua.load(r#"
            local gui = Instance.new("ScreenGui")
            gui.Name = "Gui"
            local vf = Instance.new("ViewportFrame")
            vf.Name = "View"
            local cam = Instance.new("Camera")
            cam.CFrame = CFrame.new(1, 2, 3)
            cam.FieldOfView = 30
            cam.Parent = vf
            vf.CurrentCamera = cam
            vf.Parent = gui
            gui.Parent = game:GetService("ReplicatedStorage")
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        let view = |c: &Runtime| {
            let w = c.world_mut().unwrap();
            let d = w.d();
            let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();
            // (find_child goes by class)
            let v = d.find_child(d.find_child(rs, "ScreenGui").unwrap(), "ViewportFrame").unwrap();
            let pos = match d.prop(v, "CameraCFrame") {
                Some(Variant::CFrame(cf)) => [cf.position.x, cf.position.y, cf.position.z],
                other => panic!("{other:?}"),
            };
            let fov = match d.prop(v, "CameraFieldOfView") {
                Some(Variant::Float32(f)) => f.to_degrees().round(),
                other => panic!("{other:?}"),
            };
            (pos, fov)
        };
        assert_eq!(view(&c), ([1.0, 2.0, 3.0], 30.0));
        s.lua.load(r#"
            local cam = game:GetService("ReplicatedStorage").Gui.View.Camera
            cam.CFrame = CFrame.new(4, 5, 6)
            cam.FieldOfView = 50
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        assert_eq!(view(&c), ([4.0, 5.0, 6.0], 50.0));
        s.lua.load(r#"game:GetService("ReplicatedStorage").Gui.View.CurrentCamera = nil"#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        assert_eq!(view(&c), ([0.0, 0.0, 0.0], 70.0));
    }

    /// A Camera the client makes stays on the client (client changes never
    /// replicate up) [user report].
    #[test]
    fn client_cameras_stay_on_the_client() {
        let (s, c, mut map) = pair();
        c.lua.load(r#"
            local cam = Instance.new("Camera")
            cam.Name = "Local"
            local p = Instance.new("Part")
            p.Name = "LocalPart"
            p.Parent = cam
            cam.Parent = workspace
        "#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        assert_eq!(camera_paths(&c, "Local"), "Local.LocalPart,Workspace.Local");
        assert_eq!(camera_paths(&s, "Local"), "");
    }

    /// Multi-client replication: PlayerGui, Backpack, StarterGear and
    /// PlayerScripts replicate ONLY to their owning Player, while the Player
    /// itself, its leaderstats, and a Tool equipped into Workspace replicate
    /// to every client (and unequipping back to Backpack removes it from other
    /// clients).
    #[test]
    fn player_private_containers_do_not_replicate_to_other_clients() {
        let mut sdoc = Document::new_place();
        sdoc.ensure_services();
        let root = sdoc.dom.root_ref();
        let players = sdoc.find_child(root, "Players").unwrap();
        let ws = sdoc.workspace().unwrap();

        let (cdoc1, mut map1) = initial_client(&sdoc, "c1".into());
        let (cdoc2, mut map2) = initial_client(&sdoc, "c2".into());

        let s = Runtime::new().unwrap();
        let mut sw0 = World::new(sdoc, crate::runtime::RunMode::Play);
        sw0.side = crate::runtime::Side::Server;
        sw0.has_peer = true;
        s.enter(sw0);
        s.bind_globals().unwrap();

        let c1 = Runtime::new().unwrap();
        let mut cw1 = World::new(cdoc1, crate::runtime::RunMode::Play);
        cw1.side = crate::runtime::Side::Client;
        cw1.has_peer = true;
        c1.enter(cw1);
        c1.bind_globals().unwrap();

        let c2 = Runtime::new().unwrap();
        let mut cw2 = World::new(cdoc2, crate::runtime::RunMode::Play);
        cw2.side = crate::runtime::Side::Client;
        cw2.has_peer = true;
        c2.enter(cw2);
        c2.bind_globals().unwrap();

        let (p1, p2, tool, p1_bp, char1) = {
            let mut sw = s.world_mut().unwrap();
            let d = sw.dm();
            let p1 = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Player1"));
            let p1_gui = d.dom.insert(p1, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
            d.dom.insert(p1_gui, InstanceBuilder::new("ScreenGui").with_name("SecretHud1"));
            let p1_bp = d.dom.insert(p1, InstanceBuilder::new("Backpack").with_name("Backpack"));
            let tool = d.dom.insert(p1_bp, InstanceBuilder::new("Tool").with_name("Sword"));
            d.dom.insert(p1, InstanceBuilder::new("StarterGear").with_name("StarterGear"));
            let p1_stats = d.dom.insert(p1, InstanceBuilder::new("Folder").with_name("leaderstats"));
            d.dom.insert(p1_stats, InstanceBuilder::new("IntValue").with_name("Score"));

            let p2 = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Player2"));
            let p2_gui = d.dom.insert(p2, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
            d.dom.insert(p2_gui, InstanceBuilder::new("ScreenGui").with_name("SecretHud2"));
            d.dom.insert(p2, InstanceBuilder::new("Backpack").with_name("Backpack"));

            let char1 = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Player1"));
            sw.record(RepOp::Parent(p1));
            sw.record(RepOp::Parent(p2));
            sw.record(RepOp::Parent(char1));
            (p1, p2, tool, p1_bp, char1)
        };
        map1.for_player = Some(p1);
        map2.for_player = Some(p2);

        // Fan out ops to both clients.
        let ops = {
            let mut sw = s.world_mut().unwrap();
            std::mem::take(&mut sw.rep)
        };
        {
            let sw = s.world_mut().unwrap();
            apply(sw.d(), &c1, &mut map1, ops.clone());
            apply(sw.d(), &c2, &mut map2, ops);
        }
        c1.dispatch();
        c2.dispatch();

        let check = |rt: &Runtime| -> String {
            rt.lua.load(r#"
                local ps = game:GetService("Players")
                local p1, p2 = ps:FindFirstChild("Player1"), ps:FindFirstChild("Player2")
                local c1 = workspace:FindFirstChild("Player1")
                return table.concat({
                    tostring(p1 ~= nil),
                    tostring(p2 ~= nil),
                    tostring(p1 and p1:FindFirstChild("PlayerGui") ~= nil),
                    tostring(p1 and p1:FindFirstChild("Backpack") ~= nil),
                    tostring(p1 and p1:FindFirstChild("StarterGear") ~= nil),
                    tostring(p1 and p1:FindFirstChild("leaderstats") ~= nil),
                    tostring(p2 and p2:FindFirstChild("PlayerGui") ~= nil),
                    tostring(p2 and p2:FindFirstChild("Backpack") ~= nil),
                    tostring(c1 and c1:FindFirstChild("Sword") ~= nil),
                }, "|")
            "#).eval().unwrap()
        };

        // Client 1 sees its own PlayerGui, both Players and their Backpack/StarterGear/leaderstats,
        // NOT Player2's PlayerGui, and Sword is still in Backpack (not in Workspace.Player1).
        assert_eq!(check(&c1), "true|true|true|true|true|true|false|true|false");
        // Client 2 sees its own PlayerGui, both Players and their Backpack/StarterGear/leaderstats,
        // NOT Player1's PlayerGui!
        assert_eq!(check(&c2), "true|true|false|true|true|true|true|true|false");

        // Equip Sword (move from Player1.Backpack -> Workspace.Player1): now BOTH clients see it in Workspace.Player1!
        {
            let mut sw = s.world_mut().unwrap();
            sw.dm().dom.transfer_within(tool, char1);
            sw.record(RepOp::Parent(tool));
        }
        let ops = std::mem::take(&mut s.world_mut().unwrap().rep);
        {
            let sw = s.world_mut().unwrap();
            apply(sw.d(), &c1, &mut map1, ops.clone());
            apply(sw.d(), &c2, &mut map2, ops);
        }
        assert_eq!(check(&c1), "true|true|true|true|true|true|false|true|true");
        assert_eq!(check(&c2), "true|true|false|true|true|true|true|true|true");

        // Unequip Sword (move back to Player1.Backpack): leaves Workspace.Player1 on both clients.
        {
            let mut sw = s.world_mut().unwrap();
            sw.dm().dom.transfer_within(tool, p1_bp);
            sw.record(RepOp::Parent(tool));
        }
        let ops = std::mem::take(&mut s.world_mut().unwrap().rep);
        {
            let sw = s.world_mut().unwrap();
            apply(sw.d(), &c1, &mut map1, ops.clone());
            apply(sw.d(), &c2, &mut map2, ops);
        }
        assert_eq!(check(&c1), "true|true|true|true|true|true|false|true|false");
        assert_eq!(check(&c2), "true|true|false|true|true|true|true|true|false");
        assert!(map2.s2c.contains_key(&tool));
        assert!(map1.s2c.contains_key(&tool));
    }

    /// Simulated one-way lag (`--rtt MS`) holds both server→client replication
    /// and remotes in both directions until `sim_time` reaches `deliver_at`,
    /// preserving replication-before-remote ordering.
    #[test]
    fn simulated_rtt_delays_replication_and_remotes_in_order() {
        let (s, c, mut map) = pair();
        // 100 ms RTT = 50 ms one-way lag = 3 frames at 60 Hz.
        map.set_one_way_lag(0.05);
        s.lua.load(r#"
            local rs = game:GetService("ReplicatedStorage")
            rs:SetAttribute("PingCheck", 42)
        "#).exec().unwrap();
        let dummy_remote = RemoteMsg {
            inst: Ref::none(),
            kind: crate::runtime::RemoteKind::Event,
            args: Vec::new(),
            target: None,
        };

        // Frame 0: enqueue replication + s2c remote + c2s remote; none arrive yet.
        sync(&s, &c, &mut map, true);
        assert!(map.gate_remotes(vec![dummy_remote.clone()]).is_empty());
        assert!(map.gate_client_remotes(vec![dummy_remote]).is_empty());
        let before: Option<i64> = c.lua.load(r#"return game:GetService("ReplicatedStorage"):GetAttribute("PingCheck")"#).eval().unwrap();
        assert_eq!(before, None);

        // Advance 2 frames (33.3 ms < 50 ms): still held.
        for _ in 0..2 {
            map.begin_frame(1.0 / 60.0);
            sync(&s, &c, &mut map, true);
            assert!(map.gate_remotes(vec![]).is_empty());
            assert!(map.gate_client_remotes(vec![]).is_empty());
        }
        let mid: Option<i64> = c.lua.load(r#"return game:GetService("ReplicatedStorage"):GetAttribute("PingCheck")"#).eval().unwrap();
        assert_eq!(mid, None);

        // Frame 3 (50.0 ms >= 50 ms): replication lands first, then remotes release.
        map.begin_frame(1.0 / 60.0);
        sync(&s, &c, &mut map, true);
        let after: Option<i64> = c.lua.load(r#"return game:GetService("ReplicatedStorage"):GetAttribute("PingCheck")"#).eval().unwrap();
        assert_eq!(after, Some(42));
        assert_eq!(map.gate_remotes(vec![]).len(), 1);
        assert_eq!(map.gate_client_remotes(vec![]).len(), 1);
    }

    /// Asymmetric inbound/outbound lag (`set_network_lag(s2c, c2s)`) delays each
    /// direction independently, and `UnreliableRemoteEvent` obeys `s2c_lag`
    /// without stalling behind a reliable replication barrier.
    #[test]
    fn asymmetric_lag_and_unreliable_remote_bypass_reliable_barrier() {
        let (s, c, mut map) = pair();
        // 20 ms server→client (2 frames at 60 Hz), 60 ms client→server (4 frames).
        map.set_network_lag(0.02, 0.06);
        assert!((map.one_way_lag() - 0.04).abs() < 1e-9);

        let reliable = RemoteMsg {
            inst: Ref::none(),
            target: None,
            kind: crate::runtime::RemoteKind::Event,
            args: Vec::new(),
        };
        let unreliable = RemoteMsg {
            inst: Ref::none(),
            target: None,
            kind: crate::runtime::RemoteKind::UnreliableEvent,
            args: Vec::new(),
        };

        // Enqueue a replication op that will be held (un-drained) plus both remotes.
        s.lua.load(r#"game:GetService("ReplicatedStorage"):SetAttribute("Barrier", 1)"#).exec().unwrap();
        let o = ops(&s);
        map.enqueue(o);
        assert!(map.gate_remotes(vec![reliable.clone(), unreliable]).is_empty());
        assert!(map.gate_client_remotes(vec![reliable]).is_empty());

        // Advance 2 frames (33.3 ms >= 20 ms s2c, < 60 ms c2s) WITHOUT draining replication:
        // - Unreliable remote releases immediately (not blocked by reliable replication queue).
        // - Reliable s2c remote stays held behind the undrained replication op.
        // - c2s remote stays held until 60 ms.
        map.begin_frame(1.0 / 60.0);
        map.begin_frame(1.0 / 60.0);
        let released_s2c = map.gate_remotes(vec![]);
        assert_eq!(released_s2c.len(), 1);
        assert!(matches!(released_s2c[0].kind, crate::runtime::RemoteKind::UnreliableEvent));
        assert!(map.gate_client_remotes(vec![]).is_empty());

        // Draining replication now releases the reliable s2c remote; c2s still waits.
        sync(&s, &c, &mut map, true);
        let released_reliable = map.gate_remotes(vec![]);
        assert_eq!(released_reliable.len(), 1);
        assert!(matches!(released_reliable[0].kind, crate::runtime::RemoteKind::Event));
        assert!(map.gate_client_remotes(vec![]).is_empty());

        // Advance 2 more frames (66.7 ms >= 60 ms c2s): c2s remote releases.
        map.begin_frame(1.0 / 60.0);
        map.begin_frame(1.0 / 60.0);
        assert_eq!(map.gate_client_remotes(vec![]).len(), 1);
    }

    /// A legacy union whose MeshData is a `CSGK…` key finds its mesh on the
    /// client: CSGDictionaryService's entries replicate [verified: Studio
    /// 0.750, a Folder put in the server's CSGDictionaryService reached the
    /// client's].
    #[test]
    fn a_legacy_union_resolves_its_csg_dictionary_mesh_on_the_client() {
        const KEY: &str = "CSGK62b5db54ca4f52fce1ca958f91edfb5c";
        // A 1-triangle SolidMesh (version 0), as in rustudio-core's
        // union_mesh_ignores_orphan_csgk_key_and_resolves_csg_dictionary.
        let mut blob = Vec::new();
        blob.extend_from_slice(b"SolidMesh");
        blob.extend_from_slice(&0u32.to_le_bytes());
        blob.extend_from_slice(&3u64.to_le_bytes());
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for x in p {
                blob.extend_from_slice(&x.to_le_bytes());
            }
        }
        for n in [0u64, 0, 0, 3] {
            blob.extend_from_slice(&n.to_le_bytes());
        }
        blob.extend_from_slice(&[0u8, 1, 1]);
        for _ in 0..3 {
            blob.extend_from_slice(&0u64.to_le_bytes());
        }
        let mut sd = Document::new_place();
        let root = sd.dom.root_ref();
        let dict = sd
            .find_child(root, "CSGDictionaryService")
            .unwrap_or_else(|| sd.dom.insert(root, InstanceBuilder::new("CSGDictionaryService").with_name("CSGDictionaryService")));
        sd.dom.insert(
            dict,
            InstanceBuilder::new("BinaryStringValue")
                .with_name(KEY)
                .with_property("Value", rbx_dom_weak::types::BinaryString::from(blob)),
        );
        let ws = sd.workspace().unwrap();
        let u = sd.dom.insert(
            ws,
            InstanceBuilder::new("UnionOperation")
                .with_name("LegacyUnion")
                .with_property("MeshData", rbx_dom_weak::types::BinaryString::from(KEY.as_bytes().to_vec())),
        );
        sd.mark_tree(dict);
        sd.mark_tree(u);
        assert!(rustudio_core::mesh::union_mesh(&sd, u).is_some(), "server");
        let (cd, map) = initial_client(&sd, "c".into());
        assert!(rustudio_core::mesh::union_mesh(&cd, map.s2c[&u]).is_some(), "client");
    }

    /// A replicated property change counts toward Stats.DataSendKbps (as
    /// before #147): a 1 MB string sends its instance and property ids (6
    /// bytes) and the string (1 000 000 + 2).
    #[test]
    fn a_replicated_property_change_counts_toward_data_send_kbps() {
        use crate::runtime::domains::services::perf;
        let (s, c, mut map) = pair();
        s.lua.load(r#"local v = Instance.new("StringValue") v.Name = "Big" v.Parent = workspace"#).exec().unwrap();
        sync(&s, &c, &mut map, false);
        s.lua.load("workspace.Big.Value = string.rep('x', 1000000)").exec().unwrap();
        let before = perf::thread_bytes(true, false);
        sync(&s, &c, &mut map, false);
        assert_eq!(c.lua.load("return #workspace.Big.Value").eval::<i64>().unwrap(), 1_000_000);
        assert_eq!(perf::thread_bytes(true, false) - before, 1_000_008);
    }

    /// Live simulation ops (`RepOp::Moved`, property writes, and reliable
    /// `RemoteEvent`s) must deliver on tick 1 without head-of-line blocking
    /// behind thousands of queued Workspace streaming arrivals.
    #[test]
    fn live_moves_and_remotes_bypass_queued_streaming_arrivals() {
        let (s, c, mut map, player) = streaming_probe("default");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0, 55, 0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);

        // Seed 5,000 Workspace parts inside StreamingTargetRadius=1024 (beyond MinRadius=64).
        let (hrp, remote) = {
            let mut sw = s.world_mut().unwrap();
            let ws = sw.d().workspace().unwrap();
            sw.dm().set_prop_live(ws, ustr("StreamingTargetRadius"), Variant::Int32(1024));
            sw.record(RepOp::Prop(ws, "StreamingTargetRadius".into()));
            let rs = sw.d().find_child(sw.d().dom.root_ref(), "ReplicatedStorage").unwrap();
            let remote = sw.dm().dom.insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Ping"));
            sw.dm().mark_tree(remote);
            sw.record(RepOp::Parent(remote));
            let hrp = sw.d().find_named(ws, "HumanoidRootPart").unwrap();
            let mut created_parts = Vec::with_capacity(5000);
            for i in 0..5000 {
                let x = 256.0 + (i % 50) as f32 * 8.0;
                let z = (i / 50) as f32 * 4.0;
                let p = sw.dm().dom.insert(
                    ws,
                    InstanceBuilder::new("Part")
                        .with_name(format!("Track{i}"))
                        .with_property("Anchored", true)
                        .with_property(
                            "CFrame",
                            Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                                rbx_dom_weak::types::Vector3::new(x, 0.0, z),
                                rbx_dom_weak::types::CFrame::identity().orientation,
                            )),
                        ),
                );
                created_parts.push(p);
            }
            for p in created_parts {
                sw.record(RepOp::Parent(p));
            }
            (hrp, remote)
        };
        // Replicate the RemoteEvent + register the 5,000 parts in StreamingIndex,
        // leaving them queued in `stream_queue` by budgeting to 1 ms.
        c.world_mut().unwrap().realtime = true;
        c.world_mut().unwrap().time = 0.6;
        map.begin_frame(1.0 / 60.0);
        map.frame_budget = Some(Duration::from_millis(1));
        {
            let sw = s.world_mut().unwrap();
            let mut initial_ops = vec![RepOp::Parent(remote)];
            update_streaming(sw.d(), &c, &mut map, player, None, &mut initial_ops, Vec::new());
            apply_budgeted(sw.d(), &c, &mut map, initial_ops);
            finish_streaming(sw.d(), &c, &mut map);
        }
        // Enqueue the 5,000 parts directly into the streaming index & stream_queue.
        {
            let mut changes = ops(&s);
            let sw = s.world_mut().unwrap();
            let mut parent_only = Vec::new();
            std::mem::swap(&mut changes, &mut parent_only);
            // Index the new parts in StreamingIndex without pushing them as live ops.
            map.streaming.as_mut().unwrap().changed(sw.d(), &parent_only);
            c.world_mut().unwrap().time = 0.8;
            map.begin_frame(1.0 / 60.0);
            map.frame_budget = Some(Duration::from_micros(500));
            let mut empty = Vec::new();
            update_streaming(sw.d(), &c, &mut map, player, None, &mut empty, Vec::new());
            apply_budgeted(sw.d(), &c, &mut map, empty);
            finish_streaming(sw.d(), &c, &mut map);
        }
        assert!(
            map.stream_backlog() > 1000,
            "expected >1000 streaming arrivals queued, got {}",
            map.stream_backlog()
        );

        // Next tick: move the character (`RepOp::Moved`) AND send a reliable RemoteEvent.
        // Both must reach the client on tick 1 even though >1000 streaming arrivals remain queued!
        let new_cf = rbx_dom_weak::types::CFrame::new(
            rbx_dom_weak::types::Vector3::new(12.0, 55.0, 0.0),
            rbx_dom_weak::types::CFrame::identity().orientation,
        );
        {
            let mut sw = s.world_mut().unwrap();
            sw.dm().set_prop_live(hrp, ustr("CFrame"), Variant::CFrame(new_cf));
        }
        c.world_mut().unwrap().time = 0.82;
        map.begin_frame(1.0 / 60.0);
        map.frame_budget = Some(Duration::from_micros(500));
        {
            let sw = s.world_mut().unwrap();
            let mut live = vec![RepOp::Moved(hrp)];
            update_streaming(sw.d(), &c, &mut map, player, None, &mut live, Vec::new());
            apply_budgeted(sw.d(), &c, &mut map, live);
            finish_streaming(sw.d(), &c, &mut map);
        }
        let gated = map.gate_remotes(vec![RemoteMsg {
            inst: remote,
            target: Some(player),
            kind: crate::runtime::RemoteKind::Event,
            args: Vec::new(),
        }]);
        assert_eq!(gated.len(), 1, "reliable RemoteEvent must not stall behind streaming backlog");
        assert_eq!(map.live_backlog(), 0, "live RepOp::Moved must drain on tick 1");
        assert!(map.stream_backlog() > 500, "background streaming arrivals remain budgeted");
        let client_x = c
            .lua
            .load("return workspace.Character.HumanoidRootPart.Position.X")
            .eval::<f64>()
            .unwrap();
        assert!((client_x - 12.0).abs() < 0.05, "character move must apply on tick 1, got x={client_x}");
    }

    /// When `GameplayPaused` triggers after jumping into a new cell while
    /// thousands of stale `StreamingTargetRadius` arrivals sit in `stream_queue`,
    /// promoting `StreamingMinRadius` parts to `stream_urgent` clears
    /// `GameplayPaused` immediately without draining stale target-radius parts first.
    #[test]
    fn min_radius_promotion_clears_gameplay_paused_ahead_of_stale_target_radius() {
        let (s, c, mut map, player) = streaming_probe("opportunistic");
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(0, 55, 0)").exec().unwrap();
        stream_at(&s, &c, &mut map, player, 0.1);
        stream_at(&s, &c, &mut map, player, 0.4);
        assert!(!map.gameplay_paused());

        // Populate 3,000 distant target-radius parts around x=256..556 (inside TargetRadius=1024,
        // beyond MinRadius=64) and one min-radius part at x=768 (`Ring768`).
        let mut stale_parts = Vec::with_capacity(3000);
        {
            let mut sw = s.world_mut().unwrap();
            let ws = sw.d().workspace().unwrap();
            sw.dm().set_prop_live(ws, ustr("StreamingTargetRadius"), Variant::Int32(1024));
            stale_parts.push(RepOp::Prop(ws, "StreamingTargetRadius".into()));
            for i in 0..3000 {
                let x = 256.0 + (i % 30) as f32 * 10.0;
                let z = (i / 30) as f32 * 4.0;
                let p = sw.dm().dom.insert(
                    ws,
                    InstanceBuilder::new("Part")
                        .with_name(format!("Stale{i}"))
                        .with_property("Anchored", true)
                        .with_property(
                            "CFrame",
                            Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                                rbx_dom_weak::types::Vector3::new(x, 0.0, z),
                                rbx_dom_weak::types::CFrame::identity().orientation,
                            )),
                        ),
                );
                stale_parts.push(RepOp::Parent(p));
            }
            map.streaming.as_mut().unwrap().changed(sw.d(), &stale_parts);
        }
        // Step at x=0 with tiny budget so the 3,000 stale parts (and Ring768!) pile into `stream_queue`.
        c.world_mut().unwrap().realtime = true;
        c.world_mut().unwrap().time = 0.6;
        map.begin_frame(1.0 / 60.0);
        map.frame_budget = Some(Duration::from_micros(200));
        {
            let sw = s.world_mut().unwrap();
            let mut empty = Vec::new();
            update_streaming(sw.d(), &c, &mut map, player, None, &mut empty, Vec::new());
            apply_budgeted(sw.d(), &c, &mut map, empty);
            finish_streaming(sw.d(), &c, &mut map);
        }
        assert!(map.stream_backlog() > 2000, "expected >2000 stale parts queued");

        // Jump the character to x=768 where `Ring768` is in `StreamingMinRadius`.
        s.lua.load("workspace.Character.HumanoidRootPart.Position = Vector3.new(768, 55, 0)").exec().unwrap();
        let live_ops = ops(&s);
        c.world_mut().unwrap().time = 0.8;
        map.begin_frame(1.0 / 60.0);
        map.frame_budget = None; // Use normal desktop streaming limits (urgent=6ms, bg=3.5ms).
        {
            let sw = s.world_mut().unwrap();
            let mut live = live_ops;
            update_streaming(sw.d(), &c, &mut map, player, None, &mut live, Vec::new());
            apply_budgeted(sw.d(), &c, &mut map, live);
            finish_streaming(sw.d(), &c, &mut map);
        }
        assert!(
            !map.gameplay_paused(),
            "GameplayPaused must clear immediately on the tick min-radius parts are promoted"
        );
        c.lua.load("assert(workspace:FindFirstChild('Ring768') and not game.Players.Tester.GameplayPaused)").exec().unwrap();
        assert!(
            map.stream_backlog() > 500,
            "stale target-radius parts should still remain budgeted in stream_queue (got {})",
            map.stream_backlog()
        );
    }
}
