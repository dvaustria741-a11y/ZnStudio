//! Use the same Studio GetValidationRules capture as AvatarCreationService.
//! Evaluate only this bundled table once, without starting a game runtime.
use super::*;
use mlua::Table;
use std::collections::BTreeMap;
use std::sync::LazyLock;

pub(super) struct Mount {
    pub name: String,
    pub offset: Vec3,
    pub size: Vec3,
}
pub(super) struct Category {
    pub name: String,
    pub value: u32,
    pub rigid: bool,
    pub mounts: Vec<Mount>,
    pub texture: u32,
}
#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}
pub(super) struct Point {
    pub name: String,
    pub lower: Vec3,
    pub upper: Vec3,
}
pub(super) struct Body {
    pub name: String,
    pub bounds: BTreeMap<String, Bounds>,
    pub parts: BTreeMap<String, Vec<Point>>,
    pub triangles: usize,
    pub texture: u32,
}
pub(super) struct Rules {
    pub categories: Vec<Category>,
    pub bodies: Vec<Body>,
    pub full_body: BTreeMap<String, Bounds>,
    pub triangles: usize,
}

pub(super) static RULES: LazyLock<Rules> = LazyLock::new(|| read().expect("bundled avatar rules"));

fn read() -> mlua::Result<Rules> {
    let lua = mlua::Lua::new();
    lua.load(
        r#"
        Enum = { AssetType = setmetatable({}, {__index = function(_, key) return key end}) }
        Vector3 = { new = function(...) return {...} end }
        Vector2, Color3 = Vector3, Vector3
    "#,
    )
    .exec()?;
    let f: mlua::Function = lua
        .load(include_str!(
            "../../crates/rustudio-engine/src/domains/avatar_rules.luau"
        ))
        .eval()?;
    let t = f.call::<Table>(())?;
    let mesh = t.get::<Table>("MeshRules")?;
    let budgets = mesh.get::<Table>("BodyPartMaxTriangles")?;
    let textures = t
        .get::<Table>("TextureRules")?
        .get::<Table>("AssetTextureLimits")?;
    let texture = |name: &str| textures.get::<Table>(name)?.get::<u32>("ColorMapSize");
    let parse_bounds = |tbl: Table| -> mlua::Result<BTreeMap<String, Bounds>> {
        let mut out = BTreeMap::new();
        for pair in tbl.pairs::<String, Table>() {
            let (scale, b) = pair?;
            out.insert(
                scale,
                Bounds {
                    min: Vec3::from(b.get::<[f32; 3]>("MinSize")?),
                    max: Vec3::from(b.get::<[f32; 3]>("MaxSize")?),
                },
            );
        }
        Ok(out)
    };
    let mut categories = vec![];
    for pair in t.get::<Table>("AccessoryRules")?.pairs::<String, Table>() {
        let (asset, rule) = pair?;
        let name = asset.strip_suffix("Accessory").unwrap_or(&asset);
        let mut mounts = vec![];
        for m in rule.get::<Table>("Attachments")?.sequence_values::<Table>() {
            let m = m?;
            let vector = |key| m.get::<[f32; 3]>(key).map(Vec3::from);
            mounts.push(Mount {
                name: m.get("Name")?,
                offset: vector("Offset")?,
                size: vector("Size")?,
            });
        }
        categories.push(Category {
            name: name.to_owned(),
            value: doc::enum_item_value("AccessoryType", name).expect("AccessoryType"),
            rigid: rule.get("RigidAllowed")?,
            mounts,
            texture: texture(&asset)?,
        });
    }
    categories.sort_by_key(|c| c.value);
    let mut bodies = vec![];
    for pair in t.get::<Table>("BodyPartRules")?.pairs::<String, Table>() {
        let (name, rule) = pair?;
        let bounds = parse_bounds(rule.get::<Table>("Bounds")?)?;
        let mut parts = BTreeMap::new();
        for p in rule.get::<Table>("SubParts")?.pairs::<String, Table>() {
            let (part, points) = p?;
            let mut list = points
                .pairs::<String, Table>()
                .map(|r| {
                    let (att, b) = r?;
                    Ok(Point {
                        name: att,
                        lower: Vec3::from(b.get::<[f32; 3]>("LowerBound")?),
                        upper: Vec3::from(b.get::<[f32; 3]>("UpperBound")?),
                    })
                })
                .collect::<mlua::Result<Vec<_>>>()?;
            list.sort_by(|a, b| a.name.cmp(&b.name));
            parts.insert(part, list);
        }
        bodies.push(Body {
            triangles: budgets.get(name.as_str())?,
            texture: texture(&name)?,
            name,
            bounds,
            parts,
        });
    }
    bodies.sort_by(|a, b| a.name.cmp(&b.name));
    let full_body = parse_bounds(
        t.get::<Table>("FullBodyRules")?
            .get::<Table>("Bounds")?,
    )?;
    Ok(Rules {
        categories,
        bodies,
        full_body,
        triangles: mesh.get("AccessoryMaxTriangles")?,
    })
}
