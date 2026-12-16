//! WrapTarget texture projection. Studio 0.750 evidence and synthetic
//! pixel comparisons are in checks/parity/wrap-cage.md.
use super::*;
use glam::{Vec3A, Vec4};

fn invalid(message: &str) -> mlua::Error {
    rt_err(format!("CreateTextureInCageSpaceAsync: {message}"))
}

fn bounds(options: Value) -> mlua::Result<(Vec2, Vec2)> {
    let mut lo = Vec2::splat(f32::INFINITY);
    let mut hi = Vec2::splat(f32::NEG_INFINITY);
    if options.is_nil() {
        return Ok((lo, hi));
    }
    let Value::Table(t) = options else {
        return Err(rt_err(format!(
            "Unable to cast {} to Dictionary",
            cast_type_name(&options)
        )));
    };
    for pair in t.pairs::<Value, Value>() {
        let (key, value) = pair?;
        let Value::String(key) = key else {
            return Err(rt_err("Unable to cast Array to Dictionary"));
        };
        let key = key.to_str()?;
        let bound = match key.as_ref() {
            "MinUVBounds" => &mut lo,
            "MaxUVBounds" => &mut hi,
            _ => return Err(invalid(&format!("unknown option key: {key}"))),
        };
        *bound = v2(&value).ok_or_else(|| invalid(&format!("{key} must be a Vector2.")))?;
        if !bound.is_finite() {
            return Err(invalid(&format!("{key} must be finite.")));
        }
    }
    // A missing endpoint comes from the cage during projection. The
    // argument check compares the two vectors only when both were passed.
    if lo.is_finite() && hi.is_finite() && !hi.cmpgt(lo).all() {
        return Err(invalid(
            "MaxUVBounds must be greater than MinUVBounds in both x and y.",
        ));
    }
    Ok((lo, hi))
}

pub(super) fn project_image(
    lua: &Lua,
    target: Ref,
    texture: Ref,
    options: Value,
) -> mlua::Result<Value> {
    let (mesh, cage, origin, lo, hi) = {
        let w = world(lua)?;
        let d = w.d();
        if !d.is_ancestor(d.dom.root_ref(), target) {
            return Err(invalid("DataModel is null."));
        }
        let (lo, hi) = bounds(options)?;
        let (mesh, cage, origin) = wrap_inputs(d, target, "CreateTextureInCageSpaceAsync")?;
        (mesh, cage, origin, lo, hi)
    };
    let (w, h, source) = wrap_source(texture)?;
    let triangles = transfer::map_uvs(&mesh, &cage, &Content::none(), origin, lo, hi)
        .map_err(|_| invalid("Failed to get mesh data for reference mesh part or cage."))?;
    // The forward job clips at the image rectangle. Only the
    // transfer supplies per-vertex falloff weights to the rasterizer.
    wrap_image(lua, w, h, || {
        rasterize(
            w,
            h,
            &source,
            triangles
                .into_iter()
                .map(|(src, dst, _)| (src, dst, [1.0; 3])),
        )
    })
}

// Sample unpremultiplied RGBA at continuous source pixel coordinates.
// The offset of half a pixel is on the destination side only.
#[inline]
fn bilinear(texels: &[[u8; 4]], width: usize, max: Vec2, p: Vec2) -> [u8; 4] {
    let p = p.clamp(Vec2::ZERO, max);
    let pixel = p.as_uvec2();
    let x = pixel.x as usize;
    let y = pixel.y as usize;
    let right = (x + 1).min(width - 1);
    let bottom = (y + 1).min(max.y as u32 as usize);
    let [dx, dy] = (p - pixel.as_vec2()).to_array();
    let row = |j: usize| {
        let a = Vec4::from_array(texels[j * width + x].map(f32::from));
        let b = Vec4::from_array(texels[j * width + right].map(f32::from));
        a + (b - a) * dx
    };
    let top = row(y);
    let pixel = top + (row(bottom) - top) * dy;
    (pixel + Vec4::splat(0.5)).to_array().map(|v| v as u8)
}

/// Each triangle carries source UVs, destination UVs and vertex opacity.
/// The first triangle with the highest resulting alpha owns the pixel.
pub(super) fn rasterize(
    w: u32,
    h: u32,
    pixels: &[u8],
    triangles: impl IntoIterator<Item = transfer::UvTriangle>,
) -> Vec<u8> {
    let size = Vec2::new(w as f32, h as f32);
    let max = size - Vec2::ONE;
    let (texels, _) = pixels.as_chunks::<4>();
    let mut out = vec![0; pixels.len()];
    let (dest, _) = out.as_chunks_mut::<4>();
    let width = w as usize;
    for (src, dst, opacity) in triangles {
        // Advance directly in source pixel coordinates. The scale is
        // constant across the triangle and the sampler clamps at its edges.
        let src = src.map(|uv| uv * size);
        let [a, b, c] = dst.map(|uv| uv * size);
        let area = (b - a).perp_dot(c - a);
        if !area.is_finite()
            || area.abs() <= (area.abs() + 1.0) * mech::WRAP_RASTER_AREA_EPSILON
            || !src.iter().all(|uv| uv.is_finite())
        {
            continue;
        }
        let lo = a.min(b).min(c).max(Vec2::ZERO);
        let hi = a.max(b).max(c).ceil().min(size);
        if !lo.cmplt(hi).all() {
            continue;
        }
        let (x0, x1) = (lo.x as usize, hi.x as usize);
        let (y0, y1) = (lo.y as usize, hi.y as usize);
        let first = Vec2::new(x0 as f32 + 0.5, y0 as f32 + 0.5);
        let edges = [c - b, a - c, b - a];
        let dx = Vec3A::from_array(edges.map(|e| -e.y)) / area;
        let dy = Vec3A::from_array(edges.map(|e| e.x)) / area;
        let mut row = Vec3A::new(
            edges[0].perp_dot(first - b),
            edges[1].perp_dot(first - c),
            edges[2].perp_dot(first - a),
        ) / area;
        // Opposite directed edges share exactly one owner at a texel center.
        let include = edges.map(|e| e.y < 0.0 || (e.y == 0.0 && e.x < 0.0));
        let include = glam::BVec3A::from_array(include);
        let opacity = Vec3A::from_array(opacity);
        let interpolate =
            |weights: Vec3A| src[0] * weights.x + src[1] * weights.y + src[2] * weights.z;
        let mut uv_row = interpolate(row);
        let uv_dx = interpolate(dx);
        let uv_dy = interpolate(dy);
        for y in y0..y1 {
            let mut uv = uv_row;
            let mut weights = row;
            for dst in &mut dest[y * width + x0..y * width + x1] {
                let inside = weights.cmpgt(Vec3A::ZERO) | (weights.cmpeq(Vec3A::ZERO) & include);
                if dst[3] < 255 && inside.all() {
                    let mut color = bilinear(texels, width, max, uv);
                    if opacity != Vec3A::ONE {
                        let alpha = weights.dot(opacity).clamp(0.0, 1.0);
                        color[3] = (color[3] as f32 * alpha + 0.5) as u8;
                    }
                    if color[3] > dst[3] {
                        *dst = color;
                    }
                }
                uv += uv_dx;
                weights += dx;
            }
            uv_row += uv_dy;
            row += dy;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cage_raster_uses_strict_alpha_and_interpolated_opacity() {
        let src = [200, 0, 0, 128, 0, 90, 0, 255];
        let dst = [Vec2::ZERO, Vec2::X * 2.0, Vec2::Y * 2.0];
        let red = ([Vec2::ZERO; 3], dst, [1.0; 3]);
        let green = |alpha| ([Vec2::ONE; 3], dst, alpha);
        let tie = rasterize(2, 1, &src, [red, green([0.5; 3])]);
        assert_eq!(tie, [200, 0, 0, 128].repeat(2));
        let higher = rasterize(2, 1, &src, [red, green([0.8; 3])]);
        assert_eq!(higher, [0, 90, 0, 204].repeat(2));
        let ramp = rasterize(2, 1, &src, [green([0.0, 1.0, 0.0])]);
        assert_eq!(ramp, [0, 90, 0, 32, 0, 90, 0, 96]);
    }

    #[test]
    fn cage_raster_shared_edge_has_one_owner_in_either_draw_order() {
        let src = [255, 0, 0, 255, 0, 255, 0, 255].repeat(2);
        let red = ([Vec2::ZERO; 3], [Vec2::ZERO, Vec2::X, Vec2::ONE], [1.0; 3]);
        let green = ([Vec2::X; 3], [Vec2::ZERO, Vec2::ONE, Vec2::Y], [1.0; 3]);
        let out = rasterize(2, 2, &src, [red, green]);
        assert_eq!(out, rasterize(2, 2, &src, [green, red]));
        assert_eq!(
            out,
            [255, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255, 255, 0, 0, 255]
        );
        let degenerate = ([Vec2::ONE; 3], [Vec2::ZERO; 3], [1.0; 3]);
        assert_eq!(rasterize(2, 2, &src, [degenerate]), [0; 16]);
    }

    #[test]
    fn cage_raster_clips_before_indexing_and_rejects_invalid_triangles() {
        let pixels = [20, 0, 0, 255, 30, 0, 0, 255];
        let face = [Vec2::ZERO, Vec2::X * 2.0, Vec2::Y * 2.0];
        let draw = |src, dst| rasterize(2, 1, &pixels, [(src, dst, [1.0; 3])]);
        for offset in [f32::NAN, f32::INFINITY, f32::MAX, -f32::MAX, 2.0, -4.0] {
            assert_eq!(draw(face, face.map(|v| v + Vec2::splat(offset))), [0; 8]);
        }
        assert_eq!(draw([Vec2::NAN; 3], face), [0; 8]);
        assert_eq!(
            draw([Vec2::splat(-99.0); 3], face),
            [20, 0, 0, 255].repeat(2)
        );
        assert_eq!(
            draw([Vec2::splat(99.0); 3], face),
            [30, 0, 0, 255].repeat(2)
        );
        // The first pixel center lies inside this sub-pixel triangle.
        let center = Vec2::new(0.25, 0.5);
        let tiny = [Vec2::ZERO, Vec2::X, Vec2::Y].map(|v| {
            center + (v - Vec2::splat(0.25)) * mech::WRAP_RASTER_AREA_EPSILON.sqrt() * 0.5
        });
        assert_eq!(draw(face, tiny), [0; 8]);
    }

    #[test]
    fn cage_texture_projects_a_mirrored_quad_and_validates_options() {
        let rt = Runtime::new().unwrap();
        let mut d = Document::new_place();
        d.ensure_services();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        security::with_main_identity(&rt.lua, security::PLUGIN_IDENT, || {
            rt.lua.load(r#"
                local A = game:GetService("AssetService")
                local function quad(flip)
                    local mesh = A:CreateEditableMesh()
                    local v, uv = {}, {}
                    for i, p in {Vector2.zero, Vector2.xAxis, Vector2.one, Vector2.yAxis} do
                        v[i] = mesh:AddVertex(Vector3.new(2*p.X-1, 2*p.Y-1, 0))
                        uv[i] = mesh:AddUV(Vector2.new(flip and 1-p.X or p.X, p.Y))
                    end
                    local f = mesh:AddTriangle(v[1], v[2], v[3])
                    local g = mesh:AddTriangle(v[1], v[3], v[4])
                    mesh:SetFaceUVs(f, {uv[1], uv[2], uv[3]})
                    mesh:SetFaceUVs(g, {uv[1], uv[3], uv[4]})
                    return mesh
                end
                local render, cage = quad(false), quad(true)
                local part = A:CreateMeshPartAsync(Content.fromObject(render))
                part.Parent = workspace
                local t = Instance.new("WrapTarget", part)
                local img = A:CreateEditableImage({Size = Vector2.new(4,2)})
                local grid = buffer.create(32)
                for i=0,7 do
                    buffer.writeu8(grid, 4*i, i%4 * 60)
                    buffer.writeu8(grid, 4*i+1, math.floor(i/4) * 120)
                    buffer.writeu8(grid, 4*i+3, 255)
                end
                img:WritePixelsBuffer(Vector2.zero, img.Size, grid)
                local function check(opts, reds, greens)
                    local out = t:CreateTextureInCageSpaceAsync(img, opts)
                    assert(out ~= img and out.Size == img.Size)
                    local px = out:ReadPixelsBuffer(Vector2.zero, out.Size)
                    for i=0,7 do
                        local r = reds[1+i%4]
                        local g = greens[1+math.floor(i/4)]
                        assert(buffer.readu8(px, 4*i) == (r or 0))
                        assert(buffer.readu8(px, 4*i+1) == (r and g or 0))
                        assert(buffer.readu8(px, 4*i+3) == (r and 255 or 0))
                    end
                    out:Destroy()
                end
                local function fails(opts, message)
                    local ok, err = pcall(function() t:CreateTextureInCageSpaceAsync(img, opts) end)
                    assert(not ok and tostring(err):find(message, 1, true), tostring(err))
                end
                fails({}, "Failed to get mesh data for reference mesh part or cage.")
                t.CageMeshContent = Content.fromObject(cage)
                check(nil, {180,150,90,30}, {60,120})
                check({MinUVBounds=Vector2.new(0.5,0)}, {105,75,45,15}, {60,120})
                check({MinUVBounds=Vector2.new(0,0.5),MaxUVBounds=Vector2.one}, {180,150,90,30}, {30,90})
                check({MaxUVBounds=Vector2.new(2,1)}, {180,60}, {60,120})
                t.CageMeshContent = Content.fromObject(render)
                check({}, {30,90,150,180}, {60,120})
                t.CageOrigin = CFrame.new(1,0,0)
                check({}, {60,180}, {60,120})
                assert(buffer.tostring(img:ReadPixelsBuffer(Vector2.zero, img.Size)) == buffer.tostring(grid))
                fails({MinUVBounds=1}, "MinUVBounds must be a Vector2.")
                fails({MaxUVBounds=Vector2.new(math.huge,1)}, "MaxUVBounds must be finite.")
                fails({MinUVBounds=Vector2.zero, MaxUVBounds=Vector2.xAxis}, "MaxUVBounds must be greater")
                fails({Unknown=true}, "unknown option key: Unknown")
                t.Parent = nil
                fails({}, "DataModel is null.")
            "#).exec().unwrap();
        });
    }
}
