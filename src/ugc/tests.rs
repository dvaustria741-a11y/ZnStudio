use super::*;
use rustudio_core::asset_import::{import_local_bytes, TargetKind};

fn fixture() -> (Document, Ref, Fit) {
    let mut doc = Document::new_place();
    let obj = b"v 0 0 0\nv 1 0 0\nv 0 1 1\nvt 0 0\nvt 1 0\nvt 0 1\nf 1/1 2/2 3/3\n";
    let dom = import_local_bytes("Crown.obj", obj, None, TargetKind::Workspace).unwrap();
    let src = doc.try_paste_dom(dom, doc.default_parent(), "Import")[0];
    let (h, f) = Fit::load(&doc, src, false).unwrap();
    (doc, h, f)
}

#[test]
fn rigid_fit_persists_and_undo_leaves_source() {
    let (mut d, h, mut f) = fixture();
    assert_eq!(RULES.categories.len(), 19);
    assert_eq!(RULES.bodies.len(), 6);
    assert_eq!(f.mount().name, "HatAttachment");
    d.dom.insert(h, InstanceBuilder::new("Script"));
    d.dom
        .insert(h, InstanceBuilder::new("Weld").with_name("AccessoryWeld"));
    d.dom.insert(h, InstanceBuilder::new("SurfaceAppearance"));
    f.degrees = Vec3::new(15., -30., 42.);
    f.offset = Vec3::new(0.1, 0.2, 0.1);
    let model = f.build(&d, h, false).unwrap();
    let acc = insert(&mut d, model, None, "").unwrap()[0];
    let (part, loaded) = Fit::load(&d, acc, false).unwrap();
    assert_eq!(loaded.category().name, "Hat");
    assert!(loaded.pose().rot.abs_diff_eq(f.pose().rot, 1e-5));
    assert!(loaded.offset.abs_diff_eq(f.offset, 1e-5));
    assert!(d.find_child(part, "Script").is_none());
    assert!(d.find_child(part, "Weld").is_none());
    assert!(d.find_child(part, "SurfaceAppearance").is_some());
    let report = validation::check(&d, acc);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.triangles, 1);
    assert!(report.local);
    let data = d.encode_local(&[acc], false).unwrap();
    let dom = Document::decode(&data).unwrap();
    assert!(dom
        .descendants()
        .any(|i| i.class == "Attachment" && i.name == "HatAttachment"));
    d.undo().unwrap();
    assert!(!d.exists(acc) && d.exists(h) && d.find_child(h, "Script").is_some());
    d.redo().unwrap();
    assert!(d.exists(acc));
}

#[test]
fn fit_mount_and_validation_use_the_same_attachment_space() {
    let (mut d, h, mut f) = fixture();
    let rig = d
        .dom
        .insert(d.default_parent(), mannequin(rig::RigType::R15));
    f.offset = Vec3::Y * 0.4;
    f.degrees = Vec3::new(0., 0., 90.);
    let draft = f.build(&d, h, false).unwrap();
    let acc = insert(&mut d, draft, Some(rig), &f.mount().name).unwrap()[0];
    let handle = named(&d.dom, acc, "Handle").unwrap();
    let expected = cf_mul(
        &target_frame(&d.dom, rig, "HatAttachment").unwrap(),
        &f.pose(),
    );
    assert!(expected
        .pos
        .abs_diff_eq(frame(&d.dom, handle, "CFrame").pos, 1e-5));
    assert!(d.find_child(handle, "Weld").is_some());
    #[cfg(target_os = "linux")]
    {
        let place = Document::decode(&ui::studio_place(&d, acc).unwrap()).unwrap();
        assert!(place.descendants().any(|i| i.class == "Accessory"));
        assert!(!place
            .descendants()
            .any(|i| i.name == "AccessoryWeld" || i.class == "Humanoid"));
    }
    f.offset = Vec3::X * 2.;
    let draft = f.build(&d, h, false).unwrap();
    let bad = insert(&mut d, draft, None, "").unwrap()[0];
    assert!(validation::check(&d, bad)
        .errors
        .iter()
        .any(|e| e.contains("outside")));
}

#[test]
fn layered_requires_cages_and_preserves_settings() {
    let (mut d, h, _) = fixture();
    let (_, mut f) = Fit::load(&d, h, true).unwrap();
    assert_eq!(f.category().name, "Shirt");
    assert!(f.build(&d, h, false).is_err());
    f.inner = "123".into();
    f.outer = "456".into();
    f.order = 3;
    f.skin = 2;
    f.puff = 0.5;
    let draft = f.build(&d, h, false).unwrap();
    let acc = insert(&mut d, draft, None, "").unwrap()[0];
    let bytes = d.encode(&[acc], false).unwrap();
    let dom = Document::decode(&bytes).unwrap();
    let r = dom.root().children()[0];
    let d = Document::from_weak_dom(dom);
    let (_, fit) = Fit::load(&d, r, false).unwrap();
    assert!(fit.layered);
    assert_eq!(fit.inner, "rbxassetid://123");
    assert_eq!(fit.outer, "rbxassetid://456");
    assert_eq!((fit.order, fit.skin, fit.puff), (3, 2, 0.5));
    assert!(validation::check(&d, r)
        .notes
        .iter()
        .any(|n| n.contains("unavailable")));
}

#[test]
fn body_and_head_setup_make_copies_and_reject_missing_limbs() {
    let (mut d, h, _) = fixture();
    let head = body::prepare(&d, h).unwrap();
    assert!(head.descendants().any(|i| i.name == "HatAttachment"));
    let model = d
        .dom
        .insert(d.default_parent(), InstanceBuilder::new("Model"));
    assert!(body::prepare(&d, model).is_err());
    for group in &RULES.bodies {
        for name in group.parts.keys() {
            let p = d.dom.clone_within(h);
            d.dom.get_by_ref_mut(p).unwrap().name = name.clone();
            d.dom.transfer_within(p, model);
        }
    }
    let dom = body::prepare(&d, model).unwrap();
    let copy = insert(&mut d, dom, None, "").unwrap()[0];
    assert_eq!(
        d.dom
            .descendants_of(copy)
            .filter(|i| i.class == "Motor6D")
            .count(),
        15
    );
    assert_eq!(
        d.dom
            .descendants_of(model)
            .filter(|i| i.class == "Motor6D")
            .count(),
        0
    );
    let report = validation::check(&d, copy);
    assert_eq!(report.meshes, 15);
    assert!(report.errors.iter().any(|e| e.contains("FaceControls")));
}

#[test]
fn local_cages_are_bundled_and_keep_native_coordinates() {
    use rustudio_core::{
        asset_import,
        local_assets::{self, PreparedMesh, Upload},
    };
    let (mut doc, h, _) = fixture();
    let id = uri(&doc, h, "MeshId");
    let layer = doc.dom.insert(
        h,
        InstanceBuilder::new("WrapLayer")
            .with_property("ReferenceMeshId", ContentId::from(id.clone()))
            .with_property("CageMeshId", ContentId::from(id.clone())),
    );
    let files = asset_import::exportable_assets_of(&doc, layer);
    assert_eq!(files.len(), 2);
    let bundle = crate::asset_bundle::build(&doc, &[layer]).unwrap();
    assert_eq!((bundle.saved, bundle.missing), (1, 0));
    for key in ["CageMeshId", "ReferenceMeshId"] {
        assert!(bundle.bytes.windows(key.len()).any(|w| w == key.as_bytes()));
    }
    let rows = local_assets::scan(&doc.save_snapshot_async());
    let mesh = rows.iter().find(|m| m.source == id).unwrap();
    assert!(mesh.key().starts_with("cage:"));
    let PreparedMesh::Native(upload) = Upload::prepare_mesh(mesh).unwrap() else {
        panic!("Cage would be packed into a GLB")
    };
    let raw = mesh.bytes().unwrap();
    let parsed = rustudio_core::mesh::parse(&raw).unwrap();
    let encoded = rustudio_core::fbx::mesh_v2(&rustudio_core::fbx::Geometry {
        positions: parsed.positions,
        normals: parsed.normals,
        uvs: parsed.uvs,
        skin: None,
    });
    assert!(upload.native_mesh().unwrap().matches(&encoded));
    assert_eq!(local_assets::apply(&mut doc, &[(mesh, 123)]), 3);
    assert_eq!(uri(&doc, layer, "CageMeshId"), "rbxassetid://123");
    assert_eq!(uri(&doc, layer, "ReferenceMeshId"), "rbxassetid://123");
    doc.undo();
    assert_eq!(uri(&doc, layer, "ReferenceMeshId"), id);
}

#[test]
fn thumbnail_is_local_to_handle_and_targets_the_copy() {
    let (mut d, h, mut f) = fixture();
    let camera = Xform {
        pos: Vec3::new(1., 2., 3.),
        rot: Mat3::from_rotation_y(0.3),
    };
    f.thumbnail = Some(camera);
    f.scale = "Classic".into();
    let draft = f.build(&d, h, false).unwrap();
    let acc = insert(&mut d, draft, None, "").unwrap()[0];
    let dom = Document::decode(&d.encode(&[acc], false).unwrap()).unwrap();
    let acc = dom.root().children()[0];
    let d = Document::from_weak_dom(dom);
    let (copy, fit) = Fit::load(&d, acc, false).unwrap();
    let target = d.find_named(acc, "ThumbnailCameraTarget").unwrap();
    assert_eq!(d.prop(target, "Value"), Some(Variant::Ref(copy)));
    assert_eq!(fit.thumbnail.unwrap().pos, camera.pos);
    assert_eq!(fit.scale, "Classic");
}

#[test]
fn triangle_budget_includes_exact_limit() {
    for extra in [0, 1] {
        let mut doc = Document::new_place();
        let count = RULES.triangles + extra;
        let obj = format!("v 0 0 0\nv 1 0 0\nv 0 1 1\n{}", "f 1 2 3\n".repeat(count));
        let dom =
            import_local_bytes("Budget.obj", obj.as_bytes(), None, TargetKind::Workspace).unwrap();
        let source = doc.try_paste_dom(dom, doc.default_parent(), "Import")[0];
        let (h, fit) = Fit::load(&doc, source, false).unwrap();
        let draft = fit.build(&doc, h, false).unwrap();
        let acc = insert(&mut doc, draft, None, "").unwrap()[0];
        let report = validation::check(&doc, acc);
        assert_eq!(report.triangles, count);
        assert_eq!(
            report.errors.iter().any(|e| e.contains("accessory limit")),
            extra == 1
        );
    }
}

#[test]
fn surface_maps_are_editable_without_changing_the_source() {
    let (mut doc, h, mut fit) = fixture();
    fit.maps = ["12", "34", "56", "78"].map(String::from);
    let draft = fit.build(&doc, h, false).unwrap();
    let acc = insert(&mut doc, draft, None, "").unwrap()[0];
    let dom = Document::decode(&doc.encode(&[acc], false).unwrap()).unwrap();
    let r = dom.root().children()[0];
    let copy = Document::from_weak_dom(dom);
    let (_, fit) = Fit::load(&copy, r, false).unwrap();
    assert_eq!(
        fit.maps,
        ["12", "34", "56", "78"].map(|v| format!("rbxassetid://{v}"))
    );
    assert!(doc.find_child(h, "SurfaceAppearance").is_none());
}

#[test]
fn ribbon_entries_switch_and_close_the_same_window() {
    let ctx = egui::Context::default();
    rustudio_engine::theme::apply(&ctx);
    let mut app = crate::app::RustudioApp::new_in(
        &ctx,
        None,
        None,
        None,
        crate::app::Harness::test_empty(),
        false,
    );
    let ed = &mut app.ed;
    let entries = [
        "avatar_setup",
        "accessory_editor",
        "adaptive",
        "ugc_validation",
    ];
    for action in entries {
        assert_eq!(ed.action_state(action), (true, Some(false)));
        ed.ui_action(&ctx, action);
        for other in entries {
            assert_eq!(ed.action_state(other), (true, Some(action == other)));
        }
    }
    ed.ui_action(&ctx, "ugc_validation");
    assert_eq!(ed.action_state("ugc_validation"), (true, Some(false)));
}

#[cfg(not(target_arch = "wasm32"))]
fn neutral_head() -> (Document, Ref) {
    let mut obj = String::new();
    for y in 0..=20 {
        for x in 0..=20 {
            let u = x as f32 / 20. - 0.5;
            let v = y as f32 / 20. - 0.5;
            obj.push_str(&format!("v {u} {v} {}\n", -0.5 + 0.25 * (u * u + v * v)));
            if x > 0 && y > 0 {
                let i = x + y * 21 + 1;
                obj.push_str(&format!(
                    "f {} {} {i}\nf {} {i} {}\n",
                    i - 22,
                    i - 1,
                    i - 22,
                    i - 21
                ));
            }
        }
    }
    obj.push_str("v 0 0 0.5\nf 1 21 442\nf 21 441 442\nf 441 421 442\nf 421 1 442\n");
    let dom = import_local_bytes("Head.obj", obj.as_bytes(), None, TargetKind::Workspace).unwrap();
    let mut d = Document::new_place();
    let source = d.try_paste_dom(dom, d.default_parent(), "Import")[0];
    let (h, _) = Fit::load(&d, source, false).unwrap();
    (d, h)
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn all_required_expressions_deform_the_reopened_skinned_head() {
    use rustudio_core::{assets, local_assets, mesh};
    use rustudio_render::skin;
    let (mut doc, h) = neutral_head();
    let opts = generate::Options {
        cages: false,
        ..Default::default()
    };
    let dom = generate::setup(body::prepare(&doc, h).unwrap(), None, opts).unwrap();
    let copy = insert(&mut doc, dom, None, "").unwrap()[0];
    assert!(doc.find_child(h, "FaceControls").is_none());
    let id = uri(&doc, copy, "MeshId");
    let rows = local_assets::scan(&doc.save_snapshot_async());
    let upload = rows.iter().find(|r| r.source == id).unwrap();
    assert!(matches!(
        local_assets::Upload::prepare_mesh(upload).unwrap(),
        local_assets::PreparedMesh::Native(_)
    ));
    let bytes = doc.encode_local(&[copy], false).unwrap();
    let dom = Document::decode(&bytes).unwrap();
    let head = dom.root().children()[0];
    let mut d = Document::from_weak_dom(dom);
    let fc = d.find_child(head, "FaceControls").unwrap();
    let data = assets::generated(&id).unwrap();
    let base = skin::base(&id, &data).unwrap();
    let sample = |d: &Document| {
        let (pose, scale, origin) = skin::pose(d, head, &base).unwrap();
        skin::deform(&base, &pose, scale, origin).0
    };
    let neutral = base.positions.clone();
    for c in face::CONTROLS {
        let key = mesh::control_property(c);
        d.visual_facs.insert((fc, ustr(key)), 1.);
        let moved = sample(&d);
        assert!(moved.iter().all(|v| v.is_finite()));
        assert!(
            moved
                .iter()
                .zip(&neutral)
                .any(|(v, w)| v.distance(*w) > 0.001),
            "{key}"
        );
        d.visual_facs.clear();
    }
    doc.undo();
    assert!(doc.exists(h) && !doc.exists(copy));
}

#[test]
#[ignore = "Requires Roblox's creator template in the cache or a network connection"]
#[cfg(not(target_arch = "wasm32"))]
fn template_cages_preserve_standard_uv_sets() {
    use rustudio_core::{assets, mesh};
    let (mut doc, h) = neutral_head();
    let id = uri(&doc, h, "MeshId");
    let (inner, outer) = generate::clothing(&id, None, "Shirt", 0.02).unwrap();
    let decode = |id: &str| mesh::parse(&assets::generated(id).unwrap()).unwrap();
    let a = decode(&inner);
    let b = decode(&outer);
    assert_eq!(a.uvs, b.uvs);
    assert_ne!(a.positions, b.positions);
    let unique = |m: &mesh::MeshData| {
        m.uvs
            .iter()
            .map(|v| v.to_array().map(f32::to_bits))
            .collect::<std::collections::HashSet<_>>()
            .len()
    };
    assert_eq!(unique(&a), 1709);
    let generated =
        generate::setup(body::prepare(&doc, h).unwrap(), None, Default::default()).unwrap();
    let head = insert(&mut doc, generated, None, "").unwrap()[0];
    let wrap = doc.find_child(head, "WrapTarget").unwrap();
    assert_eq!(unique(&decode(&uri(&doc, wrap, "CageMeshId"))), 343);
    assert!(doc.find_child(head, "FaceControls").is_some());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[ignore = "Uses the public Roblox cage template"]
fn segmented_setup_generates_all_body_cages_and_preserves_authored_ones() {
    let (mut d, head) = neutral_head();
    let model = d
        .dom
        .insert(d.default_parent(), InstanceBuilder::new("Model"));
    for name in RULES.bodies.iter().flat_map(|b| b.parts.keys()) {
        let p = d.dom.clone_within(head);
        d.dom.get_by_ref_mut(p).unwrap().name = name.clone();
        d.dom.transfer_within(p, model);
    }
    let dom = generate::setup(body::prepare(&d, model).unwrap(), None, Default::default()).unwrap();
    assert_eq!(
        dom.descendants()
            .filter(|i| i.class == "WrapTarget")
            .count(),
        15
    );
    let copy = insert(&mut d, dom, None, "").unwrap()[0];
    let head = named(&d.dom, copy, "Head").unwrap();
    let id = uri(&d, head, "MeshId");
    let target = d.find_child(head, "WrapTarget").unwrap();
    let cage = uri(&d, target, "CageMeshId");
    let options = generate::Options {
        pad: 0.08,
        ..Default::default()
    };
    let second = generate::setup(body::prepare(&d, copy).unwrap(), None, options).unwrap();
    let second = insert(&mut d, second, None, "").unwrap()[0];
    let h = named(&d.dom, second, "Head").unwrap();
    assert_eq!(uri(&d, h, "MeshId"), id);
    assert_eq!(
        uri(&d, d.find_child(h, "WrapTarget").unwrap(), "CageMeshId"),
        cage
    );
    assert_eq!(
        d.dom
            .descendants_of(second)
            .filter(|i| i.class == "FaceControls")
            .count(),
        1
    );
}

#[test]
fn shoe_pair_requires_both_sides_and_validates_both_handles() {
    let (mut doc, mesh, mut fit) = fixture();
    let shoes = doc
        .dom
        .insert(doc.default_parent(), InstanceBuilder::new("Model"));
    for name in ["LeftShoe", "RightShoe"] {
        fit.category = RULES
            .categories
            .iter()
            .position(|c| c.name == name)
            .unwrap();
        fit.layered = true;
        fit.offset = fit.mount().offset;
        fit.size = fit.mount().size * 0.25;
        fit.inner = "123".into();
        fit.outer = "456".into();
        let dom = fit.build(&doc, mesh, false).unwrap();
        let acc = insert(&mut doc, dom, None, "").unwrap()[0];
        doc.dom.transfer_within(acc, shoes);
        let report = validation::check(&doc, shoes);
        assert_eq!(validation::bundle(&doc, shoes).0, "Shoes");
        if name == "LeftShoe" {
            assert!(report.errors.iter().any(|s| s.contains("RightShoe")));
        } else {
            assert_eq!(report.meshes, 2);
            assert!(report.errors.is_empty(), "{:?}", report.errors);
        }
    }
}

#[test]
fn rotated_and_offset_remote_handles_are_rejected_by_bounds_check() {
    let mut doc = Document::new_place();
    let remote_handle = doc.dom.insert(
        doc.default_parent(),
        InstanceBuilder::new("MeshPart")
            .with_name("RemoteHat")
            .with_property("MeshId", ContentId::from("rbxassetid://999999999999"))
            .with_property("Size", Variant::Vector3(rv3(Vec3::new(2.5, 2.5, 1.0)))),
    );
    let (_, mut fit) = Fit::load(&doc, remote_handle, false).unwrap();
    assert_eq!(fit.category().name, "Hat");

    // 45° around Z: rotated X extent is 2.5 * sqrt(2) ≈ 3.535 > 3.0 Hat X limit.
    fit.degrees = Vec3::new(0., 0., 45.);
    fit.offset = Vec3::ZERO;
    let draft = fit.build(&doc, remote_handle, false).unwrap();
    let rotated = insert(&mut doc, draft, None, "").unwrap()[0];
    assert!(
        validation::check(&doc, rotated)
            .errors
            .iter()
            .any(|e| e.contains("outside")),
        "45-degree rotated oversized Handle should fail bounds check"
    );

    // Offset remote Handle: 1x1x1 shifted by X=2.0 extends to X=2.5 > 1.5.
    fit.degrees = Vec3::ZERO;
    fit.size = Vec3::ONE;
    fit.offset = Vec3::X * 2.0;
    let draft = fit.build(&doc, remote_handle, false).unwrap();
    let offset = insert(&mut doc, draft, None, "").unwrap()[0];
    assert!(
        validation::check(&doc, offset)
            .errors
            .iter()
            .any(|e| e.contains("outside")),
        "offset remote Handle should fail bounds check"
    );

    // 45° rotated 1x1x1 Handle centered at origin fits comfortably inside 3x4x3.
    fit.degrees = Vec3::new(0., 0., 45.);
    fit.size = Vec3::ONE;
    fit.offset = Vec3::ZERO;
    let draft = fit.build(&doc, remote_handle, false).unwrap();
    let valid = insert(&mut doc, draft, None, "").unwrap()[0];
    assert!(
        !validation::check(&doc, valid)
            .errors
            .iter()
            .any(|e| e.contains("outside")),
        "centered 1x1x1 rotated Handle should fit inside Hat box"
    );
}

#[test]
fn body_validation_checks_bounds_attachments_and_head_class() {
    let (mut doc, h, _) = fixture();
    let head_dom = body::prepare(&doc, h).unwrap();
    let head = insert(&mut doc, head_dom, None, "").unwrap()[0];

    // Oversized head (> 3x3x3 max DynamicHead bounds).
    doc.dom
        .get_by_ref_mut(head)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(rv3(Vec3::splat(4.0))));
    let report = validation::check(&doc, head);
    assert!(
        report.errors.iter().any(|e| e.contains("DynamicHead bounds")),
        "{:?}",
        report.errors
    );

    // Restore valid size, then push HatAttachment below head center (LowerBound.y > 0).
    doc.dom
        .get_by_ref_mut(head)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(rv3(Vec3::ONE)));
    let hat = named(&doc.dom, head, "HatAttachment").unwrap();
    doc.dom.get_by_ref_mut(hat).unwrap().properties.insert(
        ustr("CFrame"),
        Variant::CFrame(
            Xform {
                pos: Vec3::new(0., -0.4, 0.),
                rot: Mat3::IDENTITY,
            }
            .to_cframe(),
        ),
    );
    let report = validation::check(&doc, head);
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("HatAttachment") && e.contains("bounds")),
        "{:?}",
        report.errors
    );

    // A Model with a non-MeshPart named "Head" plus one other MeshPart is Body, not DynamicHead.
    let model = doc
        .dom
        .insert(doc.default_parent(), InstanceBuilder::new("Model"));
    doc.dom
        .insert(model, InstanceBuilder::new("Folder").with_name("Head"));
    let part = doc.dom.clone_within(h);
    doc.dom.get_by_ref_mut(part).unwrap().name = "LeftHand".into();
    doc.dom.transfer_within(part, model);
    assert_eq!(validation::bundle(&doc, model).0, "Body");

    // Non-shoe/eyebrow/eyelash Accessory inside a bundle Model must be flagged.
    let head_bundle = doc
        .dom
        .insert(doc.default_parent(), InstanceBuilder::new("Model"));
    let head_part = doc.dom.clone_within(head);
    doc.dom.transfer_within(head_part, head_bundle);
    let hat_type = doc::enum_item_value("AccessoryType", "Hat").unwrap();
    doc.dom.insert(
        head_bundle,
        InstanceBuilder::new("Accessory")
            .with_name("ExtraHat")
            .with_property("AccessoryType", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(hat_type))),
    );
    let report = validation::check(&doc, head_bundle);
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("Unexpected accessory") && e.contains("ExtraHat")),
        "{:?}",
        report.errors
    );
}
