//! WrapDeformer inputs are private mesh data. Only its script-visible
//! CreateEditableMeshAsync result enters EditableService accounting.
use super::*;
use mlua::IntoLua;
use rustudio_core::cage_rbf;

// Release the mesh lock before reading the next input. The part and
// either cage are allowed to refer to the same EditableMesh.
fn read<T>(content: Value, f: impl FnOnce(&Mesh) -> mlua::Result<T>) -> mlua::Result<T> {
    read_mesh(&content_of(&content).unwrap_or_else(Content::none), f)
}

pub(super) fn read_mesh<T>(content: &Content, f: impl FnOnce(&Mesh) -> mlua::Result<T>) -> mlua::Result<T> {
    match content.value() {
        ContentType::Object(r) => {
            let mesh = with(|s| s.meshes.get(r).cloned())
                .ok_or_else(|| rt_err("the object is not an EditableMesh"))?;
            let guard = lock(&mesh);
            f(&guard)
        }
        ContentType::Uri(uri) if !uri.is_empty() => {
            let mesh =
                mesh_from_uri(uri).map_err(|_| rt_err(format!("Failed to load mesh {uri}")))?;
            f(&mesh)
        }
        _ => Err(rt_err("Failed to load mesh ")),
    }
}

fn positions(mesh: &Mesh, offset: Vec3) -> Vec<Vec3> {
    mesh.verts.iter().map(|(_, v)| v.p - offset).collect()
}

fn center(points: &[Vec3]) -> Vec3 {
    let Some(&first) = points.first() else {
        return Vec3::ZERO;
    };
    let (lo, hi) = points
        .iter()
        .fold((first, first), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    (lo + hi) * 0.5
}

/// Internal avatar callback. The destination is a mesh part for display,
/// a point for GetDeformedCFrameAsync or nil for a new fixed mesh.
pub(crate) fn deform(
    lua: &Lua,
    (rest, goal, source, origin, destination): (Value, Value, Value, Value, Value),
) -> mlua::Result<Value> {
    let o = opt_ud::<LVector3>(&origin)
        .ok_or_else(|| rt_err("Missing cage origin"))?
        .0;
    let rest = read(rest, |m| Ok(positions(m, Vec3::ZERO)))?;
    let goal = read(goal, |m| Ok(positions(m, Vec3::ZERO)))?;
    if let Some(point) = opt_ud::<LVector3>(&destination) {
        let mesh = read(source, |m| Ok(positions(m, o)))?;
        let p = point.0 - o;
        let q = cage_rbf::fit_points_near(&rest, &goal, &mesh, &[p])
            .and_then(|v| v.first().copied())
            .unwrap_or(p);
        return LVector3(q).into_lua(lua);
    }
    if let Some(part) = opt_inst(&destination) {
        let mut mesh = read(source, |m| Ok(m.clone()))?;
        let points = positions(&mesh, o);
        if let Some(deformed) = cage_rbf::fit_points(&rest, &goal, &points) {
            let c = mesh.bounds().map_or(Vec3::ZERO, |(lo, hi)| (lo + hi) * 0.5);
            mesh.set_wrap_positions(&deformed, o);
            show_mesh(lua, part, Some(&mesh), c)?;
        } else {
            show_mesh(lua, part, None, Vec3::ZERO)?;
        }
        return Ok(Value::Nil);
    }
    let (mut mesh, bytes) = read(source, |m| {
        let count = m
            .faces
            .iter()
            .map(|(_, f)| match f.v.len() {
                4 => 2,
                3 => 1,
                _ => 0,
            })
            .sum();
        let bytes = Budget::admit_wrap(lua, count)?;
        Ok((m.wrap_result()?, bytes))
    })?;
    let points = positions(&mesh, o);
    if let Some(deformed) = cage_rbf::fit_points(&rest, &goal, &points) {
        mesh.set_wrap_positions(&deformed, -center(&deformed));
    }
    add_mesh(lua, mesh, bytes)
}
