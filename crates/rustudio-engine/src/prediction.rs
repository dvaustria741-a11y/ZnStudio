//! `RunService:GetPredictionStatus` / `SetPredictionMode` / `IsResimulating`
//! and AuroraService client-prediction snapshot history, misprediction
//! comparison, and rollback reporting under Server Authority.
//!
//! Verified 1:1 from observed Studio behaviour:
//! - `RunService::setPredictionMode`: server warning,
//!   `AuthorityMode != Server` warning, predictable class check
//!   (`{FullName} cannot be predicted because it is of type {ClassName}.`),
//! and assembly/mechanism propagation.
//! - `RunService::getPredictionStatus`: per-instance status.
//! - `AuroraService` physics tolerance compare:
//!   `tol = 0.1` studs, `dt = 1/60` s, `|dp|² > tol²`, `|dv|² > (tol/dt)²`,
//!   `|dw|² > (tol/(2*dt))²`, rotation `|a-b| > (|a|+1)*tol*0.5`.
//! - `AuroraService` misprediction report (,
//! ): `{ Instance, Properties, Attributes }` and
//!   `{ ResimulationTime }`.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::sync::LazyLock;

use glam::{Mat3, Quat, Vec3};
use rbx_dom_weak::types::{Attributes, CFrame, Matrix3, Ref, Variant, Vector3};
use rbx_dom_weak::{ustr, Instance, Ustr};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::{doc, mech};

use crate::runtime::domains::world::part::with_graph;
use crate::runtime::{world, Side, World};
use rustudio_core::log::Level;

/// Enum.PredictionStatus values.
pub const AUTHORITATIVE: u32 = 0;
pub const PREDICTED: u32 = 1;
pub const NONE: u32 = 2;

/// Studio exact warning strings.
pub const WARN_SERVER: &str = "RunService:setPredictionMode() should not be called on the server.";
pub const WARN_NOT_SA: &str = "Workspace.AuthorityMode must be set to Server to enable prediction.";

/// Physics kinematics snapshot for one predicted `BasePart`.
#[derive(Clone, Debug)]
pub struct PartPhysicsState {
    pub pos: Vec3,
    pub rot: Mat3,
    pub lin_vel: Vec3,
    pub ang_vel: Vec3,
}

impl PartPhysicsState {
    pub fn cframe(&self) -> CFrame {
        let cols = self.rot.to_cols_array_2d();
        CFrame::new(
            Vector3::new(self.pos.x, self.pos.y, self.pos.z),
            Matrix3::new(
                Vector3::new(cols[0][0], cols[1][0], cols[2][0]),
                Vector3::new(cols[0][1], cols[1][1], cols[2][1]),
                Vector3::new(cols[0][2], cols[1][2], cols[2][2]),
            ),
        )
    }

    pub fn from_cframe_vel(cf: &CFrame, lin_vel: Vec3, ang_vel: Vec3) -> Self {
        let pos = Vec3::new(cf.position.x, cf.position.y, cf.position.z);
        let o = &cf.orientation;
        let rot = Mat3::from_cols(
            Vec3::new(o.x.x, o.y.x, o.z.x),
            Vec3::new(o.x.y, o.y.y, o.z.y),
            Vec3::new(o.x.z, o.y.z, o.z.z),
        );
        Self { pos, rot, lin_vel, ang_vel }
    }
}

/// Captured predicted state of one instance at a simulation frame.
#[derive(Clone, Debug)]
pub struct InstanceSnapshot {
    pub class: Ustr,
    pub props: FxHashMap<Ustr, Variant>,
    pub attrs: Attributes,
    pub physics: Option<PartPhysicsState>,
}

/// Captured predicted state of all predicted client instances at `frame`.
#[derive(Clone, Debug)]
pub struct FrameSnapshot {
    pub frame: u64,
    pub instances: FxHashMap<Ref, InstanceSnapshot>,
    pub(crate) animation: Vec<crate::runtime::domains::anim::anim_tracks::TrackClock>,
}

/// Predicted vs Authoritative value for a single property or attribute.
#[derive(Clone, Debug)]
pub struct FieldDiff {
    pub predicted: Option<Variant>,
    pub authoritative: Option<Variant>,
}

/// One instance's entry in `RunService.Misprediction`'s second argument
/// (: `{ Instance, Properties, Attributes }`).
#[derive(Clone, Debug)]
pub struct InstanceMisprediction {
    pub inst: Ref,
    pub properties: Vec<(Ustr, FieldDiff)>,
    pub attributes: Vec<(String, FieldDiff)>,
}

/// Incremental journal-backed cache of unanchored `BasePart`s under Workspace,
/// avoiding O(total_parts) Workspace walks every 60 Hz simulation frame on
/// large places (where 99%+ of parts are anchored static geometry).
#[derive(Default, Debug)]
struct UnanchoredCache {
    doc_id: u64,
    pos: Option<u64>,
    parts: FxHashSet<Ref>,
}

impl UnanchoredCache {
    fn sync(&mut self, d: &doc::Document) {
        let Some(ws) = d.workspace() else {
            self.parts.clear();
            self.doc_id = d.id;
            self.pos = Some(d.journal_end());
            return;
        };
        let anchored_key = ustr("Anchored");
        let is_unanchored_part = |r: Ref| -> bool {
            d.dom.get_by_ref(r).is_some_and(|i| {
                doc::is_a(i.class.as_str(), "BasePart")
                    && !matches!(i.properties.get(&anchored_key), Some(Variant::Bool(true)))
            })
        };
        if self.doc_id == d.id {
            if let Some(pos) = self.pos {
                if let Some(marks) = d.marks_since(pos) {
                    let mut prune_dead = false;
                    for m in marks {
                        match *m {
                            doc::Mark::Prop(r, prop) => {
                                if prop == anchored_key {
                                    if d.is_ancestor(ws, r) && is_unanchored_part(r) {
                                        self.parts.insert(r);
                                    } else {
                                        self.parts.remove(&r);
                                    }
                                }
                            }
                            doc::Mark::Tree(r) => {
                                if d.exists(r) && d.is_ancestor(ws, r) {
                                    for inst in d.dom.descendants_of(r) {
                                        let ir = inst.referent();
                                        if doc::is_a(inst.class.as_str(), "BasePart")
                                            && !matches!(
                                                inst.properties.get(&anchored_key),
                                                Some(Variant::Bool(true))
                                            )
                                        {
                                            self.parts.insert(ir);
                                        } else {
                                            self.parts.remove(&ir);
                                        }
                                    }
                                } else {
                                    self.parts.remove(&r);
                                    prune_dead = true;
                                }
                            }
                        }
                    }
                    if prune_dead {
                        self.parts.retain(|r| d.exists(*r) && d.is_ancestor(ws, *r));
                    }
                    self.pos = Some(d.journal_end());
                    return;
                }
            }
        }
        // Full rebuild once per session (or if journal wrapped).
        self.parts.clear();
        for inst in d.dom.descendants_of(ws) {
            let r = inst.referent();
            if r != ws
                && doc::is_a(inst.class.as_str(), "BasePart")
                && !matches!(inst.properties.get(&anchored_key), Some(Variant::Bool(true)))
            {
                self.parts.insert(r);
            }
        }
        self.doc_id = d.id;
        self.pos = Some(d.journal_end());
    }
}

/// What the client predicts (`World.predicted`).
#[derive(Default, Debug)]
pub struct Predicted {
    /// SetPredictionMode On / Off (Automatic takes an instance out of both).
    pub on: HashSet<Ref>,
    pub off: HashSet<Ref>,
    /// The local character's HumanoidRootPart (client ref) and the side's
    /// `World::time` when it spawned (Play sets it).
    pub character: Option<(Ref, f64)>,
    /// Instances this client's scripts made (never predicted on their own).
    pub client_made: HashSet<Ref>,
    /// `RunService:IsResimulating` (`AuroraService + 0x372`).
    pub is_resimulating: bool,
    /// Per-frame client predicted state snapshots for rollback comparison
    /// (ring-bounded to `mech::SA_HISTORY_FRAMES`).
    pub history: VecDeque<FrameSnapshot>,
    /// Incrementally maintained unanchored Workspace BasePart index.
    unanchored: RefCell<UnanchoredCache>,
}

impl Predicted {
    /// SetPredictionMode (Enum.PredictionMode Automatic 0, On 1, Off 2).
    pub fn set_mode(&mut self, r: Ref, mode: u32) {
        self.on.remove(&r);
        self.off.remove(&r);
        match mode {
            1 => {
                self.on.insert(r);
            }
            2 => {
                self.off.insert(r);
            }
            _ => {}
        }
    }

    /// Records a predicted frame snapshot, overwriting any previous snapshot
    /// for the same frame (e.g. during resimulation).
    pub fn push_snapshot(&mut self, snap: FrameSnapshot) {
        if let Some(pos) = self.history.iter().position(|s| s.frame == snap.frame) {
            self.history[pos] = snap;
            return;
        }
        // Keep history ordered by frame.
        if self.history.back().is_some_and(|b| b.frame > snap.frame) {
            self.history.retain(|s| s.frame < snap.frame);
        }
        self.history.push_back(snap);
        while self.history.len() > mech::SA_HISTORY_FRAMES {
            self.history.pop_front();
        }
    }

    /// Looks up the predicted snapshot recorded at `frame`.
    pub fn snapshot_at(&self, frame: u64) -> Option<&FrameSnapshot> {
        self.history.iter().rev().find(|s| s.frame == frame)
    }

    /// Drops snapshots strictly older than `frame` once confirmed by the server.
    pub fn prune_before(&mut self, frame: u64) {
        while self.history.front().is_some_and(|s| s.frame < frame) {
            self.history.pop_front();
        }
    }

    /// Drops snapshots at or after `frame` when rolling back.
    pub fn truncate_from(&mut self, frame: u64) {
        while self.history.back().is_some_and(|s| s.frame >= frame) {
            self.history.pop_back();
        }
    }
}

/// Whether `class` can have `SetPredictionMode(..., Enum.PredictionMode.On)`
/// called on it.
pub fn can_predict_class(class: &str) -> bool {
    if matches!(class, "Terrain" | "Camera" | "Workspace" | "WorldRoot") {
        return false;
    }
    if matches!(
        class,
        "Model" | "Folder" | "Configuration" | "Animator" | "Player" | "InputContext" | "InputBinding"
    ) {
        return true;
    }
    let Some(api) = rustudio_core::api::get() else {
        return doc::is_a(class, "BasePart") || doc::is_a(class, "Humanoid");
    };
    let mut cur = Some(class);
    let mut guard = 0;
    while let Some(c) = cur {
        let Some(info) = api.classes.get(c) else { break };
        if info.service {
            return false;
        }
        if info
            .members
            .values()
            .any(|m| m.kind == rustudio_core::api::Kind::Property && m.simulation_access)
        {
            return true;
        }
        cur = info.superclass.as_deref();
        guard += 1;
        if guard > 64 {
            break;
        }
    }
    false
}

/// Full dot-separated DataModel path of `r` for Studio's warning message.
fn full_name(d: &doc::Document, r: Ref) -> String {
    let root = d.dom.root_ref();
    let mut parts = Vec::new();
    let mut cur = r;
    let mut guard = 0;
    while let Some(i) = d.dom.get_by_ref(cur) {
        if cur == root {
            break;
        }
        parts.push(i.name.as_str());
        let p = i.parent();
        if p.is_none() || p == cur {
            break;
        }
        cur = p;
        guard += 1;
        if guard > 128 {
            break;
        }
    }
    parts.reverse();
    parts.join(".")
}

/// `RunService:SetPredictionMode(instance, mode)` (,
//).
pub fn set_prediction_mode(lua: &mlua::Lua, r: Ref, mode: u32) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if w.side == Side::Server {
        w.output.push((Level::Warn, WARN_SERVER.to_string()));
        return Ok(());
    }
    if !w.authority.server {
        w.output.push((Level::Warn, WARN_NOT_SA.to_string()));
        return Ok(());
    }
    let Some(class) = w.d().class_of(r) else {
        return Ok(());
    };
    if mode == 1 && !can_predict_class(class.as_str()) {
        let path = full_name(w.d(), r);
        w.output.push((
            Level::Warn,
            format!("{path} cannot be predicted because it is of type {class}."),
        ));
        return Ok(());
    }
    w.predicted.set_mode(r, mode);
    // Studio + : for a BasePart in Workspace, propagate
    // the prediction mode to the assembly's root part as well.
    if doc::is_a(class.as_str(), "BasePart") {
        let root_to_prop = {
            let d = w.d();
            let in_ws = d.workspace().is_some_and(|ws| d.is_ancestor(ws, r));
            if in_ws {
                let root = with_graph(d, |g| g.root(d, r));
                (root != r && root.is_some()).then_some(root)
            } else {
                None
            }
        };
        if let Some(root) = root_to_prop {
            w.predicted.set_mode(root, mode);
        }
    }
    Ok(())
}

/// The automatic prediction radius `t` seconds after the character spawned.
pub fn radius(t: f64) -> f32 {
    (t.max(0.0) as f32 * mech::SA_PREDICTION_RADIUS_GROWTH).min(mech::SA_PREDICTION_RADIUS_MAX)
}

/// `RunService:GetPredictionStatus(r)` on this side.
pub fn status(lua: &mlua::Lua, r: Ref) -> mlua::Result<u32> {
    let w = world(lua)?;
    if w.side == Side::Server {
        return Ok(AUTHORITATIVE);
    }
    if !w.authority.server {
        return Ok(NONE);
    }
    Ok(client_status(&w, r))
}

pub fn client_status(w: &World, r: Ref) -> u32 {
    let p = &w.predicted;
    if p.off.contains(&r) {
        return NONE;
    }
    if p.on.contains(&r) {
        return PREDICTED;
    }
    let d = w.d();
    let Some(class) = d.class_of(r) else { return NONE };
    let predicted = if doc::is_a(class.as_str(), "BasePart") {
        root_predicted(w, r)
    } else if class == "Model" {
        model_predicted(w, r)
    } else if class == "Humanoid" {
        let parent = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
        d.class_of(parent).is_some_and(|c| c == "Model") && model_predicted(w, parent)
    } else {
        false
    };
    if predicted { PREDICTED } else { NONE }
}

/// A Model whose direct child is the root part of a predicted assembly.
fn model_predicted(w: &World, m: Ref) -> bool {
    let d = w.d();
    let Some(i) = d.dom.get_by_ref(m) else { return false };
    i.children()
        .iter()
        .any(|c| d.class_of(*c).is_some_and(|k| doc::is_a(k.as_str(), "BasePart")) && root_predicted(w, *c))
}

/// Whether `r` is the root part of an assembly this client predicts.
fn root_predicted(w: &World, r: Ref) -> bool {
    let d = w.d();
    let p = &w.predicted;
    if p.off.contains(&r) || p.client_made.contains(&r) {
        return false;
    }
    // Fast-path: an Anchored part is always grounded (no graph lock needed).
    if matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true))) {
        return false;
    }
    let Some(ws) = d.workspace() else { return false };
    if !d.is_ancestor(ws, r) {
        return false;
    }
    let Some((hrp, spawned)) = p.character else { return false };
    let (is_root_ungrounded, has_on_member) = with_graph(d, |g| {
        let root = g.root(d, r);
        if root != r || g.grounded(d, r) {
            return (false, false);
        }
        if r == hrp || p.on.is_empty() {
            return (true, false);
        }
        let has_on = g.assembly(root).iter().any(|m| p.on.contains(m));
        (true, has_on)
    });
    if !is_root_ungrounded {
        return false;
    }
    if r == hrp || has_on_member {
        return true;
    }
    let pos = |x: Ref| match d.prop(x, "CFrame") {
        Some(Variant::CFrame(c)) => Some(Vec3::new(c.position.x, c.position.y, c.position.z)),
        _ => None,
    };
    let rad = radius(w.time - spawned);
    match (pos(r), pos(hrp)) {
        (Some(a), Some(b)) => a.distance_squared(b) <= rad * rad,
        _ => false,
    }
}

/// Enumerates all client instances currently predicted in `w` (explicitly set
/// `On`, plus the local character root/model/humanoid and automatically
/// predicted assemblies within the prediction radius). Uses the incremental
/// `UnanchoredCache` + single `with_graph` lock so large static maps pay O(1)
/// instead of scanning all Workspace descendants.
pub fn predicted_instances(w: &World) -> Vec<Ref> {
    if w.side != Side::Client || !w.authority.server {
        return Vec::new();
    }
    let d = w.d();
    let p = &w.predicted;
    let explicit = p.on.iter().copied().filter(|r| !p.off.contains(r) && d.exists(*r));
    let Some((hrp, spawned)) = p.character else {
        return explicit.collect();
    };
    // Until the final explicit union, a Model in this set has already
    // contributed its Humanoids. A model with N loose assembly roots
    // needs one child scan, even when explicitly predicted itself.
    let mut out: FxHashSet<Ref> = FxHashSet::default();
    let add_root_and_model = |r: Ref, out: &mut FxHashSet<Ref>| {
        out.insert(r);
        let Some(parent) = d.dom.get_by_ref(r).map(|i| i.parent()) else { return };
        let Some(model) = d.dom.get_by_ref(parent) else { return };
        if model.class != "Model" || p.off.contains(&parent) || !out.insert(parent) {
            return;
        }
        for &c in model.children() {
            if d.class_of(c).is_some_and(|k| k == "Humanoid") && !p.off.contains(&c) {
                out.insert(c);
            }
        }
    };
    if d.exists(hrp) && !p.off.contains(&hrp) && client_status(w, hrp) == PREDICTED {
        add_root_and_model(hrp, &mut out);
    }
    // Sync incremental unanchored-part index (O(changed marks), zero full-map scan).
    let mut cache = p.unanchored.borrow_mut();
    cache.sync(d);
    if !cache.parts.is_empty() {
        let cf_key = ustr("CFrame");
        let hrp_pos = match d.dom.get_by_ref(hrp).and_then(|i| i.properties.get(&cf_key)) {
            Some(Variant::CFrame(c)) => Some(Vec3::new(c.position.x, c.position.y, c.position.z)),
            _ => None,
        };
        let rad = radius(w.time - spawned);
        let rad_sq = rad * rad;
        // Standalone predicted values cannot belong to an assembly.
        let has_explicit_on = p.on.iter().any(|&r| {
            d.class_of(r).is_some_and(|class| doc::is_a(&class, "BasePart"))
        });
        // Pre-filter candidates by distance BEFORE touching the joint graph
        // (unless `p.on` has explicit overrides that might belong to a distant assembly).
        let candidates: Vec<Ref> = cache
            .parts
            .iter()
            .copied()
            .filter(|&r| {
                // Only the local character root already contributed its
                // Model and Humanoid. An explicit root (including one
                // propagated from a limb) still needs to contribute both.
                if r == hrp || p.off.contains(&r) || p.client_made.contains(&r) {
                    return false;
                }
                if has_explicit_on {
                    return true;
                }
                let Some(hp) = hrp_pos else { return false };
                match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&cf_key)) {
                    Some(Variant::CFrame(c)) => {
                        Vec3::new(c.position.x, c.position.y, c.position.z).distance_squared(hp) <= rad_sq
                    }
                    _ => false,
                }
            })
            .collect();
        drop(cache);
        if !candidates.is_empty() {
            let roots: Vec<Ref> = with_graph(d, |g| {
                let mut found = Vec::new();
                for r in candidates {
                    let root = g.root(d, r);
                    if root != r || g.grounded(d, r) {
                        continue;
                    }
                    // Without an explicit part override, the candidate
                    // already passed the radius test before taking the lock.
                    let within = !has_explicit_on
                        || hrp_pos.is_some_and(|hp| {
                            match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&cf_key)) {
                                Some(Variant::CFrame(c)) => {
                                    Vec3::new(c.position.x, c.position.y, c.position.z).distance_squared(hp) <= rad_sq
                                }
                                _ => false,
                            }
                        });
                    if within || p.on.contains(&r) || (has_explicit_on && g.assembly(root).iter().any(|m| p.on.contains(m))) {
                        found.push(r);
                    }
                }
                found
            });
            for r in roots {
                add_root_and_model(r, &mut out);
            }
        }
    }
    out.extend(explicit);
    out.into_iter().collect()
}

/// Read the simulation pose, never a render-only interpolation. A part
/// saved at its constructor transform need not have a CFrame entry.
pub fn part_cframe(d: &doc::Document, inst: &Instance) -> Option<CFrame> {
    if !doc::is_a(inst.class.as_str(), "BasePart") {
        return None;
    }
    let key = ustr("CFrame");
    match inst.properties.get(&key) {
        Some(Variant::CFrame(cf)) => Some(*cf),
        Some(_) => None,
        None => match d.prop_key(inst.referent(), key) {
            Some(Variant::CFrame(cf)) => Some(cf),
            None => Some(CFrame::identity()),
            _ => None,
        },
    }
}

/// Look up only SimulationAccess keys that the client actually materialized
/// and the server omitted. This preserves serialized aliases and constructor
/// defaults without walking a class's entire property set every frame.
/// A missing instance reference reads as nil even without a database default.
pub fn implicit_properties<'a>(
    pred: &'a InstanceSnapshot,
    server: &'a doc::Document,
    inst: &'a Instance,
) -> impl Iterator<Item = (Ustr, Variant)> + 'a {
    pred.props.iter().filter_map(move |(&key, value)| {
        if matches!(key.as_str(), "CFrame" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity")
            || inst.properties.contains_key(&key)
        {
            return None;
        }
        let effective = server.prop_key(inst.referent(), key).or_else(|| {
            matches!(value, Variant::Ref(_)).then(|| Variant::Ref(Ref::none()))
        })?;
        Some((key, effective))
    })
}

/// Captures a `FrameSnapshot` of all currently predicted client instances.
pub fn capture_snapshot(w: &World, frame: u64) -> FrameSnapshot {
    let refs = predicted_instances(w);
    let d = w.d();
    let attrs_key = ustr("Attributes");
    let mut instances = FxHashMap::with_capacity_and_hasher(refs.len(), Default::default());
    for r in refs {
        let Some(inst) = d.dom.get_by_ref(r) else { continue };
        let attrs = match inst.properties.get(&attrs_key) {
            Some(Variant::Attributes(a)) => a.clone(),
            _ => Attributes::new(),
        };
        let mut props = FxHashMap::default();
        for (k, v) in &inst.properties {
            if *k == attrs_key || k.as_str() == "Tags" {
                continue;
            }
            if is_predicted_prop(inst.class, *k) {
                props.insert(*k, v.clone());
            }
        }
        let physics = part_cframe(d, inst).map(|cf| {
            if !inst.properties.contains_key(&ustr("CFrame")) {
                props.insert(ustr("CFrame"), Variant::CFrame(cf));
            }
            let lin = w.velocities.get(&r).copied().unwrap_or(Vec3::ZERO);
            let ang = match inst.properties.get(&ustr("AssemblyAngularVelocity")) {
                Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
                _ => Vec3::ZERO,
            };
            PartPhysicsState::from_cframe_vel(&cf, lin, ang)
        });
        instances.insert(r, InstanceSnapshot { class: inst.class, props, attrs, physics });
    }
    FrameSnapshot { frame, instances, animation: Vec::new() }
}

/// Process-global cached map: `class -> set of SimulationAccess property Ustrs`
/// (computed once from `api-dump.json` so `is_predicted_prop` is O(1)).
static PREDICTED_PROPS: LazyLock<FxHashMap<Ustr, FxHashSet<Ustr>>> = LazyLock::new(|| {
    let mut map: FxHashMap<Ustr, FxHashSet<Ustr>> = FxHashMap::default();
    let Some(api) = rustudio_core::api::get() else {
        return map;
    };
    for cname in api.classes.keys() {
        let mut set = FxHashSet::default();
        let mut cur = Some(cname.as_str());
        let mut guard = 0;
        while let Some(c) = cur {
            let Some(info) = api.classes.get(c) else { break };
            for (mname, m) in &info.members {
                if m.kind == rustudio_core::api::Kind::Property && m.simulation_access {
                    set.insert(ustr(mname));
                }
            }
            cur = info.superclass.as_deref();
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        if !set.is_empty() {
            map.insert(ustr(cname), set);
        }
    }
    map
});

/// Whether `prop` on `class` is a predictable (`SimulationAccess`) property
/// tracked for rollback & misprediction comparison (O(1) cached lookup).
pub fn is_predicted_prop(class: Ustr, prop: Ustr) -> bool {
    if prop == ustr("CFrame")
        || prop == ustr("AssemblyLinearVelocity")
        || prop == ustr("AssemblyAngularVelocity")
        || prop == ustr("Anchored")
        || prop == ustr("Value")
    {
        return true;
    }
    PREDICTED_PROPS.get(&class).is_some_and(|s| s.contains(&prop))
}

/// Exact Studio physics misprediction tolerance check:
/// returns `true` if `a` and `b` match within Studio's Aurora tolerances.
pub fn physics_matches(a: &PartPhysicsState, b: &PartPhysicsState) -> bool {
    let tol = mech::SA_MISPREDICT_TOLERANCE;
    let dt_window = (1.0 / mech::STUDIO_PHYSICS_HZ) * (mech::SA_MISPREDICT_STEP_WINDOW as f32);
    if (a.pos - b.pos).length_squared() > tol * tol {
        return false;
    }
    let v_tol = tol / dt_window;
    if (a.lin_vel - b.lin_vel).length_squared() > v_tol * v_tol {
        return false;
    }
    let w_tol = tol / (2.0 * dt_window);
    if (a.ang_vel - b.ang_vel).length_squared() > w_tol * w_tol {
        return false;
    }
    // lines 38-53: quaternion component compare with (|a| + 1) * tol * 0.5
    let qa = Quat::from_mat3(&a.rot).normalize();
    let qb_raw = Quat::from_mat3(&b.rot).normalize();
    let qb = if qa.dot(qb_raw) < 0.0 { -qb_raw } else { qb_raw };
    for (fa, fb) in [(qa.x, qb.x), (qa.y, qb.y), (qa.z, qb.z), (qa.w, qb.w)] {
        if fa != fb {
            let bound = (fa.abs() + 1.0) * tol * mech::SA_MISPREDICT_ROT_SCALE;
            if (fa - fb).abs() > bound {
                return false;
            }
        }
    }
    true
}

/// Compares two `Variant` property/attribute values for misprediction.
pub fn variant_matches(a: &Variant, b: &Variant) -> bool {
    const EPS: f32 = 1e-4;
    const EPS64: f64 = 1e-6;
    match (a, b) {
        (Variant::Float32(x), Variant::Float32(y)) => (*x - *y).abs() <= EPS,
        (Variant::Float64(x), Variant::Float64(y)) => (*x - *y).abs() <= EPS64,
        (Variant::Vector3(x), Variant::Vector3(y)) => {
            (x.x - y.x).abs() <= EPS && (x.y - y.y).abs() <= EPS && (x.z - y.z).abs() <= EPS
        }
        (Variant::Vector2(x), Variant::Vector2(y)) => (x.x - y.x).abs() <= EPS && (x.y - y.y).abs() <= EPS,
        (Variant::CFrame(x), Variant::CFrame(y)) => {
            let pa = PartPhysicsState::from_cframe_vel(x, Vec3::ZERO, Vec3::ZERO);
            let pb = PartPhysicsState::from_cframe_vel(y, Vec3::ZERO, Vec3::ZERO);
            physics_matches(&pa, &pb)
        }
        _ => a == b,
    }
}

/// Compares one predicted instance's snapshot against the authoritative server
/// state (with server `Variant::Ref` values already remapped to client refs).
/// Returns `Some(InstanceMisprediction)` if any physics/property/attribute
/// diverged beyond Studio's tolerance.
pub fn diff_instance(
    inst: Ref,
    pred: &InstanceSnapshot,
    auth_props: &FxHashMap<Ustr, Variant>,
    auth_attrs: Option<&Attributes>,
    auth_physics: Option<&PartPhysicsState>,
) -> Option<InstanceMisprediction> {
    let mut properties = Vec::new();
    let mut attributes = Vec::new();

    // 1. BasePart kinematics check via exact tolerances.
    let cf_key = ustr("CFrame");
    let lv_key = ustr("AssemblyLinearVelocity");
    let av_key = ustr("AssemblyAngularVelocity");
    if let (Some(pp), Some(ap)) = (&pred.physics, auth_physics) {
        if !physics_matches(pp, ap) {
            let tol = mech::SA_MISPREDICT_TOLERANCE;
            let dt = (1.0 / mech::STUDIO_PHYSICS_HZ) * (mech::SA_MISPREDICT_STEP_WINDOW as f32);
            let pos_or_rot_diff = (pp.pos - ap.pos).length_squared() > tol * tol || {
                let qa = Quat::from_mat3(&pp.rot).normalize();
                let qb_raw = Quat::from_mat3(&ap.rot).normalize();
                let qb = if qa.dot(qb_raw) < 0.0 { -qb_raw } else { qb_raw };
                [(qa.x, qb.x), (qa.y, qb.y), (qa.z, qb.z), (qa.w, qb.w)]
                    .iter()
                    .any(|(fa, fb)| fa != fb && (fa - fb).abs() > (fa.abs() + 1.0) * tol * mech::SA_MISPREDICT_ROT_SCALE)
            };
            if pos_or_rot_diff {
                properties.push((
                    cf_key,
                    FieldDiff {
                        predicted: Some(Variant::CFrame(pp.cframe())),
                        authoritative: Some(Variant::CFrame(ap.cframe())),
                    },
                ));
            }
            let v_tol = tol / dt;
            if (pp.lin_vel - ap.lin_vel).length_squared() > v_tol * v_tol {
                properties.push((
                    lv_key,
                    FieldDiff {
                        predicted: Some(Variant::Vector3(Vector3::new(pp.lin_vel.x, pp.lin_vel.y, pp.lin_vel.z))),
                        authoritative: Some(Variant::Vector3(Vector3::new(ap.lin_vel.x, ap.lin_vel.y, ap.lin_vel.z))),
                    },
                ));
            }
            let w_tol = tol / (2.0 * dt);
            if (pp.ang_vel - ap.ang_vel).length_squared() > w_tol * w_tol {
                properties.push((
                    av_key,
                    FieldDiff {
                        predicted: Some(Variant::Vector3(Vector3::new(pp.ang_vel.x, pp.ang_vel.y, pp.ang_vel.z))),
                        authoritative: Some(Variant::Vector3(Vector3::new(ap.ang_vel.x, ap.ang_vel.y, ap.ang_vel.z))),
                    },
                ));
            }
        }
    }

    // 2. Other predicted SimulationAccess properties present on the server.
    for (k, av) in auth_props {
        if *k == cf_key || *k == lv_key || *k == av_key {
            continue;
        }
        if !is_predicted_prop(pred.class, *k) {
            continue;
        }
        let pv = pred.props.get(k);
        let matches = pv.is_some_and(|p| variant_matches(p, av));
        if !matches {
            properties.push((
                *k,
                FieldDiff {
                    predicted: pv.cloned(),
                    authoritative: Some(av.clone()),
                },
            ));
        }
    }

    // 3. Authoritative attributes set by the server (client-only attributes
    //    that the server never set are left alone per Studio 0.749).
    if let Some(aa) = auth_attrs {
        for (k, av) in aa.iter() {
            let pv = pred.attrs.get(k.as_str());
            let matches = pv.is_some_and(|p| variant_matches(p, av));
            if !matches {
                attributes.push((
                    k.clone(),
                    FieldDiff {
                        predicted: pv.cloned(),
                        authoritative: Some(av.clone()),
                    },
                ));
            }
        }
    }

    if properties.is_empty() && attributes.is_empty() {
        None
    } else {
        Some(InstanceMisprediction { inst, properties, attributes })
    }
}

/// Zero-allocation variant of `diff_instance` for the 0-latency live path:
/// compares directly against the server instance's `UstrMap<Variant>` and
/// remaps `Variant::Ref` on the fly without allocating an intermediate
/// `FxHashMap` or cloning `Variant`s unless an actual misprediction occurs.
pub fn diff_instance_live(
    inst: Ref,
    pred: &InstanceSnapshot,
    server: &doc::Document,
    server_inst: &Instance,
    s2c: &rustudio_core::RefMap,
    auth_attrs: Option<&Attributes>,
    auth_physics: Option<&PartPhysicsState>,
) -> Option<InstanceMisprediction> {
    let mut properties = Vec::new();
    let mut attributes = Vec::new();

    let cf_key = ustr("CFrame");
    let lv_key = ustr("AssemblyLinearVelocity");
    let av_key = ustr("AssemblyAngularVelocity");
    let attrs_key = ustr("Attributes");
    let tags_key = ustr("Tags");

    if let (Some(pp), Some(ap)) = (&pred.physics, auth_physics) {
        if !physics_matches(pp, ap) {
            let tol = mech::SA_MISPREDICT_TOLERANCE;
            let dt = (1.0 / mech::STUDIO_PHYSICS_HZ) * (mech::SA_MISPREDICT_STEP_WINDOW as f32);
            let pos_or_rot_diff = (pp.pos - ap.pos).length_squared() > tol * tol || {
                let qa = Quat::from_mat3(&pp.rot).normalize();
                let qb_raw = Quat::from_mat3(&ap.rot).normalize();
                let qb = if qa.dot(qb_raw) < 0.0 { -qb_raw } else { qb_raw };
                [(qa.x, qb.x), (qa.y, qb.y), (qa.z, qb.z), (qa.w, qb.w)]
                    .iter()
                    .any(|(fa, fb)| fa != fb && (fa - fb).abs() > (fa.abs() + 1.0) * tol * mech::SA_MISPREDICT_ROT_SCALE)
            };
            if pos_or_rot_diff {
                properties.push((
                    cf_key,
                    FieldDiff {
                        predicted: Some(Variant::CFrame(pp.cframe())),
                        authoritative: Some(Variant::CFrame(ap.cframe())),
                    },
                ));
            }
            let v_tol = tol / dt;
            if (pp.lin_vel - ap.lin_vel).length_squared() > v_tol * v_tol {
                properties.push((
                    lv_key,
                    FieldDiff {
                        predicted: Some(Variant::Vector3(Vector3::new(pp.lin_vel.x, pp.lin_vel.y, pp.lin_vel.z))),
                        authoritative: Some(Variant::Vector3(Vector3::new(ap.lin_vel.x, ap.lin_vel.y, ap.lin_vel.z))),
                    },
                ));
            }
            let w_tol = tol / (2.0 * dt);
            if (pp.ang_vel - ap.ang_vel).length_squared() > w_tol * w_tol {
                properties.push((
                    av_key,
                    FieldDiff {
                        predicted: Some(Variant::Vector3(Vector3::new(pp.ang_vel.x, pp.ang_vel.y, pp.ang_vel.z))),
                        authoritative: Some(Variant::Vector3(Vector3::new(ap.ang_vel.x, ap.ang_vel.y, ap.ang_vel.z))),
                    },
                ));
            }
        }
    }

    for (k, sv) in implicit_properties(pred, server, server_inst) {
        let av = match sv {
            Variant::Ref(sr) if sr.is_some() => Variant::Ref(s2c.get(&sr).copied().unwrap_or_else(Ref::none)),
            other => other,
        };
        let pv = &pred.props[&k];
        if !variant_matches(pv, &av) {
            properties.push((k, FieldDiff { predicted: Some(pv.clone()), authoritative: Some(av) }));
        }
    }
    for (k, sv) in &server_inst.properties {
        if *k == cf_key || *k == lv_key || *k == av_key || *k == attrs_key || *k == tags_key {
            continue;
        }
        if !is_predicted_prop(pred.class, *k) {
            continue;
        }
        let pv = pred.props.get(k);
        let matches = match (pv, sv) {
            (Some(Variant::Ref(pr)), Variant::Ref(sr)) => {
                let mapped = if sr.is_some() { s2c.get(sr).copied().unwrap_or_else(Ref::none) } else { Ref::none() };
                *pr == mapped
            }
            (Some(p), other) => variant_matches(p, other),
            (None, _) => false,
        };
        if !matches {
            let av = match sv {
                Variant::Ref(sr) if sr.is_some() => {
                    Variant::Ref(s2c.get(sr).copied().unwrap_or_else(Ref::none))
                }
                other => other.clone(),
            };
            properties.push((
                *k,
                FieldDiff {
                    predicted: pv.cloned(),
                    authoritative: Some(av),
                },
            ));
        }
    }

    if let Some(aa) = auth_attrs {
        for (k, av) in aa.iter() {
            let pv = pred.attrs.get(k.as_str());
            if !pv.is_some_and(|p| variant_matches(p, av)) {
                attributes.push((
                    k.clone(),
                    FieldDiff {
                        predicted: pv.cloned(),
                        authoritative: Some(av.clone()),
                    },
                ));
            }
        }
    }

    if properties.is_empty() && attributes.is_empty() {
        None
    } else {
        Some(InstanceMisprediction { inst, properties, attributes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pos: Vec3, lin: Vec3, ang: Vec3) -> PartPhysicsState {
        PartPhysicsState { pos, rot: Mat3::IDENTITY, lin_vel: lin, ang_vel: ang }
    }

    #[test]
    fn physics_tolerance_matches_studio() {
        let base = state(Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
        // Position tolerance = 0.1 studs
        assert!(physics_matches(&base, &state(Vec3::new(0.09, 0.0, 0.0), Vec3::ZERO, Vec3::ZERO)));
        assert!(!physics_matches(&base, &state(Vec3::new(0.11, 0.0, 0.0), Vec3::ZERO, Vec3::ZERO)));
        // Velocity tolerance = 0.1 / (1/60) = 6.0 studs/s
        assert!(physics_matches(&base, &state(Vec3::ZERO, Vec3::new(5.9, 0.0, 0.0), Vec3::ZERO)));
        assert!(!physics_matches(&base, &state(Vec3::ZERO, Vec3::new(6.1, 0.0, 0.0), Vec3::ZERO)));
        // Angular velocity tolerance = 0.1 / (2/60) = 3.0 rad/s
        assert!(physics_matches(&base, &state(Vec3::ZERO, Vec3::ZERO, Vec3::new(2.9, 0.0, 0.0))));
        assert!(!physics_matches(&base, &state(Vec3::ZERO, Vec3::ZERO, Vec3::new(3.1, 0.0, 0.0))));
        // Rotation tolerance = (|a| + 1) * 0.1 * 0.5 = 0.05 on component 0 (~0.1 rad)
        let small_rot = PartPhysicsState {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(0.05),
            lin_vel: Vec3::ZERO,
            ang_vel: Vec3::ZERO,
        };
        let big_rot = PartPhysicsState {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(0.3),
            lin_vel: Vec3::ZERO,
            ang_vel: Vec3::ZERO,
        };
        assert!(physics_matches(&base, &small_rot));
        assert!(!physics_matches(&base, &big_rot));
    }

    #[test]
    fn prediction_shared_model_keeps_explicit_roots_and_per_humanoid_exclusions() {
        use crate::runtime::{RunMode, World};
        use rbx_dom_weak::InstanceBuilder;
        let mut d = doc::Document::new_place();
        rustudio_core::authority::set_server(&mut d);
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let a = d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let b = d.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let score = d.dom.insert(ws, InstanceBuilder::new("NumberValue"));
        let mut part = |parent, x| d.dom.insert(
            parent,
            InstanceBuilder::new("Part")
                .with_property("Anchored", false)
                .with_property("CFrame", CFrame::new(Vector3::new(x, 0., 0.), CFrame::identity().orientation)),
        );
        let root = part(ws, 0.);
        let near: Vec<_> = (1..=32).map(|x| part(model, x as f32)).collect();
        let far = part(model, 1024.);
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.authority.server = true;
        w.time = 10.;
        w.predicted.set_mode(model, 1);
        w.predicted.set_mode(score, 1);
        w.predicted.set_mode(b, 2);
        let selected = |w: &World| predicted_instances(w).into_iter().collect::<FxHashSet<_>>();
        assert_eq!(selected(&w), [model, score].into_iter().collect());
        w.predicted.character = Some((root, 0.));
        let mut expect: FxHashSet<_> = near.iter().copied().chain([root, score, model, a]).collect();
        assert_eq!(selected(&w), expect);
        w.predicted.set_mode(far, 1);
        w.predicted.set_mode(b, 0);
        expect.extend([b, far]);
        assert_eq!(selected(&w), expect);
        w.predicted.set_mode(model, 2);
        for r in [a, b, model] {
            expect.remove(&r);
        }
        assert_eq!(selected(&w), expect);
    }

    /// Performance regression test: on a 20,000-part map (19,980 anchored static
    /// parts + 20 unanchored parts), steady-state `capture_snapshot` +
    /// `diff_instance_live` uses the incremental `UnanchoredCache` and stays
    /// well under 1 ms per 60 Hz frame even in debug/test builds.
    #[test]
    fn large_map_snapshot_and_diff_stay_submillisecond() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, World};

        let mut doc = Document::new_place();
        rustudio_core::authority::set_server(&mut doc);
        let ws = doc.workspace().unwrap();
        let hrp = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", Variant::Bool(false))
                .with_property("CFrame", Variant::CFrame(CFrame::identity())),
        );
        for i in 0..19_980 {
            doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name(format!("Static{i}"))
                    .with_property("Anchored", Variant::Bool(true))
                    .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(i as f32, 0.0, 0.0), Matrix3::identity()))),
            );
        }
        let mut loose = Vec::new();
        for i in 0..20 {
            let r = doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name(format!("Loose{i}"))
                    .with_property("Anchored", Variant::Bool(false))
                    .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(i as f32 * 0.5, 2.0, 0.0), Matrix3::identity()))),
            );
            loose.push(r);
        }

        let mut w = World::new(doc, RunMode::Play);
        w.side = Side::Client;
        w.authority.server = true;
        w.time = 10.0;
        w.predicted.character = Some((hrp, 0.0));

        // Warmup builds UnanchoredCache + PREDICTED_PROPS once.
        let warm = capture_snapshot(&w, 1);
        assert!(warm.instances.len() >= 21, "expected HRP + 20 loose parts, got {}", warm.instances.len());

        let s2c = rustudio_core::RefMap::default();
        let t0 = std::time::Instant::now();
        let iters = 120u32;
        for f in 0..iters {
            let snap = capture_snapshot(&w, u64::from(f));
            for (&r, ps) in &snap.instances {
                let inst = w.d().dom.get_by_ref(r).unwrap();
                let diff = diff_instance_live(r, ps, w.d(), inst, &s2c, None, ps.physics.as_ref());
                assert!(diff.is_none());
            }
        }
        let elapsed = t0.elapsed();
        let per_frame_us = elapsed.as_secs_f64() * 1e6 / f64::from(iters);
        eprintln!("[SA perf] 20,000 parts (19,980 anchored + 20 loose): {per_frame_us:.1} µs/frame ({} predicted instances)", warm.instances.len());
        // Must stay comfortably sub-millisecond even in unoptimized/debug-info test builds.
        assert!(per_frame_us < 1000.0, "SA prediction per-frame cost too high: {per_frame_us:.1} µs");
    }
}
