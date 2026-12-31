//! Runs small effects on pictures with known pixels. Skipped without a GPU.

use std::sync::mpsc::channel;

use super::*;

const SIZE: [u32; 2] = [64, 32];

const COMMON: &str = r#"
texture BackTex : COLOR;
texture DepthTex : DEPTH;
sampler Back { Texture = BackTex; };
sampler DepthS { Texture = DepthTex; };
void VS(uint id : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD)
{
	uv = float2(id == 2 ? 2 : 0, id == 1 ? 2 : 0);
	pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
#define PS(name) float4 name(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target
#define SIMPLE(tech, ps) technique tech { pass { VertexShader = VS; PixelShader = ps; } }
"#;

struct Bench {
    rs: egui_wgpu::RenderState,
    depth: wgpu::TextureView,
    lens: Lens,
}

fn bench() -> Option<Bench> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        eprintln!("no GPU adapter here: skipped");
        return None;
    };
    if adapter.get_info().backend == wgpu::Backend::Gl {
        eprintln!("OpenGL has no ReShade effects: skipped");
        return None;
    }
    let desc = wgpu::DeviceDescriptor {
        required_limits: crate::gpu_caps::required_limits(&adapter.limits()),
        required_features: adapter.features()
            & (WANTED_FEATURES | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
        ..Default::default()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&desc)).unwrap();
    let renderer = egui_wgpu::Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm, Default::default());
    let rs = egui_wgpu::RenderState {
        adapter: adapter.clone(),
        available_adapters: vec![adapter],
        instance,
        device,
        queue,
        target_format: wgpu::TextureFormat::Rgba8Unorm,
        renderer: Arc::new(egui::mutex::RwLock::new(renderer)),
        surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
    };
    let depth = depth(&rs, 0.0, 1);
    Some(Bench { rs, depth, lens: Lens { near: 0.1, ortho_far: None } })
}

/// A depth buffer with one value everywhere.
fn depth(rs: &egui_wgpu::RenderState, value: f32, samples: u32) -> wgpu::TextureView {
    let view = rs
        .device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("test depth"),
            size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: crate::render::DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let mut encoder = rs.device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &view,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(value), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    }));
    rs.queue.submit([encoder.finish()]);
    view
}

/// A pixel of the test picture.
fn pixel(x: u32, y: u32) -> [u8; 4] {
    [(x * 4) as u8, (y * 8) as u8, 100, 255]
}

fn config(text: &str, preset: &str) -> Config {
    files_config(vec![("Test.fx".to_owned(), text.as_bytes().to_vec())], preset)
}

fn files_config(mut files: Vec<(String, Vec<u8>)>, preset: &str) -> Config {
    files.push(("Common.fxh".to_owned(), COMMON.as_bytes().to_vec()));
    Config { library: Arc::new(Library::from_memory(files)), preset: Arc::new(Preset::parse(preset)) }
}

impl Bench {
    fn start(&self, config: Config) -> ReShade {
        let mut r = ReShade::new(&self.rs, None, config).expect("effects that run");
        r.chain_for(SIZE);
        r.wait();
        r
    }

    /// Runs the effects once on the test picture: its pixels, row by row.
    fn frame(&self, r: &mut ReShade, view: &mut Option<Box<ViewEffects>>, size: [u32; 2]) -> Vec<[u8; 4]> {
        use wgpu::TextureUsages as U;
        let device = &self.rs.device;
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let picture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test picture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            // (as the viewport's display texture, and to fill it)
            usage: U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST,
            view_formats: &[],
        });
        let pixels: Vec<u8> = (0..size[1]).flat_map(|y| (0..size[0]).flat_map(move |x| pixel(x, y))).collect();
        let row = |padded: bool| wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(if padded { (size[0] * 4).next_multiple_of(256) } else { size[0] * 4 }),
            rows_per_image: None,
        };
        self.rs.queue.write_texture(picture.as_image_copy(), &pixels, row(false), extent);
        let mut encoder = device.create_command_encoder(&Default::default());
        let picture_view = picture.create_view(&Default::default());
        r.encode(&self.rs, &mut encoder, view, &picture, &picture_view, &self.depth, self.lens);
        let stride = (size[0] * 4).next_multiple_of(256);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride * size[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let to = wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: row(true) };
        encoder.copy_texture_to_buffer(picture.as_image_copy(), to, extent);
        self.rs.queue.submit([encoder.finish()]);
        let (tx, rx) = channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();
        let data = buffer.slice(..).get_mapped_range().unwrap();
        let line = |y: u32| &data[(y * stride) as usize..][..(size[0] * 4) as usize];
        let out = (0..size[1]).flat_map(|y| line(y).chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]])).collect();
        assert_eq!(crate::gpu_caps::pop_error_scope(validation).map(|e| e.to_string()), None);
        out
    }

    /// The picture after an effect with everything in it turned on.
    #[track_caller]
    fn run(&self, text: &str, techniques: &str) -> Vec<[u8; 4]> {
        let text = format!("#include \"Common.fxh\"\n{text}");
        let mut r = self.start(config(&text, &format!("Techniques={techniques}")));
        let errors: Vec<_> = r.problems().iter().map(ToString::to_string).collect();
        assert!(errors.is_empty(), "{errors:#?}");
        self.frame(&mut r, &mut None, SIZE)
    }
}

#[track_caller]
fn check(got: &[[u8; 4]], tolerance: u8, want: impl Fn(u32, u32) -> [f32; 3]) {
    for (i, p) in got.iter().enumerate() {
        let (x, y) = (i as u32 % SIZE[0], i as u32 / SIZE[0]);
        let want = want(x, y).map(|v| v.clamp(0.0, 255.0).round() as u8);
        let near = |i: usize| p[i].abs_diff(want[i]) <= tolerance;
        assert!((0..3).all(near) && p[3] == 255, "at {x},{y}: {p:?}, not {want:?}");
    }
}

fn rgb(x: u32, y: u32) -> [f32; 3] {
    let [r, g, b, _] = pixel(x, y).map(f32::from);
    [r, g, b]
}

#[test]
fn a_colour_effect_changes_every_pixel() {
    let Some(b) = bench() else { return };
    let got = b.run("PS(Invert) { return 1 - tex2D(Back, uv); }\nSIMPLE(T, Invert)", "T@Test.fx");
    check(&got, 0, |x, y| rgb(x, y).map(|v| 255.0 - v));
}

#[test]
fn techniques_run_in_the_preset_s_order_on_each_other_s_result() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        uniform float By = 0.1;
        PS(Halve) { return tex2D(Back, uv) * 0.5; } SIMPLE(Halve, Halve)
        PS(Add) { return tex2D(Back, uv) + By; } SIMPLE(Add, Add)";
    let run = |preset: &str| {
        let mut r = b.start(config(text, preset));
        assert!(r.problems().is_empty());
        b.frame(&mut r, &mut None, SIZE)
    };
    // (the value of the uniform is the preset's too)
    let both = "Techniques=Add@Test.fx,Halve@Test.fx\nTechniqueSorting=Halve@Test.fx,Add@Test.fx\n[Test.fx]\nBy=0.2";
    check(&run(both), 1, |x, y| rgb(x, y).map(|v| v * 0.5 + 51.0));
    let other = "Techniques=Add@Test.fx,Halve@Test.fx\n[Test.fx]\nBy=0.2";
    check(&run(other), 1, |x, y| rgb(x, y).map(|v| (v + 51.0).min(255.0) * 0.5));
    let one = "Techniques=Halve@Test.fx";
    check(&run(one), 1, |x, y| rgb(x, y).map(|v| v * 0.5));
}

#[test]
fn passes_draw_into_textures_and_blend() {
    let Some(b) = bench() else { return };
    let text = "texture ATex { Width = BUFFER_WIDTH; Height = BUFFER_HEIGHT; Format = RGBA16F; };
        texture BTex { Width = BUFFER_WIDTH; Height = BUFFER_HEIGHT; Format = R8; };
        sampler A { Texture = ATex; MinFilter = POINT; MagFilter = POINT; }; sampler B { Texture = BTex; };
        void Split(float4 pos : SV_Position, float2 uv : TEXCOORD, out float4 a : SV_Target0, out float b : SV_Target1)
        { a = tex2D(Back, uv) * 4 - 1; b = 0.25; }
        PS(Join) { return float4((tex2D(A, uv).rgb + 1) / 4 * tex2D(B, uv).r * 2, 0.5); }
        technique T
        {
            pass { VertexShader = VS; PixelShader = Split; RenderTarget0 = ATex; RenderTarget1 = BTex; }
            pass { VertexShader = VS; PixelShader = Join; BlendEnable = true; SrcBlend = ONE; DestBlend = SRCALPHA; }
        }";
    // Half from the texture, plus half of what was there.
    check(&b.run(text, "T@Test.fx"), 1, |x, y| rgb(x, y).map(|v| v * 0.5 + v * 0.5));
}

#[test]
fn alpha_goes_from_pass_to_pass_but_not_out() {
    let Some(b) = bench() else { return };
    let text = "PS(Keep) { return float4(tex2D(Back, uv).rgb, 0.25); }
        PS(Use) { float4 c = tex2D(Back, uv); return float4(c.aaa, 0); }
        technique T { pass { VertexShader = VS; PixelShader = Keep; } pass { VertexShader = VS; PixelShader = Use; } }";
    // (`check` looks at the alpha of the result)
    check(&b.run(text, "T@Test.fx"), 1, |_, _| [63.75; 3]);
}

#[test]
fn mip_levels_follow_the_texture() {
    let Some(b) = bench() else { return };
    let text = "texture MTex { Width = 64; Height = 32; MipLevels = 6; Format = RGBA16F; };
        sampler M { Texture = MTex; };
        PS(Fill) { return pos.x < 32 ? 1.0 : 0.0; }
        PS(Show) { return float4(tex2Dlod(M, float4(0.5, 0.5, 0, 5)).r, tex2Dlod(M, float4(0.1, 0.5, 0, 3)).r, tex2Dsize(M, 5).x / 255.0, 1); }
        technique T
        {
            pass { VertexShader = VS; PixelShader = Fill; RenderTarget = MTex; }
            pass { VertexShader = VS; PixelShader = Show; }
        }";
    check(&b.run(text, "T@Test.fx"), 1, |_, _| [127.5, 255.0, 2.0]);
}

#[test]
fn a_stencil_limits_later_passes() {
    let Some(b) = bench() else { return };
    let text = "PS(Mark) { if (pos.x > 32) discard; return tex2D(Back, uv); }
        PS(White) { return 1; }
        technique T
        {
            pass { VertexShader = VS; PixelShader = Mark; StencilEnable = true; StencilPass = REPLACE; StencilRef = 1; }
            pass { VertexShader = VS; PixelShader = White; StencilEnable = true; StencilFunc = EQUAL; StencilRef = 1; }
        }";
    check(&b.run(text, "T@Test.fx"), 0, |x, y| if x < 32 { [255.0; 3] } else { rgb(x, y) });
}

#[test]
fn textures_keep_their_content_between_frames_and_apart_between_views() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        texture NowTex { Width = 4; Height = 4; Format = R32F; }; texture LastTex { Width = 4; Height = 4; Format = R32F; };
        sampler<float> Now { Texture = NowTex; }; sampler<float> Last { Texture = LastTex; };
        uniform int Frames < source = \"framecount\"; >;
        float Count(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target { return tex2D(Last, uv) + 1; }
        float Copy(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target { return tex2D(Now, uv); }
        PS(Show) { return float4(tex2D(Now, uv) * 10 / 255, Frames * 10 / 255.0, 0, 1); }
        technique T
        {
            pass { VertexShader = VS; PixelShader = Count; RenderTarget = NowTex; }
            pass { VertexShader = VS; PixelShader = Copy; RenderTarget = LastTex; }
            pass { VertexShader = VS; PixelShader = Show; }
        }";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    assert!(r.problems().is_empty(), "{:?}", r.problems());
    assert!(r.needs_repaint(), "it counts frames");
    let (mut one, mut two) = (None, None);
    for n in 1..=3 {
        let want = n as f32 * 10.0;
        check(&b.frame(&mut r, &mut one, SIZE), 0, |_, _| [want, want, 0.0]);
    }
    check(&b.frame(&mut r, &mut two, SIZE), 0, |_, _| [10.0, 10.0, 0.0]);
    check(&b.frame(&mut r, &mut one, SIZE), 0, |_, _| [40.0, 40.0, 0.0]);
}

#[test]
fn compute_shaders_write_textures() {
    let Some(b) = bench() else { return };
    let text = "texture CTex { Width = 64; Height = 32; Format = RGBA16F; };
        storage2D C { Texture = CTex; }; sampler CS { Texture = CTex; };
        groupshared uint Seen;
        void Main(uint3 id : SV_DispatchThreadID, uint3 local : SV_GroupThreadID)
        {
            if (all(local == 0)) Seen = 0;
            barrier();
            atomicAdd(Seen, 1u);
            barrier();
            tex2Dstore(C, id.xy, float4(tex2Dfetch(Back, id.xy).rg, Seen / 255.0, 1));
        }
        PS(Show) { return tex2Dfetch(CS, pos.xy); }
        technique T
        {
            pass { ComputeShader = Main<8, 8>; DispatchSizeX = 8; DispatchSizeY = 4; }
            pass { VertexShader = VS; PixelShader = Show; }
        }";
    check(&b.run(text, "T@Test.fx"), 0, |x, y| [rgb(x, y)[0], rgb(x, y)[1], 64.0]);
}

/// The distance an effect works out as ReShade.fxh does, with the planes it
/// has unless told otherwise.
#[test]
fn depth_reads_as_distance() {
    let Some(mut b) = bench() else { return };
    let text = "PS(Show)
        {
            float d = 1 - tex2Dlod(DepthS, float4(uv, 0, 0)).x;
            float linear01 = d / (1000.0 - d * (1000.0 - 1.0));
            return float4(linear01, frac(linear01 * 10), frac(linear01 * 100), 1);
        }
        SIMPLE(T, Show)";
    for samples in [1, 4] {
        for distance in [0.5f32, 12.5, 50.5, 253.3, 777.7] {
            b.depth = depth(&b.rs, 0.1 / distance, samples);
            let linear = distance / 1000.0;
            let got = b.run(text, "T@Test.fx")[0];
            let near = |v: u8, want: f32, by: f32| (f32::from(v) / 255.0 - want).abs() < by;
            assert!(
                near(got[0], linear, 0.003) && near(got[1], (linear * 10.0).fract(), 0.01) && near(got[2], (linear * 100.0).fract(), 0.03),
                "{distance} studs at {samples}x: {got:?}"
            );
        }
        // The sky, and beyond the far plane.
        for d in [0.0, 0.1 / 5000.0] {
            b.depth = depth(&b.rs, d, samples);
            assert_eq!(b.run(text, "T@Test.fx")[0][0], 255);
        }
    }
    b.depth = depth(&b.rs, 0.98, 1);
    b.lens.ortho_far = Some(10_000.0);
    let got = b.run(text, "T@Test.fx")[0][0];
    assert!((50..=52).contains(&got), "200 studs, orthographic: {got}");
}

#[test]
fn srgb_textures_convert_both_ways() {
    let Some(b) = bench() else { return };
    let same = "sampler Linear { Texture = BackTex; SRGBTexture = true; };
        PS(Copy) { return tex2D(Linear, uv); }
        technique T { pass { VertexShader = VS; PixelShader = Copy; SRGBWriteEnable = true; } }";
    check(&b.run(same, "T@Test.fx"), 1, rgb);
    let read = "sampler Linear { Texture = BackTex; SRGBTexture = true; };
        PS(Copy) { return tex2D(Linear, uv); } SIMPLE(T, Copy)";
    let to_linear = |v: f32| {
        let v = v / 255.0;
        255.0 * if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    check(&b.run(read, "T@Test.fx"), 1, |x, y| rgb(x, y).map(to_linear));
}

#[test]
fn images_load_from_the_folder() {
    let Some(b) = bench() else { return };
    let mut png = Vec::new();
    let image = image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba([200 * x as u8, 50, 25, 255]));
    image.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let text = "#include \"Common.fxh\"
        texture ITex < source = \"two.png\"; > { Width = 2; Height = 1; };
        texture MissTex < source = \"none.png\"; > { Width = 2; Height = 1; };
        sampler I { Texture = ITex; MinFilter = POINT; MagFilter = POINT; }; sampler Miss { Texture = MissTex; };
        PS(Show) { return tex2D(I, uv) + tex2D(Miss, uv); } SIMPLE(T, Show)";
    let files = vec![("Shaders/Test.fx".to_owned(), text.as_bytes().to_vec()), ("Textures/two.png".to_owned(), png)];
    let mut r = b.start(files_config(files, "Techniques=T@Test.fx"));
    let problems: Vec<_> = r.problems().iter().map(|p| (p.error, p.to_string())).collect();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(!problems[0].0 && problems[0].1.contains("'none.png' is missing"), "{problems:?}");
    check(&b.frame(&mut r, &mut None, SIZE), 0, |x, _| [if x < 32 { 0.0 } else { 200.0 }, 50.0, 25.0]);
}

/// An image is loaded after what the effects declare was checked, and for all
/// the ways they use it.
#[test]
fn images_wait_for_every_effect_and_the_size_check() {
    let Some(b) = bench() else { return };
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([188; 4]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let effect = |width: u32, sampler: &str| {
        format!(
            "#include \"Common.fxh\"
            texture ITex < source = \"one.png\"; > {{ Width = {width}; Height = 1; }};
            sampler I {{ Texture = ITex; {sampler} }};
            PS(Show) {{ return tex2D(I, uv); }} SIMPLE(T, Show)"
        )
    };
    let run = |a: String, c: String| {
        let files = [("A.fx", a.into_bytes()), ("B.fx", c.into_bytes()), ("one.png", png.clone())];
        let files = files.map(|(n, bytes)| (n.to_owned(), bytes)).to_vec();
        let validation = b.rs.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut r = b.start(files_config(files, "Techniques=T@A.fx,T@B.fx"));
        assert!(crate::gpu_caps::pop_error_scope(validation).is_none());
        let shown = b.frame(&mut r, &mut None, SIZE);
        (r.problems().iter().map(|p| p.to_string()).collect::<Vec<_>>(), shown)
    };
    // The second effect alone reads it as sRGB.
    let (problems, shown) = run(effect(1, ""), effect(1, "SRGBTexture = true;"));
    assert!(problems.is_empty(), "{problems:?}");
    check(&shown, 1, |_, _| [128.0; 3]);
    // No GPU takes a texture this wide.
    let caught = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let count = caught.clone();
    b.rs.device.on_uncaptured_error(std::sync::Arc::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));
    let (problems, shown) = run(effect(200_000, ""), effect(1, ""));
    assert!(problems.iter().any(|p| p.contains("200000x1")), "{problems:?}");
    assert_eq!(caught.load(std::sync::atomic::Ordering::Relaxed), 0, "an error outside a scope");
    check(&shown, 0, rgb);
}

/// What can't run is left out and named; the rest and the frame are fine.
#[test]
fn a_bad_technique_does_not_take_the_frame_with_it() {
    let Some(b) = bench() else { return };
    let good = "#include \"Common.fxh\"
        PS(Invert) { return 1 - tex2D(Back, uv); } SIMPLE(Good, Invert)
        texture STex { Width = 8; Height = 8; }; sampler S { Texture = STex; };
        PS(Self) { return 1 + tex2D(S, uv); }
        PS(Mix) { return tex2D(Back, uv) + tex2D(S, uv).r * 0.0; }
        technique Loop { pass { VertexShader = VS; PixelShader = Self; RenderTarget = STex; } pass { VertexShader = VS; PixelShader = Mix; } }
        texture UTex { Width = 8; Height = 8; Format = RGBA32U; };
        technique WrongType { pass { VertexShader = VS; PixelShader = Invert; RenderTarget = UTex; } }
        technique Many { pass { VertexShader = VS; PixelShader = Invert; VertexCount = 4000000000; } }";
    let files = vec![
        ("Broken.fx".to_owned(), b"float x = ;".to_vec()),
        ("Test.fx".to_owned(), good.as_bytes().to_vec()),
    ];
    let on = "Techniques=Any@Broken.fx,Good@Test.fx,Loop@Test.fx,WrongType@Test.fx,Many@Test.fx,Gone@Test.fx";
    let mut r = b.start(files_config(files, on));
    let list: Vec<_> = r.problems().iter().map(|p| (p.error, p.to_string())).collect();
    let has = |error: bool, a: &str| list.iter().any(|p| p.0 == error && p.1.contains(a));
    assert!(has(true, "Broken.fx(1, 11): error"), "{list:#?}");
    assert!(has(false, "reads 'V__STex', which it writes"), "{list:#?}");
    assert!(has(true, "Test.fx, WrongType:") && has(true, "Test.fx, Many:"), "{list:#?}");
    assert!(has(false, "Test.fx, Gone: this technique was not found"), "{list:#?}");
    check(&b.frame(&mut r, &mut None, SIZE), 0, |x, y| rgb(x, y).map(|v| 255.0 - v));
}

#[test]
fn effects_can_t_take_all_the_memory() {
    let Some(b) = bench() else { return };
    let many: String = (0..40)
        .map(|i| format!("texture T{i} {{ Width = 8192; Height = 8192; Format = RGBA32F; }}; PS(P{i}) {{ return 0; }}\n"))
        .collect();
    let passes: String =
        (0..40).map(|i| format!("pass {{ VertexShader = VS; PixelShader = P{i}; RenderTarget = T{i}; }}\n")).collect();
    let text = format!("#include \"Common.fxh\"\n{many}technique T {{ {passes} }}");
    let mut r = b.start(config(&text, "Techniques=T@Test.fx"));
    assert!(r.problems()[0].message.contains("MiB of GPU memory"), "{:?}", r.problems());
    check(&b.frame(&mut r, &mut None, SIZE), 0, rgb);
}

#[test]
fn a_new_size_keeps_the_effects_on_while_it_is_built() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        PS(Show) { return float4(BUFFER_WIDTH / 255.0, 0.2, 0, 1); } SIMPLE(T, Show)";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    let mut view = None;
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0], [64, 51, 0, 255]);
    // Stretched from the old size (or new already, if the build was quick).
    let first = b.frame(&mut r, &mut view, [100, 50])[0][0];
    assert!(first == 64 || first == 100, "{first}");
    r.wait();
    assert_eq!(b.frame(&mut r, &mut view, [100, 50])[99], [100, 51, 0, 255]);
    // Back again: still there.
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0][0], 64);
    assert!(!r.is_building());
}

#[test]
fn nothing_runs_unless_a_preset_turns_it_on() {
    let Some(b) = bench() else { return };
    let text = format!("#include \"Common.fxh\"\n{}", "PS(P) { return 0; } SIMPLE(T, P)");
    for preset in ["", "Techniques=", "TechniqueSorting=T@Test.fx", "Techniques=T@Other.fx"] {
        assert!(ReShade::new(&b.rs, None, config(&text, preset)).is_none(), "{preset:?}");
    }
}

#[test]
fn values_change_without_a_build() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        uniform float3 Tint = float3(1, 1, 1);
        PS(Show) { return float4(Tint, 1); } SIMPLE(T, Show)";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    let mut view = None;
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0], [255; 4]);
    r.set_values(Arc::new(Preset::parse("Techniques=T@Test.fx\n[Test.fx]\nTint=1,0,0.2\n")));
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0], [255, 0, 51, 255]);
    assert!(!r.is_building());
    // Taken out of the preset: the default again.
    r.set_values(Arc::new(Preset::parse("Techniques=T@Test.fx")));
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0], [255; 4]);
}

#[test]
fn a_technique_with_a_timeout_ends_and_is_named() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        PS(White) { return 1; }
        technique T < timeout = 60; > { pass { VertexShader = VS; PixelShader = White; } }";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    let mut view = None;
    assert_eq!(b.frame(&mut r, &mut view, SIZE)[0], [255; 4]);
    assert!(r.needs_repaint());
    std::thread::sleep(Duration::from_millis(80));
    check(&b.frame(&mut r, &mut view, SIZE), 0, rgb);
    assert_eq!(r.take_expired(), ["T@Test.fx"]);
}

/// The budget counts all views: one too many goes without, the others stay.
#[test]
fn views_share_the_memory_effects_may_take() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        PS(White) { return 1; } SIMPLE(T, White)";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    // (room for two and a bit)
    r.budget = r.chains[0].bytes * 5 / 2;
    let (mut one, mut two, mut three) = (None, None, None);
    assert_eq!(b.frame(&mut r, &mut one, SIZE)[0], [255; 4]);
    assert_eq!(b.frame(&mut r, &mut two, SIZE)[0], [255; 4]);
    assert_eq!(r.status(), Status::Running);
    check(&b.frame(&mut r, &mut three, SIZE), 0, rgb);
    assert!(matches!(r.status(), Status::OutOfMemory(_)));
    drop(one);
    assert_eq!(b.frame(&mut r, &mut three, SIZE)[0], [255; 4]);
    assert_eq!(r.status(), Status::Running);
}

#[test]
fn effects_are_proven_once_the_gpu_is_through_with_them() {
    let Some(b) = bench() else { return };
    let text = "#include \"Common.fxh\"
        PS(White) { return 1; } SIMPLE(T, White)";
    let mut r = b.start(config(text, "Techniques=T@Test.fx"));
    let mut view = None;
    assert!(!r.is_proven(Duration::ZERO));
    for _ in 0..6 {
        b.frame(&mut r, &mut view, SIZE);
    }
    assert!(r.is_proven(Duration::ZERO) && !r.is_proven(Duration::from_secs(60)));
    r.set_config(config(text, "Techniques=T@Test.fx"));
    assert!(!r.is_proven(Duration::ZERO));
}
