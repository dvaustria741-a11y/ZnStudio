//! The renderer on this machine's OpenGL adapter, where there is one (Mesa
//! on Linux, the Windows GL driver of an HD 4600): what WGPU_BACKEND=gl runs.
//! Its own test binary: on an NVIDIA driver, once a GL device has
//! been dropped, the next Vulkan or D3D12 device made in the same process
//! hangs or comes back lost.

use std::sync::{Mutex, OnceLock};

use egui_wgpu::wgpu;

struct GlesErrorCapture;

static GLES_ERRORS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

impl log::Log for GlesErrorCapture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Error && metadata.target().starts_with("wgpu_hal::gles")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let msg = format!("{}: {}", record.target(), record.args());
            if let Some(list) = GLES_ERRORS.get() {
                if let Ok(mut guard) = list.lock() {
                    guard.push(msg);
                }
            }
        }
    }

    fn flush(&self) {}
}

#[test]
fn renderer_builds_on_opengl() {
    let _ = GLES_ERRORS.set(Mutex::new(Vec::new()));
    let _ = log::set_logger(&GlesErrorCapture);
    log::set_max_level(log::LevelFilter::Error);

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let Ok(adapter) = rustudio_render::gpu_caps::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        eprintln!("no OpenGL adapter here: skipped");
        return;
    };
    rustudio_render::render::gpu_check::build_and_draw(&instance, &adapter, None);

    // OpenGL uses a single GL context lock (1 s timeout on Windows WGL):
    // verify the renderer enabled single-threaded GPU mode and that lightgrid
    // uploads pack CPU bytes instead of mapping a wgpu::Buffer off-thread.
    assert!(rustudio_render::render_thread::is_inline());
    assert!(egui_wgpu::prewarm::single_thread_gpu());

    let limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
    let (device, queue) = rustudio_render::gpu_caps::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: limits,
        required_features: adapter.features() & wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
        ..Default::default()
    }))
    .expect("OpenGL device");
    assert!(rustudio_render::gpu_caps::single_context_backend(&device));
    let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
    let mut renderer = rustudio_render::render::Renderer::with_caps(&device, &queue, &caps);
    let patch = rustudio_render::lightgrid::LocalPatch {
        lo: [0, 0, 0],
        hi: [3, 3, 3],
        data: vec![0x7Fu8; 4 * 4 * 4 * 4],
    };
    let upload = rustudio_render::lightgrid_gpu::GridUpload::of_patches(&device, &[patch]);
    assert!(!upload.is_empty());
    assert!(upload.uses_cpu_bytes());
    renderer.upload_lightgrid(upload);

    // Regression test for P0 GLES material texture corruption:
    // dirty GL texture unit 0's GL_TEXTURE_2D target via a bright-magenta 2D
    // mipgen pass (like egui's font atlas), then generate mips 1..2 for every
    // layer (layer 0 AND layers > 0) of a 4-layer D2Array texture. Every mip
    // must match its own array layer and never sample the stale 2D texture,
    // with zero wgpu_hal::gles errors (neither binding/heuristic errors nor GL
    // API errors).
    if let Some(list) = GLES_ERRORS.get() {
        list.lock().unwrap().clear();
    }
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut mipgen = egui_wgpu::mipgen::MipGenerator::new(&device);
    let decoy_2d = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gl mipgen 2d decoy"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let magenta: Vec<u8> = [255u8, 0, 255, 255].into_iter().cycle().take(4 * 4 * 4).collect();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &decoy_2d,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &magenta,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );

    let array_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gl mipgen d2array"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 3,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let layer_colors: [[u8; 4]; 4] = [
        [240, 20, 20, 255],
        [20, 220, 40, 200],
        [30, 50, 230, 150],
        [210, 180, 40, 100],
    ];
    for (layer, color) in layer_colors.iter().enumerate() {
        let level0: Vec<u8> = color.iter().copied().cycle().take(4 * 4 * 4).collect();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &array_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 0, z: layer as u32 },
                aspect: wgpu::TextureAspect::All,
            },
            &level0,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
            wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        );
    }

    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gl mipgen test") });
    mipgen.encode_layer(&device, &mut enc, &decoy_2d, 0, egui_wgpu::mipgen::MipMode::PremulSrgb, None, None);
    for layer in 0..4u32 {
        mipgen.encode_layer(&device, &mut enc, &array_tex, layer, egui_wgpu::mipgen::MipMode::Squared, None, None);
    }
    queue.submit([enc.finish()]);

    for (layer, expected) in layer_colors.iter().enumerate() {
        for read_mip in [1u32, 2u32] {
            let rw = 4 >> read_mip;
            let rh = 4 >> read_mip;
            let padded_bpr = 256u32;
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gl mipgen readback"),
                size: u64::from(padded_bpr * rh),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &array_tex,
                    mip_level: read_mip,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: layer as u32 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_bpr),
                        rows_per_image: Some(rh),
                    },
                },
                wgpu::Extent3d { width: rw, height: rh, depth_or_array_layers: 1 },
            );
            queue.submit([enc.finish()]);
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            rx.recv().unwrap().unwrap();
            let mapped = slice.get_mapped_range().unwrap();
            for y in 0..rh as usize {
                let row = y * padded_bpr as usize;
                for x in 0..rw as usize {
                    let px = &mapped[row + x * 4..row + x * 4 + 4];
                    for c in 0..4 {
                        assert!(
                            px[c].abs_diff(expected[c]) <= 2,
                            "OpenGL D2Array layer {layer} mip {read_mip} ({x},{y}) expected {expected:?}, got {px:?}"
                        );
                    }
                }
            }
            drop(mapped);
            buf.unmap();
        }
    }
    assert!(
        rustudio_render::gpu_caps::pop_error_scope(scope).is_none(),
        "wgpu validation error during OpenGL D2Array mipgen"
    );
    let gles_errors = GLES_ERRORS
        .get()
        .map(|m| m.lock().unwrap().clone())
        .unwrap_or_default();
    assert!(
        gles_errors.is_empty(),
        "unexpected wgpu_hal::gles errors during OpenGL test:\n{}",
        gles_errors.join("\n")
    );

    // Verify the lightweight 16x16 3D Reverse-Z render self-test probe passes on OpenGL.
    rustudio_render::gpu_caps::probe_gles_3d_render(&adapter, &device, &queue)
        .expect("OpenGL 3D Reverse-Z render probe should pass");

    // Verify full Renderer pixel output under PowerVR tight_bindings + Quality Level 1
    // (opaque_low + terrain_low + empty @group(2) glass_bg + Reverse-Z sky pass).
    let mut tight_caps = caps.clone();
    tight_caps.name = "PowerVR B-Series BXM-8-256".into();
    assert!(tight_caps.tight_bindings());
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut tight_r = rustudio_render::render::Renderer::with_caps(&device, &queue, &tight_caps);
    let rs = egui_wgpu::RenderState {
        adapter: adapter.clone(),
        available_adapters: vec![adapter.clone()],
        instance: instance.clone(),
        device: device.clone(),
        queue: queue.clone(),
        target_format: wgpu::TextureFormat::Rgba8Unorm,
        renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
            &device,
            wgpu::TextureFormat::Rgba8Unorm,
            Default::default(),
        ))),
        surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
    };

    let cam = glam::Vec3::new(0.0, 6.0, 14.0);
    let view = glam::Mat4::look_at_rh(cam, glam::Vec3::new(0.0, 2.0, 0.0), glam::Vec3::Y);
    let view_rel = glam::Mat4::look_to_rh(glam::Vec3::ZERO, (glam::Vec3::new(0.0, 2.0, 0.0) - cam).normalize(), glam::Vec3::Y);
    let proj_rev = glam::Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let proj_ord = glam::Mat4::perspective_rh(1.0, 16.0 / 9.0, 0.1, 1000.0);

    let mut globals: rustudio_render::render::Globals = bytemuck::Zeroable::zeroed();
    globals.view_proj = (proj_rev * view_rel).to_cols_array_2d();
    globals.inv_view_proj = (proj_rev * view_rel).inverse().to_cols_array_2d();
    globals.cam_pos = [cam.x, cam.y, cam.z, 0.0];
    let sun = glam::Vec3::new(0.3, 0.8, 0.4).normalize();
    globals.sun_dir = [sun.x, sun.y, sun.z, 1.0];
    globals.sun_color = [1.0, 1.0, 1.0, 0.0];
    globals.ambient = [0.4, 0.4, 0.4, 0.0];
    globals.outdoor = [0.4, 0.4, 0.4, 1.0];
    globals.low_ambient = [0.45, 0.45, 0.45, 16.0];
    globals.low_outdoor = [0.4, 0.4, 0.4, 1.0];
    globals.sky_top = [0.1, 0.35, 0.9, 1.0];
    globals.sky_horizon = [0.55, 0.72, 0.95, 1.0];
    globals.sky_tint = [1.0, 1.0, 1.0, 1.0];
    globals.params = [0.0, 1.0, 0.0, 0.0];
    globals.fog = [0.0, 1000.0, 0.0, 1.0];
    globals.perf = [1.0, 0.0, 0.0, 0.0];

    let mut doc = rustudio_core::doc::Document::new_place();
    let mut scene = rustudio_render::scene::Scene::default();
    scene.sync(&mut doc);
    let red_block = rustudio_render::render::PartDraw {
        xf: rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, 2.5, 0.0), rot: glam::Mat3::IDENTITY },
        size: glam::Vec3::new(5.0, 5.0, 5.0),
        color: [0.95, 0.05, 0.05],
        alpha: 1.0,
        material: 2.0, // SmoothPlastic -> hits fs_part_opaque_low
        mesh: rustudio_render::render::MeshKind::Block,
        custom_mesh: None,
        ..scene.parts[0].draw
    };
    tight_r.set_item(rbx_dom_weak::types::Ref::new(), vec![red_block]);

    // Add a solid terrain quad across the lower foreground.
    let tv = |pos: [f32; 3], corner: i8| rustudio_core::terrain::TerrainVertex {
        pos,
        normal: [0, 127, 0, corner],
        palette: [0, 0, 0, 0],
        axis: [8, 8, 8, 0],
        rand: [0, 0, 0, 0],
        wind_local: [0.0, 0.0, 0.0, 0.0],
    };
    let terrain_verts = vec![
        tv([-20.0, -1.0, -20.0], 0), tv([-20.0, -1.0, 20.0], 1), tv([20.0, -1.0, 20.0], 2),
        tv([-20.0, -1.0, -20.0], 0), tv([20.0, -1.0, 20.0], 1), tv([20.0, -1.0, -20.0], 2),
    ];
    tight_r.set_terrain_chunk(&device, [0, 0, 0], &terrain_verts);

    let cascades = rustudio_render::sun_shadow::cascades(cam, (glam::Vec3::new(0.0, 2.0, 0.0) - cam).normalize(), [0.5, 0.9], sun, 0.2);
    let frame = rustudio_render::render::Frame {
        globals,
        postfx: Default::default(),
        quality: Some(rustudio_render::quality::Profile::at(1)),
        cull_view_proj: proj_ord * view,
        fov_y: 1.0,
        lights: &[],
        shadows: false,
        immediate_shadows: false,
        sun_cascades: cascades,
        lines: &[],
        sky: true,
        water: Default::default(),
        clouds: None,
        probe: None,
        wireframe: false,
        adorn: &[],
    };
    tight_r.render(&rs, [160, 90], &frame);
    tight_r.finish_frame(&rs);
    let (w, h, pixels) = tight_r.read_frame(&rs).expect("tight GLES frame readback");
    let px = |x: u32, y: u32| -> [u8; 4] {
        let o = ((y * w + x) * 4) as usize;
        [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]]
    };
    let center = px(w / 2, h / 2);
    let sky_top = px(w / 2, 4);
    assert!(
        center[0] > center[2].saturating_add(60),
        "expected red SmoothPlastic part at center under tight GLES Level 1, got center={center:?} sky={sky_top:?}"
    );
    assert!(
        sky_top[2] > sky_top[0].saturating_add(30),
        "expected blue sky at top under tight GLES Level 1, got sky={sky_top:?} center={center:?}"
    );
    assert!(
        rustudio_render::gpu_caps::pop_error_scope(scope).is_none(),
        "wgpu validation error during tight GLES Level 1 render"
    );
    let gles_errors = GLES_ERRORS
        .get()
        .map(|m| m.lock().unwrap().clone())
        .unwrap_or_default();
    assert!(
        gles_errors.is_empty(),
        "unexpected wgpu_hal::gles errors during tight GLES Level 1 render:\n{}",
        gles_errors.join("\n")
    );
}
