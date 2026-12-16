use super::*;
use glam::Mat3;

fn obstacle(shape: u8, half: Vec3) -> Obstacle {
    Obstacle {
        shape,
        xf: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        half,
        mesh: None,
        label: 0,
    }
}

fn input(obs: Vec<Obstacle>) -> FieldInput {
    FieldInput { obs, modifiers: vec![], labels: vec!["Plastic".into()], voxels: None }
}

fn centre(g: &FieldInput) -> Field {
    Field::rasterise(g, -Vec2::splat(0.5), Vec2::splat(0.5), 1.0, -30.0, 30.0, &Agent::default())
}

#[test]
fn rotated_box_tests_face_in_world_space_even_on_a_diagonal() {
    for (degrees, walkable) in [(44.0_f32, true), (46.0, false)] {
        let mut ramp = obstacle(0, Vec3::new(8.0, 0.5, 8.0));
        ramp.xf.rot = Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4) * Mat3::from_rotation_x(degrees.to_radians());
        let field = centre(&input(vec![ramp]));
        assert_eq!(field.solids[0].len(), 1);
        assert_eq!(!field.cells[0].is_empty(), walkable);
    }
    // A standing block has a flat end, despite its local Y being horizontal.
    let mut block = obstacle(0, Vec3::splat(2.0));
    block.xf.rot = Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2);
    assert_eq!(centre(&input(vec![block])).cells[0].len(), 1);
}

#[test]
fn wedge_top_and_headroom_survive_span_merge() {
    let mut floor = obstacle(0, Vec3::new(2.0, 1.0, 2.0));
    floor.xf.pos.y = -1.5;
    for (rise, walkable) in [(1.0, true), (2.0, true), (2.1, false)] {
        let ramp = obstacle(3, Vec3::new(2.0, rise, 2.0));
        let f = centre(&input(vec![floor.clone(), ramp.clone()]));
        assert_eq!(f.solids[0].len(), 1);
        assert_eq!(!f.cells[0].is_empty(), walkable);
        let mut ceiling = floor.clone();
        ceiling.xf.pos.y = 5.5;
        let covered = centre(&input(vec![floor.clone(), ramp, ceiling]));
        assert_eq!(covered.cells[0].len(), 1);
        assert_eq!(covered.cells[0][0].h, 6.5);
    }
}

#[test]
fn corner_wedge_and_curved_parts_use_the_local_contact_face() {
    let wedge = obstacle(4, Vec3::new(1.0, 2.0, 4.0));
    assert_eq!(column_interval(&wedge, -0.5, 0.0).unwrap().2, Vec2::new(2.0, 0.0));
    assert_eq!(column_interval(&wedge, 0.0, 2.0).unwrap().2, Vec2::new(0.0, -0.5));
    for shape in [1, 2] {
        let rounded = obstacle(shape, Vec3::splat(2.0));
        assert_eq!(column_interval(&rounded, 0.0, 0.0).unwrap().2, Vec2::ZERO);
        assert!(column_interval(&rounded, 0.0, 1.8).unwrap().2.length() > 1.0);
    }
}

#[test]
fn mesh_gradient_accounts_for_nonuniform_scale_and_shared_edges() {
    let a = Vec3::new(-0.5, -0.5, -0.5);
    let b = Vec3::new(-0.5, 0.5, 0.5);
    let c = Vec3::new(0.5, 0.5, 0.5);
    let d = Vec3::new(0.5, -0.5, -0.5);
    for (rise, walkable) in [(1.0, true), (4.0, false)] {
        let mut ramp = obstacle(0, Vec3::new(2.0, rise, 2.0));
        ramp.mesh = Some(std::sync::Arc::new(vec![[a, b, c], [a, c, d]]));
        let f = centre(&input(vec![ramp]));
        assert_eq!(f.solids[0].len(), 1);
        assert_eq!(!f.cells[0].is_empty(), walkable);
    }
}

#[test]
fn open_mesh_paths_work_on_both_windings_and_keep_the_floor_below() {
    let quad = |y, up| {
        let a = Vec3::new(-0.5, y, -0.5);
        let b = Vec3::new(0.5, y, -0.5);
        let c = Vec3::new(0.5, y, 0.5);
        let d = Vec3::new(-0.5, y, 0.5);
        if up { [[a, c, b], [a, d, c]] } else { [[a, b, c], [a, c, d]] }
    };
    let cross = |mesh: &Obstacle, y: f32| {
        let path = NavInput {
            agent: Agent { can_jump: false, ..Agent::default() },
            start: Vec3::new(3., y + 3., -5.),
            finish: Vec3::new(3., y + 3., 5.),
            field: input(vec![mesh.clone()]),
            links: vec![],
            trusses: vec![],
        }.solve();
        assert_eq!(path.status, S_SUCCESS);
        assert!(path.waypoints.len() >= 2);
        assert!(path.waypoints.iter().all(|w| (w.pos.y - y).abs() < 1e-4), "{:?}", path.waypoints);
    };
    let mut part = obstacle(0, Vec3::new(20., 0.5, 20.));
    for up in [true, false] {
        part.mesh = Some(std::sync::Arc::new(quad(0., up).to_vec()));
        cross(&part, 0.);
    }

    // A lower slab from -1 to 0 and an open deck at +16 in one mesh.
    part.half.y = 8.5;
    part.xf.pos.y = 7.5;
    for up in [true, false] {
        let layers = [quad(-0.5, false), quad(-7.5 / 17., true), quad(0.5, up)];
        part.mesh = Some(std::sync::Arc::new(layers.concat()));
        cross(&part, 0.);
        cross(&part, 16.);
    }
}

#[test]
fn continuous_grade_does_not_increase_step_height_on_stairs() {
    let n = Node { h: 0.0, gradient: Vec2::splat(0.65), label: 0, clear: 3.0 };
    let high = Node { h: 1.3, ..n };
    assert!(n.can_step(&high, Vec2::ONE));
    assert!(high.can_step(&n, -Vec2::ONE));
    let step = Node { gradient: Vec2::ZERO, ..n };
    assert!(!step.can_step(&Node { h: 1.3, ..step }, Vec2::ONE));
    // A lip between two sloping faces can be taller than the difference
    // between their centre samples when walking against the grade.
    assert!(!n.can_step(&Node { h: -0.9, ..n }, Vec2::X));
}

#[test]
fn uneven_terrain_uses_surface_triangles() {
    let mut v = rustudio_core::terrain::Voxels::empty();
    for x in -4..4 {
        for z in -4..4 {
            v.set([x, 0, z], 2, if x < 0 { 0.4 } else { 0.9 });
        }
    }
    let mut g = input(vec![]);
    let bounds = v.bounds().unwrap();
    g.voxels = Some((std::sync::Arc::new(v), bounds));
    let f = centre(&g);
    assert_eq!(f.cells[0].len(), 1);
    assert!(f.cells[0][0].gradient.x > 0.0);
}

#[test]
fn paths_cross_diagonal_ramps_without_jumps_but_cannot_climb_steep_faces() {
    for degrees in [42.0_f32, 48.0] {
        let mut ramp = obstacle(0, Vec3::new(10.0, 1.0, 40.0));
        ramp.xf.rot = Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4) * Mat3::from_rotation_x(degrees.to_radians());
        let point = |z| ramp.xf.apply(Vec3::new(0.0, 1.0, z)) + Vec3::Y * 2.0;
        for can_jump in [false, true] {
            let path = NavInput {
                agent: Agent { can_jump, ..Agent::default() },
                start: point(20.0),
                finish: point(-20.0),
                field: input(vec![ramp.clone()]),
                links: vec![],
                trusses: vec![],
            }.solve();
            if degrees < 45.0 {
                assert_eq!(path.status, S_SUCCESS);
                assert!(path.waypoints.iter().all(|w| w.action == 0));
            } else {
                assert_eq!(path.status, S_NO_PATH);
            }
        }
    }
}
