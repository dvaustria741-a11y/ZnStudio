//! `--headless` / `--no-render`: run the app with no window, no compositor
//! and no display server (no gamescope or Xvfb wrapper).
//!
//! `--headless` makes a wgpu device without a surface and paints each egui
//! frame into an offscreen Rgba8Unorm texture the size of `--window WxH`;
//! `ViewportCommand::Screenshot` reads that texture back and answers with an
//! `Event::Screenshot` the next frame, as eframe does for a window, so the
//! harness (--shots, --screenshot) is the same code. `--no-render` makes no
//! device at all: simulation, scripts, physics and audio state run, egui
//! lays the frame out, nothing is drawn, and screenshots come back empty
//! (the harness writes no picture, only the log and frame times).
//!
//! Frames are paced at 60 Hz (a display's vsync, which a windowed test run
//! gets from gamescope), or at `RUSTUDIO_HEADLESS_HZ`, except under --bench
//! without it, which measures unpaced. A run that only takes a picture of the
//! edit view leaves the waits out while nothing is loading; the run's clock
//! goes on as if it had waited (sim_clock::skip).
//!
//! `--device-scale S` draws at a device pixel scale, as a Roblox client on a
//! HiDPI display: the GUI lays out in the `--window WxH` logical points and
//! the frame (and every shot) is W × S by H × S device px, the egui pixels
//! per point being S.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_wgpu::wgpu;

pub struct Options {
    /// The window in logical points (`--window WxH`).
    pub size: [u32; 2],
    pub render: bool,
    pub paced: bool,
    /// Device px per logical point (`--device-scale`, 1 without it).
    pub scale: f32,
}

/// `--device-scale S`: a positive device pixel scale up to 8 (Roblox
/// clients run at 1, 1.25, 1.5, 2, 3 ...).
pub fn parse_device_scale(v: &str) -> Option<f32> {
    v.parse::<f32>().ok().filter(|s| s.is_finite() && *s > 0.0 && *s <= 8.0)
}

/// The wgpu device as eframe would make it (rustudio's limits and
/// features: main.rs), without a surface.
fn render_state(config: &egui_wgpu::WgpuConfiguration) -> Result<egui_wgpu::RenderState, String> {
    pollster::block_on(async {
        let instance = config.wgpu_setup.new_instance().await;
        egui_wgpu::RenderState::create(config, &instance, None, egui_wgpu::RendererOptions::default())
            .await
            .map_err(|e| e.to_string())
    })
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

fn target(rs: &egui_wgpu::RenderState, size: [u32; 2]) -> Target {
    let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen frame"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: rs.target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    Target { texture, view }
}

/// The frame's pixels (the same conversion as egui_wgpu's window capture).
fn read_back(rs: &egui_wgpu::RenderState, t: &Target, size: [u32; 2]) -> egui::ColorImage {
    let [w, h] = size;
    let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("offscreen readback"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = rs.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        t.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    rs.queue.submit([enc.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = rs.device.poll(wgpu::PollType::wait_indefinitely());
    if !matches!(rx.recv(), Ok(Ok(()))) {
        return egui::ColorImage::new([0, 0], Vec::new());
    }
    let order = match rs.target_format {
        wgpu::TextureFormat::Bgra8Unorm => [2, 1, 0, 3],
        _ => [0, 1, 2, 3],
    };
    let Ok(data) = slice.get_mapped_range() else {
        return egui::ColorImage::new([0, 0], Vec::new());
    };
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        let r = &data[y * row as usize..][..w as usize * 4];
        for p in r.chunks_exact(4) {
            pixels.push(egui::Color32::from_rgba_premultiplied(p[order[0]], p[order[1]], p[order[2]], p[order[3]]));
        }
    }
    drop(data);
    buffer.unmap();
    egui::ColorImage::new([w as usize, h as usize], pixels)
}

/// Runs the app until it asks to close; returns the exit code.
pub fn run<A: eframe::App>(
    config: egui_wgpu::WgpuConfiguration,
    opts: Options,
    make: impl FnOnce(&egui::Context, Option<egui_wgpu::RenderState>) -> A,
    mut draw: impl FnMut(&mut A, &mut egui::Ui),
    mut skips_wait: impl FnMut(&mut A) -> bool,
) -> i32 {
    let ctx = egui::Context::default();
    let rs = if opts.render {
        match render_state(&config) {
            Ok(rs) => Some(rs),
            Err(e) => {
                eprintln!("--headless: no GPU device without a window: {e}");
                return 1;
            }
        }
    } else {
        None
    };
    let atlas_device_limit = rs.as_ref().map(|rs| rs.device.limits().max_texture_dimension_2d as usize);
    let mut font_limit = None;
    let scale = if opts.scale.is_finite() && opts.scale > 0.0 { opts.scale } else { 1.0 };
    // (device px: the window's logical points times the scale)
    let size = [
        ((opts.size[0].max(1) as f32 * scale).round() as u32).max(1),
        ((opts.size[1].max(1) as f32 * scale).round() as u32).max(1),
    ];
    let points = egui::vec2(size[0] as f32 / scale, size[1] as f32 / scale);
    let frame = rs.as_ref().map(|rs| target(rs, size));
    let mut app = make(&ctx, rs.clone());
    let start = rustudio_core::sim_clock::now();
    // RUSTUDIO_HEADLESS_HZ: another display rate (a 144 Hz monitor's vsync).
    let hz = std::env::var("RUSTUDIO_HEADLESS_HZ")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|hz| hz.is_finite() && *hz > 1e-6)
        .unwrap_or(60.0);
    let period = Duration::from_secs_f64(1.0 / hz);
    let mut next = Instant::now();
    let mut events: Vec<egui::Event> = vec![egui::Event::WindowFocused(true)];
    loop {
        let egui_time = rustudio_core::sim_clock::since(start).as_secs_f64();
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
            time: Some(egui_time),
            predicted_dt: rustudio_core::sim_clock::dt().unwrap_or_else(|| period.as_secs_f32()),
            max_texture_side: font_limit,
            focused: true,
            events: std::mem::take(&mut events),
            ..Default::default()
        };
        {
            let v = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            v.native_pixels_per_point = Some(scale);
            v.focused = Some(true);
            v.inner_rect = raw.screen_rect;
            v.outer_rect = raw.screen_rect;
            v.monitor_size = Some(points);
        }
        app.raw_input_hook(&ctx, &mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            draw(&mut app, ui);
            // RawInput defaults to a 2048 atlas offscreen. Keep its packing
            // for small scenes, but grow to the device limit when epaint
            // would otherwise discard the full atlas and start over.
            if font_limit.is_none() {
                if let Some(limit) = atlas_device_limit {
                    if ctx.fonts(|fonts| {
                        fonts.options().max_texture_side < limit && fonts.font_atlas_fill_ratio() > 0.8
                    }) {
                        font_limit = Some(limit);
                    }
                }
            }
        });
        // (epaint's debug builds assert that a TexturesDelta was handled
        // before it is dropped: applied below where there is a GPU, and
        // there is nothing to apply it to without one)
        let mut textures_delta = std::mem::take(&mut out.textures_delta);
        let mut close = false;
        let mut shots = Vec::new();
        for (_, v) in out.viewport_output.iter() {
            for c in &v.commands {
                match c {
                    egui::ViewportCommand::Close => close = true,
                    egui::ViewportCommand::Screenshot(data) => shots.push(data.clone()),
                    _ => {}
                }
            }
        }
        let ppp = out.pixels_per_point;
        if let (Some(rs), Some(t)) = (rs.as_ref(), frame.as_ref()) {
            let jobs = ctx.tessellate(out.shapes, ppp);
            let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: ppp };
            // (egui shows the viewport texture the frame drew: its commands
            // are submitted first)
            rustudio_render::render_thread::wait();
            let encode = rustudio_core::bench::scope("offscreen_egui_encode");
            let mut renderer = rs.renderer.write();
            for (id, deltas) in &textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(&rs.device, &rs.queue, *id, delta);
                }
            }
            let mut enc = rs.device.create_command_encoder(&Default::default());
            let extra = renderer.update_buffers(&rs.device, &rs.queue, &mut enc, &jobs, &screen);
            {
                let pass = wgpu::RenderPassDescriptor {
                    label: Some("offscreen egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &t.view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                };
                renderer.render_to_texture(&rs.device, &mut enc, &t.texture, pass, &jobs, &screen);
            }
            let commands = enc.finish();
            drop(encode);
            {
                let _submit = rustudio_core::bench::scope("offscreen_egui_submit");
                rustudio_render::gpu_timing::submit_finished(&rs.device, &rs.queue, "gpu: egui (offscreen)", extra.into_iter().chain([commands]));
            }
            for id in &textures_delta.free {
                renderer.free_texture(id);
            }
            drop(renderer);
            if !shots.is_empty() {
                let image = Arc::new(read_back(rs, t, size));
                for user_data in shots {
                    events.push(egui::Event::Screenshot {
                        viewport_id: egui::ViewportId::ROOT,
                        user_data,
                        image: image.clone(),
                    });
                }
            } else {
                // Wall time waiting for this submission, including driver
                // callbacks and queue contention. GPU timestamps measure a
                // different interval and must not be added to this one.
                let _wait = rustudio_core::bench::scope("offscreen_gpu_wait");
                let _ = rs.device.poll(wgpu::PollType::wait_indefinitely());
            }
        } else {
            // No GPU: the harness gets an empty picture (it writes none).
            for user_data in shots {
                events.push(egui::Event::Screenshot {
                    viewport_id: egui::ViewportId::ROOT,
                    user_data,
                    image: Arc::new(egui::ColorImage::new([0, 0], Vec::new())),
                });
            }
        }
        textures_delta.clear();
        if close {
            app.on_exit();
            return 0;
        }
        if opts.paced {
            // RunService:setThrottleFramerateEnabled(true): at most APP_THROTTLE_FPS.
            let step = if rustudio_engine::runtime::THROTTLE_FRAMERATE.load(std::sync::atomic::Ordering::Relaxed) {
                period.max(Duration::from_secs_f32(1.0 / rustudio_core::mech::APP_THROTTLE_FPS))
            } else {
                period
            };
            next += step;
            let skips = skips_wait(&mut app);
            let now = Instant::now();
            if next > now {
                if skips {
                    rustudio_core::sim_clock::skip(next - now);
                    next = now;
                } else {
                    std::thread::sleep(next - now);
                }
            } else if now - next > step * 4 {
                // (fell behind: don't run a burst of catch-up frames)
                next = now;
            }
        }
    }
}

/// The interactive window presents in mailbox mode (Settings > rustudio >
/// Performance > Presentation, `RUSTUDIO_PERF_PRESENT=fifo` forces Fifo).
pub fn interactive_mailbox() -> bool {
    rustudio_core::rustudio_settings::performance_value("present") != "fifo"
}

fn memory_hints(
    backend: egui_wgpu::wgpu::Backend,
    android32: bool,
    android_low_ram: bool,
) -> egui_wgpu::wgpu::MemoryHints {
    use egui_wgpu::wgpu::{Backend, MemoryHints};
    if backend == Backend::Vulkan {
        if android32 {
            // gpu-allocator maps the entire host-visible block. Growing to 32 MiB
            // can exhaust contiguous address space even for a tiny staging write.
            // wgpu 30 takes the two endpoints as min/max, and halves both for host.
            let bytes = rustudio_core::mech::ANDROID32_VULKAN_BLOCK_BYTES;
            return MemoryHints::Manual { suballocated_device_memory_block_size: bytes..bytes };
        }
        if android_low_ram {
            // <= 4 GiB 64-bit Android devices share RAM with the GPU; bound
            // suballocation blocks to 16 MiB (8 MiB host-visible) instead of
            // gpu-allocator's 64 MiB default to avoid StagingBelt/texture OOMs.
            let bytes: u64 = 16 << 20;
            return MemoryHints::Manual { suballocated_device_memory_block_size: bytes..bytes };
        }
    }
    MemoryHints::MemoryUsage
}

pub fn wgpu_options(bench_mode: bool) -> egui_wgpu::WgpuConfiguration {
    egui_wgpu::WgpuConfiguration {
        wgpu_setup: {
            let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
            // wgpu's build-config flags turn the Khronos validation layer on
            // in every debug-assertions build (the dev profile): it checked
            // every GPU call on the render thread and tore the device down
            // under it at exit (a SIGSEGV in libVkLayer_khronos_validation
            // while the render thread freed a buffer).
            // Discard HAL labels by default as well: wgpu-hal's GLES backend
            // forwards labels to `glPushDebugGroup`, which SIGSEGVs inside
            // `libGLESv2_adreno.so` (`strlcpy`) on Android Adreno GLES drivers.
            // WGPU_VALIDATION=1 / WGPU_DEBUG=1 still turn them on.
            let base_flags = if std::env::var_os("WGPU_DEBUG").is_some() {
                egui_wgpu::wgpu::InstanceFlags::empty()
            } else {
                egui_wgpu::wgpu::InstanceFlags::DISCARD_HAL_LABELS
            };
            setup.instance_descriptor.flags = base_flags.with_env();
            #[cfg(target_os = "android")]
            if egui_wgpu::wgpu::Backends::from_env().is_none() {
                // Start with a Vulkan-only instance on Android so `create_surface`
                // never registers both Vulkan (`vkCreateAndroidSurfaceKHR`) and
                // EGL (`ANativeWindow_setBuffersGeometry`) on the same
                // `ANativeWindow` (which makes `eglCreateWindowSurface` fail with
                // `BadAlloc`/`BadSurface` if GLES is chosen). `egui_wgpu::winit`
                // cleanly drops the Vulkan surface and falls back to a GL-only
                // instance if Vulkan cannot initialize on a device.
                setup.instance_descriptor.backends = egui_wgpu::wgpu::Backends::VULKAN;
            }
            #[cfg(target_os = "windows")]
            if egui_wgpu::wgpu::Backends::from_env().is_none() {
                // Start with a DX12-only instance on Windows so `wgpu::Instance::new()`
                // never eagerly initializes OpenGL/WGL (whose `wgpu-hal WGL Instance
                // Thread` uses a 256 KiB stack that overflows on Windows 11 with modern
                // OpenGL ICDs / overlay hooks) or broken third-party implicit Vulkan
                // layers. `egui_wgpu::winit` lazily falls back to Vulkan, OpenGL, and
                // finally DX12 WARP when DX12 has no usable hardware GPU.
                setup.instance_descriptor.backends = egui_wgpu::wgpu::Backends::DX12;
            }
            let descriptor = setup.device_descriptor.clone();
            // A real GPU before a software one, a native API before
            // OpenGL (gpu_caps::rank_adapters): on Windows an HD 4600's GL
            // driver before WARP, its only DX12 adapter. The vendored
            // egui-wgpu tries the next one when a device can't be made.
            setup.native_adapter_selector = Some(std::sync::Arc::new(|adapters, surface| {
                let ranked = rustudio_render::gpu_caps::rank_adapters(adapters, surface);
                #[cfg(target_os = "android")]
                if egui_wgpu::wgpu::Backends::from_env().is_none() {
                    let mut skipped: Option<(String, &'static str)> = None;
                    for adapter in ranked {
                        let info = adapter.get_info();
                        if let Some(reason) = rustudio_render::gpu_caps::android_vulkan_blocklist_reason(&info) {
                            skipped.get_or_insert((info.name, reason));
                            continue;
                        }
                        return Ok(adapter);
                    }
                    if let Some((name, reason)) = skipped {
                        return Err(format!("skipping Vulkan on {name}: {reason}"));
                    }
                    return Err(format!(
                        "no graphics adapter can draw to this window ({} found)",
                        adapters.len()
                    ));
                }
                ranked
                    .into_iter()
                    .next()
                    .ok_or_else(|| format!("no graphics adapter can draw to this window ({} found)", adapters.len()))
            }));
            setup.device_descriptor = std::sync::Arc::new(move |adapter| {
                let mut d = descriptor(adapter);
                // Only what the adapter offers (gpu_caps.rs): unchanged on a
                // capable GPU; OpenGL's 16 texture units, WARP's limits and
                // the like get the renderer's reduced binding set.
                d.required_limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
                // Studio HBAO writes its full-resolution R8 visibility UAV.
                d.required_features |= adapter.features() & egui_wgpu::wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
                let adapter_info = adapter.get_info();
                // Hardware per-fragment depth clamping for sun shadow cascades
                // (prevents giant parts like Baseplate from clipping out of cascade 0).
                // Skipped on PowerVR Rogue / A/B-Series Vulkan drivers where
                // depth clamping on depth-only passes can trigger TBDR faults.
                if !rustudio_render::gpu_caps::skip_depth_clip_control(&adapter_info) {
                    d.required_features |= adapter.features() & egui_wgpu::wgpu::Features::DEPTH_CLIP_CONTROL;
                }
                // Texture formats and sampler modes ReShade effects ask for.
                #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
                {
                    d.required_features |= adapter.features() & rustudio_render::reshade::WANTED_FEATURES;
                }
                // RUSTUDIO_GPU_TIMING: timestamp queries (gpu_timing.rs).
                // Skipped on PowerVR Rogue / A/B-Series Vulkan drivers to avoid
                // per-frame query resolves and `"gpu timing read"` map_async
                // readbacks on TBDR drivers.
                if !rustudio_render::gpu_caps::skip_timestamp_queries(&adapter_info) {
                    d.required_features |= rustudio_render::gpu_timing::features(adapter.features());
                }
                // The driver's pipeline cache, kept between runs (Vulkan;
                // pipeline_cache.rs): a second start skips the shader compiles
                // of its first. Skipped on PowerVR / low-limit Android Vulkan
                // drivers whose pipeline-cache IO crashes on launch.
                if !rustudio_render::gpu_caps::skip_pipeline_cache(&adapter_info, &adapter.limits()) {
                    d.required_features |= adapter.features() & egui_wgpu::wgpu::Features::PIPELINE_CACHE;
                }
                // GPU memory in blocks sized for memory use (8-64 MB), not
                // wgpu's default 128-256 MB device blocks: the allocator keeps
                // its last empty block, so a 1440 island settled 2.18-2.19 GB
                // with them and 1.79-1.81 GB with these, with the same frame
                // instructions, GPU time and texture load time (RX 9070,
                // Vulkan; Windows RTX 3070: 1.83-2.09 -> 1.58-1.61 GB).
                // RUSTUDIO_GPU_MEMORY=performance: wgpu's default blocks.
                if std::env::var("RUSTUDIO_GPU_MEMORY").ok().as_deref() != Some("performance") {
                    d.memory_hints = memory_hints(
                        adapter_info.backend,
                        cfg!(all(target_os = "android", target_pointer_width = "32")),
                        rustudio_render::gpu_caps::android_is_low_ram(),
                    );
                }
                d
            });
            egui_wgpu::WgpuSetup::CreateNew(setup)
        },
        surface: egui_wgpu::SurfaceConfig {
            // No vsync when measuring or driven for captures: a shot waits
            // for a few frames after each camera move.
            present_mode: if bench_mode || std::env::var_os("RUSTUDIO_CONTROL").is_some() {
                egui_wgpu::wgpu::PresentMode::AutoNoVsync
            } else if interactive_mailbox() {
                // Studio presents without waiting for the refresh (its
                // D3D11 frames run past the display rate with a higher
                // TaskSchedulerTargetFps) and paces them with its own
                // frame cap; composited, so nothing tears. Mailbox is the
                // tear-free equivalent; the vendored egui-wgpu falls back
                // to Fifo on a surface without it, and native_loop.rs
                // paces redraws. FIFO blocked a low-end laptop's main thread on
                // the GPU (a test place 24.6 -> 30.5 fps with mailbox).
                egui_wgpu::wgpu::PresentMode::Mailbox
            } else {
                egui_wgpu::wgpu::PresentMode::AutoVsync
            },
            ..egui_wgpu::SurfaceConfig::LOW_LATENCY
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_android32_vulkan_keeps_small_mapped_blocks() {
        use egui_wgpu::wgpu::{Backend, MemoryHints};
        let MemoryHints::Manual { suballocated_device_memory_block_size: block } =
            super::memory_hints(Backend::Vulkan, true, false)
        else {
            panic!("32-bit Android must constrain Vulkan block growth");
        };
        assert_eq!((block.start, block.end), (8 << 20, 8 << 20));
        let MemoryHints::Manual { suballocated_device_memory_block_size: low_ram_block } =
            super::memory_hints(Backend::Vulkan, false, true)
        else {
            panic!("<= 4 GiB 64-bit Android must constrain Vulkan block growth");
        };
        assert_eq!((low_ram_block.start, low_ram_block.end), (16 << 20, 16 << 20));
        assert!(matches!(super::memory_hints(Backend::Gl, true, true), MemoryHints::MemoryUsage));
        assert!(matches!(super::memory_hints(Backend::Vulkan, false, false), MemoryHints::MemoryUsage));
    }

    /// A debug-assertions build (the dev profile, these tests) creates its
    /// GPU instance without the validation layer and debug labels; only
    /// WGPU_VALIDATION / WGPU_DEBUG turn them on.
    #[test]
    fn dev_builds_create_the_gpu_without_validation() {
        if std::env::var_os("WGPU_VALIDATION").is_some() || std::env::var_os("WGPU_DEBUG").is_some() {
            return;
        }
        let egui_wgpu::WgpuSetup::CreateNew(setup) = super::wgpu_options(false).wgpu_setup else {
            panic!("the player creates its own GPU instance");
        };
        let checks = egui_wgpu::wgpu::InstanceFlags::VALIDATION | egui_wgpu::wgpu::InstanceFlags::DEBUG;
        assert!(!setup.instance_descriptor.flags.intersects(checks), "{:?}", setup.instance_descriptor.flags);
        assert!(
            setup
                .instance_descriptor
                .flags
                .contains(egui_wgpu::wgpu::InstanceFlags::DISCARD_HAL_LABELS),
            "HAL labels must be discarded by default to avoid Adreno GLES glPushDebugGroup crashes: {:?}",
            setup.instance_descriptor.flags
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_defaults_to_dx12_without_eager_gl() {
        if egui_wgpu::wgpu::Backends::from_env().is_some() {
            return;
        }
        let egui_wgpu::WgpuSetup::CreateNew(setup) = super::wgpu_options(false).wgpu_setup else {
            panic!("the player creates its own GPU instance");
        };
        assert_eq!(setup.instance_descriptor.backends, egui_wgpu::wgpu::Backends::DX12);
    }
}
