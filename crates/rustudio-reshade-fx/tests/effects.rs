//! Compiles effects written for these tests and checks what comes out: the
//! description of the effect, that its WGSL is valid, and the errors.

use rustudio_reshade_fx::*;

/// What most effects include: the two pictures and a full screen triangle.
const COMMON: &str = r#"
#pragma once
#ifndef TEST_STRENGTH
	#define TEST_STRENGTH 2
#endif
namespace Common
{
	texture BackTex : COLOR;
	texture DepthTex : DEPTH;
	sampler Back { Texture = BackTex; };
	sampler Depth { Texture = DepthTex; };
	float Linear(float2 uv)
	{
		const float far = 1000.0;
		float d = 1.0 - tex2Dlod(Depth, float4(uv, 0, 0)).x;
		return d / (far - d * (far - 1.0));
	}
}
void FullScreenVS(in uint id : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD)
{
	uv = float2(id == 2 ? 2.0 : 0.0, id == 1 ? 2.0 : 0.0);
	pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
"#;

fn compile_files(files: &[(&str, &str)], options: &Options) -> Compiled {
    let mut all = vec![("Shaders/Common.fxh", COMMON)];
    all.extend_from_slice(files);
    let library = Library::from_memory(all);
    let file = library.effects().next().expect("an effect");
    compile(&library, file, options)
}

fn compile_text(text: &str) -> Compiled {
    compile_files(&[("Shaders/Test.fx", text)], &Options::new(1920, 1080))
}

fn messages(c: &Compiled) -> Vec<String> {
    c.diagnostics.iter().map(ToString::to_string).collect()
}

fn check_wgsl(e: &Effect) {
    for wgsl in [&e.vertex_wgsl, &e.pixel_wgsl, &e.compute_wgsl].into_iter().filter(|w| !w.is_empty()) {
        let module = naga::front::wgsl::parse_str(wgsl).unwrap_or_else(|x| panic!("{}\n{wgsl}", x.emit_to_string(wgsl)));
        let (flags, all) = (naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all());
        if let Err(x) = naga::valid::Validator::new(flags, all).validate(&module) {
            panic!("{}\n{wgsl}", x.emit_to_string(wgsl));
        }
    }
}

#[track_caller]
fn good(text: &str) -> Effect {
    let c = compile_text(text);
    let Some(e) = c.effect else { panic!("{:#?}", messages(&c)) };
    check_wgsl(&e);
    e
}

/// An effect of one pass with this pixel shader body and these globals.
fn pixel(globals: &str, body: &str) -> String {
    format!(
        "#include \"Common.fxh\"\n{globals}\nfloat4 PS(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target\n{{\n{body}\n}}\n\
         technique T {{ pass {{ VertexShader = FullScreenVS; PixelShader = PS; }} }}\n"
    )
}

#[track_caller]
fn bad(text: &str, want: &str) {
    let c = compile_text(text);
    assert!(c.effect.is_none(), "it compiled");
    let list = messages(&c);
    assert!(list.iter().any(|m| m.contains(want)), "no {want:?} in {list:#?}");
}

#[test]
fn an_effect_is_described_in_full() {
    let e = good(
        r#"
#include "Common.fxh"
uniform float Amount < ui_type = "slider"; ui_label = "How much"; ui_min = 0.0; ui_max = 2; ui_step = 0.5; > = 1.5;
uniform float3 Tint < ui_type = "color"; > = float3(1, 0.5, 0.25);
uniform int Mode < ui_type = "combo"; ui_items = "Off\0On\0"; > = 1;
uniform bool Invert = true;
uniform float4x4 Turn = float4x4(1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1);
uniform float Weights[3] = { 0.25, 0.5, 0.25 };
uniform float Clock < source = "timer"; >;
texture HalfTex { Width = BUFFER_WIDTH / 2; Height = BUFFER_HEIGHT / 2; Format = RGBA16F; MipLevels = 4; };
texture Lut < source = "lut.png"; > { Width = 1024; Height = 32; };
sampler Half { Texture = HalfTex; AddressU = WRAP; AddressV = BORDER; MinFilter = POINT; MagFilter = POINT; };
sampler LutS { Texture = Lut; SRGBTexture = true; };
float4 First(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target
{
	return tex2D(Common::Back, uv) * Amount * Weights[1];
}
float4 Second(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target
{
	float4 c = tex2D(Half, uv) + tex2D(LutS, uv);
	c.rgb = mul(Turn, float4(c.rgb, 1)).rgb * Tint * Weights[Mode] + frac(Clock * 0.001);
	return Invert ? 1.0 - c : c;
}
technique Glow < ui_label = "Glow!"; ui_tooltip = "It glows."; >
{
	pass Down { VertexShader = FullScreenVS; PixelShader = First; RenderTarget = HalfTex; ClearRenderTargets = true; }
	pass { VertexShader = FullScreenVS; PixelShader = Second; BlendEnable = true; SrcBlend = SRCALPHA; DestBlend = INVSRCALPHA;
		StencilEnable = true; StencilRef = 3; StencilFunc = EQUAL; StencilPass = INCRSAT; ColorWriteMask = 7; }
}
"#,
    );
    let uniforms: Vec<_> = e.uniforms.iter().map(|u| (u.name.as_str(), u.offset, u.size)).collect();
    let want = [
        ("Amount", 0, 4),
        ("Tint", 16, 12),
        ("Mode", 28, 4),
        ("Invert", 32, 4),
        ("Turn", 48, 64),
        ("Weights", 112, 48),
        ("Clock", 160, 4),
    ];
    assert_eq!(uniforms, want);
    assert_eq!(e.uniform_size, 176);
    let amount = &e.uniforms[0];
    assert_eq!(amount.annotations.text("ui_label"), "How much");
    assert_eq!((amount.annotations.float("ui_max"), amount.annotations.float("ui_step")), (Some(2.0), Some(0.5)));
    assert_eq!(amount.annotations.float("ui_nothing"), None);
    assert_eq!(amount.initial.f(0), 1.5);
    assert_eq!([0, 1, 2].map(|i| e.uniforms[1].initial.f(i)), [1.0, 0.5, 0.25]);
    assert_eq!(e.uniforms[2].annotations.text("ui_items"), "Off\0On\0");
    assert_eq!(e.uniforms[5].initial.items.len(), 3);
    assert_eq!(e.uniforms[6].source(), "timer");

    let block = e.uniform_block();
    let at = |byte: usize| u32::from_ne_bytes(block[byte..byte + 4].try_into().unwrap());
    assert_eq!([0, 16, 20, 24].map(|b| f32::from_bits(at(b))), [1.5, 1.0, 0.5, 0.25]);
    assert_eq!((at(28), at(32)), (1, 1));
    // (matrix rows and array elements 16 bytes apart)
    assert_eq!([48, 52, 68, 108].map(|b| f32::from_bits(at(b))), [1.0, 0.0, 1.0, 1.0]);
    assert_eq!([112, 128, 144].map(|b| f32::from_bits(at(b))), [0.25, 0.5, 0.25]);

    let half = e.texture("V__HalfTex").unwrap();
    assert_eq!((half.width, half.height, half.levels, half.format), (960, 540, 4, Format::Rgba16F));
    assert!(half.render_target);
    assert_eq!(e.texture("V__Lut").unwrap().annotations.text("source"), "lut.png");
    let half = e.samplers.iter().find(|s| s.name == "Half").unwrap();
    let state = &e.states[half.state];
    assert_eq!((state.min_linear, state.mag_linear, state.mip_linear), (false, false, true));
    assert_eq!(state.address, [Address::Wrap, Address::Border, Address::Clamp]);
    assert!(e.samplers.iter().find(|s| s.name == "LutS").unwrap().srgb);

    let t = &e.techniques[0];
    assert_eq!((t.name.as_str(), t.annotations.text("ui_label")), ("Glow", "Glow!"));
    let (a, b) = (&t.passes[0], &t.passes[1]);
    assert_eq!((a.name.as_str(), a.targets[0].as_str(), a.size), ("Down", "V__HalfTex", [960, 540, 1]));
    assert!(a.clear && a.blend.iter().all(|b| !b.enabled) && a.stencil.is_none());
    assert_eq!((b.targets[0].as_str(), b.size), ("", [0, 0, 1]));
    assert_eq!(b.blend[0].color, (BlendFactor::SrcAlpha, BlendOp::Add, BlendFactor::InvSrcAlpha));
    assert_eq!((b.blend[0].enabled, b.blend[0].write_mask), (true, 7));
    let stencil = b.stencil.unwrap();
    assert_eq!((stencil.reference, stencil.compare, stencil.pass), (3, Compare::Equal, StencilOp::IncrementClamp));
    // Only what a shader reads is bound to it.
    let first = e.entry_point(&a.pixel).unwrap();
    let read: Vec<_> = first.views.iter().map(|v| e.views[*v].texture.as_str()).collect();
    assert_eq!((read, first.outputs), (vec!["V__Common__BackTex"], 1));
}

#[test]
fn the_language_compiles_to_valid_wgsl() {
    good(
        r#"
#include "Common.fxh"
struct Light { float3 color; float power[2]; int kind; };
struct Varyings { float4 pos : SV_Position; float2 uv : TEXCOORD0; nointerpolation int id : TEXCOORD1; float2x2 m : TEXCOORD2; };
static const float Table[4] = { 1.0, 2.0, -3.0, 1e-7 };
static float Running = 0.5;
uniform int Choice = 2;
uniform uint Bits = 5u;
texture ATex { Width = 8; Height = 8; Format = R32F; };
texture BTex { Width = 8; Height = 8; Format = RGBA32I; };
texture1D RampTex { Width = 16; };
sampler<float> A { Texture = ATex; };
sampler2D<int4> B { Texture = BTex; };
sampler1D Ramp { Texture = RampTex; };

void VS(uint id : SV_VertexID, out Varyings o)
{
	o.uv = float2((id << 1) & 2, id & 2);
	o.pos = float4(o.uv * float2(2, -2) + float2(-1, 1), 0, 1);
	o.id = int(id) - 1;
	o.m = float2x2(1, 2, 3, 4);
}
float Overload(float x) { return x; }
float Overload(float2 x) { return x.x + x.y; }
int Overload(int x) { return -x; }
void Change(inout float3 v, out float sum, float by = 2.0) { v *= by; v.zx = v.xz; sum = dot(v, 1); }
float3 Blur(sampler2D s, float2 uv, int steps)
{
	float3 total = 0;
	[loop] for (int i = -steps; i <= steps; ++i)
		total += tex2Dlod(s, float4(uv + i * BUFFER_RCP_WIDTH, 0, 0)).rgb;
	return total / (2 * steps + 1);
}
Light MakeLight(float p) { Light l = { float3(p, 0, 1), { p, 2 }, 3 }; l.power[1] += p; return l; }
float4 PS(Varyings i) : SV_Target
{
	float4 c = tex2D(Common::Back, i.uv);
	Light light = MakeLight(c.a);
	float sum;
	Change(c.rgb, sum);
	Change(light.color, sum, 3);
	c.rgb += Blur(Common::Back, i.uv, Choice) + light.color * light.power[Choice];
	c.xy = c.yx;
	c.yx[Choice % 2] = 0.5;
	c[Choice] += Table[Choice] + float4(1, 2, 3, 4)[Choice] + Overload(c.x) + Overload(c.xy) + Overload(Choice);
	int n = 0, k = 10;
	while (n < k) { n++; if (n == 3) continue; if (n > 7) break; k -= n % 2; }
	do { n--; if (n == 2) continue; } while (n > 0);
	switch (Choice)
	{
	case 0: c *= 2; break;
	case 1: case 2: { c.g = saturate(c.g); if (c.g > 0.5) break; c.b = 0; } break;
	case -3: return c;
	default: c.r = sin(c.r); break;
	}
	float4x4 big = float4x4(c, c.wzyx, c, 1, 2, 3, 4);
	float3x3 small = float3x3(big[0].xyz, big[1].yzw, 1, 0, 1);
	small += (big * small) * 0.5;
	small._m00_m11 = small._m11_m00;
	small[1] = small[0] * 2;
	small *= 0.5;
	c.rgb = mul(small, c.rgb) + mul(c.rgb, small) + transpose(small)[2] + determinant(small);
	uint u = (Bits >> 1) ^ ~3u | Bits & 0xFF;
	u = -u;
	bool2 flags = c.xy > 0.5 && !(c.zw <= float2(0.1, 0.2)) || bool2(true, false);
	c.xy = flags ? c.xy : 0.25;
	c.z = (Choice ? c.z : c.w) + (any(flags) ? 1 : 0) + all(c.xy) + flags.x;
	float s, cs; sincos(c.x, s, cs);
	float whole; float part = modf(c.y * 9, whole);
	int e; c.w = frexp(c.w, e) + ldexp(s, e) + part + whole + cs;
	c += pow(c, 2) + pow(abs(c), 1.5) + pow(c.x, -3) + fmod2(c.x) + c % 0.3 + 7 % 4 + log(0.0) + 1.0 / 0.0;
	c += float4(ddx(c.x), ddy(c.yz), fwidth(c.w)) + smoothstep(0, 1, c) + lerp(c, 1, 0.5) + step(0.5, c);
	c.x += tex2Dfetch(A, int2(i.pos.xy)) + tex2Dfetch(B, int2(1, 2), 0).y + tex2D(B, i.uv).x + tex1D(Ramp, c.x).g;
	c += tex2D(Common::Back, i.uv, int2(1, -1)) + tex2D(Common::Back, i.uv, int2(Choice, 0));
	c += tex2DgatherG(Common::Back, i.uv) + tex2Dgrad(Common::Back, i.uv, ddx(i.uv), ddy(i.uv));
	c.xy += tex2Dsize(Common::Back) + tex2Dsize(A, 0) + i.m[1] + i.m._m00_m01;
	c.x += asfloat(asuint(c.x) + firstbitlow(Bits) + countbits(Bits)) + f16tof32(f32tof16(c.y)) + isnan(c.z);
	Running += c.x; c.x = Running; c.y += i.id;
	if (c.x < 0) discard;
	return c;
}
#undef BUFFER_WIDTH
technique T { pass { VertexShader = VS; PixelShader = PS; } }
"#
        .replace("fmod2(c.x)", "Overload(c.x)")
        .as_str(),
    );
}

#[test]
fn names_older_effects_use_still_work() {
    good(&pixel(
        "",
        "return tex2Doffset(Common::Back, uv, int2(1, 0)) + tex2Dlodoffset(Common::Back, float4(uv, 0, 0), int2(0, 1))
            + tex2Dgather(Common::Back, uv, 2) + tex2Dgather(Common::Back, uv) + tex2Dgatheroffset(Common::Back, uv, int2(1, 1), 0);",
    ));
}

#[test]
fn compute_shaders_share_memory_and_write_storage() {
    let e = good(
        r#"
#include "Common.fxh"
texture HistTex { Width = 256; Height = 1; Format = R32F; };
storage2D<float> Hist { Texture = HistTex; };
groupshared uint Bins[256];
groupshared uint Total;
void CS(uint3 id : SV_DispatchThreadID, uint index : SV_GroupIndex)
{
	Bins[index] = 0;
	barrier();
	float3 c = tex2Dfetch(Common::Back, id.xy).rgb;
	atomicAdd(Bins[uint(saturate(c.g) * 255)], 1u);
	atomicMax(Total, index);
	barrier();
	tex2Dstore(Hist, int2(index, 0), Bins[index] / 256.0 + tex2Dfetch(Hist, int2(0, 0)));
}
technique T { pass { ComputeShader = CS<16, 16>; DispatchSizeX = 4; DispatchSizeY = 2; } }
"#,
    );
    let pass = &e.techniques[0].passes[0];
    assert_eq!((pass.compute.as_str(), pass.size), ("E__CS_16_16_1", [4, 2, 1]));
    assert!(e.storages[0].reads && e.texture("V__HistTex").unwrap().storage_access);
    let entry = e.entry_point(&pass.compute).unwrap();
    assert_eq!((entry.stage, entry.storages.as_slice()), (Stage::Compute, &[0][..]));
    bad(
        "texture T { Width = 1; Height = 1; Format = R32U; }; storage2D<uint> S { Texture = T; };
         void CS() { atomicAdd(S, int2(0, 0), 1u); }",
        "not supported: atomics on storage textures",
    );
}

#[test]
fn macros_expand_as_in_c() {
    let value = |text: &str| {
        let e = good(&pixel(&format!("{text}\nuniform float X = VALUE;"), "return X;"));
        e.uniforms.last().unwrap().initial.f(0)
    };
    assert_eq!(value("#define VALUE 1 + 2 * 3"), 7.0);
    assert_eq!(value("#define F(a, b) a##b\n#define VALUE F(1, 2)"), 12.0);
    assert_eq!(value("#define N 3\n#define F(a) (a * N)\n#define VALUE F(F(2))"), 18.0);
    assert_eq!(value("#define NEG -1\n#define VALUE 5 -NEG"), 6.0);
    // (not expanded again inside itself)
    assert_eq!(value("static const float VALUE2 = 4;\n#define VALUE2 (VALUE2 + 1)\n#define VALUE VALUE2"), 5.0);
    assert_eq!(value("#define F(x, ...) x + float2(__VA_ARGS__).y\n#define VALUE F(1, 2, 3)"), 4.0);
    assert_eq!(value("#define LONG 1 + \\\n 2\n#define VALUE LONG"), 3.0);
    assert_eq!(value("#define A 5\n#undef A\n#define A 6\n#define VALUE A"), 6.0);
    let conditions = "#if defined(MISSING) || (3 > 2 && !0) && 7 % 4 == 3 && (1 << 3) == 8 && -1 < 0\n\
                      #if MISSING\n#define VALUE 1\n#elif 0x10 == 16\n#define VALUE 2\n#else\n#define VALUE 3\n#endif\n\
                      #else\n#error \"never\"\n#endif";
    assert_eq!(value(conditions), 2.0);
    let e = good(&pixel(
        "#define S(x) #x\nuniform float X < ui_label = S(a \"b\" c); ui_text = \"one \" \"two\"; > = 0;",
        "return X;",
    ));
    let x = &e.uniforms[0].annotations;
    assert_eq!((x.text("ui_label"), x.text("ui_text")), ("a \"b\" c", "one two"));
}

#[test]
fn definitions_come_from_the_user_first() {
    let text = pixel("uniform float X = TEST_STRENGTH * 10 + BUFFER_WIDTH;", "return X;");
    let c = compile_text(&text);
    assert_eq!(c.effect.unwrap().uniforms[0].initial.f(0), 1940.0);
    // What an effect has a default for is offered for change.
    assert_eq!(c.definitions, [("TEST_STRENGTH".to_owned(), "2".to_owned())]);
    let mut options = Options::new(100, 50);
    options.definitions = vec![("TEST_STRENGTH".into(), "3".into()), ("TEST_STRENGTH".into(), "4".into())];
    let c = compile_files(&[("Shaders/Test.fx", &text)], &options);
    assert_eq!(c.effect.unwrap().uniforms[0].initial.f(0), 130.0);
    assert_eq!(c.definitions[0].1, "3");
}

#[test]
fn errors_say_which_file_line_and_column() {
    let c = compile_text(&pixel("", "\tfloat x = 1;\n\treturn float4(x, y, 0, 1);"));
    assert_eq!(messages(&c), ["Shaders/Test.fx(6, 19): error: undeclared identifier 'y'"]);
    // In an included file, and after it again.
    let files = [
        ("Shaders/Bad.fxh", "\n\nfloat Broken() { return missing; }\n"),
        ("Shaders/Test.fx", "#include \"Bad.fxh\"\n\n#define M(a) a\nfloat F() { return M(\n1) + gone; }\n"),
    ];
    let c = compile_files(&files, &Options::new(8, 8));
    let list = messages(&c);
    assert_eq!(list[0], "Shaders/Bad.fxh(3, 25): error: undeclared identifier 'missing'");
    assert!(list[1].starts_with("Shaders/Test.fx(") && list[1].ends_with("undeclared identifier 'gone'"), "{list:?}");
    let c = compile_text("\n  #include \"Nowhere.fxh\"\n");
    assert_eq!(messages(&c), ["Shaders/Test.fx(2, 3): error: could not open included file 'Nowhere.fxh'"]);
}

#[test]
fn mistakes_are_refused() {
    bad(&pixel("", "uv.x = float4x4(1);"), "incorrect number of arguments");
    bad(&pixel("uniform float X;", "X = 1; return X;"), "l-value specifies const object");
    bad(&pixel("", "return uv.z;"), "swizzle out of range");
    bad(&pixel("", "float a[3]; return a[3];"), "array index out of bounds");
    bad(&pixel("float F(float x) { return F(x); }", "return F(1);"), "recursive functions not allowed");
    bad(&pixel("float F(int a, float b) { return 1; } float F(float a, int b) { return 2; }", "return F(1, 1);"), "ambiguous");
    bad(&pixel("", "return 1; return 2;"), "unreachable code");
    bad(&pixel("", "break;"), "break must be inside loop");
    bad(&pixel("", "switch (1) { case 0: uv.x = 1; case 1: break; } return 0;"), "must have break or return");
    bad(&pixel("texture X { Width = 1; }; sampler Y { };", "return 0;"), "missing 'Texture' property");
    bad("float4 PS() { return 1; } technique T { pass { VertexShader = PS; } }", "missing semantics");
    bad(
        "void V(uint i : SV_VertexID, out float4 p : SV_Position) { p = i; }
         float4 P(float2 uv : TEXCOORD5) : SV_Target { return uv.x; }
         technique T { pass { VertexShader = V; PixelShader = P; } }",
        "the pixel shader reads TEXCOORD5, which the vertex shader does not write",
    );
    bad("#if 1\nfloat x;", "unterminated #if");
    bad("#error \"no good\"", "no good");
}

/// The step count of a loop decides whether it carries a counter.
#[test]
fn loops_that_may_not_end_are_counted() {
    let counted = |body: &str| {
        let e = good(&pixel("uniform int N = 5;", &format!("float x = uv.x;\n{body}\nreturn x;")));
        e.pixel_wgsl.matches("_iterations +=").count()
    };
    assert_eq!(counted("for (int i = 0; i < 64; ++i) x += i;"), 0);
    assert_eq!(counted("for (float f = 1; f > 0; f -= 0.125) x += f;"), 0);
    assert_eq!(counted("for (int i = 0; i < N; ++i) x += i;"), 1);
    assert_eq!(counted("while (x < 1) x *= 1.5;"), 1);
    assert_eq!(counted("for (;;) { x += 1; if (x > 9) break; }"), 1);
    // The counter is changed inside, or goes the wrong way, or nowhere.
    assert_eq!(counted("for (int i = 0; i < 64; ++i) { x += i; i = 0; }"), 1);
    assert_eq!(counted("for (int i = 0; i < 64; --i) x += i;"), 1);
    assert_eq!(counted("for (float f = 1e9; f < 2e9; f += 0.001) x += f;"), 1);
    assert_eq!(counted("for (uint i = 5; i >= 0; i--) x += i;"), 1);
    // Many steps, alone or one loop inside another.
    assert_eq!(counted("for (int i = 0; i < 1000000; ++i) x += i;"), 1);
    assert_eq!(counted("for (int i = 0; i < 1000; ++i) for (int j = 0; j < 1000; ++j) x += j;"), 1);
}

#[test]
fn hostile_files_end_in_an_error() {
    let deep = |open: &str, close: &str, n: usize| format!("{}1{}", open.repeat(n), close.repeat(n));
    bad(&format!("float F() {{ return {}; }}", deep("(", ")", 200_000)), "nested too deeply");
    bad(&format!("float F() {{ return {}; }}", deep("-", "", 200_000)), "nested too deeply");
    bad(&format!("static const float X = {};", deep("{", "}", 200_000)), "nested too deeply");
    bad(&format!("void F() {{ {} {} }}", "{".repeat(100_000), "}".repeat(100_000)), "nested too deeply");
    bad(&"namespace N { ".repeat(100_000), "nested too deeply");
    bad(&format!("void F(vector<{}", "vector<".repeat(100_000)), "expected an element type");
    let bomb: String = (1..60).map(|i| format!("#define A{i} A{0} A{0}\n", i - 1)).collect();
    bad(&format!("#define A0 x x\n{bomb}int v = A59;"), "too many macro expansions");
    let chain: String = (1..5000).map(|i| format!("#define B{i} B{} x\n", i - 1)).collect();
    bad(&format!("{chain}int v = B4999;"), "nested too deeply");
    let long: String = (1..40).map(|i| format!("#define C{i}(a) C{}(a a)\n", i - 1)).collect();
    bad(&format!("#define C0(a) a\n{long}int v = C39(x);"), "");
    let calls: String = (1..40).map(|i| format!("float F{i}(float x) {{ return F{0}(x) + F{0}(x + 1); }}\n", i - 1)).collect();
    bad(&pixel(&format!("float F0(float x) {{ return x; }}\n{calls}"), "return F39(uv.x);"), "too many steps");
    bad("#include \"Test.fx\"", "recursive #include");
    for name in ["../../../etc/passwd", "/etc/passwd", "C:/Windows/win.ini"] {
        bad(&format!("#include \"{name}\""), "could not open included file");
    }
    bad("uniform float X[65536];\nuniform float Y[65536];", "64 KiB");
    // Odd bytes, and files that stop in the middle of something.
    for text in ["\"", "#", "\\", "/*", "float4 F(", "technique T { pass {", "\u{0}", "\u{1}\u{fd}\u{fe}", "#line 5 \"\u{1}99\"\nx", "#define F(a) a\nF(\"", "sampler S {", "'", "0x", "1e", "..."] {
        let c = compile_text(text);
        assert!(c.effect.is_none_or(|e| e.techniques.is_empty()), "{text:?}");
    }
}

#[test]
fn a_cancelled_compilation_ends() {
    let options = Options::new(8, 8);
    options.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    let c = compile_files(&[("Shaders/Test.fx", &pixel("", "return 0;"))], &options);
    assert!(c.effect.is_none());
}

/// Slopes of coordinates stop some compilers from taking a loop: a texture
/// with one level, read the same way near and far, needs none.
#[test]
fn textures_of_one_level_are_sampled_without_slopes() {
    let implicit = |levels: u32, filter: &str| {
        let globals = format!(
            "texture T1 {{ Width = 8; Height = 8; MipLevels = {levels}; }}; sampler S1 {{ Texture = T1; {filter} }};"
        );
        let body = "float4 c = 0; int n = uv.x * 40; for (int i = 0; i < n; i++) c += tex2D(S1, uv * i); return c;";
        let module = naga::front::wgsl::parse_str(&good(&pixel(&globals, body)).pixel_wgsl).unwrap();
        let by_slope = |e: &naga::Expression| {
            matches!(e, naga::Expression::ImageSample { level: naga::SampleLevel::Auto, .. })
        };
        let found = module.functions.iter().any(|f| f.1.expressions.iter().any(|e| by_slope(e.1)));
        found
    };
    assert!(!implicit(1, ""));
    assert!(!implicit(1, "MinFilter = POINT; MagFilter = POINT; MipFilter = POINT;"));
    assert!(implicit(4, ""));
    assert!(implicit(1, "MagFilter = POINT;"));
    assert!(implicit(1, "MinFilter = ANISOTROPIC; MagFilter = ANISOTROPIC; MipFilter = ANISOTROPIC;"));
}

#[test]
fn a_header_that_declares_the_depth_does_not_read_it() {
    assert!(!good(&pixel("", "return tex2D(Common::Back, uv);")).reads_depth());
    assert!(good(&pixel("", "return Common::Linear(uv);")).reads_depth());
}
