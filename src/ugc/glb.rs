//! Keep the same detached insertion and undo path as server-upload avatars.
use super::*;
use rustudio_core::asset_import::{self, TargetKind};
use std::{collections::HashMap, path::Path};

/// A saved Auto Setup result should reopen with the same rig as a job
/// download. Other GLBs use the ordinary importer and its sibling resolver.
fn is_auto_setup(data: &[u8]) -> bool {
    if !data.starts_with(b"glTF") || data.len() < 20 || &data[16..20] != b"JSON" {
        return false;
    }
    let len = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    let Some(chunk) = data[20..].get(..len) else {
        return false;
    };
    // Read only the generator tag. Don't construct a second copy of a
    // potentially large scene just to decide which importer should own it.
    #[derive(serde::Deserialize)]
    struct Header<'a> {
        #[serde(borrow)]
        asset: Asset<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Asset<'a> {
        #[serde(borrow)]
        generator: std::borrow::Cow<'a, str>,
    }
    serde_json::from_slice::<Header>(chunk)
        .is_ok_and(|h| h.asset.generator.starts_with("Roblox meshlab-common "))
        && (chunk.windows(10).any(|w| w == b"_OuterCage")
            || chunk.windows(13).any(|w| w == b"RootFaceJoint")
            || chunk.windows(16).any(|w| w == b"HumanoidRootNode"))
}

pub(crate) fn import_bytes(
    name: &str,
    data: &[u8],
    base: Option<&Path>,
    siblings: Option<&HashMap<String, Vec<u8>>>,
    target: TargetKind,
) -> Result<WeakDom, String> {
    if is_auto_setup(data) {
        return import(data);
    }
    asset_import::import_local_bytes_with_siblings(name, data, base, siblings, target)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn import_file(path: &Path, target: TargetKind) -> Result<WeakDom, String> {
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("glb"))
    {
        return asset_import::import_local_file(path, target);
    }
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    import_bytes(
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("avatar.glb"),
        &data,
        path.parent(),
        None,
        target,
    )
}

pub(super) fn import(data: &[u8]) -> Result<WeakDom, String> {
    import_with(data, true)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn inspect(data: &[u8]) -> Result<WeakDom, String> {
    import_with(data, false)
}

fn import_with(data: &[u8], register: bool) -> Result<WeakDom, String> {
    let dom = if register {
        rustudio_core::asset_import::import_avatar_glb(data)?
    } else {
        rustudio_core::asset_import::import_avatar_glb_without_register(data)?
    };
    let model = dom.root().children()[0];
    if named(&dom, model, "LowerTorso").is_none() {
        return Ok(dom);
    }
    let mut rigged = body::prepare(&Document::from_weak_dom(dom), model)?;
    let root = rigged.root().children()[0];
    // Recompute hip height from the imported limb lengths. Keep every mesh
    // in its bind pose and move only the invisible root to its new joint.
    rig::reseat_r15_joints(&mut rigged, root);
    let root_part = named(&rigged, root, "HumanoidRootPart").ok_or("Missing R15 root.")?;
    let lower = named(&rigged, root, "LowerTorso").ok_or("Missing R15 lower torso.")?;
    let attachment = |part| {
        named(&rigged, part, "RootRigAttachment")
            .map(|a| frame(&rigged, a, "CFrame"))
            .ok_or("Missing R15 root attachment.")
    };
    let joint = cf_mul(&frame(&rigged, lower, "CFrame"), &attachment(lower)?);
    let pose = cf_mul(&joint, &attachment(root_part)?.inverse());
    rigged
        .get_by_ref_mut(root_part)
        .unwrap()
        .properties
        .insert(ustr("CFrame"), Variant::CFrame(pose.to_cframe()));
    rig::upgrade_rig(&mut rigged, root);
    Ok(rigged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::{assets, mesh};
    use rustudio_render::skin;

    #[test]
    fn recognizes_only_avatar_exports() {
        fn header(generator: &str, label: &str) -> Vec<u8> {
            let text =
                serde_json::json!({"asset":{"generator":generator},"nodes":[{"name":label}]})
                    .to_string();
            let mut bytes = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
            bytes.extend((text.len() as u32).to_le_bytes());
            bytes.extend(b"JSON");
            bytes.extend(text.as_bytes());
            bytes
        }
        let tag = "Roblox meshlab-common v1.1.84";
        assert!(is_auto_setup(&header(tag, "HumanoidRootNode")));
        assert!(is_auto_setup(&header(tag, "Head_OuterCage")));
        assert!(!is_auto_setup(&header("Other", "Head_OuterCage")));
        assert!(!is_auto_setup(&header(tag, "Tree")));
        assert!(!is_auto_setup(b"glTF"));
    }

    #[test]
    #[ignore = "requires a saved Auto Setup GLB from the 15-part mannequin"]
    fn saved_mannequin_round_trip() {
        let Some(path) = std::env::var_os("RUSTUDIO_AUTO_SETUP_GLB") else {
            return;
        };
        let path = Path::new(&path);
        assert!(is_auto_setup(&std::fs::read(path).unwrap()));
        let dom = import_file(path, TargetKind::Workspace).unwrap();
        let model = dom.root().children()[0];
        let doc = Document::from_weak_dom(dom);
        let data = doc.encode_local(&[model], false).unwrap();
        let mut d = Document::from_weak_dom(Document::decode(&data).unwrap());
        let count = |class: &str| d.dom.descendants().filter(|i| i.class == class).count();
        assert_eq!(count("AnimationConstraint"), 15);
        assert_eq!(count("WrapTarget"), 15);
        assert_eq!(count("MeshPart"), 15);
        assert_eq!(count("FaceControls"), 1);
        for i in d.dom.descendants() {
            let key = match i.class.as_str() {
                "MeshPart" => "MeshId",
                "WrapTarget" => "CageMeshId",
                _ => continue,
            };
            let id = uri(&d, i.referent(), key);
            let bytes = assets::generated(&id).unwrap();
            let m = mesh::parse(&bytes).unwrap();
            assert_eq!(i.class == "MeshPart", m.skin.is_some());
            if i.class == "WrapTarget" && i.name == "HeadWrapTarget" {
                assert_eq!(
                    m.uvs
                        .iter()
                        .map(|v| v.to_array().map(f32::to_bits))
                        .collect::<std::collections::HashSet<_>>()
                        .len(),
                    343
                );
            }
        }
        let head = d
            .dom
            .descendants()
            .find(|i| i.class == "MeshPart" && i.name == "Head")
            .unwrap()
            .referent();
        let fc = d.find_child(head, "FaceControls").unwrap();
        let id = uri(&d, head, "MeshId");
        let bytes = assets::generated(&id).unwrap();
        let f = mesh::parse_mesh_facs(&bytes).unwrap();
        assert_eq!((f.controls.len(), f.two.len(), f.three.len()), (47, 43, 5));
        let base = skin::base(&id, &bytes).unwrap();
        let sample = |d: &Document| match skin::pose(d, head, &base) {
            Some((pose, scale, origin)) => skin::deform(&base, &pose, scale, origin).0,
            None => base.positions.clone(),
        };
        let neutral = sample(&d);
        for control in &f.controls {
            d.visual_facs
                .insert((fc, ustr(mesh::control_property(control))), 1.);
            let moved = sample(&d);
            assert!(moved.iter().all(|v| v.is_finite()));
            assert!(
                moved
                    .iter()
                    .zip(&neutral)
                    .any(|(v, w)| v.distance(*w) > 0.001),
                "{control}"
            );
            d.visual_facs.clear();
        }
        if let Some(out) = std::env::var_os("RUSTUDIO_AUTO_SETUP_COPY") {
            use std::io::Write;
            std::fs::File::create_new(out)
                .unwrap()
                .write_all(&data)
                .unwrap();
        }
    }
}
