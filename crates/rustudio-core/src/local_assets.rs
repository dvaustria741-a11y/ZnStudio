//! Local imports referenced by a place. Only Asset Manager creates assets.
//! Cloud saves just check for unresolved references.
use crate::{
    asset_import::IMPORT_PREFIX,
    assets,
    doc::{self, Document, SaveSnapshot},
    mesh, texture,
};
use image::ImageEncoder;
use rbx_dom_weak::{
    types::{Content, Ref, Variant},
    ustr, Ustr,
};
use rustudio_account::cloud::AssetUploadRequest;
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

fn uri(value: &Variant) -> Option<&str> {
    match value {
        Variant::Content(c) => c.as_uri(),
        Variant::ContentId(id) => Some(id.as_str()),
        _ => None,
    }
}

// Old places sometimes store a string instead of a ContentId. Never
// interpret arbitrary strings (e.g. Script.Source) as files.
fn reference<'a>(name: &str, value: &'a Variant) -> Option<&'a str> {
    match value {
        Variant::String(s) if name.ends_with("Content") || doc::content_twin(name).is_some() => Some(s.as_str()),
        _ => uri(value),
    }
    .filter(|s| !s.trim().is_empty())
}

enum Source {
    Embedded,
    Content(String),
    Path,
}

fn looks_like_local_path(id: &str) -> bool {
    if !assets::is_local_path(id) {
        return false;
    }
    if id.starts_with("file://") {
        return true;
    }
    if id.contains("://") {
        return false;
    }
    // Reject malformed schemes like `rbxassetid:1234` or `http:foo` while
    // still allowing Windows drive paths like `C:\foo\bar.png` or `C:/foo.png`.
    if let Some(colon) = id.find(':') {
        let drive = colon == 1
            && id.as_bytes()[0].is_ascii_alphabetic()
            && matches!(id.as_bytes().get(2), Some(b'/' | b'\\'));
        if !drive {
            return false;
        }
    }
    if id.contains('/') || id.contains('\\') {
        return true;
    }
    // Bare filename without separators: require a non-empty stem and a file
    // extension starting with an ASCII letter (e.g. `plate.png`, `clip.wav`).
    let path = Path::new(id);
    let has_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| !s.is_empty());
    let has_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            (2..=6).contains(&e.len())
                && e.as_bytes()[0].is_ascii_alphabetic()
                && e.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    has_stem && has_ext
}

fn source(id: &str) -> Option<Source> {
    let id = id.trim();
    if id.starts_with("rbxtemp://") {
        Some(Source::Embedded)
    } else if id.starts_with("rbxassetid://") {
        None
    } else if looks_like_local_path(id) {
        Some(Source::Path)
    } else {
        assets::project_content(id).map(Source::Content)
    }
}

pub const LOCAL_SAVE_WARNING: &str = "This place uses local assets. Open Local Assets in Asset Manager to upload, replace or remove them before saving to Roblox.";

/// Maximum `BasePart.Size` axis Roblox allows before silently clamping around
/// the part's center `CFrame`.
pub const ROBLOX_MAX_PART_SIZE: f32 = 2048.0;

/// Non-blocking compatibility warning for publishing a place to Roblox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishWarning {
    pub instance: Ref,
    pub name: String,
    pub message: String,
}

/// Extract project-local `rbxasset://...` URIs found inside non-comment Luau
/// string literals (single-quoted, double-quoted, backtick interpolated, or
/// long-bracket `[[...]]` / `[=[...]=]`). Stock Roblox/Studio `rbxasset://`
/// assets (textures, fonts, sounds, etc.) are filtered out via `project_content`.
fn script_local_rbxasset_uris(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let match_long_open = |pos: usize| -> Option<(usize, usize)> {
        if bytes.get(pos) != Some(&b'[') {
            return None;
        }
        let mut k = pos + 1;
        while bytes.get(k) == Some(&b'=') {
            k += 1;
        }
        if bytes.get(k) == Some(&b'[') {
            Some((k - pos - 1, k + 1))
        } else {
            None
        }
    };

    let skip_long_body = |mut pos: usize, eqs: usize| -> usize {
        while pos < len {
            if bytes[pos] == b']' {
                let mut k = pos + 1;
                let mut count = 0;
                while count < eqs && bytes.get(k) == Some(&b'=') {
                    k += 1;
                    count += 1;
                }
                if count == eqs && bytes.get(k) == Some(&b']') {
                    return k + 1;
                }
            }
            pos += 1;
        }
        len
    };

    let mut scan_text = |text: &str| {
        let mut rest = text;
        while let Some(pos) = rest
            .as_bytes()
            .windows(11)
            .position(|w| w.eq_ignore_ascii_case(b"rbxasset://"))
        {
            let tail = &rest[pos..];
            let end = tail
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ')' | ']' | '}' | ',' | ';')
                })
                .unwrap_or(tail.len());
            let uri = &tail[..end];
            if assets::project_content(uri).is_some() && seen.insert(uri.to_owned()) {
                found.push(uri.to_owned());
            }
            rest = &tail[end.max(11)..];
        }
    };

    while i < len {
        // Line or block comment: skip without scanning.
        if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            if let Some((eqs, body)) = match_long_open(i) {
                i = skip_long_body(body, eqs);
            } else {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            continue;
        }
        // Quoted or interpolated string literal.
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < len && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if let Ok(text) = std::str::from_utf8(&bytes[start..i]) {
                scan_text(text);
            }
            if i < len {
                i += 1;
            }
            continue;
        }
        // Long bracket string literal `[[...]]` / `[=[...]=]`.
        if let Some((eqs, body)) = match_long_open(i) {
            let end = skip_long_body(body, eqs);
            let close_len = eqs + 2;
            let content_end = end.saturating_sub(close_len).max(body);
            if let Ok(text) = std::str::from_utf8(&bytes[body..content_end]) {
                scan_text(text);
            }
            i = end;
            continue;
        }
        i += 1;
    }
    found
}

/// Inspect a place snapshot for common Roblox compatibility issues that pass
/// local property scanning but break or distort once published to Roblox:
/// 1. `BasePart`s (other than `Terrain`) larger than 2048 studs on any axis
///    (Roblox hard-clamps `BasePart.Size <= 2048` around the part center).
/// 2. Scripts referencing project-local `rbxasset://` URIs in `Source`, which
///    cannot be resolved on Roblox clients/servers.
pub fn publish_warnings(snapshot: &SaveSnapshot) -> Vec<PublishWarning> {
    let mut warnings = Vec::new();
    snapshot.for_each_instance(|inst| {
        let class = inst.class.as_str();
        if class != "Terrain" && doc::is_a(class, "BasePart") {
            let size = inst
                .properties
                .get(&ustr("Size"))
                .or_else(|| inst.properties.get(&ustr("size")));
            if let Some(Variant::Vector3(v)) = size {
                if v.x > ROBLOX_MAX_PART_SIZE
                    || v.y > ROBLOX_MAX_PART_SIZE
                    || v.z > ROBLOX_MAX_PART_SIZE
                {
                    warnings.push(PublishWarning {
                        instance: inst.referent(),
                        name: inst.name.clone(),
                        message: format!(
                            "{} ({class}) has Size ({:.1}, {:.1}, {:.1}) exceeding Roblox's 2048-stud limit and will be clamped around its center.",
                            inst.name, v.x, v.y, v.z
                        ),
                    });
                }
            }
        }
        if doc::is_a(class, "LuaSourceContainer") {
            if let Some(Variant::String(src)) = inst.properties.get(&ustr("Source")) {
                let uris = script_local_rbxasset_uris(src);
                if !uris.is_empty() {
                    let preview = if uris.len() <= 2 {
                        uris.join(", ")
                    } else {
                        format!("{}, {} (+{} more)", uris[0], uris[1], uris.len() - 2)
                    };
                    warnings.push(PublishWarning {
                        instance: inst.referent(),
                        name: inst.name.clone(),
                        message: format!(
                            "{} ({class}) references local content in code ({preview}) that will not load on Roblox.",
                            inst.name
                        ),
                    });
                }
            }
        }
    });
    warnings
}

pub fn validate_snapshot(snapshot: &SaveSnapshot) -> Result<(), String> {
    let mut pending = false;
    snapshot.for_each_instance(|inst| {
        if pending {
            return;
        }
        pending = inst.properties.iter().any(|(k, v)| {
            reference(k.as_str(), v).and_then(source).is_some() && !doc::shadowed_decal_view(inst, k.as_str())
        });
    });
    if pending {
        Err(LOCAL_SAVE_WARNING.into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Image,
    Audio,
    Mesh,
}

impl Kind {
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Image => "Decal",
            Self::Audio => "Audio",
            Self::Mesh => "Model",
        }
    }

    fn of(class: &str, property: &str) -> Result<Self, String> {
        match doc::content_twin(property).unwrap_or(property) {
            "AudioContent" if matches!(class, "Sound" | "AudioPlayer") => Ok(Self::Audio),
            "TextureContent"
            | "BaseTextureContent"
            | "OverlayTextureContent"
            | "ImageContent"
            | "LocalizedImageContent"
            | "ColorMapContent"
            | "NormalMapContent"
            | "RoughnessMapContent"
            | "MetalnessMapContent"
            | "EmissiveMask"
            | "EmissiveMaskContent"
            | "HoverImageContent"
            | "PressedImageContent"
            | "ShirtTemplateContent"
            | "PantsTemplateContent"
            | "TopImageContent"
            | "MidImageContent"
            | "BottomImageContent"
            | "FallbackImageContent"
            | "SkyboxBackContent"
            | "SkyboxDownContent"
            | "SkyboxFrontContent"
            | "SkyboxLeftContent"
            | "SkyboxRightContent"
            | "SkyboxUpContent"
            | "SunTextureContent"
            | "MoonTextureContent"
            | "CursorIconContent"
            | "ActivatedCursorIconContent"
            | "IconContent"
            | "MouseIconContent"
            | "DisplayImage"
            | "CameraButtonIcon"
            | "CameraButtonIconContent" => Ok(Self::Image),
            // Wrap geometry requires native mesh delivery. Never let the
            // static GLB packer recenter or rescale a cage.
            "CageMeshContent" if matches!(class, "WrapLayer" | "WrapTarget") => Ok(Self::Mesh),
            "ReferenceMeshContent" if class == "WrapLayer" => Ok(Self::Mesh),
            "MeshContent" if class == "MeshPart" => Ok(Self::Mesh),
            _ => Err(format!(
                "Cannot publish local {class}.{property}. Upload it separately and assign a Roblox asset ID first."
            )),
        }
    }
}

// Scanning only stats the distinct files. Read and decode bytes on demand
// on the worker, and reject replacements between preview, upload and apply.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiskFile {
    location: PathBuf,
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

impl DiskFile {
    fn at(location: &Path, root: Option<&Path>) -> Result<Self, String> {
        let path = location
            .canonicalize()
            .map_err(|_| "File missing or inaccessible. Restore it and refresh.")?;
        if let Some(root) = root {
            if !root.canonicalize().is_ok_and(|dir| path.starts_with(dir)) {
                return Err("File is outside the permitted folder.".into());
            }
        }
        let meta = path.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Not a regular file.".into());
        }
        Ok(Self {
            location: location.to_owned(),
            path,
            modified: meta.modified().map_err(|e| e.to_string())?,
            len: meta.len(),
        })
    }

    fn current(&self) -> bool {
        Self::at(&self.location, None).as_ref() == Ok(self)
    }
}

#[derive(Clone, Debug)]
pub struct LocalAsset {
    pub name: String,
    pub source: String,
    pub kind: Result<Kind, String>,
    pub usages: Vec<Ref>,
    key: String,
    file: Option<DiskFile>,
    props: Vec<(Ref, Ustr, Arc<str>)>,
}

impl LocalAsset {
    fn is_cage(&self) -> bool {
        self.kind == Ok(Kind::Mesh) && self.props.iter().any(|(_, key, _)| {
            matches!(key.as_str(), "CageMeshId" | "CageMeshContent" | "ReferenceMeshId" | "ReferenceMeshContent")
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// All distinct content URIs referencing this local asset.
    pub fn sources(&self) -> impl Iterator<Item = &str> {
        let mut seen = std::collections::HashSet::new();
        std::iter::once(self.source.as_str())
            .chain(self.props.iter().map(|(_, _, uri)| uri.as_ref()))
            .filter(move |s| seen.insert(*s))
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    pub fn current(&self) -> bool {
        self.file.as_ref().is_none_or(DiskFile::current)
    }

    pub fn bytes(&self) -> Result<Arc<Vec<u8>>, String> {
        self.kind.as_ref().map_err(Clone::clone)?;
        if let Some(file) = &self.file {
            if file.current() {
                let data = std::fs::read(&file.path).map_err(|e| e.to_string())?;
                if data.len() as u64 == file.len && file.current() {
                    return Ok(Arc::new(data));
                }
            }
            return Err("File changed. Refresh Local Assets and review it again.".into());
        }
        let data = assets::generated(self.source.trim()).ok_or("Missing imported file")?;
        if Some(blake3::hash(&data).to_hex().as_str()) != digest(self.source.trim()) {
            return Err("Imported asset checksum mismatch".into());
        }
        Ok(data)
    }
}

fn digest(source: &str) -> Option<&str> {
    let (hash, _) = source.strip_prefix(IMPORT_PREFIX)?.split_once('/')?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

fn locate(
    id: &str,
    content: &Path,
    dir: Option<&Path>,
    fallback: &impl Fn(u64) -> Option<PathBuf>,
) -> Option<Result<Option<DiskFile>, String>> {
    let id = id.trim();
    Some(match source(id) {
        Some(Source::Embedded) if digest(id).is_some() => Ok(None),
        Some(Source::Embedded) => Err("Temporary content. Reimport from a file or replace its ID.".into()),
        Some(Source::Content(rel)) => {
            if !Path::new(&rel).components().all(|c| matches!(c, Component::Normal(_))) {
                return Some(Err("Invalid content path.".into()));
            }
            let Some((root, path)) = assets::content_file(content, &rel) else {
                return Some(Err("File missing or inaccessible. Restore it and refresh.".into()));
            };
            DiskFile::at(&path, Some(&root)).map(Some)
        }
        Some(Source::Path) => {
            let path = Path::new(id.strip_prefix("file://").unwrap_or(id));
            let root = if assets::local_content_opt_in() {
                None
            } else if let Some(dir) = dir.filter(|d| d.join(assets::LOCAL_CONTENT_MARKER).is_file()) {
                Some(dir)
            } else {
                return Some(Err(
                    "Import the file or opt this place folder in with .rustudio-local-content.".into(),
                ));
            };
            let path = if path.is_absolute() {
                path.to_owned()
            } else if let Some(d) = dir {
                d.join(path)
            } else {
                return Some(Err("Save this place before using relative paths.".into()));
            };
            DiskFile::at(&path, root).map(Some)
        }
        None => {
            // A configured fallback may also be a perfectly valid Roblox ID.
            // Never publish it again, rewrite it or block cloud saves for it.
            if id.get(..11).is_some_and(|p| p.eq_ignore_ascii_case("rbxasset://")) {
                return None;
            }
            let asset = assets::asset_ref(id)?;
            if asset.version.is_some() || asset.id == 0 {
                return None;
            }
            let path = fallback(asset.id)?;
            Err(format!(
                "Local fallback for Roblox ID {} at {}. The ID is preserved.",
                asset.id,
                path.display()
            ))
        }
    })
}

pub fn scan(snapshot: &SaveSnapshot) -> Vec<LocalAsset> {
    scan_in(snapshot, None)
}

pub fn scan_in(snapshot: &SaveSnapshot, dir: Option<&Path>) -> Vec<LocalAsset> {
    scan_with(snapshot, dir, &assets::content_dir())
}

fn scan_with(snapshot: &SaveSnapshot, dir: Option<&Path>, content: &Path) -> Vec<LocalAsset> {
    let mut rows: Vec<LocalAsset> = vec![];
    let fallback = std::cell::LazyCell::new(assets::local_fallbacks);
    let mut keys = HashMap::new();
    let mut seen: HashMap<Arc<str>, Option<usize>> = HashMap::new();
    snapshot.for_each_instance(|inst| {
        for (key, val) in &inst.properties {
            let name = key.as_str();
            let Some(raw) = reference(name, val) else {
                continue;
            };
            if doc::shadowed_decal_view(inst, name) {
                continue;
            }
            let modern = doc::content_twin(name).and_then(|t| inst.properties.get(&ustr(t)));
            if modern.and_then(uri) == Some(raw) {
                continue;
            }
            let (original, index) = if let Some((s, i)) = seen.get_key_value(raw) {
                let Some(i) = *i else { continue };
                (s.clone(), i)
            } else {
                let original: Arc<str> = raw.into();
                let Some(located) = locate(raw, content, dir, &|id| fallback(id)) else {
                    seen.insert(original, None);
                    continue;
                };
                let file = located.as_ref().ok().and_then(Option::as_ref);
                let identity = match file {
                    Some(f) => format!("file:{:?}:{:?}:{}", f.path, f.modified, f.len),
                    None => digest(raw.trim()).unwrap_or(raw).to_owned(),
                };
                let index = *keys.entry(identity.clone()).or_insert_with(|| {
                    let filename = file.and_then(|f| f.path.file_name()?.to_str()).or_else(|| {
                        raw.rsplit(['/', '\\'])
                            .next()
                            .filter(|_| !raw.starts_with("rbxtemp://"))
                    });
                    rows.push(LocalAsset {
                        name: filename.unwrap_or(&inst.name).to_owned(),
                        source: raw.to_owned(),
                        key: identity,
                        kind: located
                            .as_ref()
                            .map_err(Clone::clone)
                            .and_then(|_| Kind::of(inst.class.as_str(), name)),
                        file: file.cloned(),
                        usages: vec![],
                        props: vec![],
                    });
                    rows.len() - 1
                });
                seen.insert(original.clone(), Some(index));
                (original, index)
            };
            let row = &mut rows[index];
            if row.kind.is_ok() {
                if matches!(val, Variant::String(_)) {
                    row.kind = Err("Legacy string reference. Reassign this property first.".into());
                } else if modern.is_some()
                    || (name.ends_with("Content")
                        && doc::content_legacy_names(name)
                            .iter()
                            .filter_map(|k| inst.properties.get(&ustr(k)))
                            .any(|v| uri(v) != Some(raw)))
                {
                    row.kind = Err("Conflicting references. Reassign this property first.".into());
                } else if row.kind != Kind::of(inst.class.as_str(), name) {
                    row.kind = Err("Mixed or unsupported uses. Replace these references manually.".into());
                }
            }
            let id = inst.referent();
            if row.usages.last() != Some(&id) {
                row.usages.push(id);
            }
            row.props.push((id, *key, original));
        }
    });
    // Never reuse an earlier GLB receipt for a mesh now used as a cage.
    for row in &mut rows {
        if row.is_cage() {
            row.key.insert_str(0, "cage:");
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.source.cmp(&b.source)));
    rows
}

/// Resolved mesh asset ID and the `InitialSize` Roblox assigned to its imported
/// `MeshPart` inside the uploaded `Model`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedMesh {
    pub id: u64,
    pub initial_size: Option<[f32; 3]>,
}

/// One resolved local asset ready to be applied back to the place document.
pub struct ResolvedAsset<'a> {
    pub asset: &'a LocalAsset,
    pub id: u64,
    /// Uploaded mesh extent reported by Roblox (`InitialSize` / `MeshSize`).
    pub uploaded_initial_size: Option<[f32; 3]>,
    /// Original local mesh extent prior to upload, so any custom `Size / InitialSize`
    /// scaling ratio is preserved if Roblox clamped an oversized mesh.
    pub original_mesh_extent: Option<[f32; 3]>,
}

/// Only apply the exact properties the user approved. A change to a property
/// during an upload must never overwrite the newer edit.
pub fn apply(doc: &mut Document, resolved: &[(&LocalAsset, u64)]) -> usize {
    let items: Vec<_> = resolved
        .iter()
        .map(|&(asset, id)| ResolvedAsset {
            asset,
            id,
            uploaded_initial_size: None,
            original_mesh_extent: None,
        })
        .collect();
    apply_resolved(doc, &items)
}

/// Apply resolved local assets and sync `InitialSize` / `MeshSize` on updated
/// `MeshPart`s so Roblox/Rustudio's `Size / InitialSize` scaling stays 1:1.
pub fn apply_resolved(doc: &mut Document, resolved: &[ResolvedAsset<'_>]) -> usize {
    use rbx_dom_weak::types::Vector3;
    let mut edits = Vec::new();
    let mut ref_updates = 0usize;
    for item in resolved {
        let (asset, id) = (item.asset, item.id);
        if id == 0 || asset.kind.is_err() || !asset.current() {
            continue;
        }
        let remote = format!("rbxassetid://{id}");
        let mut updated_mesh_parts = std::collections::HashSet::new();
        for &(r, k, ref original) in &asset.props {
            let Some(inst) = doc.dom.get_by_ref(r) else {
                continue;
            };
            let Some(v) = inst.properties.get(&k) else {
                continue;
            };
            if uri(v) != Some(original.as_ref()) {
                continue;
            }
            let value = match v {
                Variant::Content(_) => Variant::Content(Content::from_uri(remote.as_str())),
                _ => Variant::ContentId(remote.as_str().into()),
            };
            edits.push((r, k, value));
            ref_updates += 1;
            if asset.kind == Ok(Kind::Mesh) && inst.class == "MeshPart" {
                updated_mesh_parts.insert(r);
            }
        }
        if let Some([nx, ny, nz]) = item.uploaded_initial_size.filter(|s| s.iter().all(|v| v.is_finite() && *v > 1e-6)) {
            let orig_ext = item
                .original_mesh_extent
                .filter(|s| s.iter().all(|v| v.is_finite() && *v > 1e-6));
            for r in updated_mesh_parts {
                let Some(inst) = doc.dom.get_by_ref(r) else {
                    continue;
                };
                for prop_name in ["InitialSize", "MeshSize"] {
                    let key = ustr(prop_name);
                    let Some(Variant::Vector3(orig_init)) = inst.properties.get(&key) else {
                        continue;
                    };
                    let next = if let Some([ox, oy, oz]) = orig_ext {
                        let cand = Vector3::new(
                            orig_init.x * (nx / ox),
                            orig_init.y * (ny / oy),
                            orig_init.z * (nz / oz),
                        );
                        if cand.x.is_finite()
                            && cand.y.is_finite()
                            && cand.z.is_finite()
                            && cand.x > 1e-6
                            && cand.y > 1e-6
                            && cand.z > 1e-6
                        {
                            cand
                        } else {
                            Vector3::new(nx, ny, nz)
                        }
                    } else {
                        Vector3::new(nx, ny, nz)
                    };
                    edits.push((r, key, Variant::Vector3(next)));
                }
            }
        }
    }
    if !edits.is_empty() {
        doc.set_props("Use uploaded assets", edits, None);
    }
    ref_updates
}

fn decode_model_dom(bytes: &[u8]) -> Option<rbx_dom_weak::WeakDom> {
    use std::io::Read;
    let mut inflated = Vec::new();
    let data = if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes)
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut inflated)
            .ok()?;
        inflated.as_slice()
    } else {
        bytes
    };
    if data.len() > 16 * 1024 * 1024
        || (!data.starts_with(b"<roblox!") && data.windows(9).any(|s| s.eq_ignore_ascii_case(b"<!DOCTYPE")))
    {
        return None;
    }
    Document::decode(data).ok()
}

fn mesh_part_initial_size(part: &rbx_dom_weak::Instance) -> Option<[f32; 3]> {
    for name in ["InitialSize", "MeshSize", "size", "Size"] {
        if let Some(Variant::Vector3(v)) = part.properties.get(&ustr(name)) {
            if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() && v.x > 1e-6 && v.y > 1e-6 && v.z > 1e-6 {
                return Some([v.x, v.y, v.z]);
            }
        }
    }
    None
}

fn mesh_part_id(part: &rbx_dom_weak::Instance, model: u64) -> Option<u64> {
    let mut target = None;
    for name in ["MeshContent", "MeshId"] {
        let Some(value) = part.properties.get(&ustr(name)) else {
            continue;
        };
        let id = uri(value)?.trim();
        let parsed = if let Some(num) = id.strip_prefix("rbxassetid://") {
            num.parse::<u64>().ok()?
        } else if id.starts_with("https://www.roblox.com/asset/") || id.starts_with("http://www.roblox.com/asset/") {
            let a = assets::asset_ref(id)?;
            if a.version.is_some() {
                return None;
            }
            a.id
        } else {
            id.parse::<u64>().ok()?
        };
        if parsed == 0 || parsed == model || target.is_some_and(|t| t != parsed) {
            return None;
        }
        target = Some(parsed);
    }
    target
}

/// A GLB upload creates a Model. Only the MeshPart inside that Model
/// identifies the render mesh. Never guess from the first URL or from
/// SourceAssetId, and reject a model Roblox split into multiple parts.
pub fn model_mesh_info(bytes: &[u8], model: u64) -> Option<ResolvedMesh> {
    let dom = decode_model_dom(bytes)?;
    let mut parts = dom.descendants().filter(|p| p.class == "MeshPart");
    let part = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let id = mesh_part_id(part, model)?;
    Some(ResolvedMesh {
        id,
        initial_size: mesh_part_initial_size(part),
    })
}

pub fn model_mesh_id(bytes: &[u8], model: u64) -> Option<u64> {
    model_mesh_info(bytes, model).map(|m| m.id)
}

fn parse_asset_uri_id(raw: &str, exclude: u64) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = if let Some(a) = assets::cloud_asset_ref(trimmed) {
        if a.version.is_some() {
            return None;
        }
        a.id
    } else {
        trimmed.parse::<u64>().ok()?
    };
    (parsed > 0 && parsed != exclude).then_some(parsed)
}

/// Extracts the underlying Image asset ID from a downloaded Roblox Decal asset
/// (supporting LZ4/Zstd-compressed binary `.rbxm`, XML `.rbxmx`, gzipped
/// payloads, and raw text URL fallback).
pub fn decal_image_id(bytes: &[u8], decal: u64) -> Option<u64> {
    if let Some(dom) = decode_model_dom(bytes) {
        for inst in dom.descendants() {
            if !matches!(
                inst.class.as_str(),
                "Decal" | "Texture" | "ImageLabel" | "ImageButton" | "Shirt" | "Pants"
            ) {
                continue;
            }
            for prop in ["TextureContent", "Texture", "ColorMapContent", "Image"] {
                let Some(val) = inst.properties.get(&ustr(prop)) else {
                    continue;
                };
                if let Some(id) = uri(val).and_then(|s| parse_asset_uri_id(s, decal)) {
                    return Some(id);
                }
            }
        }
    }
    // Fallback for raw XML/uncompressed snippets that fail full DOM decode.
    use std::io::Read;
    let mut inflated = Vec::new();
    let data = if bytes.starts_with(&[0x1f, 0x8b]) {
        if flate2::read::GzDecoder::new(bytes)
            .take(4 * 1024 * 1024)
            .read_to_end(&mut inflated)
            .is_ok()
        {
            inflated.as_slice()
        } else {
            bytes
        }
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(data);
    for needle in [
        "roblox.com/asset/?id=",
        "roblox.com/asset?id=",
        "rbxassetid://",
    ] {
        let mut rest = text.as_ref();
        while let Some(pos) = rest.find(needle) {
            let after = &rest[pos + needle.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 && id != decal {
                    return Some(id);
                }
            }
            rest = after;
        }
    }
    None
}

/// Extract `MeshPart` mesh IDs and `InitialSize`s by exact instance name from a
/// multi-mesh Model uploaded from a packed GLB. Any name that appears more than
/// once (e.g. if Roblox split one mesh into multiple parts) is excluded so it
/// never maps ambiguously.
pub fn model_mesh_infos(bytes: &[u8], model: u64) -> Option<HashMap<String, ResolvedMesh>> {
    let dom = decode_model_dom(bytes)?;
    let mut by_name: HashMap<String, Option<ResolvedMesh>> = HashMap::new();
    for part in dom.descendants().filter(|p| p.class == "MeshPart") {
        let resolved = mesh_part_id(part, model).map(|id| ResolvedMesh {
            id,
            initial_size: mesh_part_initial_size(part),
        });
        by_name
            .entry(part.name.clone())
            .and_modify(|existing| *existing = None)
            .or_insert(resolved);
    }
    Some(
        by_name
            .into_iter()
            .filter_map(|(name, info)| info.map(|info| (name, info)))
            .collect(),
    )
}

pub fn model_mesh_ids(bytes: &[u8], model: u64) -> Option<HashMap<String, u64>> {
    model_mesh_infos(bytes, model).map(|m| m.into_iter().map(|(k, v)| (k, v.id)).collect())
}

/// A native Mesh create has no Model wrapper. Check the delivered file
/// before using its ID. Remember only the digest for delivery-only retries.
#[derive(Clone, Copy)]
pub struct NativeMesh(blake3::Hash);

impl NativeMesh {
    pub fn matches(self, delivered: &[u8]) -> bool {
        mesh_bytes(delivered).is_ok_and(|raw| blake3::hash(&raw) == self.0)
    }
}

// Asset Delivery may wrap the same file in gzip. Bound inflation like the
// renderer, but reject oversize input instead of publishing a prefix.
fn mesh_bytes(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    use std::io::Read;
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes.into());
    }
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(bytes)
        .take(LIMIT + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > LIMIT || out.starts_with(&[0x1f, 0x8b]) {
        return Err("Mesh exceeds the decompression limit or uses nested compression.".into());
    }
    Ok(out.into())
}

pub struct Upload {
    native_mesh: Option<NativeMesh>,
    kind: Kind,
    filename: &'static str,
    mime: &'static str,
    bytes: Vec<u8>,
}

pub enum PreparedMesh {
    /// Skinned or multi-LOD mesh: must be uploaded natively as FileMeshData.
    Native(Upload),
    /// Static single-LOD mesh: can be uploaded alone or packed into a multi-mesh GLB.
    Static(mesh::MeshData),
}

impl Upload {
    pub fn native_mesh(&self) -> Option<NativeMesh> {
        self.native_mesh
    }

    pub fn packed_mesh_glb(bytes: Vec<u8>) -> Self {
        Self {
            native_mesh: None,
            kind: Kind::Mesh,
            filename: "mesh.glb",
            mime: "model/gltf-binary",
            bytes,
        }
    }

    pub fn prepare_mesh(asset: &LocalAsset) -> Result<PreparedMesh, String> {
        let kind = asset.kind.clone()?;
        if kind != Kind::Mesh {
            return Err("Expected a local mesh asset.".into());
        }
        let data = asset.bytes()?;
        let raw = mesh_bytes(data.as_slice())?;
        let (mesh, lods) = mesh::parse_for_upload(&raw)?;
        let cage = asset.is_cage();
        if cage || mesh.skin.is_some() || !lods.face_offsets.is_empty() {
            // Imported OBJ cages have no native envelope. Reuse the FBX
            // writer so their stud coordinates and UV order survive.
            let raw = if cage && !raw.starts_with(b"version ") && mesh.skin.is_none() && lods.face_offsets.is_empty() {
                std::borrow::Cow::Owned(crate::fbx::mesh_v2(&crate::fbx::Geometry {
                    positions: mesh.positions.clone(), normals: mesh.normals.clone(), uvs: mesh.uvs.clone(), skin: None,
                }))
            } else {
                raw
            };
            // Studio mesh upload serializes FileMeshData
            // (type 4). Keep the original envelopes, subset palettes,
            // bind frames and LOD table together in one Mesh.
            if !raw.starts_with(b"version ") || mesh.positions.is_empty()
                || mesh.positions.iter().any(|p| !p.is_finite())
                || mesh.normals.iter().any(|n| !n.is_finite())
                || mesh.uvs.iter().any(|uv| !uv.is_finite())
            {
                return Err("Invalid native mesh geometry.".into());
            }
            return Ok(PreparedMesh::Native(Self {
                native_mesh: Some(NativeMesh(blake3::hash(&raw))),
                kind,
                filename: "mesh.mesh",
                mime: "model/x-file-mesh-data",
                bytes: raw.into_owned(),
            }));
        }
        Ok(PreparedMesh::Static(mesh))
    }

    pub fn prepare(asset: &LocalAsset, mesh_glb: fn(&mesh::MeshData) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        let kind = asset.kind.clone()?;
        if kind == Kind::Mesh {
            return match Self::prepare_mesh(asset)? {
                PreparedMesh::Native(upload) => Ok(upload),
                PreparedMesh::Static(mesh) => Ok(Self::packed_mesh_glb(mesh_glb(&mesh)?)),
            };
        }
        let data = asset.bytes()?;
        let raw = data.as_slice();
        let (filename, mime, bytes) = match kind {
            Kind::Mesh => unreachable!(),
            Kind::Image => {
                // Some import formats (DDS, BMP, TGA) aren't upload formats.
                let (img, _) = texture::decode_with_orig_size(raw, 0)?;
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png)
                    .write_image(&img.pixels, img.width, img.height, image::ExtendedColorType::Rgba8)
                    .map_err(|e| e.to_string())?;
                ("image.png", "image/png", png)
            }
            Kind::Audio => {
                let (name, mime) = if raw.starts_with(b"OggS") {
                    ("sound.ogg", "audio/ogg")
                } else if raw.starts_with(b"fLaC") {
                    ("sound.flac", "audio/flac")
                } else if raw.starts_with(b"RIFF") && raw.get(8..12) == Some(b"WAVE") {
                    ("sound.wav", "audio/wav")
                } else if raw.starts_with(b"ID3") || raw.get(..2).is_some_and(|b| b[0] == 0xff && b[1] & 0xe0 == 0xe0) {
                    ("sound.mp3", "audio/mpeg")
                } else {
                    return Err("Unrecognized audio payload".into());
                };
                (name, mime, raw.to_vec())
            }
        };

        Ok(Self {
            native_mesh: None,
            kind,
            filename,
            mime,
            bytes,
        })
    }

    pub fn request<'a>(&'a self, name: &'a str, group_id: Option<u64>) -> AssetUploadRequest<'a> {
        AssetUploadRequest {
            asset_type: if self.native_mesh.is_some() { "Mesh" } else { self.kind.api_name() },
            display_name: name,
            description: "Imported through Rustudio",
            group_id,
            asset_id: None,
            expected_price: Some(0),
            filename: self.filename,
            mime: self.mime,
            bytes: &self.bytes,
            resolve_image_id: self.kind == Kind::Image,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset_import::{import_local_bytes, TargetKind};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_account::{
        mock::{MockReply, MockServer},
        CloudApi, Cookie, Endpoints, Profile, Session,
    };
    use std::sync::Arc;

    fn prepare(asset: &LocalAsset) -> Result<Upload, String> {
        Upload::prepare(asset, |_| Err("No mesh exporter in this test".into()))
    }

    fn fixture() -> Document {
        let mut doc = Document::new_place();
        let png = include_bytes!("../../../assets/icons/rustudio-32.png");
        for (name, bytes, target) in [
            ("Lake.png", png.as_slice(), TargetKind::Workspace),
            ("Copy.png", png, TargetKind::GuiObject),
            ("Bell.wav", b"RIFF1234WAVE", TargetKind::Workspace),
        ] {
            let dom = import_local_bytes(name, bytes, None, target).unwrap();
            doc.try_paste_dom(dom, doc.default_parent(), "Import");
        }
        doc
    }

    #[test]
    fn selection_updates_all_uses_and_round_trips_in_one_undo() {
        let mut d = fixture();
        let rows = scan(&d.save_snapshot_async());
        assert_eq!(rows.len(), 2);
        let image = rows.iter().find(|r| r.kind == Ok(Kind::Image)).unwrap();
        assert_eq!(image.usages.len(), 2);
        assert_eq!(apply(&mut d, &[(image, 12345)]), 2);
        for xml in [true, false] {
            let reopened = Document::from_place_bytes(&d.encode_all(xml).unwrap(), "test".into()).unwrap();
            let left = scan(&reopened.save_snapshot_async());
            assert_eq!(left.len(), 1);
            assert_eq!(left[0].kind, Ok(Kind::Audio));
        }
        d.undo();
        assert_eq!(scan(&d.save_snapshot_async()).len(), 2);
        d.redo();
        assert_eq!(scan(&d.save_snapshot_async()).len(), 1);
        assert_eq!(apply(&mut d, &[(image, 88)]), 0);
    }

    #[test]
    fn mixed_batch_is_undoable_and_cloud_save_only_checks_dependencies() {
        let mut d = fixture();
        let rows = scan(&d.save_snapshot_async());
        let before = d.undo_len();
        assert!(validate_snapshot(&d.save_snapshot_async()).is_err());
        assert_eq!(apply(&mut d, &[(&rows[0], 22), (&rows[1], 33)]), 3);
        assert_eq!(d.undo_len(), before + 1);
        validate_snapshot(&d.save_snapshot_async()).unwrap();
        d.undo();
        assert_eq!(scan(&d.save_snapshot_async()).len(), 2);
    }

    #[test]
    fn unsupported_and_stale_imports_are_not_uploaded() {
        let mut d = fixture();
        let image = scan(&d.save_snapshot_async())
            .into_iter()
            .find(|r| r.kind == Ok(Kind::Image))
            .unwrap();
        d.insert(
            d.default_parent(),
            InstanceBuilder::new("MeshPart").with_property("MeshContent", Content::from_uri("rbxtemp://mesh")),
        );
        let r = d.insert(
            d.default_parent(),
            InstanceBuilder::new("Decal")
                .with_property("TextureContent", Content::none())
                .with_property("ColorMap", Variant::ContentId("rbxtemp://stale".into())),
        );
        let rows = scan(&d.save_snapshot_async());
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| !row.usages.contains(&r)));
        assert!(prepare(rows.iter().find(|r| r.source == "rbxtemp://mesh").unwrap()).is_err());
        assert!(prepare(&image).is_ok());
    }

    #[test]
    fn group_upload_uses_underlying_image_and_does_not_grant_permissions() {
        let d = fixture();
        let image = scan(&d.save_snapshot_async())
            .into_iter()
            .find(|r| r.kind == Ok(Kind::Image))
            .unwrap();
        let base = Arc::new(std::sync::Mutex::new(String::new()));
        let address = base.clone();
        let server=MockServer::start(Arc::new(move |r|match (r.method.as_str(),r.path.as_str()){
            ("POST","/apis/assets/user-auth/v1/assets")=>{
                let body=String::from_utf8_lossy(&r.body);
                assert!(body.contains("\"expectedPrice\":0") && body.contains("\"groupId\":\"77\""));
                MockReply::json(200,r#"{"done":true,"response":{"assetId":"500"}}"#)
            }
            ("GET","/assetdelivery/v2/assetId/500")=>MockReply::json(200,&format!(r#"{{"locations":[{{"location":"{}/cdn/wrapper"}}]}}"#,address.lock().unwrap())),
            ("GET","/cdn/wrapper")=> MockReply { status: 200, headers: vec![], body: br#"<roblox version="4"><Item class="Decal"><Properties><Content name="Texture"><url>rbxassetid://501</url></Content></Properties></Item></roblox>"#.to_vec() },
            _=>MockReply::json(404,"{}"),
        })).unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(
            Session::unchecked(
                Cookie::new("mock-local-assets").unwrap(),
                Profile {
                    id: 1,
                    name: "me".into(),
                    display_name: "Me".into(),
                },
            ),
            Endpoints::mock(&server.base),
            None,
        );
        let upload = prepare(&image).unwrap();
        let created = api
            .upload_asset_ex_once(&upload.request(&image.name, Some(77)))
            .unwrap();
        assert_eq!(created.asset_id, 500);
        assert_eq!(created.image_asset_id, Some(501));
        assert_eq!(server.requests().iter().filter(|r| r.method != "GET").count(), 1);
    }
    #[test]
    fn only_saved_asset_references_enter_the_review() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        doc.insert(
            ws,
            InstanceBuilder::new("StringValue").with_property("Value", Variant::String("rbxtemp://plain-text".into())),
        );
        let gui = doc.insert(doc.dom.root_ref(), InstanceBuilder::new("CoreGui"));
        doc.insert(
            gui,
            InstanceBuilder::new("ImageLabel").with_property("ImageContent", Content::from_uri("rbxtemp://editor")),
        );
        validate_snapshot(&doc.save_snapshot_async()).unwrap();
        doc.insert(
            ws,
            InstanceBuilder::new("Decal").with_property("Texture", Variant::String("rbxtemp://legacy".into())),
        );
        let snapshot = doc.save_snapshot_async();
        assert_eq!(scan(&snapshot)[0].source, "rbxtemp://legacy");
        assert!(validate_snapshot(&snapshot).is_err());
        assert!(scan(&snapshot)[0].kind.is_err());
    }
    fn put(doc: &mut Document, class: &str, prop: &str, id: &str) -> Ref {
        let value = if prop.ends_with("Content") {
            Variant::Content(Content::from_uri(id))
        } else {
            Variant::ContentId(id.into())
        };
        doc.insert(
            doc.default_parent(),
            InstanceBuilder::new(class).with_property(prop, value),
        )
    }

    fn files() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustudio-local-{}", Ref::new()));
        let folder = dir.join("models/project");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("plate.png"),
            include_bytes!("../../../assets/icons/rustudio-32.png"),
        )
        .unwrap();
        std::fs::write(folder.join("part.mesh"), b"mesh").unwrap();
        std::fs::write(folder.join("clip.wav"), b"RIFF1234WAVE").unwrap();
        dir
    }

    #[test]
    fn content_folder_uses_one_row_per_file_and_replaces_only_reviewed_properties() {
        let dir = files();
        let mut d = Document::new_place();
        let image = "rbxasset://models/project/plate.png";
        let alias = "RBXASSET://Models//PROJECT\\PLATE.PNG";
        let part = d.insert(
            d.default_parent(),
            InstanceBuilder::new("MeshPart")
                .with_property("TextureContent", Content::from_uri(image))
                .with_property("TextureID", Variant::ContentId(image.into()))
                .with_property("MeshContent", Content::from_uri("rbxasset://models/project/part.mesh")),
        );
        let second = put(&mut d, "MeshPart", "TextureID", alias);
        put(&mut d, "SurfaceAppearance", "ColorMapContent", image);
        put(&mut d, "Sky", "SkyboxBk", image);
        put(&mut d, "ScrollingFrame", "BottomImageContent", image);
        put(&mut d, "Sound", "SoundId", "rbxasset://models/project/clip.wav");
        let snap = d.save_snapshot_async();
        assert!(validate_snapshot(&snap).is_err());
        let rows = scan_with(&snap, None, &dir);
        assert_eq!(rows.len(), 3);
        let png = rows.iter().find(|a| a.kind == Ok(Kind::Image)).unwrap();
        assert_eq!(png.name, "plate.png");
        assert_eq!(png.usages.len(), 5);
        assert!(png.usages.contains(&part));
        assert!(prepare(png).is_ok());
        assert!(prepare(rows.iter().find(|a| a.kind == Ok(Kind::Audio)).unwrap()).is_ok());
        let mesh = rows.iter().find(|a| a.name == "part.mesh").unwrap();
        assert_eq!(mesh.kind, Ok(Kind::Mesh));
        assert_eq!(apply(&mut d, &[(png, 90210)]), 5);
        let prop = |d: &Document, r, name| {
            uri(&d.dom.get_by_ref(r).unwrap().properties[&ustr(name)])
                .unwrap()
                .to_owned()
        };
        assert_eq!(prop(&d, part, "TextureID"), "rbxassetid://90210");
        assert_eq!(prop(&d, second, "TextureID"), "rbxassetid://90210");
        assert_eq!(prop(&d, part, "MeshContent"), mesh.source);
        d.undo();
        assert_eq!(prop(&d, second, "TextureID"), alias);
        assert_eq!(prop(&d, part, "TextureContent"), image);
        std::fs::write(dir.join("models/project/plate.png"), b"changed").unwrap();
        assert!(png.bytes().is_err());
        assert_eq!(apply(&mut d, &[(png, 12)]), 0);
        assert!(scan_with(&d.save_snapshot_async(), None, &dir)
            .iter()
            .all(|a| a.key() != png.key()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn marked_place_paths_merge_but_missing_and_escaping_files_do_not_upload() {
        let dir = files();
        let mut d = Document::new_place();
        let path = dir.join("models/project/plate.png");
        put(&mut d, "ImageLabel", "Image", "models/project/plate.png");
        put(&mut d, "ImageLabel", "Image", &path.to_string_lossy());
        put(&mut d, "ImageLabel", "Image", &format!("file://{}", path.display()));
        let snap = d.save_snapshot_async();
        if !assets::local_content_opt_in() {
            assert!(scan_in(&snap, Some(&dir)).iter().all(|a| a.kind.is_err()));
        }
        std::fs::write(dir.join(assets::LOCAL_CONTENT_MARKER), b"").unwrap();
        let rows = scan_in(&snap, Some(&dir));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usages.len(), 3);
        assert!(prepare(&rows[0]).is_ok());
        let mut bad = Document::new_place();
        put(
            &mut bad,
            "ImageLabel",
            "Image",
            "rbxasset://../models/project/plate.png",
        );
        put(
            &mut bad,
            "ImageLabel",
            "Image",
            "rbxasset://models/project/not-here.png",
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join(assets::LOCAL_CONTENT_MARKER), dir.join("models/other.png")).unwrap();
            put(&mut bad, "ImageLabel", "Image", "rbxasset://other.png");
        }
        let rows = scan_with(&bad.save_snapshot_async(), None, &dir.join("models"));
        assert_eq!(rows.len(), if cfg!(unix) { 3 } else { 2 });
        assert!(rows.iter().all(|a| prepare(a).is_err()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_assets_and_cloud_references_are_not_pending_files() {
        let mut d = Document::new_place();
        for id in [
            "rbxasset://textures/face.png",
            "RBXASSET://Textures/UI/Button.png",
            "rbxasset://sounds/swordlunge.wav",
            "rbxasset://sounds/uuhhh.mp3",
            "rbxasset://sky/moon.jpg",
            "rbxasset://textures/particles/sparkles_main.dds",
            "rbxasset://fonts//leftarm.mesh",
            "rbxasset://models/AssetImporter/icon.png",
            "rbxasset://models/ServerCoreScripts.rbxm",
            "rbxassetid://111?version=2",
            "rbxgameasset://Images/Foo",
            "rbxthumb://type=Asset&id=44",
            "https://www.roblox.com/asset/?id=111&version=2",
            "rbxlocaltheme://icons/a.png",
        ] {
            put(&mut d, "ImageLabel", "ImageContent", id);
        }
        let snap = d.save_snapshot_async();
        validate_snapshot(&snap).unwrap();
        assert!(scan(&snap).is_empty());
        for id in [
            "rbxasset://t7/custom.png",
            "rbxasset://sounds/project/music.ogg",
            "rbxasset://textures/my_icon.png",
        ] {
            assert!(matches!(source(id), Some(Source::Content(_))));
        }
        let fallback = |id| (id == 14).then(|| PathBuf::from("14.png"));
        for id in ["14", "rbxassetid://14", "https://www.roblox.com/asset/?id=14"] {
            assert!(source(id).is_none());
            assert!(locate(id, Path::new(""), None, &fallback).unwrap().is_err());
        }
        assert!(locate("rbxassetid://14?version=2", Path::new(""), None, &fallback).is_none());
    }

    #[test]
    fn non_path_placeholder_ids_do_not_block_cloud_save() {
        let mut d = Document::new_place();
        for id in [
            "random_anim",
            "none",
            "rbxassetid:123456",
            "-1",
            "12345abc",
            "v1.05",
            "WalkAnim",
        ] {
            put(&mut d, "Animation", "AnimationId", id);
        }
        let snap = d.save_snapshot_async();
        validate_snapshot(&snap).unwrap();
        assert!(scan(&snap).is_empty());

        for id in [
            "file:///tmp/a.png",
            "/tmp/a.png",
            "models/project/plate.png",
            r"C:\assets\plate.png",
            "plate.png",
            "clip.wav",
        ] {
            assert!(matches!(source(id), Some(Source::Path)), "{id}");
        }
    }

    #[test]
    fn publish_warnings_flags_oversized_parts_and_script_local_rbxasset() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        // Loaded .rbxl/.rbxlx files can carry raw `size` > 2048 directly in the DOM.
        let big = d.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("Lagoon")
                .with_property("size", rbx_dom_weak::types::Vector3::new(2962.0, 0.2, 2626.0)),
        );
        d.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("OkPart")
                .with_property("Size", rbx_dom_weak::types::Vector3::new(2048.0, 10.0, 2048.0)),
        );
        d.insert(
            ws,
            InstanceBuilder::new("Terrain")
                .with_name("Terrain")
                .with_property("Size", rbx_dom_weak::types::Vector3::new(4096.0, 256.0, 4096.0)),
        );
        let script = d.insert(
            ws,
            InstanceBuilder::new("LocalScript")
                .with_name("Porto")
                .with_property(
                    "Source",
                    Variant::String(
                        r#"
-- rbxasset://models/porto/comment_only.png
--[[ rbxasset://models/porto/block_comment.png ]]
local stock = "rbxasset://textures/face.png"
local sound = 'rbxasset://models/porto/cove.ogg'
local frame = string.format("rbxasset://models/porto/tide%03d.jpg", 0)
"#
                        .into(),
                    ),
                ),
        );
        d.insert(
            ws,
            InstanceBuilder::new("Script")
                .with_name("CleanScript")
                .with_property(
                    "Source",
                    Variant::String("local icon = 'rbxasset://textures/face.png'".into()),
                ),
        );
        let warnings = publish_warnings(&d.save_snapshot_async());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.instance == big && w.message.contains("2048")));
        let sw = warnings.iter().find(|w| w.instance == script).unwrap();
        assert!(sw.message.contains("cove.ogg"), "{}", sw.message);
        assert!(sw.message.contains("tide%03d.jpg"), "{}", sw.message);
        assert!(!sw.message.contains("comment_only"), "{}", sw.message);
        assert!(!sw.message.contains("block_comment"), "{}", sw.message);
        assert!(!sw.message.contains("face.png"), "{}", sw.message);
    }

    #[test]
    fn decal_image_id_decodes_lz4_compressed_binary_rbxm_and_xml() {
        let mut dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let decal = dom.insert(
            root,
            InstanceBuilder::new("Decal")
                .with_name("Decal")
                .with_property(
                    "Texture",
                    Variant::ContentId(rbx_dom_weak::types::ContentId::from(
                        "http://www.roblox.com/asset/?id=987654321",
                    )),
                ),
        );
        let decal2 = dom.insert(
            root,
            InstanceBuilder::new("Decal")
                .with_name("Decal2")
                .with_property(
                    "Texture",
                    Variant::ContentId(rbx_dom_weak::types::ContentId::from(
                        "http://www.roblox.com/asset/?id=987654321",
                    )),
                ),
        );
        let mut binary = Vec::new();
        crate::doc::binary_serializer()
            .compression_type(rbx_binary::CompressionType::Zstd)
            .serialize(&mut binary, &dom, &[decal, decal2])
            .expect("serialize compressed binary decal");
        // Verify raw text scan cannot find the URL inside the Zstd-compressed chunk.
        assert!(
            !String::from_utf8_lossy(&binary).contains("987654321"),
            "test fixture should actually be compressed"
        );
        assert_eq!(decal_image_id(&binary, 111), Some(987654321));
        assert_eq!(decal_image_id(&binary, 987654321), None);

        let xml = br#"<roblox version="4"><Item class="Decal"><Properties><Content name="Texture"><url>rbxassetid://445566</url></Content></Properties></Item></roblox>"#;
        assert_eq!(decal_image_id(xml, 111), Some(445566));
    }
}
