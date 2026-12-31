//! Numerical attachment transform regressions, independent of rendering.
use super::*;
use rbx_dom_weak::InstanceBuilder;
fn cf(p: Vec3, r: Mat3) -> Variant { Variant::CFrame(Xform {pos:p,rot:r}.to_cframe()) }
#[test]
fn nested_bones_and_terrain() {
    let mut d = Document::new_place();
    let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
    let p = d.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", cf(Vec3::new(10.,0.,0.), Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2))));
    let b = d.insert(p, InstanceBuilder::new("Bone").with_property("CFrame", cf(Vec3::X, Mat3::IDENTITY)).with_property("Transform", cf(Vec3::Y, Mat3::IDENTITY)));
    assert!((world(&d,b,false).unwrap().pos-Vec3::new(10.,1.,0.)).length()<1e-5);
    assert!((world(&d,b,true).unwrap().pos-Vec3::new(9.,1.,0.)).length()<1e-5);
    let a = d.insert(b, InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::X, Mat3::IDENTITY)));
    assert!((world(&d,a,false).unwrap().pos-Vec3::new(9.,2.,0.)).length()<1e-5);
    assert!((world(&d,a,true).unwrap().pos-Vec3::new(9.,2.,0.)).length()<1e-5);
    let terrain = d.insert(ws, InstanceBuilder::new("Terrain").with_property("CFrame", cf(Vec3::splat(100.), Mat3::IDENTITY)));
    let a = d.insert(terrain, InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::X, Mat3::IDENTITY)));
    assert_eq!(world(&d,a,false).unwrap().pos, Vec3::X);
    let a = d.insert(ws, InstanceBuilder::new("Attachment"));
    assert_eq!(world(&d,a,true).unwrap().pos, Vec3::ZERO);

    let cam = d.insert(
        ws,
        InstanceBuilder::new("Camera").with_property(
            "CFrame",
            cf(Vec3::new(0.0, 20.0, 0.0), Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2)),
        ),
    );
    let cam_a = d.insert(
        cam,
        InstanceBuilder::new("Attachment").with_property(
            "CFrame",
            cf(Vec3::new(0.0, 0.0, -2.0), Mat3::IDENTITY),
        ),
    );
    // Rotating (0, 0, -2) by +90 deg around Y maps -Z to -X: (-2, 20, 0).
    let cam_w = world(&d, cam_a, true).unwrap();
    assert!((cam_w.pos - Vec3::new(-2.0, 20.0, 0.0)).length() < 1e-5, "{:?}", cam_w.pos);
}

#[test]
fn model_hosted_attachment_matches_studio_pivot_to() {
    // Exact Roblox Studio Command Bar case:
    //   Model:PivotTo(CFrame.new(Vector3.new(10, 0, 0), Vector3.zero))
    //   Attachment.CFrame = CFrame.new(10, 0, 0)
    //   Attachment.WorldCFrame == (10, 0, -10, 0, 0, 1, 0, 1, 0, -1, 0, 0)
    let mut d = Document::new_place();
    let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
    // Look from (10, 0, 0) to (0, 0, 0): right=(0,0,-1), up=(0,1,0), back=(1,0,0).
    let pivot = Xform {
        pos: Vec3::new(10.0, 0.0, 0.0),
        rot: Mat3::from_cols(
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
        ),
    };
    let model = d.insert(
        ws,
        InstanceBuilder::new("Model")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot.to_cframe()))),
    );
    let _part = d.insert(
        model,
        InstanceBuilder::new("Part").with_property("CFrame", Variant::CFrame(pivot.to_cframe())),
    );
    let att = d.insert(
        model,
        InstanceBuilder::new("Attachment")
            .with_property("CFrame", cf(Vec3::new(10.0, 0.0, 0.0), Mat3::IDENTITY)),
    );

    let w = world(&d, att, true).unwrap();
    assert!((w.pos - Vec3::new(10.0, 0.0, -10.0)).length() < 1e-5, "pos={:?}", w.pos);
    // Check row-major 3x3 matches (0, 0, 1, 0, 1, 0, -1, 0, 0).
    let expected_rot = Mat3::from_cols(
        Vec3::new(0.0, 0.0, -1.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
    );
    assert!((w.rot.x_axis - expected_rot.x_axis).length() < 1e-5);
    assert!((w.rot.y_axis - expected_rot.y_axis).length() < 1e-5);
    assert!((w.rot.z_axis - expected_rot.z_axis).length() < 1e-5);
    // in_part remains strictly BasePart-only for physics joints/bodies.
    assert!(in_part(&d, att, true).is_none());
}

#[test]
fn model_hosted_attachment_handles_world_pivot_primary_part_bounds_and_nesting() {
    let mut d = Document::new_place();
    let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();

    // 1. TreadmillAdmin-style Model: WorldPivotData only, no PrimaryPart, no child Parts.
    let tm_pivot = Xform {
        pos: Vec3::new(-63.6503, 17.22884, -63.31378),
        rot: Mat3::from_cols(
            Vec3::new(-0.9872797, 0.0, 0.15899123),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-0.15899125, 0.0, -0.98728),
        ),
    };
    let tm = d.insert(
        ws,
        InstanceBuilder::new("Model")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(tm_pivot.to_cframe()))),
    );
    let a0_local = Xform {
        pos: Vec3::new(-0.33239338, -8.464621, -17.871855),
        rot: Mat3::from_cols(
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ),
    };
    let a0 = d.insert(
        tm,
        InstanceBuilder::new("Attachment").with_property("CFrame", Variant::CFrame(a0_local.to_cframe())),
    );
    let expected_a0 = compose(tm_pivot, a0_local);
    let got_a0 = world(&d, a0, true).unwrap();
    assert!((got_a0.pos - expected_a0.pos).length() < 1e-4, "{:?} vs {:?}", got_a0.pos, expected_a0.pos);

    // 2. Model with PrimaryPart + PivotOffset (PrimaryPart wins over WorldPivotData).
    let pp_model = d.insert(
        ws,
        InstanceBuilder::new("Model").with_property(
            "WorldPivotData",
            Variant::OptionalCFrame(Some(Xform { pos: Vec3::new(999.0, 0.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        ),
    );
    let pp = d.insert(
        pp_model,
        InstanceBuilder::new("Part")
            .with_property("CFrame", cf(Vec3::new(20.0, 0.0, 0.0), Mat3::IDENTITY))
            .with_property("PivotOffset", cf(Vec3::new(0.0, 5.0, 0.0), Mat3::IDENTITY)),
    );
    d.set_prop_live(pp_model, ustr("PrimaryPart"), Variant::Ref(pp));
    let pp_att = d.insert(
        pp_model,
        InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::new(0.0, 0.0, 3.0), Mat3::IDENTITY)),
    );
    assert!((world(&d, pp_att, true).unwrap().pos - Vec3::new(20.0, 5.0, 3.0)).length() < 1e-5);

    // 3. Model with neither PrimaryPart nor WorldPivotData falls back to parts bounds center,
    //    and empty Model falls back to identity.
    let bounds_model = d.insert(ws, InstanceBuilder::new("Model"));
    let _p1 = d.insert(
        bounds_model,
        InstanceBuilder::new("Part")
            .with_property("CFrame", cf(Vec3::new(4.0, 2.0, 0.0), Mat3::IDENTITY))
            .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0))),
    );
    let _p2 = d.insert(
        bounds_model,
        InstanceBuilder::new("Part")
            .with_property("CFrame", cf(Vec3::new(8.0, 2.0, 0.0), Mat3::IDENTITY))
            .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0))),
    );
    let bounds_att = d.insert(
        bounds_model,
        InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::new(0.0, 1.0, 0.0), Mat3::IDENTITY)),
    );
    assert!((world(&d, bounds_att, true).unwrap().pos - Vec3::new(6.0, 3.0, 0.0)).length() < 1e-5);

    let empty_model = d.insert(ws, InstanceBuilder::new("Model"));
    let empty_att = d.insert(
        empty_model,
        InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::new(1.0, 2.0, 3.0), Mat3::IDENTITY)),
    );
    assert!((world(&d, empty_att, true).unwrap().pos - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);

    // 4. Nested Attachment/Bone inside a Model, and nested Model inside a Model (nearest Model wins).
    let outer = d.insert(
        ws,
        InstanceBuilder::new("Model").with_property(
            "WorldPivotData",
            Variant::OptionalCFrame(Some(Xform { pos: Vec3::new(100.0, 0.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        ),
    );
    let inner = d.insert(
        outer,
        InstanceBuilder::new("Model").with_property(
            "WorldPivotData",
            Variant::OptionalCFrame(Some(Xform { pos: Vec3::new(5.0, 0.0, 0.0), rot: Mat3::IDENTITY }.to_cframe())),
        ),
    );
    let bone = d.insert(
        inner,
        InstanceBuilder::new("Bone")
            .with_property("CFrame", cf(Vec3::new(0.0, 2.0, 0.0), Mat3::IDENTITY))
            .with_property("Transform", cf(Vec3::new(0.0, 0.0, 4.0), Mat3::IDENTITY)),
    );
    let nested_att = d.insert(
        bone,
        InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::new(1.0, 0.0, 0.0), Mat3::IDENTITY)),
    );
    assert!((world(&d, nested_att, true).unwrap().pos - Vec3::new(6.0, 2.0, 4.0)).length() < 1e-5);
    assert!((parent(&d, nested_att, true).unwrap().pos - Vec3::new(5.0, 2.0, 4.0)).length() < 1e-5);

    // 5. Workspace itself is a WorldRoot, never a Model pivot host.
    let ws_att = d.insert(
        ws,
        InstanceBuilder::new("Attachment").with_property("CFrame", cf(Vec3::new(2.0, 3.0, 4.0), Mat3::IDENTITY)),
    );
    assert!((world(&d, ws_att, true).unwrap().pos - Vec3::new(2.0, 3.0, 4.0)).length() < 1e-5);
}
