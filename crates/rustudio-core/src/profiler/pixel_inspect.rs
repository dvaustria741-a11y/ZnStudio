//! Shared data types and global request/result mailbox for the Pixel Path
//! Inspector (profiler UI, viewport/player, renderer, and MCP).
//!
//! Kept in `rustudio-core` so `rustudio-render`, `rustudio-engine`,
//! `rustudio-profiler-ui`, `rustudio-player`, and the Studio app share the
//! exact same schema without introducing crate dependency cycles.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use rbx_dom_weak::types::Ref;
use serde::{Deserialize, Serialize};

/// Colour space of a pass tap's `before_rgba` / `after_rgba` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    /// Linear HDR radiance decoded from `SCENE_FORMAT` (`Rgb10a2Unorm` sqrt
    /// encoded) or `Rgba16Float` PostFx intermediates.
    HdrLinear,
    /// Display-referred 0..1 sRGB (`Rgba8Unorm` `target.display` or egui).
    Srgb8,
}

/// One pass boundary along the pixel's path through the renderer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PassTap {
    pub id: String,
    pub label: String,
    /// Matching `gpu_timing` pass label (e.g. `"gpu: ssao"`), used to link
    /// this tap to the GPU tab's timing table.
    pub gpu_pass_key: Option<String>,
    pub ran: bool,
    pub changed: bool,
    pub space: ColorSpace,
    pub before_rgba: Option<[f32; 4]>,
    pub after_rgba: Option<[f32; 4]>,
    pub delta: f32,
    pub notes: String,
}

/// One fragment shader invocation captured by the WGSL `@group(3)` pixel probe.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShaderFragmentSample {
    pub stage: String,
    pub flags: Vec<String>,
    pub depth: f32,
    pub albedo: [f32; 3],
    pub normal: [f32; 3],
    pub roughness: f32,
    pub metallic_f0: f32,
    pub alpha: f32,
    pub ambient: [f32; 3],
    pub outdoor_sky: [f32; 3],
    pub env_diffuse: [f32; 3],
    pub env_specular: [f32; 3],
    pub sun_diffuse: [f32; 3],
    pub sun_specular: [f32; 3],
    pub shadow_factor: f32,
    pub skylight: f32,
    pub lightgrid_sun: f32,
    pub local_diffuse: [f32; 3],
    pub local_specular: [f32; 3],
    pub fog_factor: f32,
    pub output_linear: [f32; 3],
}

/// Aggregated WGSL shader-internal probe output at the clicked texel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShaderProbeReport {
    pub overdraw_count: u32,
    pub fragments: Vec<ShaderFragmentSample>,
}

/// One 3D object/surface intersected by the pixel's camera ray.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorldHit {
    pub distance: f32,
    pub world_pos: [f32; 3],
    pub normal: [f32; 3],
    /// DOM `Ref` for click-to-select in Explorer (omitted from JSON; see `path`).
    #[serde(skip)]
    pub instance_ref: Option<Ref>,
    pub path: String,
    pub class_name: String,
    pub material: String,
    pub color: [u8; 3],
    pub transparency: f32,
    pub reflectance: f32,
    pub render_path: String,
    pub assets: Vec<String>,
    pub occluded_by_opaque: bool,
}

/// One local light whose spatial cluster / reach covers the inspected world hit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalLightHit {
    #[serde(skip)]
    pub instance_ref: Option<Ref>,
    pub path: String,
    pub kind: String,
    pub distance: f32,
    pub range: f32,
    pub brightness: f32,
    pub color: [f32; 3],
    pub shadow_mode: String,
}

/// CPU-side lighting, shadow, GI, and PostFx attribution at the primary hit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LightingAttribution {
    pub world_pos: [f32; 3],
    pub sun_cascade: Option<u8>,
    pub sun_irradiance: f32,
    pub sun_shadows_enabled: bool,
    pub lightgrid_skylight: Option<f32>,
    pub lightgrid_sun: Option<f32>,
    pub env_diffuse_scale: f32,
    pub env_specular_scale: f32,
    pub env_probe_blend: f32,
    pub fog_enabled: bool,
    pub atmosphere_density: f32,
    pub local_lights: Vec<LocalLightHit>,
    pub active_postfx: Vec<String>,
}

/// One 2D/3D GUI layer covering the clicked viewport point.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuiLayerHit {
    #[serde(skip)]
    pub instance_ref: Option<Ref>,
    pub path: String,
    pub class_name: String,
    pub layer: String,
    pub z_index: i32,
    pub painted: bool,
    pub blocks_input: bool,
    pub bg_transparency: f32,
    pub occluded: bool,
    pub bounds: [f32; 4],
}

/// Full Pixel Path Inspector capture result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PixelInspectResult {
    pub seq: u64,
    /// Pointer coordinates in viewport-local logical points `(x - rect.min.x, y - rect.min.y)`.
    pub viewport_pos: [f32; 2],
    /// `[min.x, min.y, width, height]` of the viewport rect in logical points.
    pub viewport_rect: [f32; 4],
    /// Normalized `[0..1, 0..1]` UV within the viewport.
    pub uv: [f32; 2],
    /// Integer texel coordinate inside `target.display` / `target.hdr`.
    pub texel: [u32; 2],
    /// Pixel dimensions of `target.display` / `target.hdr`.
    pub display_size: [u32; 2],
    pub backend: String,
    pub binding_tier: String,
    pub msaa_samples: u32,
    pub lighting_style: String,
    pub tonemap: String,
    pub exposure: f32,
    pub final_srgb: [u8; 4],
    pub final_hdr: Option<[f32; 4]>,
    /// Side length `N` of the square RGBA8 loupe patch (`N * N * 4` bytes).
    pub loupe_size: u32,
    /// `loupe_size × loupe_size` RGBA8 sRGB pixels from `target.display` centered at `texel`.
    #[serde(skip)]
    pub loupe_rgba: Vec<u8>,
    pub passes: Vec<PassTap>,
    pub shader_probe: Option<ShaderProbeReport>,
    pub shader_probe_note: Option<String>,
    pub world_hits: Vec<WorldHit>,
    pub lighting: Option<LightingAttribution>,
    pub gui_layers: Vec<GuiLayerHit>,
    /// Concise summary of every active code/render path that produced this pixel.
    pub active_paths: Vec<String>,
}

/// A programmatic capture request (used by "Re-sample" and the MCP tool).
#[derive(Clone, Debug)]
pub struct PixelPickRequest {
    /// Normalized `[0..1, 0..1]` UV inside the viewport.
    pub uv: [f32; 2],
    /// Whether to run the WGSL `@group(3)` shader-internal probe if supported.
    pub include_shader_probe: bool,
}

static ARMED: AtomicBool = AtomicBool::new(false);
static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(false);
static LOUPE_HOVERED: AtomicBool = AtomicBool::new(false);
static FREEZE_FRAME: AtomicBool = AtomicBool::new(false);
static INCLUDE_SHADER_PROBE: AtomicBool = AtomicBool::new(true);
static PENDING: AtomicBool = AtomicBool::new(false);
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
static MIN_VALID_SEQ: AtomicU64 = AtomicU64::new(0);

struct Mailbox {
    pick_req: Option<PixelPickRequest>,
    latest: Option<PixelInspectResult>,
    select_instance: Option<Ref>,
}

static MAILBOX: LazyLock<Mutex<Mailbox>> = LazyLock::new(|| {
    Mutex::new(Mailbox {
        pick_req: None,
        latest: None,
        select_instance: None,
    })
});

pub fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

pub fn set_armed(on: bool) {
    ARMED.store(on, Ordering::Relaxed);
    OVERLAY_VISIBLE.store(on, Ordering::Relaxed);
}

/// Whether the picked-pixel target reticle should be drawn on the 3D viewport.
/// Shown while picking (`armed`), or briefly while hovering the 9×9 loupe.
pub fn show_reticle() -> bool {
    ARMED.load(Ordering::Relaxed)
        || OVERLAY_VISIBLE.load(Ordering::Relaxed)
        || LOUPE_HOVERED.load(Ordering::Relaxed)
}

pub fn set_overlay_visible(on: bool) {
    OVERLAY_VISIBLE.store(on, Ordering::Relaxed);
}

pub fn loupe_hovered() -> bool {
    LOUPE_HOVERED.load(Ordering::Relaxed)
}

pub fn set_loupe_hovered(on: bool) {
    LOUPE_HOVERED.store(on, Ordering::Relaxed);
}

pub fn freeze_frame() -> bool {
    FREEZE_FRAME.load(Ordering::Relaxed)
}

pub fn set_freeze_frame(on: bool) {
    FREEZE_FRAME.store(on, Ordering::Relaxed);
}

pub fn include_shader_probe() -> bool {
    INCLUDE_SHADER_PROBE.load(Ordering::Relaxed)
}

pub fn set_include_shader_probe(on: bool) {
    INCLUDE_SHADER_PROBE.store(on, Ordering::Relaxed);
}

pub fn is_pending() -> bool {
    PENDING.load(Ordering::Relaxed)
}

pub fn set_pending(on: bool) {
    PENDING.store(on, Ordering::Relaxed);
}

pub fn next_seq() -> u64 {
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub fn request_pick(req: PixelPickRequest) {
    PENDING.store(true, Ordering::Relaxed);
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.pick_req = Some(req);
}

pub fn take_pick_request() -> Option<PixelPickRequest> {
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.pick_req.take()
}

pub fn publish_result(res: PixelInspectResult) {
    PENDING.store(false, Ordering::Relaxed);
    if res.seq < MIN_VALID_SEQ.load(Ordering::Relaxed) {
        return;
    }
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.latest = Some(res);
}

pub fn latest_result() -> Option<PixelInspectResult> {
    let g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.latest.clone()
}

pub fn with_latest_result<R>(f: impl FnOnce(Option<&PixelInspectResult>) -> R) -> R {
    let g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    f(g.latest.as_ref())
}

pub fn clear_result() {
    MIN_VALID_SEQ.store(NEXT_SEQ.load(Ordering::Relaxed), Ordering::Relaxed);
    PENDING.store(false, Ordering::Relaxed);
    OVERLAY_VISIBLE.store(false, Ordering::Relaxed);
    LOUPE_HOVERED.store(false, Ordering::Relaxed);
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.pick_req = None;
    g.latest = None;
}

pub fn request_select_instance(r: Ref) {
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.select_instance = Some(r);
}

pub fn take_select_instance() -> Option<Ref> {
    let mut g = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    g.select_instance.take()
}

/// Formats an instance's dot-separated hierarchy path (e.g. `Workspace.Map.Wall`).
pub fn instance_path(doc: &crate::doc::Document, r: Ref) -> String {
    let mut parts = Vec::new();
    let mut cur = r;
    let root = doc.dom.root_ref();
    let mut guard = 0usize;
    while cur.is_some() && cur != root && guard < 64 {
        guard += 1;
        let Some(inst) = doc.dom.get_by_ref(cur) else {
            break;
        };
        parts.push(inst.name.as_str());
        cur = inst.parent();
    }
    if parts.is_empty() {
        return doc
            .dom
            .get_by_ref(r)
            .map_or_else(|| "<missing>".to_string(), |i| i.name.clone());
    }
    parts.reverse();
    parts.join(".")
}

/// Convert a linear RGB triple to display sRGB `[u8; 3]` for UI swatches.
pub fn linear_to_srgb_u8(c: [f32; 3]) -> [u8; 3] {
    fn ch(x: f32) -> u8 {
        let x = x.clamp(0.0, 1.0);
        let s = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }
    [ch(c[0]), ch(c[1]), ch(c[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_roundtrip() {
        clear_result();
        assert!(!is_pending());
        request_pick(PixelPickRequest {
            uv: [0.5, 0.25],
            include_shader_probe: true,
        });
        assert!(is_pending());
        let req = take_pick_request().expect("pick request");
        assert_eq!(req.uv, [0.5, 0.25]);
        assert!(take_pick_request().is_none());

        let seq = next_seq();
        publish_result(PixelInspectResult {
            seq,
            viewport_pos: [100.0, 50.0],
            viewport_rect: [0.0, 0.0, 200.0, 200.0],
            uv: [0.5, 0.25],
            texel: [100, 50],
            display_size: [200, 200],
            backend: "Vulkan".into(),
            binding_tier: "Full".into(),
            msaa_samples: 4,
            lighting_style: "Realistic".into(),
            tonemap: "ACES".into(),
            exposure: 1.0,
            final_srgb: [128, 64, 32, 255],
            final_hdr: Some([0.21, 0.05, 0.015, 1.0]),
            loupe_size: 0,
            loupe_rgba: Vec::new(),
            passes: Vec::new(),
            shader_probe: None,
            shader_probe_note: None,
            world_hits: Vec::new(),
            lighting: None,
            gui_layers: Vec::new(),
            active_paths: vec!["3D: Opaque".into()],
        });
        assert!(!is_pending());
        let got = latest_result().expect("latest");
        assert_eq!(got.seq, seq);
        assert_eq!(got.final_srgb, [128, 64, 32, 255]);
        let json = serde_json::to_string(&got).expect("serialize");
        assert!(json.contains("\"Vulkan\""));

        // Clearing discards stale in-flight captures and hides the viewport reticle.
        set_armed(true);
        assert!(show_reticle());
        set_armed(false);
        assert!(!show_reticle());
        let stale_seq = next_seq();
        clear_result();
        assert!(!show_reticle());
        publish_result(PixelInspectResult { seq: stale_seq, ..got });
        assert!(latest_result().is_none());
    }
}
