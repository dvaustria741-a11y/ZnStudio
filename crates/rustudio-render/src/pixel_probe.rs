//! In-engine Pixel Path Inspector GPU capture & readback (`pixel_probe`).
//!
//! Zero-overhead when idle: buffers and the `@group(3)` shader-probe pipeline
//! variant are allocated lazily on first capture and never bound during normal
//! rendering. Uses the same non-blocking `after_submit` + `AtomicU8` readback
//! pattern as `clouds.rs` and `gpu_timing.rs` so it works cleanly across
//! desktop, WASM/WebGPU, iOS, and Android without stalling the render thread.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use egui_wgpu::wgpu;
use rustudio_core::profiler::pixel_inspect::{
    ColorSpace, GuiLayerHit, LightingAttribution, PassTap, PixelInspectResult,
    ShaderFragmentSample, ShaderProbeReport, WorldHit,
};

pub const TAP_SCENE: usize = 0;
pub const TAP_SPLIT: usize = 1;
pub const TAP_SSAO: usize = 2;
pub const TAP_WORLD_GUI: usize = 3;
pub const TAP_FORCEFIELD: usize = 4;
pub const TAP_DOF: usize = 5;
pub const TAP_BLOOM: usize = 6;
pub const TAP_SUNRAYS: usize = 7;
pub const TAP_BLUR: usize = 8;
pub const TAP_POST: usize = 9;
pub const TAP_ADORN: usize = 10;
pub const TAP_HIGHLIGHTS: usize = 11;
pub const TAP_COUNT: usize = 12;

pub const LOUPE_SIZE: u32 = 9;
const ROW_STRIDE: u64 = 256; // wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
const LOUPE_OFFSET: u64 = TAP_COUNT as u64 * ROW_STRIDE;
const LOUPE_BYTES: u64 = LOUPE_SIZE as u64 * ROW_STRIDE;
const PROBE_OFFSET: u64 = LOUPE_OFFSET + LOUPE_BYTES;
pub const PROBE_MAX_EVENTS: usize = 16;
/// 16-byte header (`target_x, target_y, count, _pad`) + 16 × 192-byte events.
pub const PROBE_BYTES: u64 = 16 + (PROBE_MAX_EVENTS as u64) * (12 * 16);
const STAGING_BYTES: u64 = (PROBE_OFFSET + PROBE_BYTES).div_ceil(256) * 256;

const STATE_IDLE: u8 = 0;
const STATE_RECORDING: u8 = 1;
const STATE_MAPPING: u8 = 2;
const STATE_MAPPED: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapFormat {
    /// `SCENE_FORMAT` (`Rgb10a2Unorm`, Studio sqrt-encoded HDR).
    SceneRgb10a2,
    /// `Rgba16Float` linear HDR (PostFx intermediates).
    Rgba16Float,
    /// `DISPLAY_FORMAT` (`Rgba8Unorm` sRGB).
    DisplayRgba8,
}

#[derive(Clone, Debug)]
struct RecordedTap {
    ran: bool,
    fmt: TapFormat,
    notes: String,
}

impl Default for RecordedTap {
    fn default() -> Self {
        Self {
            ran: false,
            fmt: TapFormat::SceneRgb10a2,
            notes: String::new(),
        }
    }
}

/// CPU-side context supplied when arming a one-shot pixel capture.
#[derive(Clone, Debug)]
pub struct CaptureMeta {
    pub seq: u64,
    pub viewport_pos: [f32; 2],
    pub viewport_rect: [f32; 4],
    pub uv: [f32; 2],
    pub texel: [u32; 2],
    pub display_size: [u32; 2],
    pub include_shader_probe: bool,
    pub backend: String,
    pub binding_tier: String,
    pub msaa_samples: u32,
    pub lighting_style: String,
    pub tonemap: String,
    pub exposure: f32,
    pub world_hits: Vec<WorldHit>,
    pub lighting: Option<LightingAttribution>,
    pub gui_layers: Vec<GuiLayerHit>,
}

struct ActiveCapture {
    meta: CaptureMeta,
    taps: [RecordedTap; TAP_COUNT],
    loupe_origin: [u32; 2],
    loupe_extent: [u32; 2],
    loupe_copied: bool,
    shader_probe_ran: bool,
    shader_probe_note: Option<String>,
}

struct GpuRes {
    probe_bgl: wgpu::BindGroupLayout,
    probe_buf: Option<wgpu::Buffer>,
    probe_bg: Option<wgpu::BindGroup>,
    staging: wgpu::Buffer,
}

impl Drop for GpuRes {
    fn drop(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(b) = &self.probe_buf {
                b.destroy();
            }
            self.staging.destroy();
        }
    }
}

/// Per-`Renderer` Pixel Path Inspector state.
pub struct PixelProbe {
    state: Arc<AtomicU8>,
    gpu: Option<GpuRes>,
    shader_probe_err: Option<&'static str>,
    active: Mutex<Option<ActiveCapture>>,
}

impl PixelProbe {
    pub fn new(caps: &crate::gpu_caps::GpuCaps) -> Self {
        let shader_probe_err = check_shader_probe_support(caps).err();
        Self {
            state: Arc::new(AtomicU8::new(STATE_IDLE)),
            gpu: None,
            shader_probe_err,
            active: Mutex::new(None),
        }
    }

    pub fn shader_probe_supported(&self) -> bool {
        self.shader_probe_err.is_none()
    }

    pub fn shader_probe_reason(&self) -> Option<&'static str> {
        self.shader_probe_err
    }

    fn ensure_gpu(&mut self, device: &wgpu::Device) {
        if self.gpu.is_some() {
            return;
        }
        let probe_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pixel probe bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let (probe_buf, probe_bg) = if self.shader_probe_err.is_none() {
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pixel probe gpu buf"),
                size: PROBE_BYTES,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pixel probe bg"),
                layout: &probe_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buf.as_entire_binding(),
                }],
            });
            (Some(buf), Some(bg))
        } else {
            (None, None)
        };
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pixel probe staging"),
            size: STAGING_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        self.gpu = Some(GpuRes {
            probe_bgl,
            probe_buf,
            probe_bg,
            staging,
        });
    }

    /// Ensures GPU resources exist and returns the `@group(3)` bind group layout
    /// for lazily building the shader-probe pipeline variant.
    pub fn bind_group_layout(&mut self, device: &wgpu::Device) -> &wgpu::BindGroupLayout {
        self.ensure_gpu(device);
        &self.gpu.as_ref().unwrap().probe_bgl
    }

    /// Returns true if a capture is currently recording or awaiting GPU readback.
    pub fn busy(&self) -> bool {
        self.state.load(Ordering::Acquire) != STATE_IDLE
    }

    /// Arms a one-shot capture for the upcoming frame. Returns `false` if a
    /// previous capture is still in flight.
    pub fn begin_capture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, meta: CaptureMeta) -> bool {
        if self.state.load(Ordering::Acquire) != STATE_IDLE {
            return false;
        }
        self.ensure_gpu(device);
        let want_probe = meta.include_shader_probe && self.shader_probe_err.is_none();
        let note = if !meta.include_shader_probe {
            Some("Shader probe disabled in options".to_string())
        } else {
            self.shader_probe_err.map(|s| s.to_string())
        };
        if want_probe {
            if let Some(buf) = self.gpu.as_ref().and_then(|g| g.probe_buf.as_ref()) {
                let header: [u32; 4] = [meta.texel[0], meta.texel[1], 0, 0];
                queue.write_buffer(buf, 0, bytemuck::cast_slice(&header));
            }
        }
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveCapture {
            meta,
            taps: std::array::from_fn(|_| RecordedTap::default()),
            loupe_origin: [0, 0],
            loupe_extent: [0, 0],
            loupe_copied: false,
            shader_probe_ran: want_probe,
            shader_probe_note: note,
        });
        self.state.store(STATE_RECORDING, Ordering::Release);
        true
    }

    pub fn is_recording(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_RECORDING
    }

    pub fn shader_probe_active(&self) -> bool {
        self.is_recording()
            && self
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|a| a.shader_probe_ran)
    }

    pub fn probe_bind_group(&self) -> Option<&wgpu::BindGroup> {
        self.gpu.as_ref()?.probe_bg.as_ref()
    }

    pub fn texel(&self) -> Option<[u32; 2]> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|a| a.meta.texel)
    }

    pub fn update_frame_meta(
        &self,
        backend: String,
        binding_tier: String,
        msaa_samples: u32,
        lighting_style: String,
        tonemap: String,
        exposure: f32,
        display_size: [u32; 2],
    ) {
        if let Some(a) = self.active.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            a.meta.backend = backend;
            a.meta.binding_tier = binding_tier;
            a.meta.msaa_samples = msaa_samples;
            a.meta.lighting_style = lighting_style;
            a.meta.tonemap = tonemap;
            a.meta.exposure = exposure;
            a.meta.display_size = display_size;
        }
    }

    pub fn set_lighting(&self, lighting: Option<LightingAttribution>) {
        if let Some(a) = self.active.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            a.meta.lighting = lighting;
        }
    }

    /// Records a 1×1 texture copy at the active texel (scaled to `tex_size`
    /// relative to `display_size`) into `slot`.
    pub fn tap_tex(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        slot: usize,
        tex: &wgpu::Texture,
        tex_size: [u32; 2],
        fmt: TapFormat,
        notes: impl Into<String>,
    ) {
        if !self.is_recording() || slot >= TAP_COUNT {
            return;
        }
        let Some(gpu) = self.gpu.as_ref() else { return };
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(a) = guard.as_mut() else { return };
        if tex_size[0] == 0 || tex_size[1] == 0 {
            return;
        }
        let disp = a.meta.display_size;
        let sx = if disp[0] > 0 {
            ((a.meta.texel[0] as u64 * tex_size[0] as u64) / disp[0] as u64)
                .min(tex_size[0].saturating_sub(1) as u64) as u32
        } else {
            0
        };
        let sy = if disp[1] > 0 {
            ((a.meta.texel[1] as u64 * tex_size[1] as u64) / disp[1] as u64)
                .min(tex_size[1].saturating_sub(1) as u64) as u32
        } else {
            0
        };
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: sx, y: sy, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &gpu.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: slot as u64 * ROW_STRIDE,
                    bytes_per_row: Some(ROW_STRIDE as u32),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        a.taps[slot] = RecordedTap {
            ran: true,
            fmt,
            notes: notes.into(),
        };
    }

    /// Copies the GPU `@group(3)` shader probe buffer into the staging buffer.
    pub fn copy_shader_probe(&self, encoder: &mut wgpu::CommandEncoder) {
        if !self.shader_probe_active() {
            return;
        }
        let Some(gpu) = self.gpu.as_ref() else { return };
        let Some(probe_buf) = gpu.probe_buf.as_ref() else { return };
        encoder.copy_buffer_to_buffer(probe_buf, 0, &gpu.staging, PROBE_OFFSET, PROBE_BYTES);
    }

    /// Copies the `9×9` `Rgba8Unorm` neighborhood around `(tx, ty)` from
    /// `target.display` for the zoomed pixel loupe.
    pub fn copy_loupe(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        display_tex: &wgpu::Texture,
        tex_size: [u32; 2],
    ) {
        if !self.is_recording() || tex_size[0] == 0 || tex_size[1] == 0 {
            return;
        }
        let Some(gpu) = self.gpu.as_ref() else { return };
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(a) = guard.as_mut() else { return };
        let half = LOUPE_SIZE / 2;
        let x0 = a.meta.texel[0].saturating_sub(half);
        let y0 = a.meta.texel[1].saturating_sub(half);
        let x1 = (a.meta.texel[0] + half + 1).min(tex_size[0]);
        let y1 = (a.meta.texel[1] + half + 1).min(tex_size[1]);
        let w = x1.saturating_sub(x0).min(LOUPE_SIZE);
        let h = y1.saturating_sub(y0).min(LOUPE_SIZE);
        if w == 0 || h == 0 {
            return;
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: display_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &gpu.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: LOUPE_OFFSET,
                    bytes_per_row: Some(ROW_STRIDE as u32),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        a.loupe_origin = [x0, y0];
        a.loupe_extent = [w, h];
        a.loupe_copied = true;
    }

    /// Marks the capture as submitted and returns the `after` closure to hand to
    /// `render_thread::perform` so `map_async` runs immediately after submit.
    pub fn finish_recording(&self) -> Option<Box<dyn FnOnce() + Send + 'static>> {
        if !self.is_recording() {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let staging = gpu.staging.clone();
        let state = self.state.clone();
        state.store(STATE_MAPPING, Ordering::Release);
        Some(Box::new(move || {
            let st = state.clone();
            staging.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                st.store(
                    if res.is_ok() { STATE_MAPPED } else { STATE_IDLE },
                    Ordering::Release,
                );
            });
        }))
    }

    /// Non-blocking poll called each frame. Returns `Some(PixelInspectResult)`
    /// once the GPU staging buffer has mapped.
    pub fn poll(&mut self, device: &wgpu::Device) -> Option<PixelInspectResult> {
        let s = self.state.load(Ordering::Acquire);
        if s == STATE_IDLE || s == STATE_RECORDING {
            return None;
        }
        if s == STATE_MAPPING {
            let _ = device.poll(wgpu::PollType::Poll);
            if self.state.load(Ordering::Acquire) != STATE_MAPPED {
                return None;
            }
        }
        let gpu = self.gpu.as_ref()?;
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let result = {
            let slice = gpu.staging.slice(..);
            match slice.get_mapped_range() {
                Ok(mapped) => Some(decode_capture(&mapped, &active)),
                Err(_) => None,
            }
        };
        gpu.staging.unmap();
        self.state.store(STATE_IDLE, Ordering::Release);
        result
    }

    /// Releases GPU buffers when the profiler/inspector closes.
    pub fn release(&mut self) {
        if self.state.load(Ordering::Acquire) == STATE_IDLE {
            self.gpu = None;
            *self.active.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

pub fn check_shader_probe_support(caps: &crate::gpu_caps::GpuCaps) -> Result<(), &'static str> {
    if !caps.storage_buffers() || caps.limits.max_storage_buffers_per_shader_stage < 4 {
        return Err("Adapter supports < 4 storage buffers per shader stage (WebGL2/GL4)");
    }
    if !caps
        .downlevel
        .contains(wgpu::DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
    {
        return Err("Adapter lacks FRAGMENT_WRITABLE_STORAGE");
    }
    Ok(())
}

fn decode_capture(buf: &[u8], active: &ActiveCapture) -> PixelInspectResult {
    let meta = &active.meta;
    let exposure = meta.exposure.max(1e-4);

    let defs: [(&str, &str, Option<&str>, ColorSpace); TAP_COUNT] = [
        ("scene", "Scene (opaque, terrain, sky, decals)", Some("gpu: scene (opaque, terrain, blends)"), ColorSpace::HdrLinear),
        ("split_see_through", "Water, Glass & Transparent", Some("gpu: water, glass, split see-through"), ColorSpace::HdrLinear),
        ("ssao", "SSAO Apply", Some("gpu: ssao"), ColorSpace::HdrLinear),
        ("world_gui_fx", "World GUI & 3D FX (Particles/Beams)", Some("gpu: world gui effects"), ColorSpace::HdrLinear),
        ("forcefield", "Enhanced ForceField", None, ColorSpace::HdrLinear),
        ("dof", "PostFX: Depth of Field", Some("gpu: dof"), ColorSpace::HdrLinear),
        ("bloom", "PostFX: Bloom Contribution", Some("gpu: bloom"), ColorSpace::HdrLinear),
        ("sunrays", "PostFX: SunRays Contribution", None, ColorSpace::HdrLinear),
        ("blur", "PostFX: Blur Contribution", None, ColorSpace::HdrLinear),
        ("postfx_image", "PostFX: Tonemap & ColorCorrection", Some("gpu: post"), ColorSpace::Srgb8),
        ("adorn3d", "3D Adornments", None, ColorSpace::Srgb8),
        ("highlights", "Highlights & Outlines", None, ColorSpace::Srgb8),
    ];

    let mut passes = Vec::with_capacity(TAP_COUNT);
    let mut prev_hdr: Option<[f32; 4]> = None;
    let mut prev_srgb: Option<[f32; 4]> = None;
    let mut final_hdr: Option<[f32; 4]> = None;
    let mut final_srgb_f = [0.0f32; 4];

    for (slot, &(id, label, gpu_key, space)) in defs.iter().enumerate() {
        let tap = &active.taps[slot];
        let is_additive_postfx = matches!(slot, TAP_BLOOM | TAP_SUNRAYS | TAP_BLUR);
        if !tap.ran {
            passes.push(PassTap {
                id: id.into(),
                label: label.into(),
                gpu_pass_key: gpu_key.map(str::to_string),
                ran: false,
                changed: false,
                space,
                before_rgba: None,
                after_rgba: None,
                delta: 0.0,
                notes: if tap.notes.is_empty() {
                    "Not run this frame".into()
                } else {
                    tap.notes.clone()
                },
            });
            continue;
        }
        let off = slot * ROW_STRIDE as usize;
        let val = decode_texel(&buf[off..off + 8], tap.fmt, exposure);
        let (before, delta, changed, mut notes) = if is_additive_postfx {
            let mag = (val[0] * val[0] + val[1] * val[1] + val[2] * val[2]).sqrt();
            (None, mag, mag > 1e-4, tap.notes.clone())
        } else if space == ColorSpace::HdrLinear {
            let before = prev_hdr;
            let delta = before.map_or_else(
                || rgb_len(val),
                |b| rgb_diff(b, val),
            );
            let changed = before.is_none() || delta > 1e-4;
            let mut n = tap.notes.clone();
            if slot == TAP_SSAO {
                if let Some(b) = before {
                    let b_lum = (b[0] + b[1] + b[2]) / 3.0;
                    let a_lum = (val[0] + val[1] + val[2]) / 3.0;
                    if b_lum > 1e-4 {
                        let factor = (a_lum / b_lum).clamp(0.0, 2.0);
                        n = format!("AO factor ×{factor:.2}");
                    }
                }
            }
            prev_hdr = Some(val);
            final_hdr = Some(val);
            (before, delta, changed, n)
        } else {
            // Srgb8 display chain
            let before = if slot == TAP_POST { prev_hdr } else { prev_srgb };
            let delta = if slot == TAP_POST {
                rgb_len(val)
            } else {
                prev_srgb.map_or_else(|| rgb_len(val), |b| rgb_diff(b, val))
            };
            let changed = slot == TAP_POST || prev_srgb.is_none() || delta > (0.5 / 255.0);
            prev_srgb = Some(val);
            final_srgb_f = val;
            (before, delta, changed, tap.notes.clone())
        };
        if slot == TAP_POST && notes.is_empty() {
            notes = format!("Tonemap {}, exp {:.2}", meta.tonemap, meta.exposure);
        }
        passes.push(PassTap {
            id: id.into(),
            label: label.into(),
            gpu_pass_key: gpu_key.map(str::to_string),
            ran: true,
            changed,
            space,
            before_rgba: before,
            after_rgba: Some(val),
            delta,
            notes,
        });
    }

    // Unpack 9×9 loupe patch centered on meta.texel (out-of-bounds pixels get dark grey).
    let mut loupe_rgba = vec![0u8; (LOUPE_SIZE * LOUPE_SIZE * 4) as usize];
    for px in loupe_rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&[18, 18, 22, 255]);
    }
    if active.loupe_copied {
        let half = LOUPE_SIZE as i32 / 2;
        let [ox, oy] = active.loupe_origin;
        let [ew, eh] = active.loupe_extent;
        for ry in 0..eh {
            let src_row = LOUPE_OFFSET as usize + ry as usize * ROW_STRIDE as usize;
            let dst_y = (oy as i32 + ry as i32) - (meta.texel[1] as i32 - half);
            if !(0..LOUPE_SIZE as i32).contains(&dst_y) {
                continue;
            }
            for rx in 0..ew {
                let dst_x = (ox as i32 + rx as i32) - (meta.texel[0] as i32 - half);
                if !(0..LOUPE_SIZE as i32).contains(&dst_x) {
                    continue;
                }
                let si = src_row + rx as usize * 4;
                let di = (dst_y as usize * LOUPE_SIZE as usize + dst_x as usize) * 4;
                loupe_rgba[di..di + 4].copy_from_slice(&buf[si..si + 4]);
            }
        }
    }

    // Decode WGSL @group(3) shader probe if it ran.
    let shader_probe = if active.shader_probe_ran {
        Some(decode_shader_probe(&buf[PROBE_OFFSET as usize..(PROBE_OFFSET + PROBE_BYTES) as usize]))
    } else {
        None
    };

    let final_srgb = [
        (final_srgb_f[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (final_srgb_f[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (final_srgb_f[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (final_srgb_f[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
    ];

    let active_paths = build_active_paths(meta, &passes, shader_probe.as_ref());

    PixelInspectResult {
        seq: meta.seq,
        viewport_pos: meta.viewport_pos,
        viewport_rect: meta.viewport_rect,
        uv: meta.uv,
        texel: meta.texel,
        display_size: meta.display_size,
        backend: meta.backend.clone(),
        binding_tier: meta.binding_tier.clone(),
        msaa_samples: meta.msaa_samples,
        lighting_style: meta.lighting_style.clone(),
        tonemap: meta.tonemap.clone(),
        exposure: meta.exposure,
        final_srgb,
        final_hdr,
        loupe_size: LOUPE_SIZE,
        loupe_rgba,
        passes,
        shader_probe,
        shader_probe_note: active.shader_probe_note.clone(),
        world_hits: meta.world_hits.clone(),
        lighting: meta.lighting.clone(),
        gui_layers: meta.gui_layers.clone(),
        active_paths,
    }
}

fn build_active_paths(
    meta: &CaptureMeta,
    passes: &[PassTap],
    probe: Option<&ShaderProbeReport>,
) -> Vec<String> {
    let mut out = Vec::new();
    out.push(format!(
        "Pipeline: {} · {} bindings · {}× MSAA · {}",
        meta.backend, meta.binding_tier, meta.msaa_samples, meta.lighting_style
    ));
    if let Some(hit) = meta.world_hits.iter().find(|h| !h.occluded_by_opaque) {
        out.push(format!(
            "3D Surface: {} ({}) via {} [{}]",
            hit.path, hit.class_name, hit.render_path, hit.material
        ));
    } else if probe.is_some_and(|p| p.fragments.iter().any(|f| f.stage == "sky")) {
        out.push("3D Surface: Sky / Atmosphere (shader.wgsl::fs_sky)".into());
    }
    if let Some(p) = probe {
        let stages: Vec<&str> = p.fragments.iter().map(|f| f.stage.as_str()).collect();
        out.push(format!(
            "Shader Probe: {} fragment(s) [{}]",
            p.overdraw_count,
            if stages.is_empty() {
                "none".to_string()
            } else {
                stages.join(" → ")
            }
        ));
    }
    if let Some(l) = &meta.lighting {
        let casc = l
            .sun_cascade
            .map_or_else(|| "outside cascades".to_string(), |c| format!("cascade {c}"));
        out.push(format!(
            "Lighting: Sun ({casc}, shadows={}) · {} local light(s)",
            if l.sun_shadows_enabled { "on" } else { "off" },
            l.local_lights.len()
        ));
    }
    let changed_passes: Vec<&str> = passes
        .iter()
        .filter(|p| p.ran && p.changed)
        .map(|p| p.label.as_str())
        .collect();
    if !changed_passes.is_empty() {
        out.push(format!("GPU Passes: {}", changed_passes.join(" → ")));
    }
    let painted_gui: Vec<String> = meta
        .gui_layers
        .iter()
        .filter(|g| g.painted)
        .take(4)
        .map(|g| format!("{} ({})", g.path, g.layer))
        .collect();
    if !painted_gui.is_empty() {
        out.push(format!("2D GUI: {}", painted_gui.join(" · ")));
    }
    out
}

pub fn decode_texel(bytes: &[u8], fmt: TapFormat, exposure: f32) -> [f32; 4] {
    match fmt {
        TapFormat::SceneRgb10a2 => {
            let w = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let r = (w & 0x3FF) as f32 / 1023.0;
            let g = ((w >> 10) & 0x3FF) as f32 / 1023.0;
            let b = ((w >> 20) & 0x3FF) as f32 / 1023.0;
            let a = ((w >> 30) & 0x3) as f32 / 3.0;
            let scale = 4.0 / exposure.max(1e-4);
            [r * r * scale, g * g * scale, b * b * scale, a]
        }
        TapFormat::Rgba16Float => [
            f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]])),
            f16_to_f32(u16::from_le_bytes([bytes[2], bytes[3]])),
            f16_to_f32(u16::from_le_bytes([bytes[4], bytes[5]])),
            f16_to_f32(u16::from_le_bytes([bytes[6], bytes[7]])),
        ],
        TapFormat::DisplayRgba8 => [
            bytes[0] as f32 / 255.0,
            bytes[1] as f32 / 255.0,
            bytes[2] as f32 / 255.0,
            bytes[3] as f32 / 255.0,
        ],
    }
}

pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x3FF) as u32;
    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let mut f = frac;
        let mut e = 127 - 14;
        while (f & 0x400) == 0 {
            f <<= 1;
            e -= 1;
        }
        f &= 0x3FF;
        return f32::from_bits(sign | (e << 23) | (f << 13));
    }
    if exp == 31 {
        return f32::from_bits(sign | (0xFF << 23) | (frac << 13));
    }
    f32::from_bits(sign | ((exp + 127 - 15) << 23) | (frac << 13))
}

fn rgb_len(a: [f32; 4]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn rgb_diff(a: [f32; 4], b: [f32; 4]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

fn decode_shader_probe(bytes: &[u8]) -> ShaderProbeReport {
    if bytes.len() < 16 {
        return ShaderProbeReport {
            overdraw_count: 0,
            fragments: Vec::new(),
        };
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let n = (count as usize).min(PROBE_MAX_EVENTS);
    let mut fragments = Vec::with_capacity(n);
    for i in 0..n {
        let base = 16 + i * 192;
        if base + 192 > bytes.len() {
            break;
        }
        let v = |slot: usize| -> [f32; 4] {
            let o = base + slot * 16;
            [
                f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()),
                f32::from_le_bytes(bytes[o + 4..o + 8].try_into().unwrap()),
                f32::from_le_bytes(bytes[o + 8..o + 12].try_into().unwrap()),
                f32::from_le_bytes(bytes[o + 12..o + 16].try_into().unwrap()),
            ]
        };
        let meta = v(0);
        let albedo_rough = v(1);
        let normal_f0 = v(2);
        let ambient_sky = v(3);
        let outdoor_lgsun = v(4);
        let env_diff_shadow = v(5);
        let env_spec_fog = v(6);
        let sun_diff = v(7);
        let sun_spec = v(8);
        let local_diff = v(9);
        let local_spec = v(10);
        let out_rgb = v(11);

        let stage_id = meta[0].round() as u32;
        let stage = match stage_id {
            1 => "part",
            2 => "part_low",
            3 => "decal_low",
            4 => "terrain",
            5 => "sky",
            6 => "water",
            7 => "grass",
            _ => "unknown",
        }
        .to_string();
        let flags = decode_probe_flags(meta[1].round() as u32);
        fragments.push(ShaderFragmentSample {
            stage,
            flags,
            depth: meta[2],
            albedo: [albedo_rough[0], albedo_rough[1], albedo_rough[2]],
            normal: [normal_f0[0], normal_f0[1], normal_f0[2]],
            roughness: albedo_rough[3],
            metallic_f0: normal_f0[3],
            alpha: meta[3],
            ambient: [ambient_sky[0], ambient_sky[1], ambient_sky[2]],
            outdoor_sky: [outdoor_lgsun[0], outdoor_lgsun[1], outdoor_lgsun[2]],
            env_diffuse: [env_diff_shadow[0], env_diff_shadow[1], env_diff_shadow[2]],
            env_specular: [env_spec_fog[0], env_spec_fog[1], env_spec_fog[2]],
            sun_diffuse: [sun_diff[0], sun_diff[1], sun_diff[2]],
            sun_specular: [sun_spec[0], sun_spec[1], sun_spec[2]],
            shadow_factor: env_diff_shadow[3],
            skylight: ambient_sky[3],
            lightgrid_sun: outdoor_lgsun[3],
            local_diffuse: [local_diff[0], local_diff[1], local_diff[2]],
            local_specular: [local_spec[0], local_spec[1], local_spec[2]],
            fog_factor: env_spec_fog[3],
            output_linear: [out_rgb[0], out_rgb[1], out_rgb[2]],
        });
    }
    ShaderProbeReport {
        overdraw_count: count,
        fragments,
    }
}

pub fn decode_probe_flags(bits: u32) -> Vec<String> {
    let table: [(u32, &str); 11] = [
        (1 << 0, "PBR"),
        (1 << 1, "MaterialLQ"),
        (1 << 2, "VoxelSun"),
        (1 << 3, "Reflective"),
        (1 << 4, "Glass"),
        (1 << 5, "Neon"),
        (1 << 6, "Textured"),
        (1 << 7, "Fog"),
        (1 << 8, "ShadowMap"),
        (1 << 9, "Transparent"),
        (1 << 10, "Emissive"),
    ];
    let mut out = Vec::new();
    for (mask, name) in table {
        if (bits & mask) != 0 {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rgb10a2_matches_studio_sqrt() {
        // Encoded 0.5 -> linear 0.25 * (4.0 / 1.0) = 1.0
        let ch = (0.5f32 * 1023.0).round() as u32;
        let word = ch | (ch << 10) | (ch << 20) | (3u32 << 30);
        let rgba = decode_texel(&word.to_le_bytes(), TapFormat::SceneRgb10a2, 1.0);
        assert!((rgba[0] - 1.0).abs() < 0.01);
        assert!((rgba[3] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn decode_f16_basics() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0xC000) - (-2.0)).abs() < 1e-6);
        assert!((f16_to_f32(0x3800) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn decode_flags_works() {
        let f = decode_probe_flags((1 << 0) | (1 << 4) | (1 << 7));
        assert_eq!(f, vec!["PBR", "Glass", "Fog"]);
    }
}
