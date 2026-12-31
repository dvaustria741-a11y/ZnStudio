// What the effects need around them: the picture copied between sizes, mip
// levels, and the scene's depth as effects expect it.

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var smooth_sampler: sampler;

struct Corner {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> Corner {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Corner(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

@fragment
fn fs_copy(in: Corner) -> @location(0) vec4<f32> {
    return textureSampleLevel(source, smooth_sampler, in.uv, 0.0);
}

// The finished picture. Effects keep data in alpha; the editor shows the
// view with blending, so it has to end up opaque.
@fragment
fn fs_show(in: Corner) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSampleLevel(source, smooth_sampler, in.uv, 0.0).rgb, 1.0);
}

struct Lens {
    near: f32,
    // RESHADE_DEPTH_LINEARIZATION_FAR_PLANE, in studs.
    far_plane: f32,
    // The orthographic camera's far distance; 0 for a perspective one.
    ortho_far: f32,
    unused: f32,
}

@group(0) @binding(0) var<uniform> lens: Lens;
@group(0) @binding(1) var depth_ms: texture_depth_multisampled_2d;
@group(0) @binding(1) var depth_1x: texture_depth_2d;

// Ours is near / distance (0: infinitely far). ReShade.fxh undoes a reversed
// depth between planes at 1 and far_plane: this is the value it turns into
// distance / far_plane.
fn encode_depth(d: f32) -> f32 {
    var distance = lens.far_plane;
    if (lens.ortho_far > 0.0) {
        distance = (1.0 - d) * lens.ortho_far;
    } else if (d > 0.0) {
        distance = lens.near / d;
    }
    let linear = clamp(distance / lens.far_plane, 0.0, 1.0);
    return (1.0 - linear) / (1.0 + linear * (lens.far_plane - 1.0));
}

// (one sample: a mean of near and far would be a distance nothing has)
@fragment
fn fs_depth_ms(in: Corner) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(depth_ms));
    return vec4<f32>(encode_depth(textureLoad(depth_ms, vec2<i32>(in.uv * size), 0)), 0.0, 0.0, 1.0);
}

@fragment
fn fs_depth_1x(in: Corner) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(depth_1x));
    return vec4<f32>(encode_depth(textureLoad(depth_1x, vec2<i32>(in.uv * size), 0)), 0.0, 0.0, 1.0);
}
