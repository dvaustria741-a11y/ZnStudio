//! Long requests used to change the cell size and even miss the wall.
//! Put the jambs on a tile boundary and check the actual segment crossing
//! with waypoint subdivision disabled. Success alone missed the regression.

use super::*;

fn doorway(width: f32, z: f32) -> Document {
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    for x in [-768., 768.] {
        doc.insert(ws, doc::new_part("Floor", 1, Vec3::new(x, 999., 0.), Vec3::new(1536., 2., 40.), [0; 3]));
    }
    for (a, b) in [(-20., z - width * 0.5), (z + width * 0.5, 20.)] {
        doc.insert(ws, doc::new_part("Wall", 1, Vec3::new(0., 1006., (a + b) * 0.5), Vec3::new(2., 12., b - a), [0; 3]));
    }
    doc
}

fn through(doc: &Document, agent: &Agent, distance: f32) -> Solved {
    solve(doc, agent, Vec3::new(-distance, 1003., 0.), Vec3::new(distance, 1003., 0.))
}

#[test]
fn long_routes_cross_the_opening_in_both_directions() {
    let doc = doorway(6., 8.);
    for can_jump in [false, true] {
        let agent = Agent { can_jump, spacing: f32::INFINITY, ..Agent::default() };
        for distance in [30., -900., 1499.5] {
            let path = through(&doc, &agent, distance);
            assert_eq!(path.status, S_SUCCESS);
            assert!(path.waypoints.iter().all(|w| w.action == 0 && w.pos.y == 1000.));
            for x in [-1., 0., 1.] {
                let pair = path.waypoints.windows(2).find(|p| {
                    (p[0].pos.x - x) * (p[1].pos.x - x) <= 0. && p[0].pos.x != p[1].pos.x
                }).unwrap();
                let (a, b) = (pair[0].pos, pair[1].pos);
                let z = a.z + (b.z - a.z) * (x - a.x) / (b.x - a.x);
                assert!((7.0..=9.0).contains(&z), "x {x}, z {z}, {:?}", path.waypoints);
            }
        }
    }
}

#[test]
fn jump_does_not_bypass_radius_and_tiles_do_not_leak_between_profiles() {
    let doc = doorway(3., 8.5);
    let small = Agent { radius: 1., ..Agent::default() };
    for distance in [30., 900.] {
        for can_jump in [true, false] {
            let agent = Agent { can_jump, ..Agent::default() };
            assert_eq!(through(&doc, &agent, distance).status, S_NO_PATH);
            assert_eq!(through(&doc, &small, distance).status, S_SUCCESS);
        }
    }
}

#[test]
fn long_occlusion_reads_live_tiles_on_both_sides_of_a_seam() {
    let mut doc = doorway(6., 0.);
    let agent = Agent::default();
    let path = through(&doc, &agent, 900.);
    assert_eq!(path.status, S_SUCCESS);
    let data = PathData { agent, status: path.status, waypoints: path.waypoints, blocked: None, checked_rev: 0, next_check: 0. };
    let world = NavWorld::default();
    assert_eq!(occlusion(&doc, &world, &data, 1), -1);
    let ws = doc.workspace().unwrap();
    doc.insert(ws, doc::new_part("Door", 1, Vec3::new(0., 1006., 0.), Vec3::new(2., 12., 6.), [0; 3]));
    let blocked = occlusion(&doc, &world, &data, 1);
    assert!(blocked > 0);
    assert_eq!(data.waypoints[blocked as usize - 1].pos.x, 0.);
    assert_eq!(through(&doc, &data.agent, 900.).status, S_NO_PATH);
}

#[test]
fn half_stud_jambs_and_thin_doors_keep_one_consistent_grid() {
    let agent = Agent::default();
    for z in [0., 0.5] {
        let mut doc = doorway(5., z);
        assert_eq!(through(&doc, &agent, 900.).status, S_SUCCESS);
        let ws = doc.workspace().unwrap();
        doc.insert(ws, doc::new_part("Panel", 1, Vec3::new(0., 1006., z), Vec3::new(0.2, 12., 5.), [0; 3]));
        assert_eq!(through(&doc, &agent, 30.).status, S_NO_PATH);
    }
}
