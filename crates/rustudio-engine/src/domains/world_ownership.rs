//! Classic Play's automatic physics ownership. Evaluated by the server,
//! independently of whether a script ever asks for GetNetworkOwner.

use super::*;
use rustc_hash::FxHashMap;
use rustudio_core::mech;
use rustudio_physics::physics::Physics;
use std::sync::Arc;

struct Region {
    player: Ref,
    next_adjustment: f64,
    center: Option<Vec3>,
    radius: f32,
    next_radius: f32,
    replica: Option<u64>,
    mover_key: Option<(u64, u64)>,
    movers: Vec<Ref>,
}

impl Region {
    // Studio 0.750. Use the stable-load
    // branch. The native client can also hold or shrink the radius under
    // pressure. A late physics step resets the timer without catching up.
    fn advance(&mut self, now: f64) {
        if now < self.next_adjustment {
            return;
        }
        self.next_adjustment = now + mech::SIMULATION_RADIUS_INTERVAL_S;
        let r = self.radius;
        if r < mech::MAX_SIMULATION_RADIUS {
            let mut delta = (mech::SIMULATION_RADIUS_FACTOR - 1.0) * r;
            let area = |x: f32| x * x * std::f32::consts::PI;
            let minimum = mech::SIMULATION_RADIUS_MIN_AREA_GROWTH;
            if area(r + delta) - area(r) < minimum {
                delta = (minimum / std::f32::consts::PI + r * r).sqrt() - r;
            }
            self.radius = (r + delta).min(mech::MAX_SIMULATION_RADIUS);
        }
    }

    fn refresh(&mut self, d: &Document, now: f64, replica: Option<u64>) -> bool {
        let old = (self.center, self.replica);
        let old_radius = self.radius;
        self.advance(now);
        self.replica = replica;
        self.center = refp(d, self.player, "Character")
            .filter(|&model| in_workspace(d, model))
            .and_then(|model| {
                d.dom
                    .get_by_ref(model)?
                    .children()
                    .iter()
                    .copied()
                    .find(|&p| {
                        d.dom
                            .get_by_ref(p)
                            .is_some_and(|i| i.name == "HumanoidRootPart")
                    })
            })
            .and_then(|root| xf(d, root, "CFrame"))
            .map(|x| x.pos);
        let explicit = |key| {
            rustudio_render::scene::f32_of(
                d.dom
                    .get_by_ref(self.player)?
                    .properties
                    .get(&ustr(key))
                    .cloned(),
            )
        };
        let max = explicit("MaximumSimulationRadius").unwrap_or(mech::MAX_SIMULATION_RADIUS);
        self.radius = explicit("SimulationRadius")
            .unwrap_or(self.radius)
            .min(max)
            .max(0.0);
        old != (self.center, self.replica)
            || self.radius < old_radius
            || self.radius > self.next_radius
    }
}

struct Grant {
    // A server grant is retained only until its transfer buffer expires.
    player: Ref,
    switch_after: f64,
    seen: bool,
    welded: bool,
}

impl Grant {
    fn transfer(&mut self, player: Ref, now: f64) {
        self.player = player;
        self.switch_after = now + mech::NETWORK_OWNER_BUFFER_S;
    }
}

#[derive(Default)]
pub struct NetworkOwners {
    // Ref::none() is an explicit server assignment, distinct from automatic.
    manual: FxHashMap<Ref, Ref>,
    automatic: FxHashMap<Ref, Grant>,
    mechanisms: Option<Arc<mechanism::Mechanisms>>,
    regions: Vec<Region>,
    loose_revision: Option<(u64, u64)>,
    next_switch: f64,
}

impl NetworkOwners {
    pub fn join(&mut self, player: Ref, now: f64) {
        self.regions.push(Region {
            player,
            next_adjustment: now + mech::SIMULATION_RADIUS_INTERVAL_S,
            center: None,
            radius: mech::INITIAL_SIMULATION_RADIUS,
            next_radius: 0.0,
            replica: None,
            mover_key: None,
            movers: Vec::new(),
        });
    }

    pub fn leave(&mut self, player: Ref, now: f64) {
        self.loose_revision = None;
        self.regions.retain(|r| r.player != player);
        self.manual.retain(|_, p| *p != player);
        for grant in self.automatic.values_mut() {
            if grant.player == player {
                grant.transfer(Ref::none(), now);
            }
        }
    }

    pub(super) fn set_manual(&mut self, root: Ref, player: Ref) {
        self.loose_revision = None;
        if self.automatic.remove(&root).is_some() {
            for r in &mut self.regions {
                r.mover_key = None;
            }
        }
        self.manual.insert(root, player);
    }

    pub(super) fn set_auto(&mut self, root: Ref) {
        self.loose_revision = None;
        self.manual.remove(&root);
    }

    pub fn manual(&self, root: Ref) -> Option<Ref> {
        self.manual.get(&root).copied()
    }

    pub fn owner(&self, root: Ref) -> Ref {
        let root = self
            .mechanisms
            .as_ref()
            .and_then(|m| m.roots.get(&root).copied())
            .unwrap_or(root);
        self.owner_at_root(root)
    }

    // Script calls resolve the live graph, which can change between ticks.
    pub(super) fn owner_at_root(&self, root: Ref) -> Ref {
        self.manual(root)
            .or_else(|| self.automatic.get(&root).map(|a| a.player))
            .unwrap_or_else(Ref::none)
    }

    /// Candidates for a remote physics grant. Iterate assignments rather
    /// than walking every loose assembly in the scene once per peer.
    pub fn assigned_to(&self, player: Ref) -> impl Iterator<Item = Ref> + '_ {
        self.automatic
            .iter()
            .filter_map(move |(&r, grant)| (grant.player == player).then_some(r))
            .chain(
                self.manual
                    .iter()
                    .filter_map(move |(&r, &owner)| (owner == player).then_some(r)),
            )
            // Keep unsupported articulated mechanisms (e.g. cross-owner ground
            // cycles or non-delegatable constraint classes) on the host.
            .filter(|r| {
                !self
                    .mechanisms
                    .as_ref()
                    .is_some_and(|m| m.groups.contains_key(r) && !m.delegated.contains_key(r))
            })
    }

    pub fn delegated_mechanism(&self, key: Ref) -> Option<&mechanism::DelegatedMechanism> {
        self.mechanisms.as_ref()?.delegated.get(&key)
    }

    pub fn is_empty(&self) -> bool {
        self.manual.is_empty() && self.automatic.is_empty()
    }

    /// Plain single parts cannot have a BodyMover, attachment or joint
    /// edit. Recheck when the client tree, mapping or ownership changes.
    pub fn mover_roots(
        &mut self,
        player: Ref,
        client: &Document,
        map: &crate::replicate::RepMap,
    ) -> Vec<Ref> {
        let mut roots: Vec<_> = self
            .manual
            .iter()
            .filter_map(|(&r, &p)| (p == player).then_some(r))
            .collect();
        if let Some(m) = self.mechanisms.as_ref() {
            let n = roots.len();
            for i in 0..n {
                let key = roots[i];
                if let Some(group) = m.groups.get(&key) {
                    roots.extend(group.iter().copied().filter(|r| *r != key));
                }
            }
        }
        if self.automatic.is_empty() {
            return roots;
        }
        let Some(region) = self.regions.iter_mut().find(|r| r.player == player) else {
            return roots;
        };
        let key = (client.structure_revision, map.revision());
        if region.mover_key != Some(key) {
            region.mover_key = Some(key);
            region.movers.clear();
            for (&root, grant) in &self.automatic {
                if grant.player != player {
                    continue;
                }
                if let Some(group) = self.mechanisms.as_ref().and_then(|m| m.groups.get(&root)) {
                    region.movers.extend_from_slice(group);
                } else if grant.welded
                    || map
                        .s2c
                        .get(&root)
                        .and_then(|r| client.dom.get_by_ref(*r))
                        .is_some_and(|i| !i.children().is_empty())
                {
                    region.movers.push(root);
                }
            }
        }
        roots.extend_from_slice(&region.movers);
        roots
    }

    pub fn update(
        &mut self,
        d: &Document,
        physics: &Physics,
        now: f64,
        replica: impl Fn(Ref) -> Option<u64>,
        loaded: impl Fn(Ref, Ref) -> bool,
    ) {
        if !self.manual.is_empty()
            || self.mechanisms.is_some()
            || (!self.regions.is_empty()
                && physics.has_loose_assemblies()
                && physics.has_mechanism_candidates())
        {
            // A newly anchored assembly loses its manual assignment. Keep
            // Humanoids here too, even though they have no loose body.
            with_graph(d, |g| {
                let mechanisms = g.mechanisms(d);
                if self.mechanisms.as_ref().map(Arc::as_ptr) != mechanisms.map(Arc::as_ptr) {
                    self.mechanisms = mechanisms.cloned();
                    self.loose_revision = None;
                    for region in &mut self.regions {
                        region.mover_key = None;
                    }
                }
                self.manual.retain(|&r, _| {
                    in_workspace(d, r) && !g.grounded(d, r) && g.ownership_root(d, r) == r
                })
            });
        }
        if self.regions.is_empty() || !physics.has_loose_assemblies() {
            // The clock runs from player join, including frames before
            // the first loose part. No document or replica work here.
            for region in &mut self.regions {
                region.advance(now);
            }
            self.automatic.clear();
            self.loose_revision = None;
            return;
        }
        // Sleeping scenes need no walk until a player moves, the growing
        // radius reaches the next body, a buffer expires or streaming changes.
        let revision = physics.loose_revision();
        let mut dirty = self.loose_revision != Some(revision) || now > self.next_switch;
        for region in &mut self.regions {
            dirty |= region.refresh(d, now, replica(region.player));
        }
        if !dirty {
            return;
        }
        self.loose_revision = Some(revision);
        self.next_switch = f64::INFINITY;
        for region in &mut self.regions {
            region.next_radius = f32::INFINITY;
        }
        let mut changed = false;
        'bodies: for mut assembly in physics.loose_assemblies() {
            let (part, welded) = (assembly.root, assembly.welded);
            // Root tie breaking in the script graph uses creation stamps.
            // Avoid touching that graph for the usual single-part body.
            let root = if welded {
                with_graph(d, |g| g.root(d, part))
            } else {
                part
            };
            let mut group = None;
            let mut root = root;
            if let Some(m) = self.mechanisms.as_ref() {
                if let Some(&key) = m.roots.get(&root) {
                    // Rank once at the free root. A grounded support can
                    // select a non-root member of its child's rigid body.
                    if key != root
                        && (!welded
                            || !physics
                                .loose_members(root)
                                .is_some_and(|p| p.contains(&key)))
                    {
                        continue;
                    }
                    if key != part {
                        let Some((xf, _, _)) = physics.remote_root_state(key) else {
                            continue;
                        };
                        assembly.position = xf.pos;
                    }
                    group = Some(&m.groups[&key]);
                    root = key;
                }
            }
            if self.manual.contains_key(&root) {
                continue;
            }
            if let Some(group) = group {
                for &member in group {
                    let Some(other) = physics.loose_assembly(member) else {
                        continue 'bodies;
                    };
                    assembly.bounds.0 = assembly.bounds.0.min(other.bounds.0);
                    assembly.bounds.1 = assembly.bounds.1.max(other.bounds.1);
                }
            }
            let previous = self.automatic.get(&root);
            let player = choose(
                &mut self.regions,
                assembly.position,
                assembly.bounds,
                now,
                previous,
                |p| {
                    loaded(p, root)
                        && group
                            .is_none_or(|roots| roots.iter().all(|&r| r == root || loaded(p, r)))
                },
            );
            // Studio stamps a fresh deadline for every owner change,
            // including a return to server. No entry for a body that has
            // always been on the server or whose server deadline expired.
            let player = match player {
                Some(player) => player,
                None if previous.is_some_and(|g| g.player.is_some() || now <= g.switch_after) => {
                    Ref::none()
                }
                None => continue,
            };
            let grant = self.automatic.entry(root).or_insert(Grant {
                player: Ref::none(),
                switch_after: 0.0,
                seen: false,
                welded,
            });
            changed |= grant.player != player || grant.welded != welded;
            grant.welded = welded;
            if grant.player != player {
                grant.transfer(player, now);
            }
            if now <= grant.switch_after {
                self.next_switch = self.next_switch.min(grant.switch_after);
            }
            grant.seen = true;
        }
        // Remove destroyed or grounded roots and expired server grants.
        let before = self.automatic.len();
        self.automatic.retain(|_, a| std::mem::take(&mut a.seen));
        if changed || before != self.automatic.len() {
            for r in &mut self.regions {
                r.mover_key = None;
            }
        }
    }
}

// Studio 0.750 NetworkOwnerJob first finds the nearest client,
// then tests its region and the incumbent's separately. Equidistant clients
// keep the current owner, even after the transfer buffer expires.
fn choose(
    regions: &mut [Region],
    pos: Vec3,
    (low, high): (Vec3, Vec3),
    now: f64,
    previous: Option<&Grant>,
    loaded: impl Fn(Ref) -> bool,
) -> Option<Ref> {
    let mut closest = None;
    let mut distance = f32::INFINITY;
    let mut incumbent = None;
    for region in regions {
        let Some(center) = region.center else {
            continue;
        };
        let delta = center - pos;
        let d = delta.length_squared();
        // Studio uses the root for ranking but tests both corners
        // of a loose mechanism's extent with strict comparisons.
        let required = (low - center)
            .abs()
            .max((high - center).abs())
            .max_element();
        let inside = required < region.radius;
        if !inside {
            region.next_radius = region.next_radius.min(required);
        }
        if d < distance {
            distance = d;
            closest = Some((region.player, inside));
        }
        if let Some(old) = previous.filter(|g| g.player == region.player) {
            if inside && loaded(region.player) {
                incumbent = Some((old, d));
            }
        }
    }
    // The deadline applies to the challenger even if the incumbent
    // is no longer eligible. In that case the server
    // integrates the body until a new transfer is permitted.
    if previous.is_some_and(|old| now <= old.switch_after) {
        return incumbent.map(|(old, _)| old.player);
    }
    if let Some((old, d)) = incumbent {
        if d <= distance {
            return Some(old.player);
        }
    }
    closest
        .filter(|&(player, inside)| inside && loaded(player))
        .map(|(player, _)| player)
        .or_else(|| incumbent.map(|(old, _)| old.player))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(x: f32, radius: f32) -> Region {
        Region {
            player: Ref::new(),
            next_adjustment: mech::SIMULATION_RADIUS_INTERVAL_S,
            center: Some(Vec3::X * x),
            radius,
            next_radius: f32::INFINITY,
            replica: Some(0),
            mover_key: None,
            movers: Vec::new(),
        }
    }

    #[test]
    fn network_ownership_checks_each_axis_and_streamed_state() {
        let mut clients = [region(0.0, 5.0)];
        let player = clients[0].player;
        let mut pick = |pos| choose(&mut clients, pos, (pos, pos), 1.0, None, |_| true);
        assert_eq!(pick(Vec3::splat(4.9)), Some(player));
        assert_eq!(pick(Vec3::X * 5.0), None);
        assert_eq!(pick(Vec3::NEG_Y * 5.0), None);
        let zero = Vec3::ZERO;
        assert_eq!(
            choose(&mut clients, zero, (zero, zero), 1.0, None, |_| false),
            None
        );
    }

    #[test]
    fn network_ownership_growth_uses_elapsed_steps_from_join_without_loose_parts() {
        let mut doc = Document::new_place();
        let physics = Physics::new(&mut doc);
        let mut owners = NetworkOwners::default();
        owners.join(Ref::new(), 12.5);
        let mut radius = |now| {
            owners.update(
                &doc,
                &physics,
                now,
                |_| unreachable!(),
                |_, _| unreachable!(),
            );
            owners.regions[0].radius
        };
        assert_eq!(radius(13.49), 10.0);
        // The minimum area increase dominates at first.
        let first = radius(13.5);
        assert!(((first * first - 100.0) * std::f32::consts::PI - 500.0).abs() < 0.001);
        let second = radius(16.0);
        assert!((second * second - 100.0 - 1000.0 / std::f32::consts::PI).abs() < 0.001);
        assert_eq!(radius(16.99), second);
        for i in 1..=12 {
            radius(16.0 + i as f64);
        }
        let r = radius(28.0);
        assert!((radius(29.0) / r - 1.05).abs() < 0.00001);
        for i in 30..110 {
            radius(i as f64);
        }
        assert_eq!(radius(110.0), 1000.0);
    }

    #[test]
    fn network_ownership_weld_repose_updates_the_extent_without_moving_the_root() {
        use rbx_dom_weak::{types::Vector3, InstanceBuilder};
        use rustudio_core::math::Xform;
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let pose = |x| {
            Xform {
                pos: Vec3::new(x, 20.0, 0.0),
                rot: glam::Mat3::IDENTITY,
            }
            .to_cframe()
        };
        let part = |x| {
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CFrame", pose(x))
        };
        let root = doc
            .dom
            .insert(ws, part(2.0).with_property("RootPriority", 100i32));
        let child = doc.dom.insert(ws, part(3.0));
        let offset = |x| {
            Xform {
                pos: Vec3::X * x,
                rot: glam::Mat3::IDENTITY,
            }
            .to_cframe()
        };
        let weld = doc.dom.insert(
            root,
            InstanceBuilder::new("Weld")
                .with_property("Part0", root)
                .with_property("Part1", child)
                .with_property("C0", offset(1.0)),
        );
        let mut physics = Physics::new(&mut doc);
        physics.sync(&mut doc);
        let mut players = [region(0.0, 10.0)];
        players[0].center = Some(Vec3::Y * 20.0);
        let player = players[0].player;
        let mut owner = |p: &Physics| {
            let a = p.loose_assemblies().next().unwrap();
            assert!(a.welded && a.root == root);
            assert!((a.position.x - 2.0).abs() < 0.001);
            choose(&mut players, a.position, a.bounds, 1.0, None, |_| true)
        };
        assert_eq!(owner(&physics), Some(player));
        let revision = physics.loose_revision();
        doc.set_prop_live(weld, ustr("C0"), Variant::CFrame(offset(8.0)));
        doc.set_prop_live(child, ustr("CFrame"), Variant::CFrame(pose(10.0)));
        physics.sync(&mut doc);
        assert_ne!(revision, physics.loose_revision());
        assert_eq!(owner(&physics), None);
    }

    #[test]
    fn network_ownership_sleeping_scene_rechecks_radius_replica_and_character() {
        use rbx_dom_weak::{
            types::{CFrame, Vector3},
            InstanceBuilder,
        };
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let cf = |x| CFrame::new(Vector3::new(x, 20.0, 0.0), CFrame::identity().orientation);
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let root = d.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", true)
                .with_property("CFrame", cf(0.0)),
        );
        let part = d.dom.insert(
            ws,
            // A 1 x 2 x 2 box has a half diagonal of 1.5. Its
            // farthest corner is exactly 10 studs from the player.
            InstanceBuilder::new("Part")
                .with_property("Size", Vector3::new(1.0, 2.0, 2.0))
                .with_property("CFrame", cf(8.5)),
        );
        let player = d.dom.insert(
            d.dom.root_ref(),
            InstanceBuilder::new("Player").with_property("Character", model),
        );
        let mut physics = Physics::new(&mut d);
        physics.sync(&mut d);
        let mut owners = NetworkOwners::default();
        owners.join(player, 0.0);
        owners.update(&d, &physics, 0.99, |_| Some(1), |_, _| true);
        assert!(owners.owner(part).is_none());
        owners.update(&d, &physics, 1.0, |_| Some(1), |_, _| true);
        assert_eq!(owners.owner(part), player);
        owners.update(
            &d,
            &physics,
            1.05,
            |_| Some(1),
            |_, _| panic!("stationary assembly was rescanned"),
        );
        owners.update(&d, &physics, 1.16, |_| Some(2), |_, _| false);
        assert!(owners.owner(part).is_none());
        owners.update(&d, &physics, 1.17, |_| Some(3), |_, _| true);
        assert!(owners.owner(part).is_none());
        let deadline = owners.automatic[&part].switch_after;
        owners.update(&d, &physics, deadline, |_| Some(3), |_, _| true);
        assert!(owners.owner(part).is_none());
        owners.update(&d, &physics, deadline + 0.001, |_| Some(3), |_, _| true);
        assert_eq!(owners.owner(part), player);
        d.set_prop_live(root, ustr("CFrame"), Variant::CFrame(cf(50.0)));
        owners.update(&d, &physics, 1.28, |_| Some(3), |_, _| true);
        assert!(owners.owner(part).is_none());
        owners.update(&d, &physics, 1.4, |_| Some(3), |_, _| true);
        assert!(owners.is_empty());
    }

    #[test]
    fn network_ownership_retains_ties_and_buffers_transfers() {
        let mut clients = [region(0.0, 10.0), region(8.0, 10.0)];
        let incumbent = clients[1].player;
        let challenger = clients[0].player;
        let previous = Grant {
            player: incumbent,
            switch_after: 1.0,
            seen: false,
            welded: false,
        };
        let mut pick = |x, t| {
            let pos = Vec3::X * x;
            choose(&mut clients, pos, (pos, pos), t, Some(&previous), |_| true)
        };
        assert_eq!(pick(4.0, 2.0), Some(incumbent));
        assert_eq!(pick(3.0, 1.0), Some(incumbent));
        assert_eq!(pick(3.0, 1.01), Some(challenger));
        assert_eq!(pick(-3.0, 1.0), None);
        assert_eq!(pick(-3.0, 1.01), Some(challenger));
        assert_eq!(pick(25.0, 0.99), None);
    }
}
