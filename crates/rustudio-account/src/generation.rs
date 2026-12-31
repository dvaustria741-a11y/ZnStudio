//! Roblox Studio AI 3D / Model / Mesh / Material / Texture Generation API client.
//!
//! Covers the Roblox Studio Assistant generation backends:
//! - Primitive / Procedural Models: `apis.roblox.com/cube-generation-gateway/api/v1/primitive-generations`
//! - 3D Mesh / Model Generation: `apis.roblox.com/cube-generation-gateway/api/v1/model-generations`
//! - Server-side Generated Asset Publish: `apis.roblox.com/cube-generation-gateway/api/v1/asset-upload`
//! - PBR Material Generation: `apis.roblox.com/material-generation/v2/*`
//! - Mesh Texture Generation: `apis.roblox.com/cube-generation-gateway/api/v1/texture-generations`
//! - Credit Metering Quota (`product=1`): `apis.roblox.com/credit-metering-service/v1/quotaSummary?product=1`
//!
//! Credentials never leave [`Session`]; presigned S3 downloads never receive the
//! `.ROBLOSECURITY` cookie.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::assistant::{QuotaSummary, STUDIO_USER_AGENT};
use crate::{Error, Result, Session};

pub const CUBE_GENERATION_BASE: &str = "https://apis.roblox.com/cube-generation-gateway";
pub const MATERIAL_GENERATION_BASE: &str = "https://apis.roblox.com/material-generation";
/// Credit metering product ID for 3D / Cube Generation (`StudioCreditMeteringContextProvider.lua`).
pub const CUBE_GENERATION_QUOTA_PRODUCT: u32 = 1;

const PRIMITIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const PRIMITIVE_MAX_POLLS: usize = 300;

const MODEL_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MODEL_MAX_POLLS: usize = 300;

const ASSET_UPLOAD_POLL_INTERVAL: Duration = Duration::from_secs(3);
const ASSET_UPLOAD_MAX_POLLS: usize = 120;

const MATERIAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MATERIAL_MAX_POLLS: usize = 120;

const TEXTURE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const TEXTURE_MAX_POLLS: usize = 180;

#[cfg(not(target_arch = "wasm32"))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Optional reference image attached to a generation request.
#[derive(Clone, Debug)]
pub struct ImageInput {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl ImageInput {
    fn filename(&self) -> &'static str {
        match self.mime_type.to_ascii_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => "image.jpg",
            "image/webp" => "image.webp",
            _ => "image.png",
        }
    }

    fn normalized_mime(&self) -> &'static str {
        match self.mime_type.to_ascii_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => "image/jpeg",
            "image/webp" => "image/webp",
            _ => "image/png",
        }
    }
}

/// Optional bounding-box size hint in Roblox studs.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SuggestedSize {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Optional Roblox place/universe metadata sent as gateway headers.
#[derive(Clone, Copy, Debug, Default)]
pub struct GenerationContext {
    pub universe_id: Option<u64>,
    pub place_id: Option<u64>,
}

/// Classified error category from Roblox's generation endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenerationErrorKind {
    TooManyRequests,
    ModerationFailed,
    EmptyPrompt,
    QuotaExceeded,
    Canceled,
    General,
}

/// Request payload for `/generate_procedural_model` (`primitive-generations`).
#[derive(Clone, Debug)]
pub struct PrimitiveGenRequest {
    pub text_prompt: String,
    pub image: Option<ImageInput>,
    /// Up to 8 explicit part names (`schemaDefinition` repeated multipart field).
    pub schema_definition: Vec<String>,
    pub suggested_size: Option<SuggestedSize>,
    pub max_part_count: Option<u32>,
    pub context: GenerationContext,
}

/// One helper `ModuleScript` dependency downloaded for a generated `ProceduralModel`.
#[derive(Clone, Debug)]
pub struct PrimitiveDependency {
    pub module_name: String,
    pub variable_name: String,
    pub source: String,
}

/// Completed result of a `primitive-generations` job.
#[derive(Clone, Debug)]
pub struct PrimitiveGenOutput {
    pub generation_id: String,
    pub script_source: String,
    pub dependencies: Vec<PrimitiveDependency>,
    pub dependency_version: Option<String>,
    pub preview_urls: Vec<String>,
    /// Downloaded PNG/JPEG bytes for preview thumbnails (`scriptPreviewS3Urls`).
    pub preview_images: Vec<Vec<u8>>,
}

/// Request payload for `/generate_mesh` (`model-generations`).
#[derive(Clone, Debug)]
pub struct ModelGenRequest {
    pub text_prompt: String,
    pub style_hint: Option<String>,
    /// Predefined schema ID (e.g. `"Body1"`, `"CarSimple5"`). Mutually exclusive with `schema_definition`.
    pub predefined_schema: Option<String>,
    /// Up to 8 explicit part names. Mutually exclusive with `predefined_schema`.
    pub schema_definition: Vec<String>,
    pub suggested_size: Option<SuggestedSize>,
    /// Clamped to `12..=20000`, default 10000.
    pub max_triangle_count: Option<u32>,
    pub should_generate_texture: bool,
    pub image: Option<ImageInput>,
    pub context: GenerationContext,
}

/// Completed result of a `model-generations` job (plus optional server-side publish).
#[derive(Clone, Debug)]
pub struct ModelGenOutput {
    pub generation_id: String,
    /// Permanent Roblox Asset ID if server-side publish (`asset-upload`) succeeded.
    pub asset_id: Option<u64>,
    /// Downloaded `.rbxm` bytes (either from published asset or `modelRbxmUrl`).
    pub rbxm_bytes: Option<Vec<u8>>,
    /// Downloaded `.glb` bytes (from `modelGlbUrl` when `.rbxm` was unavailable).
    pub glb_bytes: Option<Vec<u8>>,
    /// Non-fatal note when preview succeeded but server-side publish failed.
    pub publish_error: Option<String>,
}

/// One PBR material map set returned by `material-generation/v2/*`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MaterialSample {
    pub color_map_url: Option<String>,
    pub normal_map_url: Option<String>,
    pub metalness_map_url: Option<String>,
    pub roughness_map_url: Option<String>,
}

/// Request payload for `/generate_material` (`material-generation/v2/*`).
#[derive(Clone, Debug)]
pub struct MaterialGenRequest {
    pub text_prompt: String,
    /// Number of candidate samples to request (Studio uses 4).
    pub samples: u32,
    /// Which sample index to upload to Roblox assets (0-based, default 0).
    pub upload_sample_index: usize,
}

/// Downloaded PBR map bytes for one preview sample (used for live pre-upload viewport preview).
#[derive(Clone, Debug, Default)]
pub struct MaterialPreviewMaps {
    pub color: Option<Vec<u8>>,
    pub normal: Option<Vec<u8>>,
    pub metalness: Option<Vec<u8>>,
    pub roughness: Option<Vec<u8>>,
}

/// Generated preview batch returned before uploading a chosen sample (1:1 Studio Material Generator).
#[derive(Clone, Debug)]
pub struct MaterialPreviewBatch {
    pub operation_id: String,
    pub prompt: String,
    pub samples: Vec<MaterialSample>,
    /// Downloaded ColorMap preview image bytes for each sample (index-aligned with `samples`).
    pub color_previews: Vec<Option<Vec<u8>>>,
    /// Full downloaded PBR map bytes (color, normal, metalness, roughness) per sample for live viewport preview.
    pub pbr_previews: Vec<MaterialPreviewMaps>,
}

/// Completed result of a `material-generation/v2/*` generate + upload flow.
#[derive(Clone, Debug)]
pub struct MaterialGenOutput {
    pub operation_id: String,
    pub upload_operation_id: String,
    /// Uploaded material with permanent `rbxassetid://` PBR map URIs.
    pub material: MaterialSample,
    pub all_preview_samples: Vec<MaterialSample>,
    /// Downloaded ColorMap preview image bytes for each preview sample.
    pub preview_color_images: Vec<Option<Vec<u8>>>,
}

/// Request payload for `/generate_texture` (`texture-generations`).
#[derive(Clone, Debug)]
pub struct TextureGenRequest {
    pub text_prompt: String,
    /// Exported `.glb` bytes of the target `MeshPart` / `Model`.
    pub glb_bytes: Option<Vec<u8>>,
    /// Existing Roblox Mesh asset ID (alternative to `glb_bytes`).
    pub asset_id: Option<u64>,
    pub image: Option<ImageInput>,
    /// Model selector (`"rbx-texture-2"` default or `"rbx-texture-1"`).
    pub model: Option<String>,
    pub context: GenerationContext,
}

/// Completed result of a `texture-generations` job.
#[derive(Clone, Debug)]
pub struct TextureGenOutput {
    pub generation_id: String,
    pub asset_id: Option<u64>,
    pub rbxm_bytes: Option<Vec<u8>>,
    pub glb_bytes: Option<Vec<u8>>,
    pub color_map_url: Option<String>,
    pub normal_map_url: Option<String>,
    pub roughness_map_url: Option<String>,
    pub metalness_map_url: Option<String>,
    pub publish_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Multipart form builder
// ---------------------------------------------------------------------------

enum MultipartPart {
    Text {
        name: String,
        value: String,
    },
    File {
        name: String,
        filename: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

/// Simple collision-free `multipart/form-data` builder supporting repeated fields
/// (such as `schemaDefinition`) and binary file attachments.
pub(crate) struct MultipartForm {
    parts: Vec<MultipartPart>,
}

impl MultipartForm {
    pub fn new() -> Self {
        Self { parts: Vec::new() }
    }

    pub fn text(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.parts.push(MultipartPart::Text {
            name: name.into(),
            value: value.into(),
        });
        self
    }

    pub fn file(
        mut self,
        name: impl Into<String>,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Self {
        self.parts.push(MultipartPart::File {
            name: name.into(),
            filename: filename.into(),
            content_type: content_type.into(),
            bytes,
        });
        self
    }

    pub fn build(self) -> (String, Vec<u8>) {
        let mut boundary = "----rustudio-gen-8f3c2a".to_owned();
        loop {
            let b = boundary.as_bytes();
            let collides = self.parts.iter().any(|p| match p {
                MultipartPart::Text { value, .. } => value.as_bytes().windows(b.len()).any(|w| w == b),
                MultipartPart::File { bytes, .. } => bytes.windows(b.len()).any(|w| w == b),
            });
            if !collides {
                break;
            }
            boundary.push('x');
        }
        let mut body = Vec::new();
        for part in self.parts {
            match part {
                MultipartPart::Text { name, value } => {
                    let safe_name = sanitize_disp(&name);
                    body.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_name}\"\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                    body.extend_from_slice(value.as_bytes());
                    body.extend_from_slice(b"\r\n");
                }
                MultipartPart::File {
                    name,
                    filename,
                    content_type,
                    bytes,
                } => {
                    let safe_name = sanitize_disp(&name);
                    let safe_file = sanitize_disp(&filename);
                    body.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_name}\"; filename=\"{safe_file}\"\r\nContent-Type: {content_type}\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                    body.extend_from_slice(&bytes);
                    body.extend_from_slice(b"\r\n");
                }
            }
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }
}

fn sanitize_disp(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '"' && *c != '\r' && *c != '\n')
        .collect()
}

// ---------------------------------------------------------------------------
// Request builders & response parsers (shared across desktop and wasm32)
// ---------------------------------------------------------------------------

pub(crate) fn build_primitive_request_body(req: &PrimitiveGenRequest) -> (String, Vec<u8>) {
    let mut form = MultipartForm::new().text("TextPrompt", req.text_prompt.clone());
    if let Some(img) = &req.image {
        form = form.file(
            "Image",
            img.filename(),
            img.normalized_mime(),
            img.bytes.clone(),
        );
    }
    for part in req.schema_definition.iter().take(8) {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            form = form.text("schemaDefinition", trimmed);
        }
    }
    if let Some(sz) = req.suggested_size {
        form = form.text(
            "suggestedSize",
            json!({ "x": sz.x, "y": sz.y, "z": sz.z }).to_string(),
        );
    }
    if let Some(max_parts) = req.max_part_count {
        form = form.text("maxPartCount", max_parts.clamp(1, 8).to_string());
    }
    form.build()
}

/// Builds either JSON (text-only) or multipart (when an image is attached) for
/// `POST /api/v1/model-generations`.
pub(crate) fn build_model_request_body(req: &ModelGenRequest) -> (String, Vec<u8>) {
    let max_tris = req.max_triangle_count.map(|n| n.clamp(12, 20_000));
    let parts: Vec<String> = req
        .schema_definition
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(8)
        .collect();

    if let Some(img) = &req.image {
        let mut form = MultipartForm::new().text("textPrompt", req.text_prompt.clone());
        if let Some(style) = req.style_hint.as_deref().filter(|s| !s.trim().is_empty()) {
            form = form.text("styleHint", style.trim());
        }
        if !parts.is_empty() {
            for p in &parts {
                form = form.text("schemaDefinition", p);
            }
        } else if let Some(schema) = req
            .predefined_schema
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            form = form.text("predefinedSchema", schema.trim());
        }
        if let Some(sz) = req.suggested_size {
            form = form.text(
                "suggestedSize",
                json!({ "x": sz.x, "y": sz.y, "z": sz.z }).to_string(),
            );
        }
        if let Some(mt) = max_tris {
            form = form.text("maxTriangleCount", mt.to_string());
        }
        form = form.text(
            "shouldGenerateTexture",
            if req.should_generate_texture { "true" } else { "false" },
        );
        form = form.file(
            "image",
            img.filename(),
            img.normalized_mime(),
            img.bytes.clone(),
        );
        return form.build();
    }

    let mut input = serde_json::Map::new();
    input.insert("textPrompt".into(), json!(req.text_prompt));
    if let Some(style) = req.style_hint.as_deref().filter(|s| !s.trim().is_empty()) {
        input.insert("styleHint".into(), json!(style.trim()));
    }
    if !parts.is_empty() {
        input.insert("schemaDefinition".into(), json!(parts));
    } else if let Some(schema) = req
        .predefined_schema
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        input.insert("predefinedSchema".into(), json!(schema.trim()));
    }

    let mut options = serde_json::Map::new();
    if let Some(sz) = req.suggested_size {
        options.insert(
            "suggestedSize".into(),
            json!({ "x": sz.x, "y": sz.y, "z": sz.z }),
        );
    }
    if let Some(mt) = max_tris {
        options.insert("maxTriangleCount".into(), json!(mt));
    }
    options.insert(
        "shouldGenerateTexture".into(),
        json!(req.should_generate_texture),
    );

    let payload = json!({
        "input": Value::Object(input),
        "options": Value::Object(options),
    });
    (
        "application/json".to_string(),
        serde_json::to_vec(&payload).unwrap_or_default(),
    )
}

pub(crate) fn build_texture_request_body(req: &TextureGenRequest) -> (String, Vec<u8>) {
    let mut form = MultipartForm::new();
    if !req.text_prompt.trim().is_empty() {
        form = form.text("textPrompt", req.text_prompt.trim());
    }
    if let Some(glb) = &req.glb_bytes {
        form = form.file("glb", "mesh.glb", "model/gltf-binary", glb.clone());
    } else if let Some(aid) = req.asset_id {
        form = form.text("assetId", aid.to_string());
    }
    if let Some(img) = &req.image {
        form = form.file(
            "image",
            img.filename(),
            img.normalized_mime(),
            img.bytes.clone(),
        );
    }
    let model = req
        .model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("rbx-texture-2");
    form = form.text("model", model);
    form.build()
}

pub fn classify_generation_error(status: u16, body: &str) -> (GenerationErrorKind, String) {
    let combined = extract_error_detail(body);
    let lower = combined.to_ascii_lowercase();
    if status == 429 {
        if lower.contains("quota") || lower.contains("budget") {
            return (
                GenerationErrorKind::QuotaExceeded,
                format!("Roblox 3D generation quota exceeded (HTTP 429): {combined}"),
            );
        }
        return (
            GenerationErrorKind::TooManyRequests,
            format!("Too many generation requests (HTTP 429). Wait a moment and retry. ({combined})"),
        );
    }
    if lower.contains("moderation")
        || lower.contains("moderated")
        || lower.contains("textfullyfiltered")
        || lower.contains("imagefiltered")
        || lower.contains("imagemoderation")
    {
        return (
            GenerationErrorKind::ModerationFailed,
            format!("Generation request was blocked by Roblox moderation: {combined}"),
        );
    }
    if lower.contains("text prompt cannot be null or empty")
        || lower.contains("either text prompt or image is required")
    {
        return (
            GenerationErrorKind::EmptyPrompt,
            "A text prompt or reference image is required for generation.".to_string(),
        );
    }
    if lower.contains("quotaexceeded")
        || lower.contains("accountinguserhasnobudget")
        || lower.contains("quota exceeded")
    {
        return (
            GenerationErrorKind::QuotaExceeded,
            format!("Roblox generation quota exceeded: {combined}"),
        );
    }
    (
        GenerationErrorKind::General,
        if combined.is_empty() {
            format!("Generation request failed (HTTP {status}).")
        } else {
            format!("Generation request failed (HTTP {status}): {combined}")
        },
    )
}

fn extract_error_detail(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let mut parts = Vec::new();
        for ptr in [
            "/error/errorCode",
            "/error/message",
            "/developerMessage",
            "/message",
            "/details",
            "/detail",
            "/filteredText",
        ] {
            if let Some(s) = v.pointer(ptr).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() && !parts.iter().any(|p: &String| p == t) {
                    parts.push(t.to_string());
                }
            }
        }
        if !parts.is_empty() {
            return truncate_str(&parts.join(" — "), 300);
        }
    }
    truncate_str(body.trim(), 300)
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut end = max;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

fn check_allowed_download_url(url: &str) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    #[cfg(test)]
    if url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") {
        return Ok(());
    }
    Err(Error::new(format!(
        "Refusing non-HTTPS generation download URL: {}",
        truncate_str(url, 80)
    )))
}

fn parse_material_samples(v: &Value) -> Vec<MaterialSample> {
    v.get("materials")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|m| MaterialSample {
                    color_map_url: m
                        .get("colorMapUrl")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    normal_map_url: m
                        .get("normalMapUrl")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    metalness_map_url: m
                        .get("metalnessMapUrl")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    roughness_map_url: m
                        .get("roughnessMapUrl")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn check_material_v2_error(v: &Value, context: &str) -> Result<()> {
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let code = err
            .get("errorCode")
            .and_then(Value::as_str)
            .unwrap_or("Unknown");
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
        if !code.is_empty() || !msg.is_empty() {
            let detail = if msg.is_empty() {
                code.to_string()
            } else {
                format!("{code}: {msg}")
            };
            return Err(Error::new(format!("{context} failed ({detail})")));
        }
    }
    Ok(())
}

fn gateway_headers(user_id: u64, ctx: GenerationContext) -> Vec<(String, String)> {
    let mut out = vec![
        ("User-Agent".to_string(), STUDIO_USER_AGENT.to_string()),
        (
            "robloxctx-authenticated-userid".to_string(),
            user_id.to_string(),
        ),
    ];
    if let Some(uid) = ctx.universe_id.filter(|&u| u > 0) {
        out.push(("roblox-universe-id".to_string(), uid.to_string()));
    }
    if let Some(pid) = ctx.place_id.filter(|&p| p > 0) {
        out.push(("roblox-place-id".to_string(), pid.to_string()));
    }
    out
}

fn parse_u64_field(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|val| {
        val.as_u64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}

// ---------------------------------------------------------------------------
// Native (desktop/mobile) synchronous API
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
fn sleep_interruptible(duration: Duration, cancel: &AtomicBool) -> bool {
    let step = Duration::from_millis(100);
    let mut remaining = duration;
    while !remaining.is_zero() {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let d = remaining.min(step);
        std::thread::sleep(d);
        remaining = remaining.saturating_sub(d);
    }
    cancel.load(Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
fn download_presigned_bytes(session: &Session, url: &str) -> Result<Vec<u8>> {
    check_allowed_download_url(url)?;
    let (status, bytes) = session.fetch_bytes(url, false)?;
    if !(200..300).contains(&status) {
        return Err(Error::new(format!(
            "Failed to download generated artifact (HTTP {status})"
        )));
    }
    Ok(bytes)
}

/// Fetches the signed-in user's 3D / Cube Generation credit quota (`product=1`).
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_generation_quota(session: &Session) -> Result<QuotaSummary> {
    crate::assistant::fetch_quota_summary(session, CUBE_GENERATION_QUOTA_PRODUCT)
}

/// Submits a `/generate_procedural_model` job, polls until completion, and downloads
/// the generated Luau script + all helper dependencies.
#[cfg(not(target_arch = "wasm32"))]
pub fn generate_primitive(
    session: &Session,
    req: &PrimitiveGenRequest,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<PrimitiveGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Generation canceled."));
    }
    let hdrs_owned = gateway_headers(session.profile.id, req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting procedural model job…");
    let (ct, body) = build_primitive_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/primitive-generations");
    let (status, text) =
        session.post_csrf_with_timeout(&start_url, &ct, &body, &hdrs, Some(REQUEST_TIMEOUT))?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_json: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid primitive-generations reply: {e}")))?;
    let gen_id = start_json
        .get("primitiveGenerationId")
        .or_else(|| start_json.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("primitive-generations reply missing primitiveGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/primitive-generations/{gen_id}");
    for attempt in 0..PRIMITIVE_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Procedural model generation canceled."));
        }
        let (st, poll_text) = session.get_with_headers(&poll_url, &hdrs)?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let v: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid primitive-generations poll JSON: {e}")))?;
        let state = v
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        let stage = v
            .get("currentStage")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if state_lower == "completed" {
            let result = v
                .get("result")
                .ok_or_else(|| Error::new("Completed primitive generation has no result object"))?;
            let script_url = result
                .get("script")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new("Completed primitive generation missing script URL"))?;

            on_progress("Downloading generated Luau script & dependencies…");
            let mut dependencies = Vec::new();
            if let Some(deps) = result.get("dependencies").and_then(Value::as_array) {
                for dep in deps {
                    let module_name = dep
                        .get("moduleName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let variable_name = dep
                        .get("variableName")
                        .and_then(Value::as_str)
                        .unwrap_or(&module_name)
                        .to_string();
                    let dep_url = dep
                        .get("scriptUrl")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !module_name.is_empty() && !dep_url.is_empty() {
                        let dep_bytes = download_presigned_bytes(session, dep_url)?;
                        let source = String::from_utf8_lossy(&dep_bytes).into_owned();
                        dependencies.push(PrimitiveDependency {
                            module_name,
                            variable_name,
                            source,
                        });
                    }
                }
            }
            let script_bytes = download_presigned_bytes(session, script_url)?;
            let script_source = String::from_utf8_lossy(&script_bytes).into_owned();
            let dependency_version = result
                .get("dependencyVersion")
                .and_then(Value::as_str)
                .map(str::to_string);
            let preview_urls: Vec<String> = result
                .get("scriptPreviewS3Urls")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut preview_images = Vec::new();
            for url in preview_urls.iter().take(4) {
                if let Ok(bytes) = download_presigned_bytes(session, url) {
                    preview_images.push(bytes);
                }
            }

            return Ok(PrimitiveGenOutput {
                generation_id: gen_id,
                script_source,
                dependencies,
                dependency_version,
                preview_urls,
                preview_images,
            });
        }
        if state_lower == "failed" || state_lower == "canceled" || state_lower == "cancelled" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Procedural model generation {state_lower}: {detail}"
            )));
        }
        if let Some(st_label) = stage {
            on_progress(&format!("Generating procedural model ({st_label})…"));
        } else {
            on_progress(&format!(
                "Generating procedural model ({state}, {}s)…",
                (attempt + 1) * PRIMITIVE_POLL_INTERVAL.as_secs() as usize
            ));
        }
        if sleep_interruptible(PRIMITIVE_POLL_INTERVAL, cancel) {
            return Err(Error::new("Procedural model generation canceled."));
        }
    }
    Err(Error::new(
        "Procedural model generation timed out after 10 minutes.",
    ))
}

/// Server-side publish of a Cube generation (`POST /api/v1/asset-upload` + poll).
#[cfg(not(target_arch = "wasm32"))]
pub fn upload_generated_asset(
    session: &Session,
    generation_id: &str,
    universe_id: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<u64> {
    let ctx = GenerationContext {
        universe_id,
        place_id: None,
    };
    let hdrs_owned = gateway_headers(session.profile.id, ctx);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let mut payload = serde_json::Map::new();
    payload.insert("generationId".into(), json!(generation_id));
    if let Some(uid) = universe_id.filter(|&u| u > 0) {
        payload.insert("universeId".into(), json!(uid));
    }
    let body = serde_json::to_vec(&Value::Object(payload))?;
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/asset-upload");
    on_progress("Publishing generated mesh to Roblox assets…");
    let (status, text) = session.post_csrf_with_timeout(
        &start_url,
        "application/json",
        &body,
        &hdrs,
        Some(REQUEST_TIMEOUT),
    )?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid asset-upload reply: {e}")))?;
    let upload_id = v
        .get("jobId")
        .or_else(|| v.get("uploadId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("asset-upload reply missing jobId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/asset-upload/{upload_id}");
    for _ in 0..ASSET_UPLOAD_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Asset upload canceled."));
        }
        let (st, poll_text) = session.get_with_headers(&poll_url, &hdrs)?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid asset-upload poll JSON: {e}")))?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "completed" {
            let asset_id = pv
                .get("result")
                .and_then(|r| parse_u64_field(r, "assetId"))
                .or_else(|| parse_u64_field(&pv, "assetId"))
                .ok_or_else(|| Error::new("Completed asset-upload missing result.assetId"))?;
            return Ok(asset_id);
        }
        if state == "failed" || state == "canceled" || state == "cancelled" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!("Asset upload {state}: {detail}")));
        }
        on_progress("Publishing generated mesh to Roblox assets…");
        if sleep_interruptible(ASSET_UPLOAD_POLL_INTERVAL, cancel) {
            return Err(Error::new("Asset upload canceled."));
        }
    }
    Err(Error::new("Asset upload timed out."))
}

/// Submits a `/generate_mesh` (`model-generations`) job, polls until completion,
/// optionally publishes to Roblox assets via `asset-upload`, and downloads the resulting
/// `.rbxm` (preferred) or `.glb` bytes.
#[cfg(not(target_arch = "wasm32"))]
pub fn generate_model(
    session: &Session,
    req: &ModelGenRequest,
    publish_to_roblox: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<ModelGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Mesh generation canceled."));
    }
    let hdrs_owned = gateway_headers(session.profile.id, req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting 3D mesh generation job…");
    let (ct, body) = build_model_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/model-generations");
    let (status, text) =
        session.post_csrf_with_timeout(&start_url, &ct, &body, &hdrs, Some(REQUEST_TIMEOUT))?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_json: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid model-generations reply: {e}")))?;
    let gen_id = start_json
        .get("modelGenerationId")
        .or_else(|| start_json.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("model-generations reply missing modelGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/model-generations/{gen_id}");
    let mut rbxm_url: Option<String> = None;
    let mut glb_url: Option<String> = None;
    let mut completed = false;
    for attempt in 0..MODEL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Mesh generation canceled."));
        }
        let (st, poll_text) = session.get_with_headers(&poll_url, &hdrs)?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let v: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid model-generations poll JSON: {e}")))?;
        let state = v
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        if state_lower == "completed" {
            let result = v
                .get("result")
                .ok_or_else(|| Error::new("Completed model generation has no result object"))?;
            rbxm_url = result
                .get("modelRbxmUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            glb_url = result
                .get("modelGlbUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            completed = true;
            break;
        }
        if state_lower != "pending" && state_lower != "running" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Model generation failed with status {state}: {detail}"
            )));
        }
        on_progress(&format!(
            "Generating 3D mesh ({state}, {}s)…",
            (attempt + 1) * MODEL_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible(MODEL_POLL_INTERVAL, cancel) {
            return Err(Error::new("Mesh generation canceled."));
        }
    }
    if !completed {
        return Err(Error::new("Mesh generation timed out after 10 minutes."));
    }

    let mut asset_id = None;
    let mut publish_error = None;
    let mut rbxm_bytes = None;
    let mut glb_bytes = None;

    if publish_to_roblox {
        match upload_generated_asset(
            session,
            &gen_id,
            req.context.universe_id,
            cancel,
            &mut on_progress,
        ) {
            Ok(id) => {
                asset_id = Some(id);
                on_progress(&format!("Downloading published mesh asset {id}…"));
                if let Ok(bytes) = session.download_asset(id, None) {
                    rbxm_bytes = Some(bytes);
                }
            }
            Err(e) => {
                publish_error = Some(e.0);
            }
        }
    }

    // Fall back to direct presigned `.rbxm` / `.glb` download if published asset wasn't fetched.
    if rbxm_bytes.is_none() {
        if let Some(url) = rbxm_url.as_deref() {
            on_progress("Downloading generated RBXM model…");
            if let Ok(bytes) = download_presigned_bytes(session, url) {
                rbxm_bytes = Some(bytes);
            }
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = glb_url.as_deref() {
            on_progress("Downloading generated GLB mesh…");
            glb_bytes = Some(download_presigned_bytes(session, url)?);
        }
    }

    if rbxm_bytes.is_none() && glb_bytes.is_none() {
        return Err(Error::new(
            "Model generation completed, but neither RBXM nor GLB geometry could be downloaded.",
        ));
    }

    Ok(ModelGenOutput {
        generation_id: gen_id,
        asset_id,
        rbxm_bytes,
        glb_bytes,
        publish_error,
    })
}

/// Step 1 of Studio's Material Generator: generates candidate PBR samples and
/// downloads their `colorMapUrl` preview images so the user can visually compare
/// and pick one before uploading to Roblox assets.
#[cfg(not(target_arch = "wasm32"))]
pub fn generate_material_previews(
    session: &Session,
    text_prompt: &str,
    samples: u32,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<MaterialPreviewBatch> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Material generation canceled."));
    }
    let hdrs = [("User-Agent", STUDIO_USER_AGENT)];
    let samples = samples.clamp(1, 4);

    on_progress("Submitting PBR material generation…");
    let gen_body = serde_json::to_vec(&json!({
        "textPrompt": text_prompt,
        "samples": samples,
    }))?;
    let gen_url = format!("{MATERIAL_GENERATION_BASE}/v2/generate-material-async");
    let (status, text) = session.post_csrf_with_timeout(
        &gen_url,
        "application/json",
        &gen_body,
        &hdrs,
        Some(REQUEST_TIMEOUT),
    )?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid material-generation reply: {e}")))?;
    check_material_v2_error(&start_v, "Material generation")?;
    let op_id = start_v
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("material-generation reply missing operationId"))?
        .to_string();

    let poll_url = format!("{MATERIAL_GENERATION_BASE}/v2/get-generated-material");
    let poll_body = serde_json::to_vec(&json!({ "operationId": op_id }))?;
    let mut preview_samples = Vec::new();
    let mut gen_complete = false;
    for attempt in 0..MATERIAL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Material generation canceled."));
        }
        let (st, poll_text) = session.post_csrf_with_timeout(
            &poll_url,
            "application/json",
            &poll_body,
            &hdrs,
            Some(REQUEST_TIMEOUT),
        )?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid get-generated-material JSON: {e}")))?;
        check_material_v2_error(&pv, "Material generation")?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "complete" || state == "completed" {
            preview_samples = parse_material_samples(&pv);
            gen_complete = true;
            break;
        }
        if state == "failed" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!("Material generation failed: {detail}")));
        }
        on_progress(&format!(
            "Generating PBR material maps ({}s)…",
            (attempt + 1) * MATERIAL_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible(MATERIAL_POLL_INTERVAL, cancel) {
            return Err(Error::new("Material generation canceled."));
        }
    }
    if !gen_complete || preview_samples.is_empty() {
        return Err(Error::new(
            "Material generation did not produce any material samples.",
        ));
    }

    on_progress("Downloading material preview maps…");
    let pbr_previews: Vec<MaterialPreviewMaps> = std::thread::scope(|scope| {
        let handles: Vec<_> = preview_samples
            .iter()
            .map(|s| {
                scope.spawn(move || {
                    if cancel.load(Ordering::Relaxed) {
                        return MaterialPreviewMaps::default();
                    }
                    let fetch = |url: Option<&str>| {
                        if cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        url.and_then(|u| download_presigned_bytes(session, u).ok())
                    };
                    MaterialPreviewMaps {
                        color: fetch(s.color_map_url.as_deref()),
                        normal: fetch(s.normal_map_url.as_deref()),
                        metalness: fetch(s.metalness_map_url.as_deref()),
                        roughness: fetch(s.roughness_map_url.as_deref()),
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Material generation canceled."));
    }
    let color_previews = pbr_previews.iter().map(|m| m.color.clone()).collect();

    Ok(MaterialPreviewBatch {
        operation_id: op_id,
        prompt: text_prompt.to_string(),
        samples: preview_samples,
        color_previews,
        pbr_previews,
    })
}

/// Step 2 of Studio's Material Generator: uploads one selected sample index from
/// a generated batch to permanent `rbxassetid://` PBR textures.
#[cfg(not(target_arch = "wasm32"))]
pub fn upload_material_sample(
    session: &Session,
    operation_id: &str,
    sample_index: usize,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<(String, MaterialSample)> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Material upload canceled."));
    }
    let hdrs = [("User-Agent", STUDIO_USER_AGENT)];
    on_progress("Uploading PBR material textures to Roblox…");
    let upload_url = format!("{MATERIAL_GENERATION_BASE}/v2/upload-material-async");
    let upload_body = serde_json::to_vec(&json!({
        "operationId": operation_id,
        "sampleIds": [sample_index],
    }))?;
    let (ust, utext) = session.post_csrf_with_timeout(
        &upload_url,
        "application/json",
        &upload_body,
        &hdrs,
        Some(REQUEST_TIMEOUT),
    )?;
    if !(200..300).contains(&ust) {
        let (_, msg) = classify_generation_error(ust, &utext);
        return Err(Error::new(msg));
    }
    let uv: Value = serde_json::from_str(&utext)
        .map_err(|e| Error::new(format!("Invalid upload-material-async reply: {e}")))?;
    check_material_v2_error(&uv, "Material upload")?;
    let upload_op_id = uv
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("upload-material-async reply missing operationId"))?
        .to_string();

    let upload_poll_url = format!("{MATERIAL_GENERATION_BASE}/v2/get-uploaded-material");
    let upload_poll_body = serde_json::to_vec(&json!({ "operationId": upload_op_id }))?;
    for _ in 0..MATERIAL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Material upload canceled."));
        }
        let (st, ptext) = session.post_csrf_with_timeout(
            &upload_poll_url,
            "application/json",
            &upload_poll_body,
            &hdrs,
            Some(REQUEST_TIMEOUT),
        )?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &ptext);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&ptext)
            .map_err(|e| Error::new(format!("Invalid get-uploaded-material JSON: {e}")))?;
        check_material_v2_error(&pv, "Material upload")?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "complete" || state == "completed" {
            let uploaded = parse_material_samples(&pv);
            let mat = uploaded
                .into_iter()
                .next()
                .ok_or_else(|| Error::new("Uploaded material reply had no material URLs"))?;
            return Ok((upload_op_id, mat));
        }
        if state == "failed" {
            let detail = extract_error_detail(&ptext);
            return Err(Error::new(format!("Material upload failed: {detail}")));
        }
        on_progress("Uploading PBR material textures to Roblox…");
        if sleep_interruptible(MATERIAL_POLL_INTERVAL, cancel) {
            return Err(Error::new("Material upload canceled."));
        }
    }
    Err(Error::new("Material upload timed out."))
}

/// Submits a `/generate_material` job (`material-generation/v2/*`), polls preview
/// completion, uploads the chosen sample to permanent `rbxassetid://` textures, and
/// returns the uploaded PBR map URIs along with preview swatch images.
#[cfg(not(target_arch = "wasm32"))]
pub fn generate_material(
    session: &Session,
    req: &MaterialGenRequest,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<MaterialGenOutput> {
    let batch = generate_material_previews(
        session,
        &req.text_prompt,
        req.samples,
        cancel,
        &mut on_progress,
    )?;
    let sample_idx = req.upload_sample_index.min(batch.samples.len() - 1);
    let (upload_op_id, mat) = upload_material_sample(
        session,
        &batch.operation_id,
        sample_idx,
        cancel,
        &mut on_progress,
    )?;
    Ok(MaterialGenOutput {
        operation_id: batch.operation_id,
        upload_operation_id: upload_op_id,
        material: mat,
        all_preview_samples: batch.samples,
        preview_color_images: batch.color_previews,
    })
}

/// Submits a `/generate_texture` job (`cube-generation-gateway/api/v1/texture-generations`),
/// polls until completion, optionally publishes the textured asset, and returns the result.
#[cfg(not(target_arch = "wasm32"))]
pub fn generate_texture(
    session: &Session,
    req: &TextureGenRequest,
    publish_to_roblox: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<TextureGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Texture generation canceled."));
    }
    if req.glb_bytes.is_none() && req.asset_id.is_none() {
        return Err(Error::new(
            "Texture generation requires either exported GLB mesh bytes or a Mesh assetId.",
        ));
    }
    let hdrs_owned = gateway_headers(session.profile.id, req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting 3D mesh texture generation job…");
    let (ct, body) = build_texture_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/texture-generations");
    let (status, text) =
        session.post_csrf_with_timeout(&start_url, &ct, &body, &hdrs, Some(REQUEST_TIMEOUT))?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid texture-generations reply: {e}")))?;
    let gen_id = start_v
        .get("textureGenerationId")
        .or_else(|| start_v.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("texture-generations reply missing textureGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/texture-generations/{gen_id}");
    let mut completed_result: Option<Value> = None;
    for attempt in 0..TEXTURE_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Texture generation canceled."));
        }
        let (st, poll_text) = session.get_with_headers(&poll_url, &hdrs)?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid texture-generations poll JSON: {e}")))?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        if state_lower == "completed" {
            completed_result = pv.get("result").cloned().or(Some(pv));
            break;
        }
        if state_lower != "pending" && state_lower != "running" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Texture generation failed with status {state}: {detail}"
            )));
        }
        on_progress(&format!(
            "Generating mesh texture ({state}, {}s)…",
            (attempt + 1) * TEXTURE_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible(TEXTURE_POLL_INTERVAL, cancel) {
            return Err(Error::new("Texture generation canceled."));
        }
    }
    let result = completed_result
        .ok_or_else(|| Error::new("Texture generation timed out."))?;

    let pick_str = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            result
                .get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
    };

    let rbxm_url = pick_str(&["modelRbxmUrl", "rbxmUrl"]);
    let glb_url = pick_str(&["modelGlbUrl", "glbUrl", "texturedGlbUrl"]);
    let color_map_url = pick_str(&["colorMapUrl", "albedoMapUrl", "diffuseMapUrl", "textureUrl"]);
    let normal_map_url = pick_str(&["normalMapUrl"]);
    let roughness_map_url = pick_str(&["roughnessMapUrl"]);
    let metalness_map_url = pick_str(&["metalnessMapUrl", "metallicMapUrl"]);

    let mut asset_id = parse_u64_field(&result, "assetId");
    let mut publish_error = None;
    let mut rbxm_bytes = None;
    let mut glb_bytes = None;

    if publish_to_roblox && asset_id.is_none() {
        // Try texture-generations/{id}/upload-asset first, fall back to /api/v1/asset-upload.
        let direct_upload = format!("{CUBE_GENERATION_BASE}/api/v1/texture-generations/{gen_id}/upload-asset");
        let mut up_payload = serde_json::Map::new();
        if let Some(uid) = req.context.universe_id.filter(|&u| u > 0) {
            up_payload.insert("universeId".into(), json!(uid));
        }
        let up_body = serde_json::to_vec(&Value::Object(up_payload)).unwrap_or_else(|_| b"{}".to_vec());
        on_progress("Publishing generated texture asset to Roblox…");
        match session.post_csrf_with_timeout(
            &direct_upload,
            "application/json",
            &up_body,
            &hdrs,
            Some(REQUEST_TIMEOUT),
        ) {
            Ok((st, txt)) if (200..300).contains(&st) => {
                if let Ok(uv) = serde_json::from_str::<Value>(&txt) {
                    if let Some(aid) = parse_u64_field(&uv, "assetId")
                        .or_else(|| uv.get("result").and_then(|r| parse_u64_field(r, "assetId")))
                    {
                        asset_id = Some(aid);
                    }
                }
            }
            _ => {}
        }
        if asset_id.is_none() {
            match upload_generated_asset(
                session,
                &gen_id,
                req.context.universe_id,
                cancel,
                &mut on_progress,
            ) {
                Ok(aid) => asset_id = Some(aid),
                Err(e) => publish_error = Some(e.0),
            }
        }
    }

    if let Some(aid) = asset_id {
        if let Ok(bytes) = session.download_asset(aid, None) {
            rbxm_bytes = Some(bytes);
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = rbxm_url.as_deref() {
            if let Ok(bytes) = download_presigned_bytes(session, url) {
                rbxm_bytes = Some(bytes);
            }
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = glb_url.as_deref() {
            if let Ok(bytes) = download_presigned_bytes(session, url) {
                glb_bytes = Some(bytes);
            }
        }
    }

    Ok(TextureGenOutput {
        generation_id: gen_id,
        asset_id,
        rbxm_bytes,
        glb_bytes,
        color_map_url,
        normal_map_url,
        roughness_map_url,
        metalness_map_url,
        publish_error,
    })
}

// ---------------------------------------------------------------------------
// Browser (`wasm32`) async API
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
async fn sleep_interruptible_async(duration: Duration, cancel: &AtomicBool) -> bool {
    let mut remaining_ms = duration.as_millis() as u32;
    while remaining_ms > 0 {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let step = remaining_ms.min(200);
        crate::web::web_http::sleep_ms(step).await;
        remaining_ms = remaining_ms.saturating_sub(step);
    }
    cancel.load(Ordering::Relaxed)
}

#[cfg(target_arch = "wasm32")]
async fn web_get_with_headers(
    session: &Session,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, String)> {
    let cookie = session.cookie_value();
    let r = crate::web::web_http::rbx_fetch_with_headers(
        "GET",
        url,
        Some(&cookie),
        None,
        None,
        None,
        headers,
    )
    .await?;
    Ok((r.status, r.text()))
}

#[cfg(target_arch = "wasm32")]
async fn web_download_presigned_bytes(url: &str) -> Result<Vec<u8>> {
    check_allowed_download_url(url)?;
    let r = crate::web::web_http::rbx_fetch_with_headers("GET", url, None, None, None, None, &[])
        .await?;
    if !(200..300).contains(&r.status) {
        return Err(Error::new(format!(
            "Failed to download generated artifact (HTTP {})",
            r.status
        )));
    }
    Ok(r.bytes)
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_generation_quota_async(session: &Session) -> Result<QuotaSummary> {
    crate::assistant::fetch_quota_summary_async(session, CUBE_GENERATION_QUOTA_PRODUCT).await
}

#[cfg(target_arch = "wasm32")]
pub async fn generate_primitive_async(
    session: &Session,
    req: &PrimitiveGenRequest,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<PrimitiveGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Generation canceled."));
    }
    let hdrs_owned = gateway_headers(session.user_id(), req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting procedural model job…");
    let (ct, body) = build_primitive_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/primitive-generations");
    let (status, text) = session.post_csrf_async(&start_url, &ct, &body, &hdrs).await?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_json: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid primitive-generations reply: {e}")))?;
    let gen_id = start_json
        .get("primitiveGenerationId")
        .or_else(|| start_json.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("primitive-generations reply missing primitiveGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/primitive-generations/{gen_id}");
    for attempt in 0..PRIMITIVE_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Procedural model generation canceled."));
        }
        let (st, poll_text) = web_get_with_headers(session, &poll_url, &hdrs).await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let v: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid primitive-generations poll JSON: {e}")))?;
        let state = v.get("status").and_then(Value::as_str).unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        if state_lower == "completed" {
            let result = v
                .get("result")
                .ok_or_else(|| Error::new("Completed primitive generation has no result object"))?;
            let script_url = result
                .get("script")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new("Completed primitive generation missing script URL"))?;
            on_progress("Downloading generated Luau script & dependencies…");
            let mut dependencies = Vec::new();
            if let Some(deps) = result.get("dependencies").and_then(Value::as_array) {
                for dep in deps {
                    let module_name = dep
                        .get("moduleName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let variable_name = dep
                        .get("variableName")
                        .and_then(Value::as_str)
                        .unwrap_or(&module_name)
                        .to_string();
                    let dep_url = dep.get("scriptUrl").and_then(Value::as_str).unwrap_or("");
                    if !module_name.is_empty() && !dep_url.is_empty() {
                        let dep_bytes = web_download_presigned_bytes(dep_url).await?;
                        dependencies.push(PrimitiveDependency {
                            module_name,
                            variable_name,
                            source: String::from_utf8_lossy(&dep_bytes).into_owned(),
                        });
                    }
                }
            }
            let script_bytes = web_download_presigned_bytes(script_url).await?;
            let dependency_version = result
                .get("dependencyVersion")
                .and_then(Value::as_str)
                .map(str::to_string);
            let preview_urls: Vec<String> = result
                .get("scriptPreviewS3Urls")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut preview_images = Vec::new();
            for url in preview_urls.iter().take(4) {
                if let Ok(bytes) = web_download_presigned_bytes(url).await {
                    preview_images.push(bytes);
                }
            }
            return Ok(PrimitiveGenOutput {
                generation_id: gen_id,
                script_source: String::from_utf8_lossy(&script_bytes).into_owned(),
                dependencies,
                dependency_version,
                preview_urls,
                preview_images,
            });
        }
        if state_lower == "failed" || state_lower == "canceled" || state_lower == "cancelled" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Procedural model generation {state_lower}: {detail}"
            )));
        }
        on_progress(&format!(
            "Generating procedural model ({state}, {}s)…",
            (attempt + 1) * PRIMITIVE_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible_async(PRIMITIVE_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Procedural model generation canceled."));
        }
    }
    Err(Error::new(
        "Procedural model generation timed out after 10 minutes.",
    ))
}

#[cfg(target_arch = "wasm32")]
pub async fn upload_generated_asset_async(
    session: &Session,
    generation_id: &str,
    universe_id: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<u64> {
    let ctx = GenerationContext {
        universe_id,
        place_id: None,
    };
    let hdrs_owned = gateway_headers(session.user_id(), ctx);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let mut payload = serde_json::Map::new();
    payload.insert("generationId".into(), json!(generation_id));
    if let Some(uid) = universe_id.filter(|&u| u > 0) {
        payload.insert("universeId".into(), json!(uid));
    }
    let body = serde_json::to_vec(&Value::Object(payload))?;
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/asset-upload");
    on_progress("Publishing generated mesh to Roblox assets…");
    let (status, text) = session
        .post_csrf_async(&start_url, "application/json", &body, &hdrs)
        .await?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid asset-upload reply: {e}")))?;
    let upload_id = v
        .get("jobId")
        .or_else(|| v.get("uploadId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("asset-upload reply missing jobId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/asset-upload/{upload_id}");
    for _ in 0..ASSET_UPLOAD_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Asset upload canceled."));
        }
        let (st, poll_text) = web_get_with_headers(session, &poll_url, &hdrs).await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid asset-upload poll JSON: {e}")))?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "completed" {
            let asset_id = pv
                .get("result")
                .and_then(|r| parse_u64_field(r, "assetId"))
                .or_else(|| parse_u64_field(&pv, "assetId"))
                .ok_or_else(|| Error::new("Completed asset-upload missing result.assetId"))?;
            return Ok(asset_id);
        }
        if state == "failed" || state == "canceled" || state == "cancelled" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!("Asset upload {state}: {detail}")));
        }
        on_progress("Publishing generated mesh to Roblox assets…");
        if sleep_interruptible_async(ASSET_UPLOAD_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Asset upload canceled."));
        }
    }
    Err(Error::new("Asset upload timed out."))
}

#[cfg(target_arch = "wasm32")]
pub async fn generate_model_async(
    session: &Session,
    req: &ModelGenRequest,
    publish_to_roblox: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<ModelGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Mesh generation canceled."));
    }
    let hdrs_owned = gateway_headers(session.user_id(), req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting 3D mesh generation job…");
    let (ct, body) = build_model_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/model-generations");
    let (status, text) = session.post_csrf_async(&start_url, &ct, &body, &hdrs).await?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_json: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid model-generations reply: {e}")))?;
    let gen_id = start_json
        .get("modelGenerationId")
        .or_else(|| start_json.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("model-generations reply missing modelGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/model-generations/{gen_id}");
    let mut rbxm_url: Option<String> = None;
    let mut glb_url: Option<String> = None;
    let mut completed = false;
    for attempt in 0..MODEL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Mesh generation canceled."));
        }
        let (st, poll_text) = web_get_with_headers(session, &poll_url, &hdrs).await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let v: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid model-generations poll JSON: {e}")))?;
        let state = v.get("status").and_then(Value::as_str).unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        if state_lower == "completed" {
            let result = v
                .get("result")
                .ok_or_else(|| Error::new("Completed model generation has no result object"))?;
            rbxm_url = result
                .get("modelRbxmUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            glb_url = result
                .get("modelGlbUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            completed = true;
            break;
        }
        if state_lower != "pending" && state_lower != "running" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Model generation failed with status {state}: {detail}"
            )));
        }
        on_progress(&format!(
            "Generating 3D mesh ({state}, {}s)…",
            (attempt + 1) * MODEL_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible_async(MODEL_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Mesh generation canceled."));
        }
    }
    if !completed {
        return Err(Error::new("Mesh generation timed out after 10 minutes."));
    }

    let mut asset_id = None;
    let mut publish_error = None;
    let mut rbxm_bytes = None;
    let mut glb_bytes = None;

    if publish_to_roblox {
        match upload_generated_asset_async(
            session,
            &gen_id,
            req.context.universe_id,
            cancel,
            &mut on_progress,
        )
        .await
        {
            Ok(id) => {
                asset_id = Some(id);
                on_progress(&format!("Downloading published mesh asset {id}…"));
                if let Ok(bytes) = session.download_asset_async(id, None).await {
                    rbxm_bytes = Some(bytes);
                }
            }
            Err(e) => publish_error = Some(e.0),
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = rbxm_url.as_deref() {
            if let Ok(bytes) = web_download_presigned_bytes(url).await {
                rbxm_bytes = Some(bytes);
            }
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = glb_url.as_deref() {
            glb_bytes = Some(web_download_presigned_bytes(url).await?);
        }
    }
    if rbxm_bytes.is_none() && glb_bytes.is_none() {
        return Err(Error::new(
            "Model generation completed, but neither RBXM nor GLB geometry could be downloaded.",
        ));
    }

    Ok(ModelGenOutput {
        generation_id: gen_id,
        asset_id,
        rbxm_bytes,
        glb_bytes,
        publish_error,
    })
}

#[cfg(target_arch = "wasm32")]
pub async fn generate_material_previews_async(
    session: &Session,
    text_prompt: &str,
    samples: u32,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<MaterialPreviewBatch> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Material generation canceled."));
    }
    let hdrs = [("User-Agent", STUDIO_USER_AGENT)];
    let samples = samples.clamp(1, 4);

    on_progress("Submitting PBR material generation…");
    let gen_body = serde_json::to_vec(&json!({
        "textPrompt": text_prompt,
        "samples": samples,
    }))?;
    let gen_url = format!("{MATERIAL_GENERATION_BASE}/v2/generate-material-async");
    let (status, text) = session
        .post_csrf_async(&gen_url, "application/json", &gen_body, &hdrs)
        .await?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid material-generation reply: {e}")))?;
    check_material_v2_error(&start_v, "Material generation")?;
    let op_id = start_v
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("material-generation reply missing operationId"))?
        .to_string();

    let poll_url = format!("{MATERIAL_GENERATION_BASE}/v2/get-generated-material");
    let poll_body = serde_json::to_vec(&json!({ "operationId": op_id }))?;
    let mut preview_samples = Vec::new();
    let mut gen_complete = false;
    for attempt in 0..MATERIAL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Material generation canceled."));
        }
        let (st, poll_text) = session
            .post_csrf_async(&poll_url, "application/json", &poll_body, &hdrs)
            .await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid get-generated-material JSON: {e}")))?;
        check_material_v2_error(&pv, "Material generation")?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "complete" || state == "completed" {
            preview_samples = parse_material_samples(&pv);
            gen_complete = true;
            break;
        }
        if state == "failed" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!("Material generation failed: {detail}")));
        }
        on_progress(&format!(
            "Generating PBR material maps ({}s)…",
            (attempt + 1) * MATERIAL_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible_async(MATERIAL_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Material generation canceled."));
        }
    }
    if !gen_complete || preview_samples.is_empty() {
        return Err(Error::new(
            "Material generation did not produce any material samples.",
        ));
    }
    on_progress("Downloading material preview maps…");
    let mut pbr_previews = Vec::with_capacity(preview_samples.len());
    for s in &preview_samples {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Material generation canceled."));
        }
        let color = match s.color_map_url.as_deref() {
            Some(u) => web_download_presigned_bytes(u).await.ok(),
            None => None,
        };
        let normal = match s.normal_map_url.as_deref() {
            Some(u) => web_download_presigned_bytes(u).await.ok(),
            None => None,
        };
        let metalness = match s.metalness_map_url.as_deref() {
            Some(u) => web_download_presigned_bytes(u).await.ok(),
            None => None,
        };
        let roughness = match s.roughness_map_url.as_deref() {
            Some(u) => web_download_presigned_bytes(u).await.ok(),
            None => None,
        };
        pbr_previews.push(MaterialPreviewMaps {
            color,
            normal,
            metalness,
            roughness,
        });
    }
    let color_previews = pbr_previews.iter().map(|m| m.color.clone()).collect();
    Ok(MaterialPreviewBatch {
        operation_id: op_id,
        prompt: text_prompt.to_string(),
        samples: preview_samples,
        color_previews,
        pbr_previews,
    })
}

#[cfg(target_arch = "wasm32")]
pub async fn upload_material_sample_async(
    session: &Session,
    operation_id: &str,
    sample_index: usize,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<(String, MaterialSample)> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Material upload canceled."));
    }
    let hdrs = [("User-Agent", STUDIO_USER_AGENT)];
    on_progress("Uploading PBR material textures to Roblox…");
    let upload_url = format!("{MATERIAL_GENERATION_BASE}/v2/upload-material-async");
    let upload_body = serde_json::to_vec(&json!({
        "operationId": operation_id,
        "sampleIds": [sample_index],
    }))?;
    let (ust, utext) = session
        .post_csrf_async(&upload_url, "application/json", &upload_body, &hdrs)
        .await?;
    if !(200..300).contains(&ust) {
        let (_, msg) = classify_generation_error(ust, &utext);
        return Err(Error::new(msg));
    }
    let uv: Value = serde_json::from_str(&utext)
        .map_err(|e| Error::new(format!("Invalid upload-material-async reply: {e}")))?;
    check_material_v2_error(&uv, "Material upload")?;
    let upload_op_id = uv
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("upload-material-async reply missing operationId"))?
        .to_string();

    let upload_poll_url = format!("{MATERIAL_GENERATION_BASE}/v2/get-uploaded-material");
    let upload_poll_body = serde_json::to_vec(&json!({ "operationId": upload_op_id }))?;
    for _ in 0..MATERIAL_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Material upload canceled."));
        }
        let (st, ptext) = session
            .post_csrf_async(&upload_poll_url, "application/json", &upload_poll_body, &hdrs)
            .await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &ptext);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&ptext)
            .map_err(|e| Error::new(format!("Invalid get-uploaded-material JSON: {e}")))?;
        check_material_v2_error(&pv, "Material upload")?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending")
            .to_ascii_lowercase();
        if state == "complete" || state == "completed" {
            let uploaded = parse_material_samples(&pv);
            let mat = uploaded
                .into_iter()
                .next()
                .ok_or_else(|| Error::new("Uploaded material reply had no material URLs"))?;
            return Ok((upload_op_id, mat));
        }
        if state == "failed" {
            let detail = extract_error_detail(&ptext);
            return Err(Error::new(format!("Material upload failed: {detail}")));
        }
        on_progress("Uploading PBR material textures to Roblox…");
        if sleep_interruptible_async(MATERIAL_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Material upload canceled."));
        }
    }
    Err(Error::new("Material upload timed out."))
}

#[cfg(target_arch = "wasm32")]
pub async fn generate_material_async(
    session: &Session,
    req: &MaterialGenRequest,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<MaterialGenOutput> {
    let batch = generate_material_previews_async(
        session,
        &req.text_prompt,
        req.samples,
        cancel,
        &mut on_progress,
    )
    .await?;
    let sample_idx = req.upload_sample_index.min(batch.samples.len() - 1);
    let (upload_op_id, mat) = upload_material_sample_async(
        session,
        &batch.operation_id,
        sample_idx,
        cancel,
        &mut on_progress,
    )
    .await?;
    Ok(MaterialGenOutput {
        operation_id: batch.operation_id,
        upload_operation_id: upload_op_id,
        material: mat,
        all_preview_samples: batch.samples,
        preview_color_images: batch.color_previews,
    })
}

#[cfg(target_arch = "wasm32")]
pub async fn generate_texture_async(
    session: &Session,
    req: &TextureGenRequest,
    publish_to_roblox: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> Result<TextureGenOutput> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::new("Texture generation canceled."));
    }
    if req.glb_bytes.is_none() && req.asset_id.is_none() {
        return Err(Error::new(
            "Texture generation requires either exported GLB mesh bytes or a Mesh assetId.",
        ));
    }
    let hdrs_owned = gateway_headers(session.user_id(), req.context);
    let hdrs: Vec<(&str, &str)> = hdrs_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    on_progress("Submitting 3D mesh texture generation job…");
    let (ct, body) = build_texture_request_body(req);
    let start_url = format!("{CUBE_GENERATION_BASE}/api/v1/texture-generations");
    let (status, text) = session.post_csrf_async(&start_url, &ct, &body, &hdrs).await?;
    if !(200..300).contains(&status) {
        let (_, msg) = classify_generation_error(status, &text);
        return Err(Error::new(msg));
    }
    let start_v: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new(format!("Invalid texture-generations reply: {e}")))?;
    let gen_id = start_v
        .get("textureGenerationId")
        .or_else(|| start_v.get("jobId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("texture-generations reply missing textureGenerationId"))?
        .to_string();

    let poll_url = format!("{CUBE_GENERATION_BASE}/api/v1/texture-generations/{gen_id}");
    let mut completed_result: Option<Value> = None;
    for attempt in 0..TEXTURE_MAX_POLLS {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::new("Texture generation canceled."));
        }
        let (st, poll_text) = web_get_with_headers(session, &poll_url, &hdrs).await?;
        if !(200..300).contains(&st) {
            let (_, msg) = classify_generation_error(st, &poll_text);
            return Err(Error::new(msg));
        }
        let pv: Value = serde_json::from_str(&poll_text)
            .map_err(|e| Error::new(format!("Invalid texture-generations poll JSON: {e}")))?;
        let state = pv
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Pending");
        let state_lower = state.to_ascii_lowercase();
        if state_lower == "completed" {
            completed_result = pv.get("result").cloned().or(Some(pv));
            break;
        }
        if state_lower != "pending" && state_lower != "running" {
            let detail = extract_error_detail(&poll_text);
            return Err(Error::new(format!(
                "Texture generation failed with status {state}: {detail}"
            )));
        }
        on_progress(&format!(
            "Generating mesh texture ({state}, {}s)…",
            (attempt + 1) * TEXTURE_POLL_INTERVAL.as_secs() as usize
        ));
        if sleep_interruptible_async(TEXTURE_POLL_INTERVAL, cancel).await {
            return Err(Error::new("Texture generation canceled."));
        }
    }
    let result = completed_result.ok_or_else(|| Error::new("Texture generation timed out."))?;
    let pick_str = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            result
                .get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
    };
    let rbxm_url = pick_str(&["modelRbxmUrl", "rbxmUrl"]);
    let glb_url = pick_str(&["modelGlbUrl", "glbUrl", "texturedGlbUrl"]);
    let color_map_url = pick_str(&["colorMapUrl", "albedoMapUrl", "diffuseMapUrl", "textureUrl"]);
    let normal_map_url = pick_str(&["normalMapUrl"]);
    let roughness_map_url = pick_str(&["roughnessMapUrl"]);
    let metalness_map_url = pick_str(&["metalnessMapUrl", "metallicMapUrl"]);

    let mut asset_id = parse_u64_field(&result, "assetId");
    let mut publish_error = None;
    let mut rbxm_bytes = None;
    let mut glb_bytes = None;

    if publish_to_roblox && asset_id.is_none() {
        match upload_generated_asset_async(
            session,
            &gen_id,
            req.context.universe_id,
            cancel,
            &mut on_progress,
        )
        .await
        {
            Ok(aid) => asset_id = Some(aid),
            Err(e) => publish_error = Some(e.0),
        }
    }
    if let Some(aid) = asset_id {
        if let Ok(bytes) = session.download_asset_async(aid, None).await {
            rbxm_bytes = Some(bytes);
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = rbxm_url.as_deref() {
            if let Ok(bytes) = web_download_presigned_bytes(url).await {
                rbxm_bytes = Some(bytes);
            }
        }
    }
    if rbxm_bytes.is_none() {
        if let Some(url) = glb_url.as_deref() {
            if let Ok(bytes) = web_download_presigned_bytes(url).await {
                glb_bytes = Some(bytes);
            }
        }
    }

    Ok(TextureGenOutput {
        generation_id: gen_id,
        asset_id,
        rbxm_bytes,
        glb_bytes,
        color_map_url,
        normal_map_url,
        roughness_map_url,
        metalness_map_url,
        publish_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_multipart_contains_repeated_schema_fields() {
        let req = PrimitiveGenRequest {
            text_prompt: "medieval watchtower".into(),
            image: Some(ImageInput {
                mime_type: "image/png".into(),
                bytes: vec![0x89, b'P', b'N', b'G'],
            }),
            schema_definition: vec!["base".into(), "roof".into(), "stairs".into()],
            suggested_size: Some(SuggestedSize {
                x: 10.0,
                y: 24.0,
                z: 10.0,
            }),
            max_part_count: Some(5),
            context: GenerationContext::default(),
        };
        let (ct, body) = build_primitive_request_body(&req);
        assert!(ct.starts_with("multipart/form-data; boundary="));
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"TextPrompt\"\r\n\r\nmedieval watchtower\r\n"));
        assert!(text.contains("name=\"schemaDefinition\"\r\n\r\nbase\r\n"));
        assert!(text.contains("name=\"schemaDefinition\"\r\n\r\nroof\r\n"));
        assert!(text.contains("name=\"schemaDefinition\"\r\n\r\nstairs\r\n"));
        assert!(text.contains("name=\"Image\"; filename=\"image.png\"\r\nContent-Type: image/png"));
        assert!(text.contains("name=\"maxPartCount\"\r\n\r\n5\r\n"));
    }

    #[test]
    fn model_request_uses_json_without_image_and_multipart_with_image() {
        let text_only = ModelGenRequest {
            text_prompt: "weathered stone well".into(),
            style_hint: None,
            predefined_schema: Some("Body1".into()),
            schema_definition: vec![],
            suggested_size: Some(SuggestedSize {
                x: 4.0,
                y: 4.0,
                z: 4.0,
            }),
            max_triangle_count: Some(50_000),
            should_generate_texture: true,
            image: None,
            context: GenerationContext::default(),
        };
        let (ct, body) = build_model_request_body(&text_only);
        assert_eq!(ct, "application/json");
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["input"]["textPrompt"], "weathered stone well");
        assert_eq!(parsed["input"]["predefinedSchema"], "Body1");
        assert_eq!(parsed["options"]["maxTriangleCount"], 20_000);
        assert_eq!(parsed["options"]["shouldGenerateTexture"], true);

        let with_img = ModelGenRequest {
            image: Some(ImageInput {
                mime_type: "image/jpeg".into(),
                bytes: vec![0xFF, 0xD8, 0xFF],
            }),
            ..text_only
        };
        let (ct2, body2) = build_model_request_body(&with_img);
        assert!(ct2.starts_with("multipart/form-data; boundary="));
        let s2 = String::from_utf8_lossy(&body2);
        assert!(s2.contains("name=\"image\"; filename=\"image.jpg\"\r\nContent-Type: image/jpeg"));
    }

    #[test]
    fn classifies_generation_errors() {
        let (k, _) = classify_generation_error(429, r#"{"message":"rate limited"}"#);
        assert_eq!(k, GenerationErrorKind::TooManyRequests);

        let (k, _) = classify_generation_error(400, r#"{"developerMessage":"Prompt moderated"}"#);
        assert_eq!(k, GenerationErrorKind::ModerationFailed);

        let (k, _) = classify_generation_error(
            400,
            r#"{"message":"Either text prompt or image is required"}"#,
        );
        assert_eq!(k, GenerationErrorKind::EmptyPrompt);

        let (k, _) = classify_generation_error(
            400,
            r#"{"error":{"errorCode":"QuotaExceeded","message":"No budget"}}"#,
        );
        assert_eq!(k, GenerationErrorKind::QuotaExceeded);
    }

    #[test]
    fn parses_material_samples_response() {
        let v = json!({
            "operationId": "op-1",
            "status": "Complete",
            "materials": [{
                "colorMapUrl": "rbxassetid://111",
                "normalMapUrl": "rbxassetid://222",
                "metalnessMapUrl": "rbxassetid://333",
                "roughnessMapUrl": "rbxassetid://444"
            }]
        });
        let samples = parse_material_samples(&v);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].color_map_url.as_deref(), Some("rbxassetid://111"));
        assert_eq!(samples[0].roughness_map_url.as_deref(), Some("rbxassetid://444"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "live Roblox generation quota probe"]
    fn probe_live_generation_quota() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        let q = fetch_generation_quota(&session).expect("fetch_generation_quota failed");
        println!("3D Generation quota (product=1): {q:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "live Roblox Material Generation probe"]
    fn probe_live_material_gen() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        let cancel = AtomicBool::new(false);
        let out = generate_material(
            &session,
            &MaterialGenRequest {
                text_prompt: "mossy weathered cobblestone".into(),
                samples: 4,
                upload_sample_index: 0,
            },
            &cancel,
            |msg| println!("[mat] {msg}"),
        )
        .expect("generate_material failed");
        println!("Uploaded material: {out:?}");
        assert!(out.material.color_map_url.is_some());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "live Roblox Primitive Generation probe"]
    fn probe_live_primitive_gen() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        let cancel = AtomicBool::new(false);
        let out = generate_primitive(
            &session,
            &PrimitiveGenRequest {
                text_prompt: "simple wooden crate with iron corners".into(),
                image: None,
                schema_definition: vec![],
                suggested_size: None,
                max_part_count: None,
                context: GenerationContext::default(),
            },
            &cancel,
            |msg| println!("[prim] {msg}"),
        )
        .expect("generate_primitive failed");
        println!(
            "Generated primitive id={} script_len={} deps={}",
            out.generation_id,
            out.script_source.len(),
            out.dependencies.len()
        );
        assert!(!out.script_source.is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "live Roblox Model (Cube 3D) Generation probe"]
    fn probe_live_model_gen() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        let cancel = AtomicBool::new(false);
        let out = generate_model(
            &session,
            &ModelGenRequest {
                text_prompt: "small wooden barrel".into(),
                style_hint: None,
                predefined_schema: Some("Body1".into()),
                schema_definition: vec![],
                suggested_size: None,
                max_triangle_count: Some(5000),
                should_generate_texture: true,
                image: None,
                context: GenerationContext::default(),
            },
            true,
            &cancel,
            |msg| println!("[mesh] {msg}"),
        )
        .expect("generate_model failed");
        println!(
            "Generated mesh id={} asset_id={:?} rbxm={:?} glb={:?} pub_err={:?}",
            out.generation_id,
            out.asset_id,
            out.rbxm_bytes.as_ref().map(Vec::len),
            out.glb_bytes.as_ref().map(Vec::len),
            out.publish_error
        );
        assert!(out.rbxm_bytes.is_some() || out.glb_bytes.is_some());
    }
}
