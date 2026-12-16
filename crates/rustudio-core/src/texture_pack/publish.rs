//! Studio previews loose SurfaceAppearance maps, but the player looks up a
//! TexturePack asset. Prepare the cloud snapshot only, never the live DOM.
use crate::{
    assets,
    doc::{self, SaveSnapshot},
};
use rbx_dom_weak::{
    types::{ContentId, Ref, Variant},
    ustr, Instance,
};
use rustudio_account::{CloudApi, CloudOrigin, CreatorKind};
use std::collections::BTreeMap;

const MAPS: [(&str, &str, &str); 5] = [
    ("color", "ColorMapContent", "ColorMap"),
    ("normal", "NormalMapContent", "NormalMap"),
    ("metalness", "MetalnessMapContent", "MetalnessMap"),
    ("roughness", "RoughnessMapContent", "RoughnessMap"),
    ("emissive", "EmissiveMaskContent", "EmissiveMask"),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Surface {
    alpha: u32,
    images: [u64; MAPS.len()],
}

impl Surface {
    fn read(inst: &Instance) -> Result<Option<Self>, String> {
        let prop = |key: &str| inst.properties.get(&ustr(key)).cloned();
        for key in ["TexturePackContent", "TexturePack"] {
            if let Some(uri) = doc::content_string(prop(key)) {
                if uri.starts_with("rbxasset://")
                    || assets::asset_ref(&uri).is_some_and(|a| a.id != 0)
                {
                    return Ok(None);
                }
            }
        }
        let mut images = [0; MAPS.len()];
        for (slot, (_, modern, legacy)) in images.iter_mut().zip(MAPS) {
            let value = prop(modern).or_else(|| prop(legacy));
            if matches!(&value, Some(Variant::Content(c)) if c.as_object().is_some()) {
                return Err(format!(
                    "Upload {}.{modern} as a Roblox image before saving",
                    inst.name
                ));
            }
            let Some(uri) = doc::content_string(value) else {
                continue;
            };
            *slot = assets::asset_ref(&uri)
                .ok_or_else(|| {
                    format!(
                        "Cannot pack {}.{modern}. Upload the image to Roblox first.",
                        inst.name
                    )
                })?
                .id;
        }
        let alpha = doc::enum_u32(prop("AlphaMode")).unwrap_or(0);
        Ok((images != [0; MAPS.len()]).then_some(Self { alpha, images }))
    }

    // Version 2 descriptor as returned by asset delivery for Studio
    // SurfaceAppearance packs (e.g. 10048458820). Unlike material variants,
    // usage and tiling are zero. Tint and strength stay on the instance.
    fn xml(&self) -> String {
        let mut xml = format!("<roblox>\n  <texturepack_version>2</texturepack_version>\n  <usage>0</usage>\n  <alphamode>{}</alphamode>\n  <tiling>0</tiling>\n", self.alpha);
        for ((tag, _, _), id) in MAPS.into_iter().zip(self.images) {
            if id != 0 {
                xml.push_str(&format!("  <{tag}>{id}</{tag}>\n"));
            }
        }
        xml.push_str("</roblox>");
        xml
    }

    fn upload(&self, api: &CloudApi, group: Option<u64>) -> Result<u64, String> {
        let owner = group.map_or_else(
            || format!("user-{}", api.session.profile.id),
            |g| format!("group-{g}"),
        );
        let [c, n, m, r, e] = self.images;
        let path = assets::cache_dir()
            .join("texture-packs")
            .join(owner)
            .join(format!("v2-sa-{}-{c}-{n}-{m}-{r}-{e}", self.alpha));
        if let Some(id) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|id| *id != 0)
        {
            return Ok(id);
        }
        let id = api
            .upload_asset(
                "TexturePack",
                "TexturePack",
                "",
                group,
                "TexturePack.xml",
                "application/xml",
                self.xml().as_bytes(),
            )
            .map_err(|e| e.0)?;
        // Keep completed uploads even if a later pack or the place upload fails.
        let _ = assets::write_cache_file(&path, id.to_string().as_bytes());
        Ok(id)
    }
}

fn encode(
    snapshot: SaveSnapshot,
    mut resolve: impl FnMut(Surface) -> Result<u64, String>,
) -> Result<Vec<u8>, String> {
    let mut groups: BTreeMap<Surface, Vec<Ref>> = BTreeMap::new();
    let mut validation = Ok(());
    snapshot.for_each_instance(|inst| {
        if inst.class.as_str() == "SurfaceAppearance" && validation.is_ok() {
            match Surface::read(inst) {
                Ok(Some(surface)) => groups.entry(surface).or_default().push(inst.referent()),
                Ok(None) => {}
                Err(e) => validation = Err(e),
            }
        }
    });
    validation?;
    let (mut dom, roots) = snapshot.into_materialized();
    for (surface, refs) in groups {
        let id = resolve(surface).map_err(|e| {
            let name = &dom.get_by_ref(refs[0]).unwrap().name;
            format!("Could not upload the texture pack for {name}. Place upload stopped. {e}")
        })?;
        let pack = Variant::ContentId(ContentId::from(format!("rbxassetid://{id}")));
        for r in refs {
            let inst = dom.get_by_ref_mut(r).unwrap();
            inst.properties.remove(&ustr("TexturePackContent"));
            inst.properties.insert(ustr("TexturePack"), pack.clone());
        }
    }
    let mut bytes = Vec::new();
    doc::binary_to_writer_zstd(&mut bytes, &dom, &roots)
        .map_err(|err| format!("Could not encode the place: {err}"))?;
    Ok(bytes)
}

/// Resolve materials on the save worker before sending any place bytes.
pub fn encode_cloud_place(
    snapshot: SaveSnapshot,
    api: &CloudApi,
    origin: &CloudOrigin,
) -> Result<Vec<u8>, String> {
    let group = (origin.creator_type == CreatorKind::Group).then_some(origin.creator_id);
    let mut shared = Vec::new();
    let bytes = encode(snapshot, |surface| {
        let id = surface.upload(api, group)?;
        if group.is_none() && origin.creator_id != api.session.profile.id {
            shared.push(id);
        }
        Ok(id)
    })?;
    if !shared.is_empty() {
        api.grant_universe_asset_permissions(origin.universe_id, &shared)
            .map_err(|e| {
                format!(
                    "Could not grant the experience access to its texture packs. {}",
                    e.0
                )
            })?;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use rbx_dom_weak::{
        types::{Content, Enum},
        InstanceBuilder,
    };

    fn appearance(alpha: u32) -> InstanceBuilder {
        InstanceBuilder::new("SurfaceAppearance")
            .with_property("AlphaMode", Enum::from_u32(alpha))
            .with_property("ColorMap", ContentId::from("rbxassetid://43"))
            .with_property("EmissiveMaskContent", Content::from("rbxassetid://87"))
    }

    #[test]
    fn packs_cloud_snapshot_only_and_round_trips_without_reupload() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        for (alpha, strength) in [(0, 0.5f32), (1, 1.0), (1, 4.0)] {
            d.insert(
                ws,
                appearance(alpha).with_property("EmissiveStrength", strength),
            );
        }
        let mut uploads = vec![];
        let bytes = encode(d.save_snapshot_async(), |pack| {
            uploads.push(pack.xml());
            Ok(100 + u64::from(pack.alpha))
        })
        .unwrap();
        assert_eq!(uploads.len(), 2);
        assert_eq!(uploads[1],"<roblox>\n  <texturepack_version>2</texturepack_version>\n  <usage>0</usage>\n  <alphamode>1</alphamode>\n  <tiling>0</tiling>\n  <color>43</color>\n  <emissive>87</emissive>\n</roblox>");
        assert!(d
            .dom
            .descendants()
            .all(|i| !i.properties.contains_key(&ustr("TexturePack"))));
        let saved = Document::from_place_bytes(&bytes, "roundtrip.rbxl".into()).unwrap();
        let mut seen = 0;
        for i in saved
            .dom
            .descendants()
            .filter(|i| i.class.as_str() == "SurfaceAppearance")
        {
            let alpha = doc::enum_u32(saved.prop(i.referent(), "AlphaMode")).unwrap();
            let get = |k| doc::content_string(saved.prop(i.referent(), k));
            assert_eq!(
                get("TexturePackContent").or_else(|| get("TexturePack")),
                Some(format!("rbxassetid://{}", 100 + alpha))
            );
            assert_eq!(
                get("EmissiveMaskContent").as_deref(),
                Some("rbxassetid://87")
            );
            seen += 1;
        }
        assert_eq!(seen, 3);
        encode(saved.save_snapshot_async(), |_| panic!("already packed")).unwrap();
    }

    #[test]
    fn validates_before_upload_and_stops_on_rejection() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        d.insert(ws, appearance(1));
        let err = encode(d.save_snapshot_async(), |_| Err("denied".into())).unwrap_err();
        assert!(err.contains("denied"));
        d.insert(
            ws,
            appearance(0).with_property("NormalMapContent", Content::from("rbxtemp://preview")),
        );
        let err = encode(d.save_snapshot_async(), |_| panic!("invalid source")).unwrap_err();
        assert!(err.contains("NormalMapContent"));
    }

    #[test]
    fn editing_a_map_invalidates_the_pack_and_undo_restores_it() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let r = d.insert(
            ws,
            appearance(1).with_property("TexturePackContent", Content::from("rbxassetid://789")),
        );
        d.set_props(
            "Tint",
            vec![(r, ustr("EmissiveStrength"), Variant::Float32(3.0))],
            None,
        );
        encode(d.save_snapshot_async(), |_| panic!("unchanged maps")).unwrap();
        d.set_props(
            "Edit",
            vec![(
                r,
                ustr("EmissiveMaskContent"),
                Variant::Content(Content::from("rbxassetid://99")),
            )],
            None,
        );
        let mut changed = false;
        encode(d.save_snapshot_async(), |s| {
            changed = true;
            assert_eq!(s.images[4], 99);
            Ok(456)
        })
        .unwrap();
        assert!(changed);
        d.undo();
        encode(d.save_snapshot_async(), |_| {
            panic!("undo should restore the old pack")
        })
        .unwrap();
    }
}
