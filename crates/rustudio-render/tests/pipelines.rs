//! Every pipeline the app compiles in the background at startup, for both
//! sample counts, on this machine's GPU or its software adapter. The other
//! tests compile only what they draw. Its own test binary: a unit test that
//! reports the GPU out of memory would stop the compiling early.

use egui_wgpu::wgpu;

#[test]
fn every_prebuilt_pipeline_compiles() {
    // OpenGL never prebuilds. (No debug flags: on DX12, FXC then optimizes
    // as in release builds; see dx12.rs.)
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        flags: wgpu::InstanceFlags::empty(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let Ok(adapter) = rustudio_render::gpu_caps::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        eprintln!("no GPU adapter here: skipped");
        return;
    };
    rustudio_render::render::gpu_check::prebuild_every_pipeline(&adapter);
}
