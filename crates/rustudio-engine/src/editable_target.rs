//! WrapTarget projects its parent MeshPart's render UVs onto a cage
//! or samples an image in that space back onto the part.
use super::*;
use rustudio_core::math::Xform;

pub(super) fn wrap_inputs(
    d: &Document,
    target: Ref,
    method: &str,
) -> mlua::Result<(Content, Content, Xform)> {
    let part = d
        .dom
        .get_by_ref(target)
        .map(|i| i.parent())
        .filter(|p| {
            d.class_of(*p)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "MeshPart"))
        })
        .ok_or_else(|| rt_err(format!("{method}: WrapTarget has no parent MeshPart.")))?;
    let mesh = transfer::content(d, part, "MeshContent", "MeshId");
    let cage = transfer::content(d, target, "CageMeshContent", "CageMeshId");
    let origin = match d.prop(target, "CageOrigin") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    };
    Ok((mesh, cage, origin))
}

pub(super) fn wrap_source(r: Ref) -> mlua::Result<(u32, u32, Arc<Vec<u8>>)> {
    with(|s| s.images.get(&r).map(|i| (i.w, i.h, Arc::clone(&i.px))))
        .ok_or_else(|| rt_err("EditableImage expected"))
}

pub(super) fn wrap_image(
    lua: &Lua,
    w: u32,
    h: u32,
    rasterize: impl FnOnce() -> Vec<u8>,
) -> mlua::Result<Value> {
    let len = u64::from(w) * u64::from(h) * 4;
    let Some(bytes) = Budget::admit(lua, "CreateEditableImageAsync", true, |_| len)? else {
        return Err(rt_err("EditableImage memory budget exceeded."));
    };
    let pixels = rasterize();
    debug_assert_eq!(pixels.len() as u64, len);
    add_image(lua, new_image(w, h, pixels), bytes)
}

fn instance(value: &Value, class: &str) -> mlua::Result<Ref> {
    opt_inst_class(value)
        .filter(|(_, c)| c.as_str() == class)
        .map(|(r, _)| r)
        .ok_or_else(|| rt_err(format!("{class} expected")))
}

pub(crate) fn wrap_cage(
    lua: &Lua,
    (target, texture, options): (Value, Value, Value),
) -> mlua::Result<Value> {
    cage::project_image(
        lua,
        instance(&target, "WrapTarget")?,
        instance(&texture, "EditableImage")?,
        options,
    )
}

pub(crate) fn wrap_target(
    lua: &Lua,
    (target, texture, transfer): (Value, Value, Value),
) -> mlua::Result<Value> {
    let target = instance(&target, "WrapTarget")?;
    let texture = instance(&texture, "EditableImage")?;
    let transfer = instance(&transfer, "WrapTextureTransfer")?;
    let ((mesh, cage, origin), reference, lo, hi) = {
        let w = world(lua)?;
        let d = w.d();
        if !d.is_ancestor(d.dom.root_ref(), target) {
            return Err(rt_err(
                "CreateTextureInTargetSpaceAsync: DataModel is null.",
            ));
        }
        // The receiver selects the target part. A transfer can supply
        // bounds and reference UVs without a Decal or prepared mesh.
        let inputs = wrap_inputs(d, target, "CreateTextureInTargetSpaceAsync")?;
        let reference = transfer::content(d, transfer, "ReferenceCageMeshContent", "");
        let bound = |key| match d.prop(transfer, key) {
            Some(Variant::Vector2(v)) => Vec2::new(v.x, v.y),
            _ => Vec2::splat(f32::INFINITY),
        };
        (inputs, reference, bound("UVMinBound"), bound("UVMaxBound"))
    };
    let (w, h, pixels) = wrap_source(texture)?;
    let tris = transfer::map_uvs(&mesh, &cage, &reference, origin, lo, hi).map_err(|error| match error {
        transfer::FETCH => rt_err("CreateTextureInTargetSpaceAsync failed: Failed to fetch required mesh data."),
        _ => rt_err("CreateTextureInTargetSpaceAsync failed: TextureCageProjection failed to produce any output images."),
    })?;
    wrap_image(lua, w, h, || {
        let reversed = tris
            .into_iter()
            .map(|(render, cage, weights)| (cage, render, weights));
        cage::rasterize(w, h, &pixels, reversed)
    })
}
