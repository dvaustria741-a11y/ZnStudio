//! Fit a neutral, front-facing (-Z) humanoid head. Distances are normalized
//! per axis, so the same weights work on tall and wide heads.
#[cfg(not(target_arch = "wasm32"))]
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use rustudio_core::{asset_import, fbx, mech, mesh};

pub(super) const CONTROLS: [&str; 17] = [
    "l_EC", "r_EC", "c_ELD", "c_JD", "c_PK", "l_LCP", "r_LCP", "c_CR", "c_CRUL", "l_CHR", "r_CHR",
    "l_IBR", "r_IBR", "l_LCD", "r_LCD", "l_LLD", "r_LLD",
];

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn bind(
    dom: &mut WeakDom,
    part: Ref,
    m: mesh::MeshData,
    anchors: [f32; 5],
) -> Result<(), String> {
    let [eyes, eye_y, mouth, brow, lips] = anchors;
    if mouth >= eye_y || eye_y >= brow {
        return Err("Keep the brows above the eyes and the eyes above the mouth.".into());
    }
    let extent = m.max - m.min;
    if !extent.is_finite() || extent.min_element() <= f32::EPSILON {
        return Err("Use a three-dimensional head mesh with finite vertices.".into());
    }
    let center = (m.max + m.min) * 0.5;
    let mut skin = fbx::MeshSkin {
        bones: vec![fbx::MeshSkinBone {
            name: "FaceRoot".into(),
            parent: None,
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        }],
        corner_bones: vec![],
        corner_weights: vec![],
    };
    let mut facs = mesh::Facs {
        controls: CONTROLS.map(str::to_owned).into(),
        cols: CONTROLS.len(),
        ..Default::default()
    };
    let mut sites = Vec::new();
    let travel = extent * mech::UGC_EXPRESSION_TRAVEL;
    let mut bone = |name: String, x: f32, y: f32, actions: &[(usize, Vec3)]| {
        let p = Vec3::new(x, y, -0.5);
        sites.push(p);
        skin.bones.push(fbx::MeshSkinBone {
            name: name.clone(),
            parent: Some(0),
            pos: p * extent,
            rot: Mat3::IDENTITY,
        });
        facs.bones.push(name);
        for c in 0..facs.cols {
            let d = actions
                .iter()
                .find(|a| a.0 == c)
                .map_or(Vec3::ZERO, |a| a.1)
                * travel;
            for (mat, v) in facs.mats.iter_mut().zip([d.x, d.y, d.z, 0., 0., 0.]) {
                mat.push(v);
            }
        }
    };
    let (up, down, forward) = (Vec3::Y, -Vec3::Y, -Vec3::Z);
    for (s, side, sign) in [(0, "Left", -1.), (1, "Right", 1.)] {
        let out = Vec3::X * sign;
        let x = sign * eyes;
        bone(
            format!("{side}Lid"),
            x,
            eye_y + mech::UGC_FACE_FALLOFF * 0.5,
            &[(s, down), (2, down * 0.5)],
        );
        bone(
            format!("{side}Eye"),
            x,
            eye_y - mech::UGC_FACE_FALLOFF * 0.5,
            &[(s, up * 0.5), (2, down)],
        );
        bone(format!("{side}Brow"), x * 0.65, brow, &[(11 + s, up)]);
        bone(
            format!("{side}Cheek"),
            x * 1.5,
            (eye_y + mouth) * 0.5,
            &[(9 + s, up + forward * 0.5), (5 + s, up * 0.5)],
        );
        bone(
            format!("{side}Corner"),
            sign * lips * 1.6,
            mouth,
            &[
                (5 + s, up + out * 0.6),
                (13 + s, down),
                (4, forward - out),
                (3, down * 0.5),
            ],
        );
        bone(
            format!("{side}LowerLip"),
            sign * lips * 0.5,
            mouth - lips * 0.5,
            &[(15 + s, down), (3, down * 1.5), (4, forward), (7, up)],
        );
    }
    bone(
        "UpperLip".into(),
        0.,
        mouth + lips * 0.5,
        &[(8, up), (4, forward)],
    );
    bone(
        "Jaw".into(),
        0.,
        (mouth - 0.5) * 0.5,
        &[(3, down * 2.), (7, up), (8, up * 0.5)],
    );
    let mut positions = m.positions;
    skin.corner_bones.reserve(positions.len());
    skin.corner_weights.reserve(positions.len());
    let mut active = vec![false; sites.len()];
    for v in &mut positions {
        *v -= center;
        let p = *v / extent;
        let mut top = [(0usize, -1.0f32); 3];
        for (i, site) in sites.iter().enumerate() {
            let delta = (p - *site).truncate() / mech::UGC_FACE_FALLOFF;
            let w = (-delta.length_squared()).exp();
            if w > top[0].1 {
                top[2] = top[1];
                top[1] = top[0];
                top[0] = (i, w);
            } else if w > top[1].1 {
                top[2] = top[1];
                top[1] = (i, w);
            } else if w > top[2].1 {
                top[2] = (i, w);
            }
        }
        let strength = (top[0].1 * 1.5).min(1.) * (-p.z * 4.).clamp(0., 1.);
        let total = (top[0].1 + top[1].1 + top[2].1).max(f32::EPSILON);
        let mut ids = [0u16; 4];
        let mut weights = [0u8; 4];
        let mut left = 255;
        for j in 0..3 {
            let (idx, w) = top[j];
            ids[j] = (idx + 1) as u16;
            weights[j] = ((w / total * strength * 255.).round() as u8).min(left);
            left -= weights[j];
            active[idx] |= weights[j] != 0;
        }
        weights[3] = left;
        skin.corner_bones.push(ids);
        skin.corner_weights.push(weights);
    }
    if active.iter().any(|a| !*a) {
        return Err("Some facial regions have no nearby vertices. Use a denser head facing −Z or adjust the eye and mouth landmarks.".into());
    }
    let part_size = doc::vec3_of(
        dom.get_by_ref(part)
            .unwrap()
            .properties
            .get(&ustr("Size"))
            .cloned(),
    )
    .unwrap_or(extent);
    let old: Vec<_> = children(dom, part)
        .filter(|i| i.class == "Bone")
        .map(|i| i.referent())
        .collect();
    for r in old {
        dom.destroy(r);
    }
    let root = dom.insert(part, InstanceBuilder::new("Bone").with_name("FaceRoot"));
    for b in &skin.bones[1..] {
        dom.insert(
            root,
            InstanceBuilder::new("Bone")
                .with_name(&b.name)
                .with_property(
                    "CFrame",
                    Xform {
                        pos: b.pos * part_size / extent,
                        rot: b.rot,
                    }
                    .to_cframe(),
                ),
        );
    }
    let g = fbx::Geometry {
        positions,
        normals: m.normals,
        uvs: m.uvs,
        skin: Some(skin),
    };
    let data = mesh::encode_dynamic_head(&g, &facs)?;
    mesh::parse(&data)?;
    let id = asset_import::register_uri("head.mesh", data);
    let props = &mut dom.get_by_ref_mut(part).unwrap().properties;
    props.remove(&ustr("MeshContent"));
    props.insert(ustr("MeshId"), Variant::ContentId(ContentId::from(id)));
    props.insert(ustr("InitialSize"), Variant::Vector3(rv3(extent)));
    props.insert(ustr("HasSkinnedMesh"), Variant::Bool(true));
    Ok(())
}
