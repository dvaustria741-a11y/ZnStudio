//! InsertService consumes a Roblox model, not an upload's source image/mesh.
//! The upload ledger deliberately maps IDs to originals; only model or FBX
//! originals may bypass the delivered Roblox model (see regression tests).

pub fn model_bytes(bytes: &[u8]) -> &[u8] {
    let mut bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    while bytes.first().is_some_and(u8::is_ascii_whitespace) { bytes = &bytes[1..]; }
    if bytes.starts_with(b"<?xml") {
        if let Some(end) = bytes.windows(2).position(|w| w == b"?>") {
            bytes = &bytes[end + 2..];
            while bytes.first().is_some_and(u8::is_ascii_whitespace) { bytes = &bytes[1..]; }
        }
    }
    bytes
}

fn is_roblox_model(bytes: &[u8]) -> bool {
    model_bytes(bytes).starts_with(b"<roblox")
}

fn is_model_source(bytes: &[u8]) -> bool {
    is_roblox_model(bytes) || rustudio_core::fbx::is_fbx(bytes)
}

pub fn select_model_source(
    local: Option<Vec<u8>>,
    delivered: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    if let Some(bytes) = local.filter(|b| is_model_source(b)) { return Ok(bytes); }
    delivered()
}

/// Resolves bytes for `InsertService:LoadAsset` / `AssetService:LoadAssetAsync`.
///
/// Local-only sources (`RUSTUDIO_LOCAL_ASSETS` / `asset-sources.json`) may
/// supply a model or `.fbx` directly. Upload-ledger entries bypass download
/// only when already a Roblox model (`.rbxm`/`.rbxmx`); ledger `.fbx`/`.png`
/// source files wait for Roblox's converted model first so real `rbxassetid://`
/// sub-meshes are used when available, falling back to a ledger `.fbx` only
/// when offline or refused by Roblox.
pub fn select_model_source_with_ledger(
    local_only: Option<Vec<u8>>,
    ledger: Option<Vec<u8>>,
    delivered: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    if let Some(bytes) = local_only.filter(|b| is_model_source(b)) {
        return Ok(bytes);
    }
    if let Some(bytes) = ledger.as_ref().filter(|b| is_roblox_model(b)) {
        return Ok(bytes.clone());
    }
    match delivered() {
        Ok(bytes) if is_roblox_model(&bytes) => Ok(bytes),
        Ok(bytes) => {
            if let Some(fbx) = ledger.filter(|b| rustudio_core::fbx::is_fbx(b)) {
                Ok(fbx)
            } else {
                Ok(bytes)
            }
        }
        Err(err) => {
            if let Some(fbx) = ledger.filter(|b| rustudio_core::fbx::is_fbx(b)) {
                Ok(fbx)
            } else {
                Err(err)
            }
        }
    }
}

pub fn asset_bytes(id: u64) -> Result<Vec<u8>, String> {
    let local_only = rustudio_core::assets::local_only_asset_path(id)
        .and_then(|p| std::fs::read(p).ok());
    let ledger = rustudio_core::assets::upload_ledger_path(id)
        .and_then(|p| std::fs::read(p).ok());
    select_model_source_with_ledger(local_only, ledger, || {
        rustudio_core::assets::remote_cached(id).map(|b| (*b).clone())
    })
}

// InsertService version ids are global, not asset ids or revision numbers.
// Never consult the ordinary asset cache, upload ledger or FBX sources here.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn version_model(root: &std::path::Path, version: u64) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(root.join("versioned").join(format!("{version}.rbxm")))
        .map_err(|_| format!("offline: asset version {version} is unavailable"))?;
    if !is_roblox_model(&bytes) {
        return Err(format!("offline: asset version {version} is not a Roblox model"));
    }
    Ok(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn latest_version(root: &std::path::Path, asset: u64) -> Result<u64, String> {
    let pin = std::fs::read_to_string(root.join("versioned").join(format!("{asset}.latest")))
        .map_err(|_| format!("offline: no pinned version for asset {asset}"))?;
    pin.trim().parse::<u64>().ok().filter(|&v| v != 0)
        .ok_or_else(|| format!("offline: invalid pinned version for asset {asset}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::doc::Document;
    // Actual session-delivered model for Place A Factory's decal 80366567625947.
    // SHA256 33da5e0f17e7945ee6942404aae24c0163b2377f91251ceb65219f3bd7d1cbe4.
    const FACTORY_DECAL: &[u8] = br#"<roblox xmlns:xmime="http://www.w3.org/2005/05/xmlmime" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:noNamespaceSchemaLocation="http://www.roblox.com/roblox.xsd" version="4">
  <External>null</External>
  <External>nil</External>
  <Item class="Decal" referent="RBX0">
    <Properties>
      <token name="Face">5</token>
      <string name="Name">Decal</string>
      <float name="Shiny">20</float>
      <float name="Specular">0</float>
      <Content name="Texture">
        <url>http://www.roblox.com/asset/?id=103327827611569</url>
      </Content>
      <bool name="archivable">true</bool>
    </Properties>
  </Item>
</roblox>"#;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pinned_versions_use_separate_ids_and_require_model_data() {
        let root = std::env::temp_dir().join(format!("model-store-{}", rbx_dom_weak::types::Ref::new()));
        let dir = root.join("versioned");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(root.join("23.rbxm"), FACTORY_DECAL).unwrap();
        std::fs::write(dir.join("17.latest"), "23\n").unwrap();
        let version = latest_version(&root, 17).unwrap();
        assert_eq!(version, 23);
        assert!(version_model(&root, version).is_err(), "regular asset must not satisfy a version read");
        std::fs::write(dir.join("23.rbxm"), b"Kaydara FBX Binary  \x00\x1a\x00").unwrap();
        assert!(version_model(&root, version).is_err());
        let dom = Document::decode(FACTORY_DECAL).unwrap();
        let mut binary = Vec::new();
        rbx_binary::to_writer(&mut binary, &dom, dom.root().children()).unwrap();
        std::fs::write(dir.join("23.rbxm"), &binary).unwrap();
        assert_eq!(version_model(&root, version).unwrap(), binary);
        assert!(version_model(&root, 17).is_err());
        assert!(latest_version(&root, version).is_err());
        for invalid in ["0", "17.rbxm", "../23"] {
            std::fs::write(dir.join("17.latest"), invalid).unwrap();
            assert!(latest_version(&root, 17).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn real_factory_decal_ignores_png_upload_source() {
        // Actual first 32 bytes of its ledger source PNG. The former loader
        // passed these image bytes to the model decoder instead of the model.
        let png_source = [0x89,0x50,0x4e,0x47,0x0d,0x0a,0x1a,0x0a,0,0,0,0x0d,0x49,0x48,0x44,0x52,0,0,4,0,0,0,2,0,8,2,0,0,0,0x93,0xaf,0x89];
        assert!(Document::decode(&png_source).unwrap_err().contains("Invalid file header"));
        let delivered = std::cell::Cell::new(false);
        let bytes = select_model_source(Some(png_source.to_vec()), || {
            delivered.set(true);
            Ok(FACTORY_DECAL.to_vec())
        }).unwrap();
        assert!(delivered.get());
        let dom = Document::decode(model_bytes(&bytes)).unwrap();
        let decal = dom.get_by_ref(dom.root().children()[0]).unwrap();
        assert_eq!(decal.class.as_str(), "Decal");
        assert_eq!(decal.properties[&rbx_dom_weak::ustr("TextureContent")], rbx_dom_weak::types::Variant::Content(rbx_dom_weak::types::Content::from_uri("http://www.roblox.com/asset/?id=103327827611569")));
    }

    #[test]
    fn real_model_xml_and_binary_still_bypass_download() {
        let mut declared = b"\xef\xbb\xbf  <?xml version=\"1.0\"?>\n".to_vec();
        declared.extend_from_slice(FACTORY_DECAL);
        let selected = select_model_source(Some(declared), || panic!("model must not download")).unwrap();
        let dom = Document::decode(model_bytes(&selected)).unwrap();
        let mut binary = Vec::new();
        rbx_binary::to_writer(&mut binary, &dom, dom.root().children()).unwrap();
        let selected = select_model_source(Some(binary), || panic!("binary model must not download")).unwrap();
        assert_eq!(Document::decode(model_bytes(&selected)).unwrap().root().children().len(), 1);
    }

    #[test]
    fn ledger_fbx_prefers_delivered_model_and_falls_back_on_error() {
        let fbx = b"Kaydara FBX Binary  \x00\x1a\x00".to_vec();
        // Ledger FBX tries delivered() first and uses Roblox's converted model.
        let called = std::cell::Cell::new(false);
        let got = select_model_source_with_ledger(None, Some(fbx.clone()), || {
            called.set(true);
            Ok(FACTORY_DECAL.to_vec())
        })
        .unwrap();
        assert!(called.get());
        assert_eq!(got, FACTORY_DECAL);

        // When Roblox refuses or offline, ledger FBX is used as fallback.
        let got = select_model_source_with_ledger(None, Some(fbx.clone()), || {
            Err("refused".into())
        })
        .unwrap();
        assert_eq!(got, fbx);

        // Local-only FBX (RUSTUDIO_LOCAL_ASSETS / asset-sources.json) bypasses download.
        let got = select_model_source_with_ledger(Some(fbx.clone()), None, || {
            panic!("local-only FBX must not download")
        })
        .unwrap();
        assert_eq!(got, fbx);

        // Ledger Roblox model still bypasses download.
        let got = select_model_source_with_ledger(None, Some(FACTORY_DECAL.to_vec()), || {
            panic!("ledger model must not download")
        })
        .unwrap();
        assert_eq!(got, FACTORY_DECAL);
    }
}
