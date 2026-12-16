use super::*;
use rbx_dom_weak::{InstanceBuilder, ustr};

fn modifier(doc: &mut Document, owner: Ref, label: &str, pass: bool) -> Ref {
    doc.insert(
        owner,
        InstanceBuilder::new("PathfindingModifier")
            .with_property("Label", label.to_owned())
            .with_property("PassThrough", pass),
    )
}

fn lane(width: f32, wall_width: f32) -> (Document, Ref, Ref, Ref) {
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let floor = doc.insert(
        ws,
        doc::new_part("Floor", 1, Vec3::new(0., 255., 0.), Vec3::new(72., 2., width), [0; 3]),
    );
    let model = doc.insert(ws, InstanceBuilder::new("Model"));
    let folder = doc.insert(model, InstanceBuilder::new("Folder"));
    let inner = doc.insert(folder, InstanceBuilder::new("Model"));
    let wall = doc.insert(
        inner,
        doc::new_part(
            "Gate",
            1,
            Vec3::new(0., 262., 0.),
            Vec3::new(16., 12., wall_width),
            [0; 3],
        ),
    );
    (doc, model, wall, floor)
}

fn route(doc: &Document, agent: &Agent) -> Solved {
    solve(doc, agent, Vec3::new(-25., 258., 0.), Vec3::new(25., 258., 0.))
}

fn lane_field(doc: &Document) -> Field {
    let (lo, hi) = (Vec2::splat(-32.), Vec2::splat(32.));
    let input = FieldInput::gather(doc, &NavWorld::default(), lo, hi);
    Field::rasterise(&input, lo, hi, 1., 230., 280., &Agent::default())
}

#[test]
fn nested_model_and_part_override_the_entire_modifier() {
    let (mut doc, model, wall, _) = lane(24., 30.);
    let inner = doc.dom.get_by_ref(wall).unwrap().parent();
    let mut agent = Agent::default();
    assert_eq!(route(&doc, &agent).status, S_NO_PATH);
    modifier(&mut doc, model, "Outer", true);
    let open = route(&doc, &agent);
    assert_eq!(open.status, S_SUCCESS);
    assert!(open.waypoints.iter().any(|w| w.label == "Outer"));
    agent.costs.insert("Outer".into(), f32::INFINITY);
    assert_eq!(route(&doc, &agent).status, S_NO_PATH);

    modifier(&mut doc, inner, "Inner", true);
    let inner_path = route(&doc, &agent);
    assert_eq!(inner_path.status, S_SUCCESS);
    assert!(inner_path.waypoints.iter().any(|w| w.label == "Inner"));
    let direct = modifier(&mut doc, wall, "Direct", false);
    assert_eq!(route(&doc, &agent).status, S_NO_PATH);
    doc.set_prop_live(direct, ustr("PassThrough"), Variant::Bool(true));
    assert!(route(&doc, &agent).waypoints.iter().any(|w| w.label == "Direct"));
}

#[test]
fn expensive_and_forbidden_noncolliding_regions_force_detours() {
    let (mut doc, model, wall, _) = lane(64., 20.);
    doc.set_prop_live(wall, ustr("CanCollide"), Variant::Bool(false));
    modifier(&mut doc, model, "Hazard", false);
    let mut agent = Agent::default();
    assert!(route(&doc, &agent).waypoints.iter().any(|w| w.label == "Hazard"));
    for cost in [30., f32::INFINITY] {
        agent.costs.insert("Hazard".into(), cost);
        let path = route(&doc, &agent);
        assert_eq!(path.status, S_SUCCESS);
        assert!(
            path.waypoints.iter().any(|w| w.pos.z.abs() >= 10.),
            "cost {cost}: {:?}",
            path.waypoints
        );
        assert!(path.waypoints.iter().all(|w| w.label != "Hazard"));
    }
}

#[test]
fn model_labels_individual_parts_and_leaves_the_gap_clear() {
    let (mut doc, model, wall, _) = lane(64., 12.);
    doc.set_prop_live(wall, ustr("CanCollide"), Variant::Bool(false));
    doc.insert(
        model,
        doc::new_part("Other", 1, Vec3::new(0., 262., 24.), Vec3::new(16., 12., 12.), [0; 3]),
    );
    modifier(&mut doc, model, "Gate", true);
    let f = lane_field(&doc);
    for (z, painted) in [(0., true), (12., false), (24., true)] {
        let (x, z) = f.cell_of(Vec3::new(0., 256., z));
        let cell = &f.cells[f.index(x, z).unwrap()];
        assert_eq!(cell.len(), 1);
        assert_eq!(cell[0].h, 256.);
        assert_eq!(f.labels[cell[0].label as usize] == "Gate", painted);
    }
}

#[test]
fn changing_parent_recomputes_surface_labels_and_passability() {
    let (mut doc, model, wall, floor) = lane(24., 30.);
    let m = modifier(&mut doc, model, "Panel", false);
    let agent = Agent::default();
    let field = lane_field(&doc);
    let top = &field.cells[field.index(32, 32).unwrap()][0];
    assert_eq!(top.h, 268.);
    assert_eq!(field.labels[top.label as usize], "Panel");
    doc.set_prop_live(m, ustr("PassThrough"), Variant::Bool(true));
    doc.set_prop_live(m, ustr("Label"), Variant::String(String::new()));
    doc.set_prop_live(
        wall,
        ustr("Material"),
        Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1280)),
    );
    let open = route(&doc, &agent);
    assert_eq!(open.status, S_SUCCESS);
    assert!(open.waypoints.iter().all(|w| w.label == "Plastic"));
    doc.reparent(&[floor], model);
    assert_eq!(route(&doc, &agent).status, S_NO_PATH);
}

#[test]
fn humanoid_descendants_do_not_paint_modifier_regions() {
    let (mut doc, model, _, _) = lane(24., 30.);
    modifier(&mut doc, model, "Character", true);
    doc.insert(model, InstanceBuilder::new("Humanoid"));
    let mut agent = Agent::default();
    agent.costs.insert("Character".into(), f32::INFINITY);
    let path = route(&doc, &agent);
    assert_eq!(path.status, S_SUCCESS);
    assert!(path.waypoints.iter().all(|w| w.label != "Character"));
}
