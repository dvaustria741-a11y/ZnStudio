//! The renderer on this machine's OpenGL adapter, where there is one (Mesa
//! on Linux, the Windows GL driver of an HD 4600): what WGPU_BACKEND=gl runs.
//! Its own test binary: on an NVIDIA driver, once a GL device has
//! been dropped, the next Vulkan or D3D12 device made in the same process
//! hangs or comes back lost.

use egui_wgpu::wgpu;

#[test]
fn renderer_builds_on_opengl() {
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
}
