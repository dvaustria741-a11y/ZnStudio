//! Network ownership follows Studio's spanning tree above the rigid
//! assemblies. An articulated edge never merges mass, pose or impulses.
use super::*;
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// Studio 0.750 MechanicalJoint type and participates-in-tree
/// flag. Constraint::register reads these from
/// constraint virtuals. Legacy Rotate joints instead expose
/// types 8–10 via SpanningEdge and always participate.
pub(super) fn mechanical_edge(d: &Document, r: Ref, class: &str) -> Option<u8> {
    let reacts = |key| boolp(d, r, key, false);
    let two = || doc::enum_u32(d.prop(r, "Mode")).unwrap_or(1) == 1;
    let relative = || doc::enum_u32(d.prop(r, "RelativeTo")) == Some(1);
    Some(match class {
        "Rotate" => 8,
        "RotateP" => 9,
        "RotateV" => 10,
        "HingeConstraint" => 11,
        "UniversalConstraint" => 12,
        "LinearVelocity" if relative() && reacts("ReactionForceEnabled") => 13,
        "PlaneConstraint" => 14,
        "BallSocketConstraint" => 15,
        "RopeConstraint" => 16,
        "RodConstraint" => 17,
        "CylindricalConstraint" => 20,
        "PrismaticConstraint" => 21,
        "SpringConstraint" => 22,
        "TorsionSpringConstraint" => 23,
        "AnimationConstraint" => 24, // IsKinematic already joined the rigid graph
        "AlignOrientation" if two() && reacts("ReactionTorqueEnabled") => 26,
        "AlignPosition" if two() && reacts("ReactionForceEnabled") => 27,
        "LineForce" if reacts("ReactionForceEnabled") => 29,
        "AngularVelocity" if relative() && reacts("ReactionTorqueEnabled") => 30,
        _ => return None,
    })
}

/// Mechanical constraint kinds that StudioSolver delegates identically on host and guest.
/// 11: HingeConstraint, 15: BallSocketConstraint, 16: RopeConstraint,
/// 17: RodConstraint, 20: CylindricalConstraint, 21: PrismaticConstraint,
/// 22: SpringConstraint.
pub(super) const fn delegatable_kind(kind: u8) -> bool {
    matches!(kind, 11 | 15 | 16 | 17 | 20 | 21 | 22)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegatedMechanism {
    /// All dynamic rigid assembly roots in this ownership unit (deterministic order).
    pub bodies: Vec<Ref>,
    /// All active mechanical joints incident to this ownership unit (deterministic order).
    pub joints: Vec<Ref>,
}

#[derive(Default)]
pub(super) struct Mechanisms {
    /// Rigid assembly root -> first free primitive below ground.
    pub roots: FxHashMap<Ref, Ref>,
    /// All the rigid assembly roots in a single ownership unit.
    pub groups: FxHashMap<Ref, Vec<Ref>>,
    /// Ownership units whose active mechanical joints are all supported and
    /// connect only bodies inside the unit or directly anchored supports.
    pub delegated: FxHashMap<Ref, DelegatedMechanism>,
}

struct Node {
    parent: usize,
    size: usize,
    /// The free primitive attached directly to a grounded assembly.
    entry: Option<Ref>,
    strongest: Ref,
}

fn find(nodes: &mut [Node], mut i: usize) -> usize {
    while nodes[i].parent != i {
        nodes[i].parent = nodes[nodes[i].parent].parent;
        i = nodes[i].parent;
    }
    i
}

impl Graph {
    /// Visit the other free assemblies in this mechanism, borrowing each
    /// member list from the tree. Grounded supports never connect siblings.
    pub(crate) fn other_assemblies(&self, d: &Document, part: Ref, mut visit: impl FnMut(Ref, &[Ref])) {
        let Some(m) = self.mechanisms(d) else { return };
        let rigid = self.root(d, part);
        let Some(group) = m.roots.get(&rigid).and_then(|key| m.groups.get(key)) else { return };
        for root in group {
            if *root != rigid {
                let members = self.group.get(root).map_or_else(
                    || std::slice::from_ref(root),
                    |&i| self.groups[i].as_slice(),
                );
                visit(*root, members);
            }
        }
    }

    pub fn ownership_root(&self, d: &Document, part: Ref) -> Ref {
        let rigid = self.root(d, part);
        self.mechanisms(d)
            .and_then(|m| m.roots.get(&rigid).copied())
            .unwrap_or(rigid)
    }

    pub(super) fn mechanisms(&self, d: &Document) -> Option<&Arc<Mechanisms>> {
        if self.mechanical.is_empty() {
            return None;
        }
        Some(
            self.mechanisms
                .get_or_init(|| Arc::new(self.build_mechanisms(d))),
        )
    }

    /// Returns the delegatable mechanism containing `part` if every active
    /// mechanical joint touching its ownership unit is supported and has no
    /// cross-owner or indirectly grounded endpoints.
    pub fn delegated_mechanism(&self, d: &Document, part: Ref) -> Option<&DelegatedMechanism> {
        let m = self.mechanisms(d)?;
        let rigid = self.root(d, part);
        let key = m.roots.get(&rigid)?;
        m.delegated.get(key)
    }

    fn build_delegated(&self, d: &Document, rigid_roots: &[Ref]) -> Option<DelegatedMechanism> {
        if rigid_roots.is_empty() {
            return None;
        }
        let mut joints = Vec::new();
        for &rigid in rigid_roots {
            if self.grounded(d, rigid) {
                return None;
            }
            for part in self.assembly(rigid) {
                let Some(list) = self.joints.get(&part) else {
                    continue;
                };
                for &j in list {
                    let Some(&(kind, a, b)) = self.mechanical.get(&j) else {
                        continue;
                    };
                    if !delegatable_kind(kind) {
                        return None;
                    }
                    for end in [a, b] {
                        if anchored(d, end) {
                            continue;
                        }
                        if self.grounded(d, end) {
                            // Indirectly grounded through a weld to an anchored part.
                            return None;
                        }
                        let end_root = self.root(d, end);
                        if !rigid_roots.contains(&end_root) {
                            // Cross-owner constraint (e.g. cycle through ground).
                            return None;
                        }
                    }
                    joints.push(j);
                }
            }
        }
        if joints.is_empty() {
            return None;
        }
        joints.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        joints.dedup();
        let mut bodies = rigid_roots.to_vec();
        bodies.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        Some(DelegatedMechanism { bodies, joints })
    }

    fn build_mechanisms(&self, d: &Document) -> Mechanisms {
        // Studio replaces the weakest edge on a cycle. Equivalently
        // take the strongest first. Ground (0) and rigid edges (2..7)
        // precede mechanical edges, free-ground edges (32) come last.
        // Studio breaks equal-type ties using endpoint maxima.
        let claim = |p| part_root_key(d, p, &self.part_stamp);
        let mut edges = Vec::with_capacity(self.mechanical.len());
        for (&j, &(kind, a, b)) in &self.mechanical {
            let (x, y) = (claim(a), claim(b));
            let strength = (
                std::cmp::Reverse(kind),
                x.0 || y.0,
                x.1.max(y.1),
                x.2.max(y.2),
                self.joint_stamp[&j],
            );
            edges.push((strength, a, b));
        }
        edges.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut indices = FxHashMap::default();
        let mut nodes = Vec::new();
        for (_, a, b) in edges {
            let mut index = |p| {
                if self.grounded(d, p) {
                    return None;
                }
                let root = self.root(d, p);
                Some(*indices.entry(root).or_insert_with(|| {
                    let i = nodes.len();
                    nodes.push(Node {
                        parent: i,
                        size: 1,
                        entry: None,
                        strongest: root,
                    });
                    i
                }))
            };
            match (index(a), index(b)) {
                (Some(i), Some(j)) => {
                    let (mut x, mut y) = (find(&mut nodes, i), find(&mut nodes, j));
                    if x == y || (nodes[x].entry.is_some() && nodes[y].entry.is_some()) {
                        continue;
                    }
                    if nodes[x].size < nodes[y].size {
                        std::mem::swap(&mut x, &mut y);
                    }
                    nodes[y].parent = x;
                    nodes[x].size += nodes[y].size;
                    nodes[x].entry = nodes[x].entry.or(nodes[y].entry);
                    if claim(nodes[y].strongest) > claim(nodes[x].strongest) {
                        nodes[x].strongest = nodes[y].strongest;
                    }
                }
                // The owner walk stops *before* the
                // grounded parent. Do not join siblings through ground.
                (Some(i), None) | (None, Some(i)) => {
                    let x = find(&mut nodes, i);
                    nodes[x]
                        .entry
                        .get_or_insert(if self.grounded(d, a) { b } else { a });
                }
                (None, None) => {}
            }
        }
        let mut result = Mechanisms::default();
        for (rigid, i) in indices {
            let x = find(&mut nodes, i);
            let key = nodes[x].entry.unwrap_or(nodes[x].strongest);
            result.roots.insert(rigid, key);
            result.groups.entry(key).or_default().push(rigid);
        }
        for (&key, group) in &result.groups {
            if let Some(mech) = self.build_delegated(d, group) {
                result.delegated.insert(key, mech);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{types::Enum, InstanceBuilder as I};

    fn part(d: &mut Document, priority: i32, anchored: bool) -> Ref {
        d.dom.insert(
            d.workspace().unwrap(),
            I::new("Part")
                .with_property("RootPriority", priority)
                .with_property("Anchored", anchored),
        )
    }

    fn link(d: &mut Document, a: Ref, b: Ref, class: &str) -> Ref {
        let a0 = d.dom.insert(a, I::new("Attachment"));
        let a1 = d.dom.insert(b, I::new("Attachment"));
        d.dom.insert(
            a,
            I::new(class)
                .with_property("Attachment0", a0)
                .with_property("Attachment1", a1),
        )
    }

    #[test]
    fn network_ownership_legacy_hinges_join_free_assemblies_without_welding() {
        for class in ["Rotate", "RotateP", "RotateV"] {
            let mut d = Document::new_place();
            let a = part(&mut d, 4, false);
            let b = part(&mut d, 1, false);
            let j = d.dom.insert(
                d.workspace().unwrap(),
                I::new(class)
                    .with_property("Part0", a)
                    .with_property("Part1", b),
            );
            assert_eq!(ownership_check(&d, b), Ok(a), "{class}");
            with_graph(&d, |g| assert_eq!(g.root(&d, b), b, "{class}"));
            d.set_prop_live(a, ustr("Anchored"), Variant::Bool(true));
            assert_eq!(ownership_check(&d, b), Ok(b), "{class}");
            assert_eq!(ownership_check(&d, a), Err(NO_ANCHORED), "{class}");
            d.set_prop_live(a, ustr("Anchored"), Variant::Bool(false));
            assert_eq!(ownership_check(&d, b), Ok(a), "{class}");
            d.set_prop_live(j, ustr("Part1"), Variant::Ref(Ref::none()));
            assert_eq!(ownership_check(&d, b), Ok(b), "{class}");
        }
    }

    #[test]
    fn network_ownership_delegated_mechanism_supports_all_core_constraints_and_rejects_cycles() {
        for (kind, supported) in [
            ("HingeConstraint", true),
            ("BallSocketConstraint", true),
            ("PrismaticConstraint", true),
            ("CylindricalConstraint", true),
            ("RopeConstraint", true),
            ("RodConstraint", true),
            ("SpringConstraint", true),
            ("UniversalConstraint", false),
            ("PlaneConstraint", false),
            ("TorsionSpringConstraint", false),
        ] {
            let mut d = Document::new_place();
            let floor = part(&mut d, 0, true);
            let a = part(&mut d, 1, false);
            let edge = link(&mut d, floor, a, kind);
            with_graph(&d, |g| {
                let mech = g.delegated_mechanism(&d, a);
                if supported {
                    let mech = mech.unwrap_or_else(|| panic!("{kind} should be delegatable"));
                    assert_eq!(mech.bodies, vec![a], "{kind}");
                    assert_eq!(mech.joints, vec![edge], "{kind}");
                } else {
                    assert!(mech.is_none(), "{kind} must stay hosted");
                }
            });
        }

        // Multi-body chain anchored at one end is delegatable as one unit.
        let mut d = Document::new_place();
        let floor = part(&mut d, 0, true);
        let a = part(&mut d, 1, false);
        let b = part(&mut d, 2, false);
        let rope = link(&mut d, floor, a, "RopeConstraint");
        let second = link(&mut d, b, a, "HingeConstraint");
        with_graph(&d, |g| {
            let mech = g.delegated_mechanism(&d, a).unwrap();
            assert_eq!(mech.bodies.len(), 2);
            assert!(mech.bodies.contains(&a) && mech.bodies.contains(&b));
            assert_eq!(mech.joints.len(), 2);
            assert!(mech.joints.contains(&rope) && mech.joints.contains(&second));
            assert_eq!(g.delegated_mechanism(&d, b), Some(mech));
            assert!(g.delegated_mechanism(&d, floor).is_none());
        });

        // Cross-owner ground cycle: a hinged to floor (kind 11), b ball-socketed to floor (kind 15),
        // and a roped to b (kind 16). Ownership splits them into two units, so the rope is cross-owner -> stays hosted.
        let mut cyc = Document::new_place();
        let cfloor = part(&mut cyc, 0, true);
        let ca = part(&mut cyc, 1, false);
        let cb = part(&mut cyc, 2, false);
        link(&mut cyc, cfloor, ca, "HingeConstraint");
        let cbs = link(&mut cyc, cfloor, cb, "BallSocketConstraint");
        link(&mut cyc, ca, cb, "RopeConstraint");
        with_graph(&cyc, |g| {
            assert!(g.delegated_mechanism(&cyc, ca).is_none(), "cross-owner cycle must stay hosted");
            assert!(g.delegated_mechanism(&cyc, cb).is_none(), "cross-owner cycle must stay hosted");
        });
        cyc.set_prop_live(cbs, ustr("Enabled"), Variant::Bool(false));
        with_graph(&cyc, |g| {
            let mech = g.delegated_mechanism(&cyc, ca).unwrap();
            assert_eq!(mech.bodies.len(), 2);
        });

        // Unanchoring the floor makes a 3-body free mechanism (floor, a, b) -> still delegatable!
        d.set_prop_live(floor, ustr("Anchored"), Variant::Bool(false));
        with_graph(&d, |g| {
            let mech = g.delegated_mechanism(&d, a).unwrap();
            assert_eq!(mech.bodies.len(), 3);
        });
        d.set_prop_live(floor, ustr("Anchored"), Variant::Bool(true));

        // Indirectly grounded support (unanchored part welded to anchored floor) must stay hosted.
        let support = part(&mut d, 0, false);
        d.dom.insert(
            floor,
            I::new("WeldConstraint")
                .with_property("Part0", floor)
                .with_property("Part1", support),
        );
        let c = part(&mut d, 1, false);
        link(&mut d, support, c, "HingeConstraint");
        with_graph(&d, |g| {
            assert!(g.delegated_mechanism(&d, c).is_none(), "indirect ground must stay hosted");
        });
    }

    #[test]
    fn network_ownership_stops_at_ground_and_breaks_cycles_in_joint_order() {
        let mut d = Document::new_place();
        let floor = part(&mut d, 0, true);
        let a = part(&mut d, 1, false);
        let b = part(&mut d, 2, false);
        let c = part(&mut d, 3, false);
        let pivot = link(&mut d, floor, a, "HingeConstraint");
        link(&mut d, floor, b, "BallSocketConstraint");
        let rope = link(&mut d, a, c, "RopeConstraint");
        link(&mut d, b, c, "SpringConstraint");
        assert_eq!(ownership_check(&d, floor), Err(NO_ANCHORED));
        assert_eq!(ownership_check(&d, a), Ok(a));
        assert_eq!(ownership_check(&d, b), Ok(b));
        assert_eq!(ownership_check(&d, c), Ok(a));
        d.set_prop_live(rope, ustr("Enabled"), Variant::Bool(false));
        assert_eq!(ownership_check(&d, c), Ok(b));
        d.set_prop_live(pivot, ustr("Enabled"), Variant::Bool(false));
        d.set_prop_live(rope, ustr("Enabled"), Variant::Bool(true));
        assert_eq!(ownership_check(&d, a), Ok(b));
        d.set_prop_live(floor, ustr("Anchored"), Variant::Bool(false));
        assert_eq!(ownership_check(&d, a), Ok(c));
        d.set_prop_live(a, ustr("RootPriority"), Variant::Int32(4));
        assert_eq!(ownership_check(&d, c), Ok(a));
        d.set_prop_live(rope, ustr("Attachment1"), Variant::Ref(Ref::none()));
        assert_eq!(ownership_check(&d, c), Ok(c));
    }

    #[test]
    fn network_ownership_reacts_only_to_two_way_mechanical_constraints() {
        for (class, reaction, mode) in [
            ("AlignPosition", "ReactionForceEnabled", "Mode"),
            ("AlignOrientation", "ReactionTorqueEnabled", "Mode"),
            ("LinearVelocity", "ReactionForceEnabled", "RelativeTo"),
            ("AngularVelocity", "ReactionTorqueEnabled", "RelativeTo"),
            ("LineForce", "ReactionForceEnabled", ""),
            ("VectorForce", "", ""),
            ("Torque", "", ""),
            ("NoCollisionConstraint", "", ""),
        ] {
            let mut d = Document::new_place();
            let a = part(&mut d, 4, false);
            let b = part(&mut d, 1, false);
            let joint = link(&mut d, a, b, class);
            if class == "NoCollisionConstraint" {
                d.set_prop_live(joint, ustr("Part0"), Variant::Ref(a));
                d.set_prop_live(joint, ustr("Part1"), Variant::Ref(b));
            }
            if !reaction.is_empty() {
                // LinearVelocity defaults ReactionForceEnabled to true.
                d.set_prop_live(joint, ustr(reaction), Variant::Bool(false));
            }
            if !mode.is_empty() {
                d.set_prop_live(joint, ustr(mode), Variant::Enum(Enum::from_u32(1)));
            }
            assert_eq!(ownership_check(&d, b), Ok(b), "{class}");
            if reaction.is_empty() {
                continue;
            }
            d.set_prop_live(joint, ustr(reaction), Variant::Bool(true));
            assert_eq!(ownership_check(&d, b), Ok(a), "{class}");
            if !mode.is_empty() {
                d.set_prop_live(joint, ustr(mode), Variant::Enum(Enum::from_u32(0)));
                assert_eq!(ownership_check(&d, b), Ok(b), "{class}");
                d.set_prop_live(joint, ustr(mode), Variant::Enum(Enum::from_u32(1)));
            }
            d.set_prop_live(joint, ustr(reaction), Variant::Bool(false));
            assert_eq!(ownership_check(&d, b), Ok(b), "{class}");
        }
    }

    #[test]
    fn network_ownership_mechanism_waits_for_all_bounds_and_replica_roots() {
        use rbx_dom_weak::types::{CFrame, Vector3};
        use rustudio_physics::physics::Physics;
        let mut d = Document::new_place();
        let a = part(&mut d, 4, false);
        let b = part(&mut d, 1, false);
        let rope = link(&mut d, a, b, "RopeConstraint");
        let pose = |x| CFrame::new(Vector3::new(x, 20.0, 0.0), CFrame::identity().orientation);
        for (p, x) in [(a, 1.0), (b, 8.5)] {
            d.set_prop_live(p, ustr("CFrame"), Variant::CFrame(pose(x)));
            d.set_prop_live(
                p,
                ustr("Size"),
                Variant::Vector3(Vector3::new(1.0, 2.0, 2.0)),
            );
        }
        let model = d.dom.insert(d.workspace().unwrap(), I::new("Model"));
        d.dom.insert(
            model,
            I::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", true)
                .with_property("CFrame", pose(0.0)),
        );
        let player = d.dom.insert(
            d.dom.root_ref(),
            I::new("Player")
                .with_property("SimulationRadius", 10.0f32)
                .with_property("Character", model),
        );
        let mut physics = Physics::new(&mut d);
        physics.sync(&mut d);
        let mut owners = NetworkOwners::default();
        owners.join(player, 0.0);
        // The trailer's outer bound is exactly on the region boundary.
        owners.update(&d, &physics, 0.1, |_| Some(1), |_, _| true);
        assert!(owners.owner(a).is_none() && owners.owner(b).is_none());
        d.set_prop_live(player, ustr("SimulationRadius"), Variant::Float32(11.0));
        owners.update(&d, &physics, 0.2, |_| Some(1), |_, r| r != b);
        assert!(owners.owner(a).is_none() && owners.owner(b).is_none());
        owners.update(&d, &physics, 0.3, |_| Some(2), |_, _| true);
        assert_eq!(owners.owner(a), player);
        assert_eq!(owners.owner(b), player);
        assert_eq!(
            owners.assigned_to(player).collect::<Vec<_>>(),
            vec![a],
            "two-body rope mechanism is eligible for guest delegation"
        );
        assert!(owners.delegated_mechanism(a).is_some());
        owners.update(
            &d,
            &physics,
            0.35,
            |_| Some(2),
            |_, _| panic!("unchanged graph rescanned"),
        );
        owners.update(&d, &physics, 0.5, |_| Some(3), |_, r| r != b);
        assert!(owners.owner(a).is_none() && owners.owner(b).is_none());
        // An edit to a sleeping mechanism, with no solver pose change.
        d.set_prop_live(rope, ustr("Enabled"), Variant::Bool(false));
        owners.update(&d, &physics, 0.7, |_| Some(3), |_, r| r != b);
        assert_eq!(owners.owner(a), player);
        assert!(owners.owner(b).is_none());
    }
}
