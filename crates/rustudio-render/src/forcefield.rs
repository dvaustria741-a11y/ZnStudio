//! `ForceField` instance visual (animated spawn-protection energy bubble).
//!
//! Draws a layered translucent energy shield around each visible `ForceField`
//! instance inside `Workspace`:
//! - Outer spherical Fresnel shell: soft glowing cyan-blue rim with gentle
//!   breathing oscillation, animated energy ripples, and smooth depth fade
//!   where the sphere meets scene geometry.
//! - Inner swirling horizontal energy vortex rings: rotating translucent bands
//!   with luminous cyan-white streaks and subtle warm-magenta highlights.
//! - Rising 4-point star sparkles: camera-aligned glowing starbursts drifting
//!   upward around the shielded object.
//!
//! Distinct from `Enum.Material.ForceField` on a `BasePart`: this pass renders
//! `ForceField` class instances (`Visible` defaults to `true`; when `Visible`
//! is `false`, nothing draws).

use std::sync::atomic::{AtomicU8, Ordering};

use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;
use glam::{Mat4, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::doc::{self, Document};

use crate::scene::{vec3_of, xform_of};

/// Selects which visual renderer draws visible `ForceField` instances.
///
/// - [`ForceFieldStyle::Studio`] (default): authentic Roblox Studio particle-emitter
///   `ForceField` (`effects.rs` using `forcefield_glow_main.dds` and `forcefield_vortex_main.dds`).
/// - [`ForceFieldStyle::Enhanced`]: opt-in procedural Fresnel glass bubble + vortex
///   ribbons + star sparkles (`ForceFieldPass`), enabled by the optional
///   "Enhanced ForceField" addon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ForceFieldStyle {
    #[default]
    Studio = 0,
    Enhanced = 1,
}

static FORCEFIELD_STYLE: AtomicU8 = AtomicU8::new(ForceFieldStyle::Studio as u8);

/// Returns the active `ForceField` visual style (lock-free, Desktop + Web).
#[inline]
pub fn style() -> ForceFieldStyle {
    match FORCEFIELD_STYLE.load(Ordering::Relaxed) {
        1 => ForceFieldStyle::Enhanced,
        _ => ForceFieldStyle::Studio,
    }
}

/// Switches the active `ForceField` visual style immediately.
#[inline]
pub fn set_style(s: ForceFieldStyle) {
    FORCEFIELD_STYLE.store(s as u8, Ordering::Relaxed);
}

/// Default shield radius in studs for a standard R6/R15 character rig,
/// measured from the visible bubble silhouette around a 5-stud character.
pub const DEFAULT_CHARACTER_RADIUS: f32 = 4.2;

/// Minimum shield radius in studs for a standalone `BasePart`.
pub const MIN_PART_RADIUS: f32 = 2.2;

/// Minimum shield radius in studs for a generic (non-character) `Model`.
pub const MIN_MODEL_RADIUS: f32 = 2.5;

/// Padding added outside a bounding sphere so the energy shell wraps cleanly.
pub const BOUNDS_PADDING: f32 = 0.85;

/// Maximum simultaneous `ForceField` bubbles drawn in a single frame.
pub const MAX_FORCEFIELDS: usize = 64;

/// Sphere mesh tessellation for the outer translucent shell.
const SHELL_LON_SEGS: u32 = 36;
const SHELL_LAT_SEGS: u32 = 20;

/// Annular ribbon tessellation for the inner swirling vortex rings.
const VORTEX_RADIAL_SEGS: u32 = 48;

/// Number of rising 4-point star sparkles per `ForceField` bubble.
const SPARKLES_PER_FIELD: u32 = 18;

/// One visible `ForceField` instance resolved to world-space sphere bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForceFieldDraw {
    pub center: Vec3,
    pub radius: f32,
    /// Per-instance animation phase offset (radians) so multiple bubbles do not
    /// pulse in lockstep.
    pub phase: f32,
}

/// Computes the world-space `(center, radius)` of a `ForceField` parented to
/// `parent` (`Model` or `BasePart`), or `None` when the parent has no drawable
/// geometry.
pub fn forcefield_bounds(d: &Document, parent: Ref) -> Option<(Vec3, f32)> {
    let class = d.class_of(parent)?;
    if doc::is_a(&class, "BasePart") {
        let xf = xform_of(d, parent)?;
        let size = vec3_of(d.prop(parent, "Size")).unwrap_or(Vec3::ONE).abs();
        let radius = (size.length() * 0.5 + BOUNDS_PADDING).max(MIN_PART_RADIUS);
        return Some((xf.pos, radius));
    }
    if class != "Model" {
        return None;
    }

    // Character models anchor the bubble on Torso (R6), then UpperTorso (R15),
    // then HumanoidRootPart. Check direct BasePart children in priority order.
    let children = d.dom.get_by_ref(parent)?.children();
    let find_anchor = |target: &str| -> Option<Vec3> {
        for &c in children {
            let inst = d.dom.get_by_ref(c)?;
            if inst.name == target && doc::is_a(&inst.class, "BasePart") {
                if let Some(xf) = xform_of(d, c) {
                    return Some(xf.pos);
                }
            }
        }
        None
    };
    let char_anchor = find_anchor("Torso")
        .or_else(|| find_anchor("UpperTorso"))
        .or_else(|| find_anchor("HumanoidRootPart"));

    // Compute world-space AABB across descendant BaseParts to size the bubble.
    let mut min_pt = Vec3::splat(f32::INFINITY);
    let mut max_pt = Vec3::splat(f32::NEG_INFINITY);
    let mut any_part = false;
    for desc in d.dom.descendants_of(parent) {
        if !doc::is_a(&desc.class, "BasePart") {
            continue;
        }
        let Some(xf) = xform_of(d, desc.referent()) else { continue };
        let half = vec3_of(d.prop(desc.referent(), "Size")).unwrap_or(Vec3::ONE).abs() * 0.5;
        let rx = xf.rot.x_axis.abs();
        let ry = xf.rot.y_axis.abs();
        let rz = xf.rot.z_axis.abs();
        let world_half = Vec3::new(
            rx.x * half.x + ry.x * half.y + rz.x * half.z,
            rx.y * half.x + ry.y * half.y + rz.y * half.z,
            rx.z * half.x + ry.z * half.y + rz.z * half.z,
        );
        min_pt = min_pt.min(xf.pos - world_half);
        max_pt = max_pt.max(xf.pos + world_half);
        any_part = true;
    }

    if let Some(anchor) = char_anchor {
        let radius = if any_part {
            let extent = (max_pt - min_pt).max(Vec3::ZERO);
            let max_axis = extent.max_element();
            if max_axis <= 7.0 {
                DEFAULT_CHARACTER_RADIUS
            } else {
                // Scale smoothly for oversized rigs while preserving standard size.
                DEFAULT_CHARACTER_RADIUS.max(extent.length() * 0.5 + BOUNDS_PADDING)
            }
        } else {
            DEFAULT_CHARACTER_RADIUS
        };
        return Some((anchor, radius));
    }

    if !any_part {
        return None;
    }
    let center = (min_pt + max_pt) * 0.5;
    let half_diag = (max_pt - min_pt).length() * 0.5;
    let radius = (half_diag + BOUNDS_PADDING).max(MIN_MODEL_RADIUS);
    Some((center, radius))
}

/// Deterministic phase angle in `[0, TAU)` derived from an instance `Ref`.
fn phase_for(r: Ref) -> f32 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    r.hash(&mut h);
    let bits = h.finish();
    ((bits & 0xFFFF) as f32 / 65536.0) * std::f32::consts::TAU
}

/// Collects all visible `ForceField` draws from `refs` inside `Workspace`.
///
/// - `ForceField.Visible` defaults to `true`; `Visible = false` suppresses drawing.
/// - Instances outside `Workspace` or parented to non-drawable parents are skipped.
pub fn collect_forcefields(d: &Document, refs: &[Ref]) -> Vec<ForceFieldDraw> {
    let Some(ws) = d.workspace() else { return Vec::new() };
    let mut out = Vec::new();
    for &ff in refs {
        if !d.exists(ff) {
            continue;
        }
        if d.class_of(ff).as_deref() != Some("ForceField") {
            continue;
        }
        if !d.is_ancestor(ws, ff) {
            continue;
        }
        if matches!(d.prop(ff, "Visible"), Some(Variant::Bool(false))) {
            continue;
        }
        let Some(parent) = d.dom.get_by_ref(ff).map(|i| i.parent()) else {
            continue;
        };
        if parent.is_none() || parent == ws {
            continue;
        }
        let Some((center, radius)) = forcefield_bounds(d, parent) else {
            continue;
        };
        if !center.is_finite() || !radius.is_finite() || radius <= 0.0 {
            continue;
        }
        out.push(ForceFieldDraw { center, radius, phase: phase_for(ff) });
        if out.len() >= MAX_FORCEFIELDS {
            break;
        }
    }
    out
}

// ----------------------------------------------------------------- GPU pass

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShellVertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct VortexVertex {
    pos: [f32; 3],
    /// x: radial fraction 0..1 (inner to outer), y: ring index 0..2, z: azimuth radians.
    ring: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ForceFieldInst {
    /// xyz: world center, w: radius (studs).
    center_radius: [f32; 4],
    /// x: per-instance phase (radians), yzw: reserved.
    phase_pad: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    view_proj: [[f32; 4]; 4],
    /// xyz: camera world position, w: animation time (seconds).
    cam_time: [f32; 4],
    /// xyz: camera right unit vector, w: near clip distance (studs).
    cam_right_near: [f32; 4],
    /// xyz: camera up unit vector, w: reserved.
    cam_up: [f32; 4],
}

struct GpuMesh {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    indices: u32,
}

fn build_shell_mesh() -> (Vec<ShellVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    for lat in 0..=SHELL_LAT_SEGS {
        let theta = (lat as f32 / SHELL_LAT_SEGS as f32) * std::f32::consts::PI;
        let sin_t = theta.sin();
        let cos_t = theta.cos();
        for lon in 0..=SHELL_LON_SEGS {
            let phi = (lon as f32 / SHELL_LON_SEGS as f32) * std::f32::consts::TAU;
            let n = [sin_t * phi.cos(), cos_t, sin_t * phi.sin()];
            verts.push(ShellVertex { pos: n, normal: n });
        }
    }
    let stride = SHELL_LON_SEGS + 1;
    for lat in 0..SHELL_LAT_SEGS {
        for lon in 0..SHELL_LON_SEGS {
            let a = lat * stride + lon;
            let b = a + 1;
            let c = a + stride;
            let d = c + 1;
            idxs.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    (verts, idxs)
}

/// Three slightly tilted concentric annular ribbons inside the sphere for the
/// swirling energy vortex bands.
fn build_vortex_mesh() -> (Vec<VortexVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    // (y_offset, inner_r, outer_r, tilt_x_rad, tilt_z_rad)
    let rings: [(f32, f32, f32, f32, f32); 3] = [
        (-0.24, 0.36, 0.84, 0.08, -0.06),
        (-0.04, 0.42, 0.88, -0.07, 0.09),
        (0.16, 0.34, 0.78, 0.06, 0.07),
    ];
    for (ring_i, &(y_off, r_in, r_out, tx, tz)) in rings.iter().enumerate() {
        let base = verts.len() as u32;
        let rot = glam::Mat3::from_euler(glam::EulerRot::XYZ, tx, 0.0, tz);
        for seg in 0..=VORTEX_RADIAL_SEGS {
            let phi = (seg as f32 / VORTEX_RADIAL_SEGS as f32) * std::f32::consts::TAU;
            let (s, c) = phi.sin_cos();
            let p_in = rot * Vec3::new(c * r_in, 0.0, s * r_in) + Vec3::Y * y_off;
            let p_out = rot * Vec3::new(c * r_out, 0.0, s * r_out) + Vec3::Y * y_off;
            verts.push(VortexVertex { pos: p_in.to_array(), ring: [0.0, ring_i as f32, phi] });
            verts.push(VortexVertex { pos: p_out.to_array(), ring: [1.0, ring_i as f32, phi] });
        }
        for seg in 0..VORTEX_RADIAL_SEGS {
            let i = base + seg * 2;
            idxs.extend_from_slice(&[i, i + 1, i + 2, i + 1, i + 3, i + 2]);
        }
    }
    (verts, idxs)
}

fn upload_mesh<V: Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    verts: &[V],
    idxs: &[u32],
) -> GpuMesh {
    let vb = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of_val(verts) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vb, 0, bytemuck::cast_slice(verts));
    let ib = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of_val(idxs) as u64,
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&ib, 0, bytemuck::cast_slice(idxs));
    GpuMesh { vb, ib, indices: idxs.len() as u32 }
}

const DEPTH_MSAA: &str = r#"
@group(0) @binding(1) var depth_tex: texture_depth_multisampled_2d;
fn sample_depth(px: vec2<i32>) -> f32 {
    return textureLoad(depth_tex, px, 0);
}
"#;

const DEPTH_SINGLE: &str = r#"
@group(0) @binding(1) var depth_tex: texture_depth_2d;
fn sample_depth(px: vec2<i32>) -> f32 {
    return textureLoad(depth_tex, px, 0);
}
"#;

const SHADER_BODY: &str = r#"
struct Params {
    view_proj: mat4x4<f32>,
    cam_time: vec4<f32>,
    cam_right_near: vec4<f32>,
    cam_up: vec4<f32>,
};
@group(0) @binding(0) var<uniform> p: Params;

// Reverse-Z soft intersection fade against opaque scene depth (near / z_ndc).
// Returns 0 when occluded behind opaque geometry, smoothly fading from 0 to 1
// over `fade_studs` in front of scene surfaces.
fn scene_depth_fade(clip: vec4<f32>, fade_studs: f32) -> f32 {
    let px = vec2<i32>(clip.xy);
    let scene_d = sample_depth(px);
    if clip.z < scene_d {
        return 0.0;
    }
    if scene_d <= 1e-6 {
        return 1.0;
    }
    let near = max(p.cam_right_near.w, 1e-4);
    let z_frag = near / max(clip.z, 1e-6);
    let z_scene = near / scene_d;
    return clamp((z_scene - z_frag) / max(fade_studs, 1e-3), 0.0, 1.0);
}

fn ff_enc(c: vec3<f32>) -> vec3<f32> {
    let k = max(p.cam_up.w, 1e-4);
    return sqrt(clamp(max(c, vec3<f32>(0.0)) * k, vec3<f32>(0.0), vec3<f32>(1.0)));
}

// ------------------------------------------------ Layer 1: Fresnel energy shell

struct ShellVIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) center_radius: vec4<f32>,
    @location(3) phase_pad: vec4<f32>,
};

struct ShellVOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) local: vec3<f32>,
    @location(3) phase: f32,
};

@vertex
fn vs_shell(v: ShellVIn) -> ShellVOut {
    let t = p.cam_time.w;
    let phase = v.phase_pad.x;
    let breathe = 1.0 + 0.02 * sin(t * 2.6 + phase);
    let rel = (v.center_radius.xyz - p.cam_time.xyz) + v.pos * (v.center_radius.w * breathe);
    var out: ShellVOut;
    out.clip = p.view_proj * vec4<f32>(rel, 1.0);
    out.world = rel;
    out.normal = v.normal;
    out.local = v.pos;
    out.phase = phase;
    return out;
}

@fragment
fn fs_shell(in: ShellVOut) -> @location(0) vec4<f32> {
    let depth_fade = scene_depth_fade(in.clip, 0.95);
    if depth_fade <= 0.001 {
        discard;
    }
    let t = p.cam_time.w;
    let n = normalize(in.normal);
    let view_dir = normalize(-in.world);
    let ndv = clamp(dot(n, view_dir), 0.0, 1.0);

    // Smooth outer silhouette feather so the shell has a soft airy halo rim
    // rather than a hard geometric edge.
    let outer_fade = smoothstep(0.0, 0.38, ndv);
    let fresnel = pow(1.0 - ndv, 2.2) * outer_fade;
    let body = 0.08 * outer_fade;

    // Subtle animated energy ripples travelling over the bubble surface.
    let az = atan2(in.local.z, in.local.x);
    let wave_a = 0.5 + 0.5 * sin(in.local.y * 9.0 - t * 3.2 + in.phase);
    let wave_b = 0.5 + 0.5 * sin(az * 3.0 + in.local.y * 5.0 + t * 2.1 - in.phase);
    let pulse = 0.88 + 0.12 * sin(t * 3.1 + in.phase);
    let energy = (fresnel * 1.05 + body) * (0.88 + 0.16 * wave_a * wave_b) * pulse;

    // Calibrated linear HDR sky-cyan / electric-blue palette with faint rim lift.
    let deep_blue = vec3<f32>(0.018, 0.14, 0.62);
    let rim_cyan = vec3<f32>(0.18, 0.60, 1.08);
    let accent = vec3<f32>(0.22, 0.08, 0.28) * (wave_a * wave_b * fresnel * 0.22);
    let rgb = mix(deep_blue, rim_cyan, clamp(fresnel * 1.5, 0.0, 1.0)) * energy + accent;
    // Low alpha keeps premultiplied blending mostly additive over bright skies
    // while giving a rich translucent blue dome against dark backdrops.
    let alpha = clamp(energy * 0.28, 0.0, 0.32) * depth_fade;
    return vec4<f32>(ff_enc(rgb) * depth_fade, alpha);
}

// -------------------------------------------- Layer 2: Swirling vortex rings

struct VortexVIn {
    @location(0) pos: vec3<f32>,
    @location(1) ring: vec3<f32>,
    @location(2) center_radius: vec4<f32>,
    @location(3) phase_pad: vec4<f32>,
};

struct VortexVOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ring: vec3<f32>,
    @location(1) phase: f32,
};

@vertex
fn vs_vortex(v: VortexVIn) -> VortexVOut {
    let t = p.cam_time.w;
    let phase = v.phase_pad.x;
    let speed = 1.15 + v.ring.y * 0.35;
    let ang = t * speed + phase + v.ring.y * 2.094;
    let c = cos(ang);
    let s = sin(ang);
    let rot_pos = vec3<f32>(
        v.pos.x * c - v.pos.z * s,
        v.pos.y,
        v.pos.x * s + v.pos.z * c,
    );
    let rel = (v.center_radius.xyz - p.cam_time.xyz) + rot_pos * v.center_radius.w;
    var out: VortexVOut;
    out.clip = p.view_proj * vec4<f32>(rel, 1.0);
    out.ring = v.ring;
    out.phase = phase;
    return out;
}

@fragment
fn fs_vortex(in: VortexVOut) -> @location(0) vec4<f32> {
    let depth_fade = scene_depth_fade(in.clip, 0.45);
    if depth_fade <= 0.001 {
        discard;
    }
    let t = p.cam_time.w;
    let u_rad = in.ring.x;
    let ring_idx = in.ring.y;
    let phi = in.ring.z;

    // Soft radial envelope peaking in the middle of each ribbon.
    let rad_env = sin(clamp(u_rad, 0.0, 1.0) * 3.14159265);
    let rad_soft = rad_env * rad_env;

    // Fine concentric filaments + multi-arm spiral streaks orbiting around the center.
    let filaments = 0.35 + 0.65 * pow(0.5 + 0.5 * sin(u_rad * 18.849556 - t * 2.2 + ring_idx * 1.3), 2.5);
    let spiral_a = sin(phi * 3.0 + u_rad * 8.5 - t * 2.4 + ring_idx * 1.7 + in.phase);
    let spiral_b = sin(phi * 5.0 - u_rad * 6.5 - t * 3.8 + ring_idx * 2.9);
    let ribbon = pow(clamp(0.5 + 0.5 * spiral_a, 0.0, 1.0), 3.5) * filaments;
    let knot = pow(clamp(0.5 + 0.5 * (spiral_a * 0.6 + spiral_b * 0.4), 0.0, 1.0), 7.5) * filaments;

    let cyan_glow = vec3<f32>(0.16, 0.54, 0.96) * (rad_soft * (0.08 + 0.38 * ribbon));
    let bright_knot = vec3<f32>(0.92, 0.88, 1.08) * (rad_soft * knot * 0.68);
    let warm_glint = vec3<f32>(0.85, 0.32, 0.58) * (rad_soft * pow(clamp(0.5 - 0.5 * spiral_b, 0.0, 1.0), 6.0) * filaments * 0.28);

    let rgb = cyan_glow + bright_knot + warm_glint;
    let alpha = clamp((0.04 + 0.11 * ribbon) * rad_soft * depth_fade, 0.0, 0.18);
    return vec4<f32>(ff_enc(rgb) * depth_fade, alpha);
}

// ----------------------------------------- Layer 3: Rising 4-point star sparkles

struct SparkleVIn {
    @location(2) center_radius: vec4<f32>,
    @location(3) phase_pad: vec4<f32>,
};

struct SparkleVOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) fade_tint: vec2<f32>,
};

fn hash11(x: f32) -> f32 {
    return fract(sin(x * 127.1 + 311.7) * 43758.5453);
}

@vertex
fn vs_sparkle(
    @builtin(vertex_index) vid: u32,
    v: SparkleVIn,
) -> SparkleVOut {
    let star_idx = vid / 6u;
    let corner_idx = vid % 6u;
    var quad = vec2<f32>(-1.0, -1.0);
    if corner_idx == 1u { quad = vec2<f32>(1.0, -1.0); }
    else if corner_idx == 2u { quad = vec2<f32>(1.0, 1.0); }
    else if corner_idx == 3u { quad = vec2<f32>(-1.0, -1.0); }
    else if corner_idx == 4u { quad = vec2<f32>(1.0, 1.0); }
    else if corner_idx == 5u { quad = vec2<f32>(-1.0, 1.0); }

    let t = p.cam_time.w;
    let phase = v.phase_pad.x;
    let fi = f32(star_idx) + phase * 3.17;
    let h0 = hash11(fi + 1.0);
    let h1 = hash11(fi + 19.3);
    let h2 = hash11(fi + 47.7);
    let h3 = hash11(fi + 83.1);

    // Repeating rising lifecycle: drifts up from waist to crown and fades softly.
    let speed = 0.22 + 0.20 * h0;
    let life = fract(t * speed + h1);
    let life_fade = sin(life * 3.14159265);
    let twinkle = 0.65 + 0.35 * sin(t * (5.0 + 4.0 * h2) + fi * 6.28);

    let orbit_r = (0.28 + 0.56 * sqrt(h2)) * v.center_radius.w * (1.0 - 0.22 * life);
    let orbit_ang = h3 * 6.2831853 + t * (0.45 + 0.55 * h0);
    let y_local = mix(-0.42, 1.02, life) * v.center_radius.w;

    let star_rel = (v.center_radius.xyz - p.cam_time.xyz) + vec3<f32>(
        cos(orbit_ang) * orbit_r,
        y_local,
        sin(orbit_ang) * orbit_r,
    );
    let half_size = (0.14 + 0.14 * h3) * (v.center_radius.w / 4.2) * (0.65 + 0.35 * life_fade);
    let rel = star_rel
        + p.cam_right_near.xyz * (quad.x * half_size)
        + p.cam_up.xyz * (quad.y * half_size);

    var out: SparkleVOut;
    out.clip = p.view_proj * vec4<f32>(rel, 1.0);
    out.uv = quad;
    out.fade_tint = vec2<f32>(life_fade * twinkle, h0);
    return out;
}

@fragment
fn fs_sparkle(in: SparkleVOut) -> @location(0) vec4<f32> {
    let depth_fade = scene_depth_fade(in.clip, 0.25);
    if depth_fade <= 0.001 {
        discard;
    }
    let ax = abs(in.uv.x);
    let ay = abs(in.uv.y);
    let r = length(in.uv);
    // Crisp 4-point starburst SDF + bright circular core.
    let spike_h = exp(-ay * 9.5 - ax * 2.2);
    let spike_v = exp(-ax * 9.5 - ay * 2.2);
    let core = exp(-r * r * 14.0);
    let star = (core * 1.35 + (spike_h + spike_v) * 0.55) * smoothstep(1.0, 0.55, r);
    let intensity = star * in.fade_tint.x * depth_fade;
    if intensity <= 0.004 {
        discard;
    }
    // Pure white core with subtle cool-cyan or soft-pink outer tint.
    let tint = mix(vec3<f32>(0.78, 0.90, 1.15), vec3<f32>(1.15, 0.72, 0.88), in.fade_tint.y);
    let col = mix(tint, vec3<f32>(1.35, 1.35, 1.40), clamp(core, 0.0, 1.0));
    // Purely additive premultiplied output (alpha = 0).
    return vec4<f32>(ff_enc(col) * intensity, 0.0);
}
"#;

/// Full WGSL shader source for `samples` (`> 1` uses multisampled depth).
pub fn shader_source(samples: u32) -> String {
    format!("{}{}", if samples > 1 { DEPTH_MSAA } else { DEPTH_SINGLE }, SHADER_BODY)
}

/// GPU render pass drawing `ForceField` instances into the scene HDR target.
pub struct ForceFieldPass {
    shell_pipe: wgpu::RenderPipeline,
    vortex_pipe: wgpu::RenderPipeline,
    sparkle_pipe: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    depth_sampler: Option<wgpu::Sampler>,
    params: wgpu::Buffer,
    insts: wgpu::Buffer,
    inst_cap: usize,
    shell: GpuMesh,
    vortex: GpuMesh,
}

impl ForceFieldPass {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        hdr_format: wgpu::TextureFormat,
        samples: u32,
    ) -> Self {
        let src = crate::gpu_caps::shader_for(device, &shader_source(samples));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("forcefield"),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        });
        let gl = crate::gpu_caps::depth_loads_as_float(device);
        let mut entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: crate::gpu_caps::depth_sample_type(device),
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: samples > 1,
                },
                count: None,
            },
        ];
        let depth_sampler = gl.then(|| {
            entries.push(crate::gpu_caps::depth_sampler_layout_entry(2));
            crate::gpu_caps::depth_nearest_sampler(device)
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("forcefield"),
            entries: &entries,
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("forcefield"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });

        let inst_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<ForceFieldInst>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4],
        };
        let premul_target = [Some(wgpu::ColorTargetState {
            format: hdr_format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];

        let shell_vbuf = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<ShellVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
            }),
            Some(inst_layout.clone()),
        ];
        let shell_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("forcefield shell"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_shell"),
                compilation_options: Default::default(),
                buffers: &shell_vbuf,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_shell"),
                compilation_options: Default::default(),
                targets: &premul_target,
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });

        let vortex_vbuf = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<VortexVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
            }),
            Some(inst_layout.clone()),
        ];
        let vortex_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("forcefield vortex"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_vortex"),
                compilation_options: Default::default(),
                buffers: &vortex_vbuf,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_vortex"),
                compilation_options: Default::default(),
                targets: &premul_target,
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });

        let sparkle_vbuf = [Some(inst_layout)];
        let sparkle_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("forcefield sparkle"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_sparkle"),
                compilation_options: Default::default(),
                buffers: &sparkle_vbuf,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_sparkle"),
                compilation_options: Default::default(),
                targets: &premul_target,
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });

        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("forcefield params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let inst_cap = 16;
        let insts = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("forcefield insts"),
            size: (inst_cap * std::mem::size_of::<ForceFieldInst>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (sv, si) = build_shell_mesh();
        let (vv, vi) = build_vortex_mesh();
        Self {
            shell_pipe,
            vortex_pipe,
            sparkle_pipe,
            layout,
            depth_sampler,
            params,
            insts,
            inst_cap,
            shell: upload_mesh(device, queue, "forcefield shell", &sv, &si),
            vortex: upload_mesh(device, queue, "forcefield vortex", &vv, &vi),
        }
    }

    /// Encodes all visible `ForceField` bubbles into `hdr` on `encoder`,
    /// sorted far-to-near relative to `cam_pos`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        hdr: &wgpu::TextureView,
        view_proj: Mat4,
        cam_pos: Vec3,
        cam_right: Vec3,
        cam_up: Vec3,
        near: f32,
        time: f32,
        exposure: f32,
        list: &[ForceFieldDraw],
    ) {
        if list.is_empty() {
            return;
        }
        let mut sorted: Vec<ForceFieldDraw> = list.iter().copied().take(MAX_FORCEFIELDS).collect();
        // Far-to-near transparency sorting.
        sorted.sort_by(|a, b| {
            let da = (a.center - cam_pos).length_squared();
            let db = (b.center - cam_pos).length_squared();
            db.total_cmp(&da)
        });
        let inst_data: Vec<ForceFieldInst> = sorted
            .iter()
            .map(|f| ForceFieldInst {
                center_radius: [f.center.x, f.center.y, f.center.z, f.radius],
                phase_pad: [f.phase, 0.0, 0.0, 0.0],
            })
            .collect();

        if inst_data.len() > self.inst_cap {
            self.inst_cap = inst_data.len().next_power_of_two();
            self.insts = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("forcefield insts"),
                size: (self.inst_cap * std::mem::size_of::<ForceFieldInst>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.insts, 0, bytemuck::cast_slice(&inst_data));

        let params = Params {
            view_proj: view_proj.to_cols_array_2d(),
            cam_time: [cam_pos.x, cam_pos.y, cam_pos.z, time],
            cam_right_near: [cam_right.x, cam_right.y, cam_right.z, near],
            cam_up: [cam_up.x, cam_up.y, cam_up.z, 0.25 * exposure.max(1e-4)],
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));

        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth) },
        ];
        if let Some(ref depth_sampler) = self.depth_sampler {
            entries.push(wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(depth_sampler),
            });
        }
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("forcefield"),
            layout: &self.layout,
            entries: &entries,
        });

        let count = inst_data.len() as u32;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("forcefield"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: hdr,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &bg, &[]);

        // 1. Swirling inner vortex rings
        pass.set_pipeline(&self.vortex_pipe);
        pass.set_vertex_buffer(0, self.vortex.vb.slice(..));
        pass.set_vertex_buffer(1, self.insts.slice(..));
        pass.set_index_buffer(self.vortex.ib.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.vortex.indices, 0, 0..count);

        // 2. Outer translucent Fresnel bubble
        pass.set_pipeline(&self.shell_pipe);
        pass.set_vertex_buffer(0, self.shell.vb.slice(..));
        pass.set_vertex_buffer(1, self.insts.slice(..));
        pass.set_index_buffer(self.shell.ib.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.shell.indices, 0, 0..count);

        // 3. Rising 4-point star sparkles
        pass.set_pipeline(&self.sparkle_pipe);
        pass.set_vertex_buffer(0, self.insts.slice(..));
        pass.draw(0..(SPARKLES_PER_FIELD * 6), 0..count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn cf(x: f32, y: f32, z: f32) -> Variant {
        Variant::CFrame(CFrame::new(Vector3::new(x, y, z), Matrix3::identity()))
    }

    fn v3(x: f32, y: f32, z: f32) -> Variant {
        Variant::Vector3(Vector3::new(x, y, z))
    }

    #[test]
    fn collect_forcefields_visibility_and_workspace_filtering() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let rs = doc.find_child(doc.dom.root_ref(), "ReplicatedStorage").unwrap();

        // Visible by default (property omitted)
        let part_default = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartDefault")
                .with_property("CFrame", cf(10.0, 4.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 2.0)),
        );
        let ff_default = doc.dom.insert(part_default, InstanceBuilder::new("ForceField"));

        // Explicitly Visible = false -> suppressed
        let part_hidden = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("PartHidden")
                .with_property("CFrame", cf(20.0, 4.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 2.0)),
        );
        let ff_hidden = doc.dom.insert(
            part_hidden,
            InstanceBuilder::new("ForceField").with_property("Visible", false),
        );

        // Outside Workspace (in ReplicatedStorage) -> suppressed
        let part_rs = doc.dom.insert(
            rs,
            InstanceBuilder::new("Part")
                .with_name("PartRS")
                .with_property("CFrame", cf(30.0, 4.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 2.0)),
        );
        let ff_rs = doc.dom.insert(part_rs, InstanceBuilder::new("ForceField"));

        // Directly under Workspace -> suppressed
        let ff_ws = doc.dom.insert(ws, InstanceBuilder::new("ForceField"));

        let draws = collect_forcefields(&doc, &[ff_default, ff_hidden, ff_rs, ff_ws]);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].center, Vec3::new(10.0, 4.0, 0.0));

        // Toggling Visible from false -> true enables it live.
        doc.dom
            .get_by_ref_mut(ff_hidden)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("Visible"), Variant::Bool(true));
        let draws2 = collect_forcefields(&doc, &[ff_default, ff_hidden, ff_rs, ff_ws]);
        assert_eq!(draws2.len(), 2);
    }

    #[test]
    fn bounding_sphere_sizing_for_model_vs_basepart() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();

        // 1. Standalone small vs tall BasePart
        let small = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("CFrame", cf(0.0, 2.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 2.0)),
        );
        let tall = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("CFrame", cf(0.0, 6.0, 0.0))
                .with_property("Size", v3(4.0, 10.0, 2.0)),
        );
        let (sc, sr) = forcefield_bounds(&doc, small).unwrap();
        let (tc, tr) = forcefield_bounds(&doc, tall).unwrap();
        assert_eq!(sc, Vec3::new(0.0, 2.0, 0.0));
        assert_eq!(tc, Vec3::new(0.0, 6.0, 0.0));
        assert!(sr >= MIN_PART_RADIUS);
        assert!(tr > sr, "taller BasePart must produce a larger bounding sphere ({tr} vs {sr})");

        // 2. R6 character Model: Torso takes anchor priority over HumanoidRootPart,
        //    and standard 5-stud character uses DEFAULT_CHARACTER_RADIUS.
        let r6 = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("R6"));
        doc.dom.insert(
            r6,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", cf(-5.0, 3.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 1.0)),
        );
        doc.dom.insert(
            r6,
            InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("CFrame", cf(5.0, 3.0, 0.0))
                .with_property("Size", v3(2.0, 2.0, 1.0)),
        );
        let (rc, rr) = forcefield_bounds(&doc, r6).unwrap();
        assert_eq!(rc, Vec3::new(5.0, 3.0, 0.0), "Torso takes priority over HumanoidRootPart");
        assert!(rr >= DEFAULT_CHARACTER_RADIUS);

        // 3. R15 character Model (UpperTorso, no Torso)
        let r15 = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("R15"));
        doc.dom.insert(
            r15,
            InstanceBuilder::new("Part")
                .with_name("UpperTorso")
                .with_property("CFrame", cf(12.0, 3.5, 0.0))
                .with_property("Size", v3(2.0, 1.6, 1.0)),
        );
        doc.dom.insert(
            r15,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("CFrame", cf(12.0, 5.0, 0.0))
                .with_property("Size", v3(1.2, 1.2, 1.2)),
        );
        let (c15, r15_rad) = forcefield_bounds(&doc, r15).unwrap();
        assert_eq!(c15, Vec3::new(12.0, 3.5, 0.0));
        assert!((r15_rad - DEFAULT_CHARACTER_RADIUS).abs() < 1e-4);

        // 4. Generic Model (no Torso/UpperTorso/HRP) wraps its descendant AABB.
        let generic = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Crate"));
        doc.dom.insert(
            generic,
            InstanceBuilder::new("Part")
                .with_property("CFrame", cf(-10.0, 2.0, 0.0))
                .with_property("Size", v3(4.0, 4.0, 4.0)),
        );
        doc.dom.insert(
            generic,
            InstanceBuilder::new("Part")
                .with_property("CFrame", cf(-2.0, 2.0, 0.0))
                .with_property("Size", v3(4.0, 4.0, 4.0)),
        );
        let (gc, gr) = forcefield_bounds(&doc, generic).unwrap();
        assert_eq!(gc, Vec3::new(-6.0, 2.0, 0.0));
        assert!(gr > 6.0, "multi-part Model sphere must enclose both parts (got {gr})");

        // 5. Empty Model returns None.
        let empty = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Empty"));
        assert!(forcefield_bounds(&doc, empty).is_none());
    }

    #[test]
    fn shader_validates_for_vulkan_dx12_and_opengl() {
        // Validate both single-sample and MSAA WGSL variants, plus the OpenGL
        // float-depth rewrite (`gpu_caps::gl_shader`), through naga's validator
        // and SPIR-V (Vulkan), HLSL (DX12), and GLSL (OpenGL) backends.
        let variants = [
            ("single", shader_source(1), false),
            ("msaa4", shader_source(4), false),
            ("gl", crate::gpu_caps::gl_shader(&shader_source(1)), true),
        ];
        for (label, src, is_gl) in variants {
            if is_gl {
                assert!(!src.contains("texture_depth_"), "gl_shader left depth texture in {label}");
            }
            let module = wgpu::naga::front::wgsl::parse_str(&src)
                .unwrap_or_else(|e| panic!("WGSL parse failed for {label}: {}", e.emit_to_string(&src)));
            let info = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validation failed for {label}: {e:?}"));
            let _ = &info;

            // wgpu only enables naga's SPIR-V / HLSL / GLSL backends on
            // Linux and Windows (macOS compiles only the Metal backend).
            #[cfg(any(windows, target_os = "linux"))]
            {
                // Vulkan (SPIR-V)
                if !is_gl {
                    wgpu::naga::back::spv::write_vec(
                        &module,
                        &info,
                        &wgpu::naga::back::spv::Options::default(),
                        None,
                    )
                    .unwrap_or_else(|e| panic!("SPIR-V codegen failed for {label}: {e:?}"));

                    // DX12 (HLSL)
                    let mut hlsl = String::new();
                    wgpu::naga::back::hlsl::Writer::new(
                        &mut hlsl,
                        &wgpu::naga::back::hlsl::Options::default(),
                        &wgpu::naga::back::hlsl::PipelineOptions::default(),
                    )
                    .write(&module, &info, None)
                    .unwrap_or_else(|e| panic!("HLSL codegen failed for {label}: {e:?}"));
                    assert!(!hlsl.is_empty());
                }

                // OpenGL (GLSL ES 3.00 / desktop GL) for all 6 entry points
                if is_gl {
                    for (stage, ep) in [
                        (wgpu::naga::ShaderStage::Vertex, "vs_shell"),
                        (wgpu::naga::ShaderStage::Fragment, "fs_shell"),
                        (wgpu::naga::ShaderStage::Vertex, "vs_vortex"),
                        (wgpu::naga::ShaderStage::Fragment, "fs_vortex"),
                        (wgpu::naga::ShaderStage::Vertex, "vs_sparkle"),
                        (wgpu::naga::ShaderStage::Fragment, "fs_sparkle"),
                    ] {
                        let mut glsl = String::new();
                        let opts = wgpu::naga::back::glsl::Options {
                            version: wgpu::naga::back::glsl::Version::new_gles(300),
                            ..Default::default()
                        };
                        let pipe = wgpu::naga::back::glsl::PipelineOptions {
                            shader_stage: stage,
                            entry_point: ep.to_string(),
                            multiview: None,
                        };
                        let mut writer = wgpu::naga::back::glsl::Writer::new(
                            &mut glsl,
                            &module,
                            &info,
                            &opts,
                            &pipe,
                            wgpu::naga::proc::BoundsCheckPolicies::default(),
                        )
                        .unwrap_or_else(|e| {
                            panic!("GLSL writer init failed for {label}/{ep}: {e:?}")
                        });
                        writer.write().unwrap_or_else(|e| {
                            panic!("GLSL codegen failed for {label}/{ep}: {e:?}")
                        });
                        assert!(!glsl.is_empty());
                    }
                }
            }
        }
    }
}
