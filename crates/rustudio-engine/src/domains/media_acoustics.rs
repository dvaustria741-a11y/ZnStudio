//! Acoustic simulation of AudioEmitters heard by AudioListeners: walls muffle
//! (occlusion), sound comes around their edges (diffraction), and the
//! listener's surroundings echo (reverb).
//!
//! It runs for an emitter and a listener that both have
//! AcousticSimulationEnabled (new ones have), while
//! SoundService.AcousticSimulationEnabled is on (it is off in a new place).
//! SimulationFidelity None, the deprecated spelling, is off too.
//! OcclusionEnabled, DiffractionEnabled and ReverbEnabled are kept but change
//! nothing. Set on the emitter and the listener that matches what was measured
//! in Studio 0.751 (reverb in closed rooms, the other two behind one small
//! wall); SoundService's were not switched there.
//! BaseParts take part by AudioCanCollide: walls by their density and
//! thickness, a room's by their Material, and only with CanCollide on.
//!
//! The rays are cast on the game thread, at most ACOUSTIC_RAYS_PER_FRAME a
//! frame, the longest waiting first, and what they find is approached
//! smoothly while rendering. With the simulation off nothing is cast and
//! `render_listener` renders exactly as without it.
//!
//! Roblox documents the switches, not the model. Walls muffle by their mass
//! and the way around one costs little and no treble, as measured in Studio
//! 0.751. The reverb is a fit to rooms measured there. mech.rs has the numbers,
//! how well they fit and what wasn't measured.
use glam::Vec3;

use rustudio_core::mech;

use super::*;

/// Above this pitch a lowpass changes nothing worth hearing.
const OPEN_HZ: f32 = 20000.0;

/// How an emitter reaches a listener, beyond distance and direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Path {
    pub gain: f32,
    /// The lowpass on it.
    pub hz: f32,
    /// Where it seems to come from: the emitter, or an edge it bends around.
    pub from: Vec3,
    /// How much of the emitter rings in the listener's room: all of it, or
    /// nothing while a wall is between them.
    pub send: f32,
}

struct Pair {
    ends: [Vec3; 2],
    traced_at: f64,
    /// Which side of an obstacle is searched next.
    side: usize,
    /// The side the best way around found so far is on.
    detour: Option<usize>,
    goal: Path,
    now: Path,
    /// The lowpass's memory, and that of the voices rendered alone.
    low: [f32; 2],
}

/// Where a ray from the listener ends on a wall.
#[derive(Clone, Copy)]
struct Wall {
    far: f32,
    /// Of the angle between the ray and the wall's normal.
    cos: f32,
    /// What its material takes of the sound.
    takes: f32,
}

/// What a listener's surroundings do to sound.
struct Room {
    at: Vec3,
    traced_at: f64,
    /// By direction, None for air.
    walls: [Option<Wall>; mech::ACOUSTIC_ROOM_RAYS],
    next: usize,
    measured: usize,
    decay: f32,
    wet: f32,
    fx: dsp::Reverb,
    /// The same room for the voices rendered alone.
    voices_fx: Option<dsp::Reverb>,
}

#[derive(Default)]
pub(super) struct Acoustics {
    pairs: rustc_hash::FxHashMap<(Ref, Ref), Pair>,
    rooms: rustc_hash::FxHashMap<Ref, Room>,
}

impl Acoustics {
    pub fn path(&self, em: Ref, li: Ref) -> Option<Path> {
        self.pairs.get(&(em, li)).map(|p| p.now)
    }

    /// How long ago each path was traced.
    #[cfg(test)]
    pub fn ages(&self, now: f64) -> Vec<f64> {
        self.pairs.values().map(|p| now - p.traced_at).collect()
    }

    #[cfg(test)]
    pub fn is_all_traced(&self) -> bool {
        self.pairs.len() > 60 && self.pairs.values().all(|p| p.traced_at.is_finite())
    }

    /// The path's lowpass over a block, from the pitch it ended the last
    /// one at.
    pub fn muffle(&mut self, em: Ref, li: Ref, voices_only: bool, block: &mut [f32]) {
        let Some(p) = self.pairs.get_mut(&(em, li)) else { return };
        let k = if p.now.hz >= OPEN_HZ { 1.0 } else { 1.0 - (-std::f32::consts::TAU * p.now.hz / dsp::RATE).exp() };
        let low = &mut p.low[voices_only as usize];
        for s in block {
            *low += k * (*s - *low);
            *s = *low;
        }
    }

    /// The reverb of `li`'s surroundings for what its emitters `sent` (none
    /// now: what still rings), added to `out`.
    pub fn echo(&mut self, li: Ref, voices_only: bool, sent: Option<Vec<f32>>, out: &mut Option<Buf>, n: usize) {
        let Some(room) = self.rooms.get_mut(&li) else { return };
        let fx = if voices_only { room.voices_fx.get_or_insert_with(dsp::Reverb::tail_only) } else { &mut room.fx };
        if sent.is_none() && !fx.is_ringing() {
            return;
        }
        let mono = sent.unwrap_or_else(|| vec![0.0; n]);
        let mut wet = vec![mono.clone(), mono];
        fx.process(&RoomParams { decay: room.decay }, &mut wet);
        let out = out.get_or_insert_with(|| dsp::silence(2, n));
        for (o, w) in out.iter_mut().zip(&wet) {
            for (o, w) in o.iter_mut().zip(w) {
                *o += w * room.wet;
            }
        }
    }
}

/// AudioReverb's parameters for a measured room: wet only.
struct RoomParams {
    decay: f32,
}

impl dsp::Params for RoomParams {
    fn f(&self, k: &str) -> f32 {
        match k {
            "DecayTime" => self.decay,
            "DryLevel" => -200.0,
            "WetLevel" => 0.0,
            // (Studio's rooms keep their high pitches about as long)
            "DecayRatio" => 1.0,
            _ => default_f("AudioReverb", k),
        }
    }
    fn b(&self, _: &str) -> bool {
        false
    }
    fn range(&self, _: &str) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn e(&self, _: &str) -> u32 {
        0
    }
}

fn is_on(d: &Document, r: Ref) -> bool {
    pb(d, r, "AcousticSimulationEnabled", true) && pe(d, r, "SimulationFidelity", 1) == 1
}

/// The instance whose own parts don't stand between it and its sound: the
/// model `r` is in (a character), else its part.
fn body(d: &Document, r: Ref) -> Ref {
    let mut cur = r;
    let mut part = Ref::none();
    while let Some(i) = d.dom.get_by_ref(cur) {
        match i.class.as_str() {
            "Workspace" | "DataModel" => break,
            "Model" => return cur,
            c if part.is_none() && rustudio_core::doc::is_a(c, "BasePart") => part = cur,
            _ => {}
        }
        cur = i.parent();
    }
    part
}

/// A ray left to cast this frame, or none.
struct Rays<'a> {
    lua: &'a Lua,
    left: usize,
}

impl Rays<'_> {
    fn cast(&mut self, from: Vec3, to: Vec3, skip: &[Ref]) -> mlua::Result<Option<ext::SoundHit>> {
        self.left = self.left.saturating_sub(1);
        ext::sound_ray(self.lua, from, to - from, skip)
    }

    /// Whether `by` is in sight of both `a` and `b`, with a hand's width
    /// around it: a point on a wall's face is not.
    fn passes_by(&mut self, a: Vec3, by: Vec3, b: Vec3, skip: &[Ref]) -> mlua::Result<bool> {
        let past = |from: Vec3| by + (by - from).normalize_or_zero() * 0.2;
        Ok(self.cast(a, past(a), skip)?.is_none() && self.cast(b, past(b), skip)?.is_none())
    }

    /// The wall of a room in the direction `way`.
    fn wall(&mut self, ears: Vec3, way: Vec3, own: Ref) -> mlua::Result<Option<Wall>> {
        self.left = self.left.saturating_sub(1);
        let Some((part, _, normal, far)) = ext::room_ray(self.lua, ears, way * mech::ACOUSTIC_ROOM_REACH, own)? else { return Ok(None) };
        let material = rustudio_core::doc::enum_item_name("Material", pe(world(self.lua)?.d(), part, "Material", 256));
        let takes = mech::acoustic_room_takes(material.as_deref().unwrap_or_default());
        Ok(Some(Wall { far, cos: way.dot(normal).abs().max(0.05), takes }))
    }

    /// The mass (density times studs) of the walls straight between `from` and
    /// `to`, and where the first one starts.
    fn through(&mut self, from: Vec3, to: Vec3, skip: &[Ref]) -> mlua::Result<(f32, Option<Vec3>)> {
        let step = (to - from).normalize_or_zero() * 0.01;
        let (mut at, mut mass, mut first) = (from, 0.0, None);
        for _ in 0..mech::ACOUSTIC_WALLS {
            let Some((wall, hit, ..)) = self.cast(at, to, skip)? else { break };
            first = first.or(Some(hit));
            // (from inside, a ray leaves a part without meeting it)
            at = hit + step;
            // Its other face is met on the way back, from the ears or from
            // where the same part is entered again.
            let end = self.cast_at(at, to, wall)?.map_or(to, |again| again - step);
            let out = self.cast_at(end, hit, wall)?.unwrap_or(end);
            let density = rustudio_physics::physics::phys_props(world(self.lua)?.d(), wall).density;
            let density = if density.is_finite() { density.max(0.0) } else { 0.0 };
            mass += density * hit.distance(out);
        }
        Ok((mass, first))
    }

    fn cast_at(&mut self, from: Vec3, to: Vec3, wall: Ref) -> mlua::Result<Option<Vec3>> {
        self.left = self.left.saturating_sub(1);
        Ok(ext::sound_ray_at(self.lua, from, to - from, wall)?.map(|(_, at, ..)| at))
    }
}

/// Rays one pair needs at most: three for each wall, and two sides of the
/// first one searched for a way around.
const PAIR_RAYS: usize = 3 * mech::ACOUSTIC_WALLS + 2 * 2 * (mech::ACOUSTIC_DETOUR_RADII.len() + mech::ACOUSTIC_DETOUR_HALVINGS);

/// Directions of a room looked in at a time, and how many rooms get a turn a
/// frame: what is left is enough to trace a pair, however many listen.
const ROOM_TURN: usize = 8;
const ROOMS_PER_FRAME: usize = (mech::ACOUSTIC_RAYS_PER_FRAME - PAIR_RAYS) / ROOM_TURN;

/// Traces what is due and moves every path a frame on. `dt`: the frame.
pub(super) fn step(lua: &Lua, lists: &NodeLists, dt: f64) -> mlua::Result<()> {
    let wanted = wanted(lua, lists)?;
    if wanted.is_empty() {
        let mut m = media(lua)?;
        if !m.acoustics.pairs.is_empty() || !m.acoustics.rooms.is_empty() {
            m.acoustics = Acoustics::default();
        }
        return Ok(());
    }
    let mut a = std::mem::take(&mut media(lua)?.acoustics);
    let done = trace(lua, &mut a, &wanted);
    let k = 1.0 - (-dt as f32 / mech::ACOUSTIC_SETTLE_SECS).exp();
    for p in a.pairs.values_mut() {
        p.now.gain += (p.goal.gain - p.now.gain) * k;
        p.now.send += (p.goal.send - p.now.send) * k;
        p.now.from += (p.goal.from - p.now.from) * k;
        // (pitch is heard by ratio)
        p.now.hz *= (p.goal.hz / p.now.hz).powf(k);
    }
    media(lua)?.acoustics = a;
    done
}

/// (emitter, its position, its body), and the same of a listener.
type Wanted = ((Ref, Vec3, Ref), (Ref, Vec3, Ref));

/// The pairs that are simulated and close enough to be heard.
fn wanted(lua: &Lua, lists: &NodeLists) -> mlua::Result<Vec<Wanted>> {
    {
        let w = world(lua)?;
        let d = w.d();
        let listens = lists.listeners.iter().any(|&li| is_on(d, li)) && lists.emitters.iter().any(|&em| is_on(d, em));
        if !listens {
            return Ok(Vec::new());
        }
        let Some(ss) = d.find_child(d.dom.root_ref(), "SoundService") else { return Ok(Vec::new()) };
        if !pb(d, ss, "AcousticSimulationEnabled", false) {
            return Ok(Vec::new());
        }
    }
    let mut out = Vec::new();
    let place = |r: Ref| -> mlua::Result<Option<(Xform, Ref)>> {
        if !is_on(world(lua)?.d(), r) {
            return Ok(None);
        }
        let Some(f) = node_frame(lua, r)? else { return Ok(None) };
        Ok(Some((f, body(world(lua)?.d(), r))))
    };
    for &li in &lists.listeners {
        let Some((fl, ears)) = place(li)? else { continue };
        for &em in &lists.emitters {
            let Some((fe, source)) = place(em)? else { continue };
            let w = world(lua)?;
            if gain_between(w.d(), (em, &fe), (li, &fl)) > 1e-4 {
                out.push(((em, fe.pos, source), (li, fl.pos, ears)));
            }
        }
    }
    Ok(out)
}

fn trace(lua: &Lua, a: &mut Acoustics, wanted: &[Wanted]) -> mlua::Result<()> {
    let now = world(lua)?.time;
    let live: rustc_hash::FxHashSet<(Ref, Ref)> = wanted.iter().map(|((e, ..), (l, ..))| (*e, *l)).collect();
    a.pairs.retain(|k, _| live.contains(k));
    a.rooms.retain(|l, _| wanted.iter().any(|(_, (li, ..))| li == l));
    let mut rays = Rays { lua, left: mech::ACOUSTIC_RAYS_PER_FRAME };
    // Rooms first, the longest waiting of them. (`wanted` goes by listener)
    let mut rooms: Vec<(Ref, Vec3, Ref)> = wanted.iter().map(|w| w.1).collect();
    rooms.dedup_by_key(|l| l.0);
    let looked_at = |a: &Acoustics, li: Ref| a.rooms.get(&li).map_or(f64::NEG_INFINITY, |r| r.traced_at);
    rooms.sort_by(|x, y| looked_at(a, x.0).total_cmp(&looked_at(a, y.0)));
    for (li, ears, own) in rooms.into_iter().take(ROOMS_PER_FRAME) {
        let room = a.rooms.entry(li).or_insert_with(|| Room::new(ears));
        room.traced_at = now;
        room.look(&mut rays, ears, own)?;
    }
    let mut due: Vec<&Wanted> = wanted.iter().collect();
    let age = |a: &Acoustics, w: &Wanted| a.pairs.get(&(w.0 .0, w.1 .0)).map_or(f64::INFINITY, |p| now - p.traced_at);
    due.retain(|w| age(a, w) >= mech::ACOUSTIC_REFRESH_SECS);
    due.sort_by(|x, y| age(a, y).total_cmp(&age(a, x)));
    for ((em, source, body_e), (li, ears, body_l)) in due {
        let open = Path { gain: 1.0, hz: OPEN_HZ, from: *source, send: 0.0 };
        let is_new = !a.pairs.contains_key(&(*em, *li));
        let pair = a.pairs.entry((*em, *li)).or_insert_with(|| Pair {
            ends: [*source, *ears],
            traced_at: f64::NEG_INFINITY,
            side: 0,
            detour: None,
            goal: open,
            now: open,
            low: [0.0; 2],
        });
        if rays.left < PAIR_RAYS {
            // (heard as in the open until its turn comes)
            continue;
        }
        pair.traced_at = now;
        pair.ends = [*source, *ears];
        pair.look(&mut rays, &[*body_e, *body_l])?;
        if is_new || pair.now == open {
            pair.now = pair.goal;
        }
    }
    Ok(())
}

impl Pair {
    fn look(&mut self, rays: &mut Rays, skip: &[Ref]) -> mlua::Result<()> {
        let [source, ears] = self.ends;
        let (mut gain, mut hz, mut from) = (1.0, OPEN_HZ, source);
        let len = source.distance(ears);
        let mut wall = None;
        if len > 0.5 {
            let mass;
            (mass, wall) = rays.through(source, ears, skip)?;
            hz = (mech::ACOUSTIC_MUFFLE_HZ * mass.powf(-mech::ACOUSTIC_MUFFLE_POWER)).clamp(mech::ACOUSTIC_MUFFLE_MIN_HZ, OPEN_HZ);
        }
        match wall {
            Some(at) => {
                if let Some(edge) = self.way_around(rays, at, skip)? {
                    let longer = source.distance(edge) + edge.distance(ears) - len;
                    let bent = dsp::db(-mech::ACOUSTIC_DETOUR_LOSS_DB * longer / (longer + 1.0));
                    let straight = (1.0 + (mech::ACOUSTIC_JUDGE_HZ / hz).powi(2)).sqrt().recip();
                    if bent > straight {
                        (gain, hz, from) = (bent, OPEN_HZ, edge);
                    }
                }
            }
            None => self.detour = None,
        }
        self.goal = Path { gain, hz, from, send: if wall.is_some() { 0.0 } else { 1.0 } };
        Ok(())
    }

    /// The shortest way found so far from the source to the ears past the
    /// wall at `at`: on the side known, or on the next one if that is shorter.
    fn way_around(&mut self, rays: &mut Rays, at: Vec3, skip: &[Ref]) -> mlua::Result<Option<Vec3>> {
        let [source, ears] = self.ends;
        let known = match self.detour {
            Some(side) => self.edge(rays, at, side, skip)?,
            None => None,
        };
        let next = self.side;
        self.side = (next + 1) % 8;
        if known.is_some() && self.detour == Some(next) {
            return Ok(known);
        }
        let other = self.edge(rays, at, next, skip)?;
        let length = |p: Vec3| source.distance(p) + p.distance(ears);
        Ok(match (known, other) {
            (Some(k), Some(o)) if length(o) > length(k) - 0.1 => Some(k),
            (k, None) => {
                self.detour = self.detour.filter(|_| k.is_some());
                k
            }
            (_, o) => {
                self.detour = Some(next);
                o
            }
        })
    }

    /// The wall's edge from `at` towards `side`: to one side, up, to the
    /// other, down, then the ways between them.
    fn edge(&self, rays: &mut Rays, at: Vec3, side: usize, skip: &[Ref]) -> mlua::Result<Option<Vec3>> {
        let [source, ears] = self.ends;
        let ahead = (ears - source).normalize_or_zero();
        let across = ahead.cross(Vec3::Y).normalize_or(Vec3::X);
        let turn = (side % 4) as f32 * std::f32::consts::FRAC_PI_2 + (side / 4) as f32 * std::f32::consts::FRAC_PI_4;
        let way = across * turn.cos() + across.cross(ahead) * turn.sin();
        let mut behind = at;
        for r in mech::ACOUSTIC_DETOUR_RADII {
            let mut past = at + way * r;
            if !rays.passes_by(source, past, ears, skip)? {
                behind = past;
                continue;
            }
            for _ in 0..mech::ACOUSTIC_DETOUR_HALVINGS {
                let mid = (behind + past) * 0.5;
                if rays.passes_by(source, mid, ears, skip)? {
                    past = mid;
                } else {
                    behind = mid;
                }
            }
            return Ok(Some(past));
        }
        Ok(None)
    }
}

impl Room {
    fn new(at: Vec3) -> Self {
        Room {
            at,
            traced_at: f64::NEG_INFINITY,
            walls: [None; mech::ACOUSTIC_ROOM_RAYS],
            next: 0,
            measured: 0,
            decay: mech::ACOUSTIC_ROOM_DECAY[0],
            wet: 0.0,
            fx: dsp::Reverb::tail_only(),
            voices_fx: None,
        }
    }

    /// Looks in the next few directions, and what the room is by now.
    fn look(&mut self, rays: &mut Rays, ears: Vec3, own: Ref) -> mlua::Result<()> {
        self.at = ears;
        let count = mech::ACOUSTIC_ROOM_RAYS;
        for _ in 0..ROOM_TURN {
            // Directions spread evenly over the sphere (golden angle), taken
            // eleven apart so each eight look all around.
            let i = self.next * 11 % count;
            self.next = (self.next + 1) % count;
            self.measured = (self.measured + 1).min(count);
            let y = 1.0 - 2.0 * (i as f32 + 0.5) / count as f32;
            let (s, c) = (i as f32 * 2.399_963).sin_cos();
            let way = Vec3::new(c, 0.0, s) * (1.0 - y * y).sqrt() + Vec3::Y * y;
            self.walls[i] = rays.wall(ears, way, own)?;
        }
        let (decay, wet) = room_of(&self.walls, self.measured);
        let k = 0.2;
        self.decay += (decay - self.decay) * k;
        self.wet += (wet - self.wet) * k;
        Ok(())
    }
}

/// (reverb time, wet gain) of surroundings. As in Sabine's formula the time
/// goes by the room's volume over its wall surface, here from how far and how
/// steeply the rays meet the walls, and by what walls and openings take.
fn room_of(walls: &[Option<Wall>], measured: usize) -> (f32, f32) {
    let (mut hits, mut volume, mut surface, mut taken) = (0.0, 0.0, 0.0, 0.0);
    for w in walls.iter().flatten() {
        let area = w.far * w.far / w.cos;
        hits += 1.0;
        volume += w.far.powi(3) / 3.0;
        surface += area;
        taken += area * w.takes;
    }
    if hits == 0.0 || surface <= 1e-6 {
        return (mech::ACOUSTIC_ROOM_DECAY[0], 0.0);
    }
    let closed = (hits / measured.max(1) as f32).min(1.0);
    let takes = (closed * taken / surface + (1.0 - closed) * mech::ACOUSTIC_ROOM_OPEN_TAKES).max(1e-6);
    let [least, most] = mech::ACOUSTIC_ROOM_DECAY;
    let decay = (mech::ACOUSTIC_ROOM_SECS * volume / surface / takes).clamp(least, most);
    let level = dsp::db(mech::ACOUSTIC_ROOM_WET_DB) * closed * closed * (1.0 - takes).max(0.0).powf(mech::ACOUSTIC_ROOM_TAKES_POWER);
    // (each ear gets half of the sound's power)
    (decay, level * (0.5 / dsp::tail_power(decay)).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_of_zero_distance_hits_stays_finite() {
        let walls = [Some(Wall { far: 0.0, cos: 1.0, takes: 0.2 }); mech::ACOUSTIC_ROOM_RAYS];
        let (decay, wet) = room_of(&walls, mech::ACOUSTIC_ROOM_RAYS);
        assert!(decay.is_finite() && wet.is_finite(), "decay={decay} wet={wet}");
        assert_eq!(wet, 0.0);
    }
}
