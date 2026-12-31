//! FBX model import for `InsertService:LoadAsset` on FBX uploads (binary FBX
//! 7.x, as Blender and most tools write it).
//!
//! What Roblox's importer makes of an FBX upload, and what this reproduces:
//! a Model holding one MeshPart per mesh node, named after the node, with
//! empty nodes becoming Models and child meshes nested under their parent.
//! Every MeshPart is re-centred on its own bounding box (its CFrame sits at
//! the box centre, Size = the box). Units: one metre in the file (after the
//! node transforms and the file's UnitScaleFactor, which counts centimetres)
//! is one stud; axes: the file's Y-up space turned 180° about Y. Those rules
//! were checked against Place A' gun packs, whose generator records where
//! the uploaded meshes ended up (Shared/GunMeshes: same sizes and centres,
//! "turned 180 degrees about Y"). Materials give the part its Color; an
//! embedded texture (Video content) becomes the MeshPart's TextureID.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use glam::{DMat3, DMat4, DVec3, Mat3, Vec2, Vec3};

#[derive(Debug, Clone)]
#[allow(dead_code)] // every FBX property type is parsed; not all are read
pub enum Prop {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Vec<u8>),
    Raw(Vec<u8>),
    Floats(Vec<f64>),
    Ints(Vec<i64>),
}

impl Prop {
    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Prop::Int(i) => Some(*i as f64),
            Prop::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Prop::Int(i) => Some(*i),
            Prop::Float(f) => Some(*f as i64),
            _ => None,
        }
    }
    pub(crate) fn as_str(&self) -> Option<&[u8]> {
        match self {
            Prop::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub props: Vec<Prop>,
    pub kids: Vec<Node>,
}

impl Node {
    pub(crate) fn child(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == name)
    }
    pub(crate) fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.kids.iter().filter(move |k| k.name == name)
    }
    /// Properties70 entries: name → values after the 4 header fields.
    pub(crate) fn props70(&self) -> HashMap<String, Vec<Prop>> {
        let mut out = HashMap::new();
        if let Some(p) = self.child("Properties70") {
            for e in p.children("P") {
                if let Some(Prop::Str(n)) = e.props.first() {
                    out.insert(
                        String::from_utf8_lossy(n).into_owned(),
                        e.props.iter().skip(4).cloned().collect(),
                    );
                }
            }
        }
        out
    }
}

const MAGIC: &[u8] = b"Kaydara FBX Binary  \0";

pub fn is_fbx(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC) || bytes.starts_with(b"; FBX")
}

struct Reader<'a> {
    b: &'a [u8],
    wide: bool,
}

impl Reader<'_> {
    fn u32(&self, o: usize) -> Result<u32, String> {
        self.b
            .get(o..o + 4)
            .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
            .ok_or_else(|| "FBX: truncated".to_string())
    }
    fn u64(&self, o: usize) -> Result<u64, String> {
        self.b
            .get(o..o + 8)
            .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
            .ok_or_else(|| "FBX: truncated".to_string())
    }
    fn slice(&self, o: usize, n: usize) -> Result<&[u8], String> {
        self.b
            .get(o..o.checked_add(n).ok_or("FBX: bad length")?)
            .ok_or_else(|| "FBX: truncated".to_string())
    }

    /// One node record at `o`; None for the null record that ends a list.
    fn node(&self, o: usize, depth: usize) -> Result<(Option<Node>, usize), String> {
        if depth > 64 {
            return Err("FBX: nodes nested too deeply".into());
        }
        let (end, nprops, mut o) = if self.wide {
            (self.u64(o)? as usize, self.u64(o + 8)? as usize, o + 24)
        } else {
            (self.u32(o)? as usize, self.u32(o + 4)? as usize, o + 12)
        };
        let name_len = *self.b.get(o).ok_or("FBX: truncated")? as usize;
        o += 1;
        if end == 0 {
            return Ok((None, o + name_len));
        }
        if end > self.b.len() || end < o {
            return Err("FBX: node runs past the end of the file".into());
        }
        let name = String::from_utf8_lossy(self.slice(o, name_len)?).into_owned();
        o += name_len;
        let mut props = Vec::with_capacity(nprops.min(64));
        for _ in 0..nprops {
            let t = *self.b.get(o).ok_or("FBX: truncated")?;
            o += 1;
            let (p, n) = self.prop(t, o)?;
            props.push(p);
            o += n;
        }
        let mut kids = Vec::new();
        while o < end {
            let (k, next) = self.node(o, depth + 1)?;
            o = next;
            match k {
                Some(k) => kids.push(k),
                None => break,
            }
        }
        Ok((Some(Node { name, props, kids }), end))
    }

    fn prop(&self, t: u8, o: usize) -> Result<(Prop, usize), String> {
        let f = |n: usize| self.slice(o, n);
        Ok(match t {
            b'Y' => (
                Prop::Int(i16::from_le_bytes(f(2)?.try_into().unwrap()) as i64),
                2,
            ),
            b'C' => (Prop::Bool(f(1)?[0] != 0), 1),
            b'I' => (
                Prop::Int(i32::from_le_bytes(f(4)?.try_into().unwrap()) as i64),
                4,
            ),
            b'F' => (
                Prop::Float(f32::from_le_bytes(f(4)?.try_into().unwrap()) as f64),
                4,
            ),
            b'D' => (
                Prop::Float(f64::from_le_bytes(f(8)?.try_into().unwrap())),
                8,
            ),
            b'L' => (Prop::Int(i64::from_le_bytes(f(8)?.try_into().unwrap())), 8),
            b'S' | b'R' => {
                let n = self.u32(o)? as usize;
                let s = self.slice(o + 4, n)?.to_vec();
                (
                    if t == b'S' {
                        Prop::Str(s)
                    } else {
                        Prop::Raw(s)
                    },
                    4 + n,
                )
            }
            b'f' | b'd' | b'l' | b'i' | b'b' => {
                let count = self.u32(o)? as usize;
                let enc = self.u32(o + 4)?;
                let clen = self.u32(o + 8)? as usize;
                let raw = self.slice(o + 12, clen)?;
                let elem = match t {
                    b'f' | b'i' => 4,
                    b'd' | b'l' => 8,
                    _ => 1,
                };
                let data = if enc == 1 {
                    let mut out = Vec::with_capacity(count.saturating_mul(elem).min(1 << 28));
                    flate2::read::ZlibDecoder::new(raw)
                        .read_to_end(&mut out)
                        .map_err(|e| format!("FBX: bad compressed array: {e}"))?;
                    out
                } else {
                    raw.to_vec()
                };
                if data.len() < count.saturating_mul(elem) {
                    return Err("FBX: array shorter than its count".into());
                }
                let p = match t {
                    b'f' => Prop::Floats(
                        data.chunks_exact(4)
                            .take(count)
                            .map(|c| f32::from_le_bytes(c.try_into().unwrap()) as f64)
                            .collect(),
                    ),
                    b'd' => Prop::Floats(
                        data.chunks_exact(8)
                            .take(count)
                            .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                    b'i' => Prop::Ints(
                        data.chunks_exact(4)
                            .take(count)
                            .map(|c| i32::from_le_bytes(c.try_into().unwrap()) as i64)
                            .collect(),
                    ),
                    b'l' => Prop::Ints(
                        data.chunks_exact(8)
                            .take(count)
                            .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                    _ => Prop::Ints(data.iter().take(count).map(|b| *b as i64).collect()),
                };
                (p, 12 + clen)
            }
            other => return Err(format!("FBX: unknown property type {:?}", other as char)),
        })
    }
}

/// Parses a binary FBX file into its top-level nodes.
pub fn parse(bytes: &[u8]) -> Result<(u32, Vec<Node>), String> {
    if bytes.starts_with(b"; FBX") {
        return Err("ASCII FBX files aren't supported (export as binary FBX)".into());
    }
    if !bytes.starts_with(MAGIC) || bytes.len() < 27 {
        return Err("not an FBX file".into());
    }
    let version = u32::from_le_bytes(bytes[23..27].try_into().unwrap());
    let r = Reader {
        b: bytes,
        wide: version >= 7500,
    };
    let mut o = 27;
    let mut top = Vec::new();
    while o + 13 < bytes.len() {
        let (n, next) = r.node(o, 0)?;
        match n {
            Some(n) => top.push(n),
            None => break,
        }
        o = next;
    }
    Ok((version, top))
}

/// What kind of Roblox instance an FBX Model node maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeKind {
    #[default]
    Group,
    Mesh,
    Bone,
}

/// One bone in a skinned mesh's bind-pose skeleton (parent-before-child).
#[derive(Debug, Clone)]
pub struct MeshSkinBone {
    pub name: String,
    /// Parent index in `MeshSkin::bones` (always `< self_index`).
    pub parent: Option<usize>,
    /// Bind-pose world position in Roblox space (studs, same space as `Geometry::positions`).
    pub pos: Vec3,
    /// Bind-pose world orientation in Roblox space (right-handed orthonormal).
    pub rot: Mat3,
}

/// Per-mesh skinning table and per-corner bone weights for Roblox `.mesh` v4.00.
#[derive(Debug, Clone, Default)]
pub struct MeshSkin {
    pub bones: Vec<MeshSkinBone>,
    /// Bone indices (into `bones`) per corner of `Geometry::positions`.
    pub corner_bones: Vec<[u16; 4]>,
    /// Quantized u8 weights (summing to 255) per corner of `Geometry::positions`.
    pub corner_weights: Vec<[u8; 4]>,
}

/// Triangle geometry in Roblox space (studs), de-indexed, UVs top-left origin.
#[derive(Debug, Clone, Default)]
pub struct Geometry {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<Vec2>,
    pub skin: Option<MeshSkin>,
}

#[derive(Debug, Clone)]
pub struct ImportNode {
    pub name: String,
    /// Index of the parent node in the list (None: the top Model).
    pub parent: Option<usize>,
    pub kind: NodeKind,
    /// Rest/bind world position in Roblox space (studs).
    pub world_pos: Vec3,
    /// Rest/bind world orientation in Roblox space (180°-Y basis-changed).
    pub world_rot: Mat3,
    pub mesh: Option<Geometry>,
    pub color: Option<[f32; 3]>,
    /// Embedded texture bytes (PNG / JPEG / ...) and file name.
    pub texture: Option<(String, Vec<u8>)>,
}

pub(crate) fn vec3_prop(p: &HashMap<String, Vec<Prop>>, name: &str, default: DVec3) -> DVec3 {
    match p.get(name) {
        Some(v) if v.len() >= 3 => DVec3::new(
            v[0].as_f64().unwrap_or(default.x),
            v[1].as_f64().unwrap_or(default.y),
            v[2].as_f64().unwrap_or(default.z),
        ),
        _ => default,
    }
}

/// Euler angles (degrees) in FBX's default XYZ order: X applied first.
fn euler(deg: DVec3) -> DMat4 {
    euler_ordered(deg, 0)
}

/// Euler angles (degrees) in an FBX RotationOrder (0 XYZ, 1 XZY, 2 YZX,
/// 3 YXZ, 4 ZXY, 5 ZYX): the order's first axis is applied first.
pub(crate) fn euler_ordered(deg: DVec3, order: i64) -> DMat4 {
    let r = deg * (std::f64::consts::PI / 180.0);
    let (x, y, z) = (DMat4::from_rotation_x(r.x), DMat4::from_rotation_y(r.y), DMat4::from_rotation_z(r.z));
    match order {
        1 => y * z * x,
        2 => x * z * y,
        3 => z * x * y,
        4 => y * x * z,
        5 => x * y * z,
        _ => z * y * x,
    }
}

/// A node's local transform (translation, pre-rotation, rotation in the
/// node's RotationOrder, scaling and their pivots, as FBX defines them).
/// The RotationOrder counts only with RotationActive set, as in the FBX SDK
/// (Studio's animation import, measured: a ZYX order without
/// RotationActive is read as XYZ; crates/rustudio-core/src/fbx_anim.rs).
pub(crate) fn local_matrix(p: &HashMap<String, Vec<Prop>>) -> DMat4 {
    let active = p.get("RotationActive").and_then(|v| v.first()?.as_i64()).unwrap_or(0) != 0;
    let order = if active { p.get("RotationOrder").and_then(|v| v.first()?.as_i64()).unwrap_or(0) } else { 0 };
    let t = vec3_prop(p, "Lcl Translation", DVec3::ZERO);
    let r = vec3_prop(p, "Lcl Rotation", DVec3::ZERO);
    let s = vec3_prop(p, "Lcl Scaling", DVec3::ONE);
    let pre = vec3_prop(p, "PreRotation", DVec3::ZERO);
    let post = vec3_prop(p, "PostRotation", DVec3::ZERO);
    let roff = vec3_prop(p, "RotationOffset", DVec3::ZERO);
    let rpiv = vec3_prop(p, "RotationPivot", DVec3::ZERO);
    let soff = vec3_prop(p, "ScalingOffset", DVec3::ZERO);
    let spiv = vec3_prop(p, "ScalingPivot", DVec3::ZERO);
    DMat4::from_translation(t)
        * DMat4::from_translation(roff)
        * DMat4::from_translation(rpiv)
        * euler(pre)
        * euler_ordered(r, order)
        * euler(post).inverse()
        * DMat4::from_translation(-rpiv)
        * DMat4::from_translation(soff)
        * DMat4::from_translation(spiv)
        * DMat4::from_scale(s)
        * DMat4::from_translation(-spiv)
}

/// A node's non-inherited FBX geometric offset (`GeometricTranslation`,
/// `GeometricRotation`, `GeometricScaling`): applies only to the node's own
/// mesh geometry and is never propagated to child nodes.
pub(crate) fn geometric_matrix(p: &HashMap<String, Vec<Prop>>) -> DMat4 {
    let gt = vec3_prop(p, "GeometricTranslation", DVec3::ZERO);
    let gr = vec3_prop(p, "GeometricRotation", DVec3::ZERO);
    let gs = vec3_prop(p, "GeometricScaling", DVec3::ONE);
    DMat4::from_translation(gt) * euler(gr) * DMat4::from_scale(gs)
}

fn floats(n: Option<&Node>) -> Vec<f64> {
    match n.and_then(|n| n.props.first()) {
        Some(Prop::Floats(v)) => v.clone(),
        _ => Vec::new(),
    }
}

fn ints(n: Option<&Node>) -> Vec<i64> {
    match n.and_then(|n| n.props.first()) {
        Some(Prop::Ints(v)) => v.clone(),
        _ => Vec::new(),
    }
}

fn text(n: Option<&Node>) -> String {
    n.and_then(|n| n.props.first())
        .and_then(|p| p.as_str())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default()
}

/// A per-corner value from a LayerElement (normals or UVs).
fn layer_value(
    mapping: &str,
    reference: &str,
    index: &[i64],
    corner: usize,
    vertex: usize,
    polygon: usize,
) -> Option<usize> {
    let i = match mapping {
        "ByPolygonVertex" => corner,
        "ByVertice" | "ByVertex" => vertex,
        "ByPolygon" => polygon,
        "AllSame" => 0,
        _ => corner,
    };
    if reference == "IndexToDirect" || reference == "Index" {
        index.get(i).and_then(|v| usize::try_from(*v).ok())
    } else {
        Some(i)
    }
}

fn subtype(n: &Node) -> String {
    n.props
        .get(2)
        .and_then(|p| p.as_str())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default()
}

fn mat4_prop(n: Option<&Node>) -> Option<DMat4> {
    let f = floats(n);
    if f.len() != 16 || !f.iter().all(|v| v.is_finite()) {
        return None;
    }
    let arr: [f64; 16] = f.try_into().ok()?;
    Some(DMat4::from_cols_array(&arr))
}

/// Converts an FBX world transform matrix (in centimetres × `unit`) to a rigid
/// Roblox world transform (studs, rotated 180° about Y by basis conjugation
/// `f * R * f` matching `fbx_anim::turn`).
fn rigid_from_fbx(m_fbx: DMat4, unit: f64) -> (Vec3, Mat3) {
    let scale = unit / 100.0;
    let p = m_fbx.w_axis.truncate() * scale;
    let pos = Vec3::new(-p.x as f32, p.y as f32, -p.z as f32);

    let c0 = m_fbx.x_axis.truncate();
    let c1 = m_fbx.y_axis.truncate();
    let c2 = m_fbx.z_axis.truncate();
    let x = if c0.length_squared() > 1e-18 {
        c0.normalize()
    } else {
        DVec3::X
    };
    let y_raw = c1 - x * c1.dot(x);
    let y = if y_raw.length_squared() > 1e-18 {
        y_raw.normalize()
    } else {
        let fallback = if x.abs().y < 0.9 { DVec3::Y } else { DVec3::Z };
        (fallback - x * fallback.dot(x)).normalize()
    };
    let mut z = x.cross(y);
    if z.length_squared() < 1e-18 {
        z = DVec3::Z;
    } else {
        z = z.normalize();
    }
    // Keep right-handed rotation even if the source matrix had reflection/scale.
    let _ = c2;
    let r_fbx = DMat3::from_cols(x, y, z);
    let f = DMat3::from_diagonal(DVec3::new(-1.0, 1.0, -1.0));
    let r_rbx = (f * r_fbx * f).as_mat3();
    (pos, r_rbx)
}

/// Quantizes up to 4 bone influences into `[u16; 4]` bone indices and `[u8; 4]`
/// weights summing to exactly 255 (falling back to `[0, 0, 0, 0]` / `[255, 0, 0, 0]`
/// when a control point has no positive weights).
fn quantize_weights(influences: &[(u16, f64)]) -> ([u16; 4], [u8; 4]) {
    let mut merged: Vec<(u16, f64)> = Vec::new();
    for &(b, w) in influences {
        if !w.is_finite() || w <= 0.0 {
            continue;
        }
        if let Some(slot) = merged.iter_mut().find(|(id, _)| *id == b) {
            slot.1 += w;
        } else {
            merged.push((b, w));
        }
    }
    merged.sort_by(|a, b| b.1.total_cmp(&a.1));
    merged.truncate(4);
    let sum: f64 = merged.iter().map(|(_, w)| *w).sum();
    if merged.is_empty() || sum <= 0.0 {
        return ([0, 0, 0, 0], [255, 0, 0, 0]);
    }

    let mut ids = [0u16; 4];
    let mut exact = [0.0f64; 4];
    let mut floors = [0u8; 4];
    let mut rem_sum: i32 = 255;
    for (k, &(b, w)) in merged.iter().enumerate() {
        ids[k] = b;
        let e = (w / sum) * 255.0;
        exact[k] = e;
        let fl = e.floor().clamp(0.0, 255.0) as u8;
        floors[k] = fl;
        rem_sum -= fl as i32;
    }
    // Distribute rounding remainder to entries with largest fractional parts.
    let mut order: Vec<usize> = (0..merged.len()).collect();
    order.sort_by(|&a, &b| (exact[b] - floors[b] as f64).total_cmp(&(exact[a] - floors[a] as f64)));
    let mut oi = 0;
    while rem_sum > 0 && !order.is_empty() {
        let idx = order[oi % order.len()];
        if floors[idx] < 255 {
            floors[idx] += 1;
            rem_sum -= 1;
        }
        oi += 1;
    }
    while rem_sum < 0 && !order.is_empty() {
        let idx = order[order.len() - 1 - (oi % order.len())];
        if floors[idx] > 0 {
            floors[idx] -= 1;
            rem_sum += 1;
        }
        oi += 1;
    }
    // Clear bone ids whose quantized weight became 0.
    for k in 0..4 {
        if floors[k] == 0 {
            ids[k] = 0;
        }
    }
    (ids, floors)
}

/// Triangles of a Geometry node, transformed by `m` (normals by its rotation),
/// optionally attaching per-corner skinning weights mapped from control points.
fn geometry(g: &Node, m: DMat4, cp_skin: Option<(&[([u16; 4], [u8; 4])], Vec<MeshSkinBone>)>) -> Geometry {
    let verts = floats(g.child("Vertices"));
    let poly = ints(g.child("PolygonVertexIndex"));
    let nl = g.child("LayerElementNormal");
    let (n_map, n_ref) = (
        text(nl.and_then(|l| l.child("MappingInformationType"))),
        text(nl.and_then(|l| l.child("ReferenceInformationType"))),
    );
    let normals = floats(nl.and_then(|l| l.child("Normals")));
    let n_index = ints(nl.and_then(|l| l.child("NormalsIndex")));
    let ul = g.child("LayerElementUV");
    let (u_map, u_ref) = (
        text(ul.and_then(|l| l.child("MappingInformationType"))),
        text(ul.and_then(|l| l.child("ReferenceInformationType"))),
    );
    let uvs = floats(ul.and_then(|l| l.child("UV")));
    let u_index = ints(ul.and_then(|l| l.child("UVIndex")));
    let nm = m.inverse().transpose();
    let flip_winding = m.determinant() < 0.0;
    let pos = |v: usize| -> Option<Vec3> {
        let p = DVec3::new(
            *verts.get(v * 3)?,
            *verts.get(v * 3 + 1)?,
            *verts.get(v * 3 + 2)?,
        );
        Some(m.transform_point3(p).as_vec3())
    };
    let mut out = Geometry::default();
    let mut skin_corner_bones = Vec::new();
    let mut skin_corner_weights = Vec::new();
    let mut face: Vec<(usize, usize)> = Vec::new(); // (vertex, corner)
    let mut polygon = 0;
    for (corner, raw) in poly.iter().enumerate() {
        let last = *raw < 0;
        let v = if last {
            (-raw - 1) as usize
        } else {
            *raw as usize
        };
        face.push((v, corner));
        if !last {
            continue;
        }
        for k in 1..face.len().saturating_sub(1) {
            let tri = if flip_winding {
                [face[0], face[k + 1], face[k]]
            } else {
                [face[0], face[k], face[k + 1]]
            };
            let ps: Option<Vec<Vec3>> = tri.iter().map(|(v, _)| pos(*v)).collect();
            let Some(ps) = ps else { continue };
            let flat = (ps[1] - ps[0]).cross(ps[2] - ps[0]).normalize_or_zero();
            for (j, (v, c)) in tri.iter().enumerate() {
                out.positions.push(ps[j]);
                let n = layer_value(&n_map, &n_ref, &n_index, *c, *v, polygon)
                    .and_then(|i| {
                        Some(DVec3::new(
                            *normals.get(i * 3)?,
                            *normals.get(i * 3 + 1)?,
                            *normals.get(i * 3 + 2)?,
                        ))
                    })
                    .map(|n| nm.transform_vector3(n).as_vec3().normalize_or_zero())
                    .unwrap_or(flat);
                out.normals.push(n);
                let uv = layer_value(&u_map, &u_ref, &u_index, *c, *v, polygon)
                    .and_then(|i| {
                        Some(Vec2::new(
                            *uvs.get(i * 2)? as f32,
                            1.0 - *uvs.get(i * 2 + 1)? as f32,
                        ))
                    })
                    .unwrap_or(Vec2::ZERO);
                out.uvs.push(uv);
                if let Some((cp_table, _)) = &cp_skin {
                    let (bi, bw) = cp_table.get(*v).copied().unwrap_or(([0, 0, 0, 0], [255, 0, 0, 0]));
                    skin_corner_bones.push(bi);
                    skin_corner_weights.push(bw);
                }
            }
        }
        face.clear();
        polygon += 1;
    }
    if let Some((_, bones)) = cp_skin {
        if !out.positions.is_empty() && !bones.is_empty() {
            out.skin = Some(MeshSkin {
                bones,
                corner_bones: skin_corner_bones,
                corner_weights: skin_corner_weights,
            });
        }
    }
    out
}

struct ClusterInfo {
    bone_id: i64,
    indexes: Vec<i64>,
    weights: Vec<f64>,
    transform: Option<DMat4>,
    transform_link: Option<DMat4>,
}

/// The nodes Roblox's importer would make from an FBX file.
pub fn import(bytes: &[u8]) -> Result<Vec<ImportNode>, String> {
    let (_, top) = parse(bytes)?;
    let find = |name: &str| top.iter().find(|n| n.name == name);
    let objects = find("Objects").ok_or("FBX: no Objects section")?;
    // Unit scale: the file counts centimetres × UnitScaleFactor; a metre is a stud.
    let unit = find("GlobalSettings")
        .map(|g| g.props70())
        .and_then(|p| p.get("UnitScaleFactor").and_then(|v| v.first()?.as_f64()))
        .unwrap_or(1.0);
    let to_roblox = DMat4::from_rotation_y(std::f64::consts::PI)
        * DMat4::from_scale(DVec3::splat(unit / 100.0));

    let mut by_id: HashMap<i64, &Node> = HashMap::new();
    for o in &objects.kids {
        if let Some(id) = o.props.first().and_then(|p| p.as_i64()) {
            by_id.insert(id, o);
        }
    }
    // Object-object links: child → parent, and parent → children (in file order).
    let mut parent: HashMap<i64, i64> = HashMap::new();
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    if let Some(c) = find("Connections") {
        for l in c.children("C") {
            let (Some(a), Some(b)) = (
                l.props.get(1).and_then(|p| p.as_i64()),
                l.props.get(2).and_then(|p| p.as_i64()),
            ) else {
                continue;
            };
            parent.entry(a).or_insert(b);
            children.entry(b).or_default().push(a);
        }
    }
    let is = |id: i64, class: &str| by_id.get(&id).is_some_and(|n| n.name == class);
    let obj_name = |n: &Node| -> String {
        let raw = n.props.get(1).and_then(|p| p.as_str()).unwrap_or_default();
        let s = raw.split(|b| *b == 0).next().unwrap_or_default();
        String::from_utf8_lossy(s).into_owned()
    };

    // Pass 1: collect skin Deformer -> Cluster links per Geometry.
    let mut geom_clusters: HashMap<i64, Vec<ClusterInfo>> = HashMap::new();
    let mut cluster_bone_ids: HashSet<i64> = HashSet::new();
    for (&id, &node) in &by_id {
        if node.name != "Geometry" {
            continue;
        }
        let mut clusters = Vec::new();
        for &skin_id in children.get(&id).into_iter().flatten() {
            if !is(skin_id, "Deformer") {
                continue;
            }
            for &cl_id in children.get(&skin_id).into_iter().flatten() {
                if !is(cl_id, "Deformer") {
                    continue;
                }
                let cl = by_id[&cl_id];
                let st = subtype(cl);
                if !st.is_empty() && !st.eq_ignore_ascii_case("Cluster") {
                    continue;
                }
                let Some(&bone_id) = children
                    .get(&cl_id)
                    .into_iter()
                    .flatten()
                    .find(|&&cid| is(cid, "Model"))
                else {
                    continue;
                };
                cluster_bone_ids.insert(bone_id);
                clusters.push(ClusterInfo {
                    bone_id,
                    indexes: ints(cl.child("Indexes")),
                    weights: floats(cl.child("Weights")),
                    transform: mat4_prop(cl.child("Transform")),
                    transform_link: mat4_prop(cl.child("TransformLink")),
                });
            }
        }
        if !clusters.is_empty() {
            geom_clusters.insert(id, clusters);
        }
    }

    // Pass 2: DFS traverse all Model nodes from root (0) to compute world matrices
    // and establish parent-before-child ordering.
    struct RawModel {
        id: i64,
        parent: Option<usize>,
        world: DMat4,
        geom_world: DMat4,
        geom_id: Option<i64>,
        is_bone: bool,
    }
    let mut raw_models: Vec<RawModel> = Vec::new();
    let mut id_to_idx: HashMap<i64, usize> = HashMap::new();
    let mut stack: Vec<(i64, Option<usize>, DMat4)> = children
        .get(&0)
        .map(|v| {
            v.iter()
                .rev()
                .filter(|c| is(**c, "Model"))
                .map(|c| (*c, None, DMat4::IDENTITY))
                .collect()
        })
        .unwrap_or_default();
    let mut visited: HashSet<i64> = HashSet::new();
    while let Some((id, up, parent_m)) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let node = by_id[&id];
        let props = node.props70();
        let world = parent_m * local_matrix(&props);
        let geom_world = world * geometric_matrix(&props);
        let kids = children.get(&id).cloned().unwrap_or_default();
        let geom_id = kids.iter().copied().find(|&k| {
            is(k, "Geometry") && !floats(by_id[&k].child("Vertices")).is_empty()
        });
        let st = subtype(node);
        let has_skeleton_attr = kids.iter().any(|&k| {
            if !is(k, "NodeAttribute") {
                return false;
            }
            let attr = by_id[&k];
            let ast = subtype(attr);
            let tf = text(attr.child("TypeFlags"));
            ast.eq_ignore_ascii_case("LimbNode")
                || ast.eq_ignore_ascii_case("Limb")
                || ast.eq_ignore_ascii_case("Skeleton")
                || tf.eq_ignore_ascii_case("Skeleton")
        });
        let is_bone = geom_id.is_none()
            && (st.eq_ignore_ascii_case("LimbNode")
                || st.eq_ignore_ascii_case("Limb")
                || has_skeleton_attr
                || cluster_bone_ids.contains(&id));
        let me = raw_models.len();
        id_to_idx.insert(id, me);
        raw_models.push(RawModel {
            id,
            parent: up,
            world,
            geom_world,
            geom_id,
            is_bone,
        });
        for k in kids.iter().rev().filter(|k| is(**k, "Model")) {
            stack.push((*k, Some(me), world));
        }
    }
    if raw_models.is_empty() {
        return Err("FBX: no models in the file".into());
    }

    // Compute canonical Roblox rest/bind transform per node (preferring Cluster
    // TransformLink when available so Bone rest CFrames match mesh skin bind poses).
    let mut node_xf: Vec<(Vec3, Mat3)> = raw_models
        .iter()
        .map(|rm| rigid_from_fbx(rm.world, unit))
        .collect();
    let mut bone_bind_override: HashMap<i64, (Vec3, Mat3)> = HashMap::new();
    for rm in &raw_models {
        let Some(gid) = rm.geom_id else { continue };
        let Some(clusters) = geom_clusters.get(&gid) else { continue };
        for cl in clusters {
            if let Some(tlink) = cl.transform_link {
                let m_bind = match cl.transform {
                    Some(tmesh) if tmesh.determinant().abs() > 1e-12 => {
                        rm.geom_world * tmesh.inverse() * tlink
                    }
                    _ => tlink,
                };
                bone_bind_override
                    .entry(cl.bone_id)
                    .or_insert_with(|| rigid_from_fbx(m_bind, unit));
            }
        }
    }
    for (idx, rm) in raw_models.iter().enumerate() {
        if rm.is_bone {
            if let Some(&xf) = bone_bind_override.get(&rm.id) {
                node_xf[idx] = xf;
            }
        }
    }

    // Pass 3: emit ImportNodes with skinned Geometry when skin clusters exist.
    let mut out = Vec::with_capacity(raw_models.len());
    for (idx, rm) in raw_models.iter().enumerate() {
        let node = by_id[&rm.id];
        let kids = children.get(&rm.id).cloned().unwrap_or_default();
        let geo = rm.geom_id.map(|gid| {
            let gnode = by_id[&gid];
            let skin_arg = geom_clusters.get(&gid).and_then(|clusters| {
                // Collect every cluster-referenced bone plus its bone ancestors.
                let mut included: HashSet<usize> = HashSet::new();
                for cl in clusters {
                    let Some(&bidx) = id_to_idx.get(&cl.bone_id) else { continue };
                    let mut cur = Some(bidx);
                    while let Some(ci) = cur {
                        if raw_models[ci].is_bone {
                            included.insert(ci);
                        }
                        cur = raw_models[ci].parent;
                    }
                }
                if included.is_empty() {
                    return None;
                }
                // Keep DFS order so every bone's parent index is strictly < self index.
                let mut ordered_bones: Vec<usize> = included.into_iter().collect();
                ordered_bones.sort_unstable();
                let mut bone_slot: HashMap<usize, usize> = HashMap::with_capacity(ordered_bones.len());
                for (slot, &mi) in ordered_bones.iter().enumerate() {
                    bone_slot.insert(mi, slot);
                }

                // Per-mesh bind overrides from this mesh's own clusters.
                let mut local_bind: HashMap<i64, (Vec3, Mat3)> = HashMap::new();
                for cl in clusters {
                    if let Some(tlink) = cl.transform_link {
                        let m_bind = match cl.transform {
                            Some(tmesh) if tmesh.determinant().abs() > 1e-12 => {
                                rm.geom_world * tmesh.inverse() * tlink
                            }
                            _ => tlink,
                        };
                        local_bind.insert(cl.bone_id, rigid_from_fbx(m_bind, unit));
                    }
                }

                let mut skin_bones = Vec::with_capacity(ordered_bones.len());
                for (slot, &mi) in ordered_bones.iter().enumerate() {
                    let bm = &raw_models[mi];
                    let raw_name = obj_name(by_id[&bm.id]);
                    let name = if raw_name.is_empty() {
                        format!("Bone_{slot}")
                    } else {
                        raw_name
                    };
                    let mut p = bm.parent;
                    let parent = loop {
                        match p {
                            Some(pi) => {
                                if let Some(&pslot) = bone_slot.get(&pi) {
                                    break Some(pslot);
                                }
                                p = raw_models[pi].parent;
                            }
                            None => break None,
                        }
                    };
                    let (pos, rot) = local_bind.get(&bm.id).copied().unwrap_or(node_xf[mi]);
                    skin_bones.push(MeshSkinBone { name, parent, pos, rot });
                }

                let num_cp = floats(gnode.child("Vertices")).len() / 3;
                let mut cp_infl: Vec<Vec<(u16, f64)>> = vec![Vec::new(); num_cp];
                for cl in clusters {
                    let Some(&mi) = id_to_idx.get(&cl.bone_id) else { continue };
                    let Some(&slot) = bone_slot.get(&mi) else { continue };
                    let Ok(slot_u16) = u16::try_from(slot) else { continue };
                    for (&vi, &w) in cl.indexes.iter().zip(&cl.weights) {
                        if vi >= 0 && (vi as usize) < num_cp && w > 0.0 && w.is_finite() {
                            cp_infl[vi as usize].push((slot_u16, w));
                        }
                    }
                }
                let cp_table: Vec<([u16; 4], [u8; 4])> = cp_infl
                    .iter()
                    .map(|inf| quantize_weights(inf))
                    .collect();
                Some((cp_table, skin_bones))
            });
            match skin_arg {
                Some((cp_table, bones)) => geometry(gnode, to_roblox * rm.geom_world, Some((&cp_table, bones))),
                None => geometry(gnode, to_roblox * rm.geom_world, None),
            }
        });
        let mut color = None;
        let mut texture = None;
        if let Some(mat) = kids.iter().find(|k| is(**k, "Material")) {
            let mp = by_id[mat].props70();
            if let Some(c) = mp.get("DiffuseColor").filter(|c| c.len() >= 3) {
                color = Some([
                    c[0].as_f64().unwrap_or(1.0) as f32,
                    c[1].as_f64().unwrap_or(1.0) as f32,
                    c[2].as_f64().unwrap_or(1.0) as f32,
                ]);
            }
            // Material ← Texture ← Video (embedded Content).
            for t in children
                .get(mat)
                .into_iter()
                .flatten()
                .filter(|t| is(**t, "Texture"))
            {
                for v in children
                    .get(t)
                    .into_iter()
                    .flatten()
                    .filter(|v| is(**v, "Video"))
                {
                    let vn = by_id[v];
                    if let Some(Prop::Raw(bytes)) =
                        vn.child("Content").and_then(|c| c.props.first())
                    {
                        if !bytes.is_empty() {
                            texture = Some((text(vn.child("RelativeFilename")), bytes.clone()));
                        }
                    }
                }
            }
        }
        let kind_mesh = geo.as_ref().is_some_and(|g| !g.positions.is_empty());
        let kind = if kind_mesh {
            NodeKind::Mesh
        } else if rm.is_bone {
            NodeKind::Bone
        } else {
            NodeKind::Group
        };
        let (world_pos, world_rot) = node_xf[idx];
        out.push(ImportNode {
            name: obj_name(node),
            parent: rm.parent,
            kind,
            world_pos,
            world_rot,
            mesh: if kind_mesh { geo } else { None },
            color,
            texture,
        });
    }
    Ok(out)
}

/// Encodes `g` as a skinned Roblox `"version 4.00"` mesh when `g.skin` is
/// present (partitioning triangles into <=26-bone subsets), or `None` if unskinned.
pub fn mesh_v4_skinned(g: &Geometry) -> Option<Vec<u8>> {
    let skin = g.skin.as_ref()?;
    let n = g.positions.len();
    if n < 3 || n % 3 != 0 || skin.bones.is_empty() || skin.corner_bones.len() != n || skin.corner_weights.len() != n {
        return None;
    }
    if skin.bones.len() > u16::MAX as usize {
        return None;
    }

    struct SubsetBuild {
        faces_begin: u32,
        faces_len: u32,
        verts_begin: u32,
        verts_len: u32,
        bones: Vec<u16>,
    }

    let num_tris = n / 3;
    let mut subsets: Vec<SubsetBuild> = Vec::new();
    let mut cur = SubsetBuild {
        faces_begin: 0,
        faces_len: 0,
        verts_begin: 0,
        verts_len: 0,
        bones: Vec::new(),
    };
    let mut out_verts: Vec<(Vec3, Vec3, Vec2)> = Vec::with_capacity(n);
    let mut out_envelopes: Vec<[u8; 8]> = Vec::with_capacity(n);
    let mut out_faces: Vec<[u32; 3]> = Vec::with_capacity(num_tris);

    for t in 0..num_tris {
        // Collect unique bones referenced with non-zero weight by this triangle (<= 12).
        let mut tri_bones: Vec<u16> = Vec::new();
        for k in 0..3 {
            let c = t * 3 + k;
            let ids = skin.corner_bones[c];
            let ws = skin.corner_weights[c];
            for j in 0..4 {
                if ws[j] > 0 && !tri_bones.contains(&ids[j]) {
                    tri_bones.push(ids[j]);
                }
            }
        }
        let add_count = tri_bones.iter().filter(|b| !cur.bones.contains(b)).count();
        if cur.faces_len > 0 && cur.bones.len() + add_count > 26 {
            subsets.push(cur);
            cur = SubsetBuild {
                faces_begin: out_faces.len() as u32,
                faces_len: 0,
                verts_begin: out_verts.len() as u32,
                verts_len: 0,
                bones: Vec::new(),
            };
        }
        for b in tri_bones {
            if !cur.bones.contains(&b) {
                cur.bones.push(b);
            }
        }
        let base_v = out_verts.len() as u32;
        for k in 0..3 {
            let c = t * 3 + k;
            let p = g.positions[c];
            let nn = g.normals.get(c).copied().unwrap_or(Vec3::Y);
            let uv = g.uvs.get(c).copied().unwrap_or(Vec2::ZERO);
            out_verts.push((p, nn, uv));
            let ids = skin.corner_bones[c];
            let ws = skin.corner_weights[c];
            let mut env = [0u8; 8];
            for j in 0..4 {
                env[4 + j] = ws[j];
                if ws[j] > 0 {
                    let local = cur.bones.iter().position(|&b| b == ids[j]).unwrap_or(0) as u8;
                    env[j] = local;
                }
            }
            out_envelopes.push(env);
        }
        out_faces.push([base_v, base_v + 1, base_v + 2]);
        cur.faces_len += 1;
        cur.verts_len += 3;
    }
    if cur.faces_len > 0 {
        subsets.push(cur);
    }
    let num_subsets = u16::try_from(subsets.len()).ok()?;

    let mut bone_names = Vec::new();
    let mut name_offsets = Vec::with_capacity(skin.bones.len());
    for b in &skin.bones {
        name_offsets.push(u32::try_from(bone_names.len()).ok()?);
        bone_names.extend_from_slice(b.name.as_bytes());
        bone_names.push(0);
    }

    let num_verts = u32::try_from(out_verts.len()).ok()?;
    let num_faces = u32::try_from(out_faces.len()).ok()?;
    let bone_names_len = u32::try_from(bone_names.len()).ok()?;
    let mut b = Vec::with_capacity(
        13 + 24
            + out_verts.len() * 48
            + out_faces.len() * 12
            + 8
            + skin.bones.len() * 60
            + bone_names.len()
            + subsets.len() * 72,
    );
    b.extend_from_slice(b"version 4.00\n");
    b.extend_from_slice(&24u16.to_le_bytes()); // header_size
    b.extend_from_slice(&0u16.to_le_bytes()); // lod_type
    b.extend_from_slice(&num_verts.to_le_bytes());
    b.extend_from_slice(&num_faces.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes()); // num_lods ([0, num_faces])
    b.extend_from_slice(&(skin.bones.len() as u16).to_le_bytes());
    b.extend_from_slice(&bone_names_len.to_le_bytes());
    b.extend_from_slice(&num_subsets.to_le_bytes());
    b.push(0); // num_hq_lods
    b.push(0); // unused

    for (p, nn, uv) in &out_verts {
        for f in [p.x, p.y, p.z, nn.x, nn.y, nn.z, uv.x, uv.y] {
            b.extend_from_slice(&f.to_le_bytes());
        }
        b.extend_from_slice(&[127u8, 127, 254, 254]); // tangent
        b.extend_from_slice(&[255u8, 255, 255, 255]); // RGBA white
    }
    for env in &out_envelopes {
        b.extend_from_slice(env);
    }
    for f in &out_faces {
        for &ix in f {
            b.extend_from_slice(&ix.to_le_bytes());
        }
    }
    // LOD offsets: [0, num_faces].
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&num_faces.to_le_bytes());

    // Bones (60 bytes each, row-major 3x3 rotation + position).
    for (bi, bone) in skin.bones.iter().enumerate() {
        b.extend_from_slice(&name_offsets[bi].to_le_bytes());
        let parent_u16 = bone.parent.map(|p| p as u16).unwrap_or(0xFFFF);
        b.extend_from_slice(&parent_u16.to_le_bytes());
        b.extend_from_slice(&0xFFFFu16.to_le_bytes()); // lod_parent
        b.extend_from_slice(&1.0f32.to_le_bytes()); // culling
        let r = bone.rot;
        for f in [
            r.x_axis.x, r.y_axis.x, r.z_axis.x,
            r.x_axis.y, r.y_axis.y, r.z_axis.y,
            r.x_axis.z, r.y_axis.z, r.z_axis.z,
            bone.pos.x, bone.pos.y, bone.pos.z,
        ] {
            b.extend_from_slice(&f.to_le_bytes());
        }
    }
    b.extend_from_slice(&bone_names);

    // Subsets (72 bytes each).
    for s in &subsets {
        b.extend_from_slice(&s.faces_begin.to_le_bytes());
        b.extend_from_slice(&s.faces_len.to_le_bytes());
        b.extend_from_slice(&s.verts_begin.to_le_bytes());
        b.extend_from_slice(&s.verts_len.to_le_bytes());
        b.extend_from_slice(&(s.bones.len() as u32).to_le_bytes());
        for k in 0..26 {
            let id = s.bones.get(k).copied().unwrap_or(0xFFFF);
            b.extend_from_slice(&id.to_le_bytes());
        }
    }
    Some(b)
}

/// Encodes `g` as a skinned Roblox `"version 4.00"` mesh when skinning data is
/// present, otherwise as an unskinned `"version 2.00"` mesh.
pub fn encode_mesh(g: &Geometry) -> Vec<u8> {
    mesh_v4_skinned(g).unwrap_or_else(|| mesh_v2(g))
}

/// A Roblox "version 2.00" mesh holding de-indexed triangles.
pub fn mesh_v2(g: &Geometry) -> Vec<u8> {
    write_mesh_v2(g, 0..g.positions.len() as u32)
}

/// Write indexed triangles, preserving shared vertices and UV seams.
pub fn mesh_v2_indexed(g: &Geometry, indices: &[u32]) -> Vec<u8> {
    write_mesh_v2(g, indices.iter().copied())
}

fn write_mesh_v2(g: &Geometry, indices: impl ExactSizeIterator<Item = u32>) -> Vec<u8> {
    let n = g.positions.len();
    debug_assert_eq!(indices.len() % 3, 0);
    let face_count = indices.len() / 3;
    let idx_count = face_count * 3;
    let mut b = Vec::with_capacity(32 + n * 36 + idx_count * 4);
    b.extend_from_slice(b"version 2.00\n");
    b.extend_from_slice(&12u16.to_le_bytes());
    b.push(36);
    b.push(12);
    b.extend_from_slice(&(n as u32).to_le_bytes());
    b.extend_from_slice(&(face_count as u32).to_le_bytes());
    for i in 0..n {
        let p = g.positions[i];
        let nn = g.normals.get(i).copied().unwrap_or(Vec3::Y);
        let uv = g.uvs.get(i).copied().unwrap_or(Vec2::ZERO);
        for f in [p.x, p.y, p.z, nn.x, nn.y, nn.z, uv.x, uv.y, 0.0] {
            b.extend_from_slice(&f.to_le_bytes());
        }
    }
    for i in indices.take(idx_count) {
        b.extend_from_slice(&i.to_le_bytes());
    }
    b
}

/// A small binary FBX (7.4) for the self-test: a group "Pack" holding one box
/// mesh "Crate" of `size_cm` centimetres, moved `at_cm` from the origin.
pub fn sample(size_cm: [f64; 3], at_cm: [f64; 3]) -> Vec<u8> {
    struct N {
        name: &'static str,
        props: Vec<Prop>,
        kids: Vec<N>,
    }
    fn n(name: &'static str, props: Vec<Prop>, kids: Vec<N>) -> N {
        N { name, props, kids }
    }
    fn write(node: &N, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(&[0; 12]);
        out.push(node.name.len() as u8);
        out.extend_from_slice(node.name.as_bytes());
        let props_at = out.len();
        for p in &node.props {
            match p {
                Prop::Int(i) => {
                    out.push(b'L');
                    out.extend_from_slice(&i.to_le_bytes());
                }
                Prop::Float(f) => {
                    out.push(b'D');
                    out.extend_from_slice(&f.to_le_bytes());
                }
                Prop::Str(s) => {
                    out.push(b'S');
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    out.extend_from_slice(s);
                }
                Prop::Floats(v) => {
                    out.push(b'd');
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&((v.len() * 8) as u32).to_le_bytes());
                    for f in v {
                        out.extend_from_slice(&f.to_le_bytes());
                    }
                }
                Prop::Ints(v) => {
                    out.push(b'i');
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&((v.len() * 4) as u32).to_le_bytes());
                    for i in v {
                        out.extend_from_slice(&(*i as i32).to_le_bytes());
                    }
                }
                _ => {}
            }
        }
        let prop_len = (out.len() - props_at) as u32;
        for k in &node.kids {
            write(k, out);
        }
        if !node.kids.is_empty() {
            out.extend_from_slice(&[0; 13]);
        }
        let end = out.len() as u32;
        out[start..start + 4].copy_from_slice(&end.to_le_bytes());
        out[start + 4..start + 8].copy_from_slice(&(node.props.len() as u32).to_le_bytes());
        out[start + 8..start + 12].copy_from_slice(&prop_len.to_le_bytes());
    }
    let s = |t: &str| Prop::Str(t.as_bytes().to_vec());
    let class_name = |name: &str, class: &str| {
        Prop::Str([name.as_bytes(), b"\x00\x01", class.as_bytes()].concat())
    };
    let p70 = |name: &str, v: [f64; 3]| {
        n(
            "P",
            vec![
                s(name),
                s("Lcl Translation"),
                s(""),
                s("A"),
                Prop::Float(v[0]),
                Prop::Float(v[1]),
                Prop::Float(v[2]),
            ],
            vec![],
        )
    };
    let h = size_cm.map(|v| v * 0.5);
    let mut verts = Vec::new();
    for z in [-1.0, 1.0] {
        for y in [-1.0, 1.0] {
            for x in [-1.0, 1.0] {
                verts.extend_from_slice(&[x * h[0], y * h[1], z * h[2]]);
            }
        }
    }
    // Six quads (the last index of each polygon is stored as -(i+1)).
    let quads: [[i64; 4]; 6] = [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ];
    let poly: Vec<i64> = quads
        .iter()
        .flat_map(|q| [q[0], q[1], q[2], -(q[3] + 1)])
        .collect();
    let top = vec![
        n(
            "GlobalSettings",
            vec![],
            vec![n(
                "Properties70",
                vec![],
                vec![n(
                    "P",
                    vec![
                        s("UnitScaleFactor"),
                        s("double"),
                        s("Number"),
                        s(""),
                        Prop::Float(1.0),
                    ],
                    vec![],
                )],
            )],
        ),
        n(
            "Objects",
            vec![],
            vec![
                n(
                    "Geometry",
                    vec![Prop::Int(10), class_name("Crate", "Geometry"), s("Mesh")],
                    vec![
                        n("Vertices", vec![Prop::Floats(verts)], vec![]),
                        n("PolygonVertexIndex", vec![Prop::Ints(poly)], vec![]),
                    ],
                ),
                n(
                    "Model",
                    vec![Prop::Int(20), class_name("Crate", "Model"), s("Mesh")],
                    vec![n(
                        "Properties70",
                        vec![],
                        vec![p70("Lcl Translation", at_cm)],
                    )],
                ),
                n(
                    "Model",
                    vec![Prop::Int(30), class_name("Pack", "Model"), s("Null")],
                    vec![],
                ),
            ],
        ),
        n(
            "Connections",
            vec![],
            vec![
                n("C", vec![s("OO"), Prop::Int(10), Prop::Int(20)], vec![]),
                n("C", vec![s("OO"), Prop::Int(20), Prop::Int(30)], vec![]),
                n("C", vec![s("OO"), Prop::Int(30), Prop::Int(0)], vec![]),
            ],
        ),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[0x1a, 0x00]);
    out.extend_from_slice(&7400u32.to_le_bytes());
    for t in &top {
        write(t, &mut out);
    }
    out.extend_from_slice(&[0; 13]);
    out
}

/// Binary FBX (7.4) fixture for rig tests:
/// - `Armature` (`Null`) holding `Hips` -> `Spine` -> `Head` (`LimbNode` + `Skeleton`
///   `NodeAttribute`), plus skinned `Body` mesh (bound via `Deformer("Skin")` +
///   `Deformer("Cluster")`s).
/// - Optional second skinned mesh `Armor` sharing the same skeleton (`multi_mesh = true`).
/// - Non-bone empty group `Props` (`Null`) holding unskinned mesh `Crate`.
pub fn sample_rigged(multi_mesh: bool) -> Vec<u8> {
    struct N {
        name: &'static str,
        props: Vec<Prop>,
        kids: Vec<N>,
    }
    fn n(name: &'static str, props: Vec<Prop>, kids: Vec<N>) -> N {
        N { name, props, kids }
    }
    fn write(node: &N, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(&[0; 12]);
        out.push(node.name.len() as u8);
        out.extend_from_slice(node.name.as_bytes());
        let props_at = out.len();
        for p in &node.props {
            match p {
                Prop::Int(i) => {
                    out.push(b'L');
                    out.extend_from_slice(&i.to_le_bytes());
                }
                Prop::Float(f) => {
                    out.push(b'D');
                    out.extend_from_slice(&f.to_le_bytes());
                }
                Prop::Str(s) => {
                    out.push(b'S');
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    out.extend_from_slice(s);
                }
                Prop::Floats(v) => {
                    out.push(b'd');
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&((v.len() * 8) as u32).to_le_bytes());
                    for f in v {
                        out.extend_from_slice(&f.to_le_bytes());
                    }
                }
                Prop::Ints(v) => {
                    out.push(b'i');
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&((v.len() * 4) as u32).to_le_bytes());
                    for i in v {
                        out.extend_from_slice(&(*i as i32).to_le_bytes());
                    }
                }
                _ => {}
            }
        }
        let prop_len = (out.len() - props_at) as u32;
        for k in &node.kids {
            write(k, out);
        }
        if !node.kids.is_empty() {
            out.extend_from_slice(&[0; 13]);
        }
        let end = out.len() as u32;
        out[start..start + 4].copy_from_slice(&end.to_le_bytes());
        out[start + 4..start + 8].copy_from_slice(&(node.props.len() as u32).to_le_bytes());
        out[start + 8..start + 12].copy_from_slice(&prop_len.to_le_bytes());
    }
    let s = |t: &str| Prop::Str(t.as_bytes().to_vec());
    let class_name = |name: &str, class: &str| {
        Prop::Str([name.as_bytes(), b"\x00\x01", class.as_bytes()].concat())
    };
    let p70 = |name: &str, v: [f64; 3]| {
        n(
            "P",
            vec![
                s(name),
                s(name),
                s(""),
                s("A"),
                Prop::Float(v[0]),
                Prop::Float(v[1]),
                Prop::Float(v[2]),
            ],
            vec![],
        )
    };
    let make_box = |size_cm: [f64; 3], offset_y: f64| -> (Vec<f64>, Vec<i64>) {
        let h = size_cm.map(|v| v * 0.5);
        let mut verts = Vec::new();
        for z in [-1.0, 1.0] {
            for y in [-1.0, 1.0] {
                for x in [-1.0, 1.0] {
                    verts.extend_from_slice(&[x * h[0], y * h[1] + offset_y, z * h[2]]);
                }
            }
        }
        let quads: [[i64; 4]; 6] = [
            [0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4],
            [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5],
        ];
        let poly: Vec<i64> = quads.iter().flat_map(|q| [q[0], q[1], q[2], -(q[3] + 1)]).collect();
        (verts, poly)
    };
    let mat_t = |tx: f64, ty: f64, tz: f64| -> Vec<f64> {
        DMat4::from_translation(DVec3::new(tx, ty, tz)).to_cols_array().to_vec()
    };
    let mat_tr = |tx: f64, ty: f64, tz: f64, rot_y_deg: f64| -> Vec<f64> {
        (DMat4::from_translation(DVec3::new(tx, ty, tz)) * euler(DVec3::new(0.0, rot_y_deg, 0.0)))
            .to_cols_array()
            .to_vec()
    };

    let (body_verts, body_poly) = make_box([100.0, 200.0, 60.0], 100.0);
    let (crate_verts, crate_poly) = make_box([100.0, 100.0, 100.0], 50.0);

    let mut objs = vec![
        // Armature Null container (id 100) + LimbNode bones Hips(101), Spine(102), Head(103)
        n("Model", vec![Prop::Int(100), class_name("Armature", "Model"), s("Null")], vec![]),
        n("NodeAttribute", vec![Prop::Int(201), class_name("Hips", "NodeAttribute"), s("LimbNode")], vec![n("TypeFlags", vec![s("Skeleton")], vec![])]),
        n("Model", vec![Prop::Int(101), class_name("Hips", "Model"), s("LimbNode")], vec![
            n("Properties70", vec![], vec![p70("Lcl Translation", [0.0, 100.0, 0.0])]),
        ]),
        n("NodeAttribute", vec![Prop::Int(202), class_name("Spine", "NodeAttribute"), s("LimbNode")], vec![n("TypeFlags", vec![s("Skeleton")], vec![])]),
        n("Model", vec![Prop::Int(102), class_name("Spine", "Model"), s("LimbNode")], vec![
            n("Properties70", vec![], vec![p70("Lcl Translation", [0.0, 50.0, 0.0])]),
        ]),
        n("NodeAttribute", vec![Prop::Int(203), class_name("Head", "NodeAttribute"), s("LimbNode")], vec![n("TypeFlags", vec![s("Skeleton")], vec![])]),
        n("Model", vec![Prop::Int(103), class_name("Head", "Model"), s("LimbNode")], vec![
            n("Properties70", vec![], vec![
                p70("Lcl Translation", [0.0, 40.0, 0.0]),
                p70("Lcl Rotation", [0.0, 90.0, 0.0]),
            ]),
        ]),
        // Skinned Body mesh (Model 300, Geometry 301, Skin 310, Clusters 311/312/313)
        n("Geometry", vec![Prop::Int(301), class_name("Body", "Geometry"), s("Mesh")], vec![
            n("Vertices", vec![Prop::Floats(body_verts.clone())], vec![]),
            n("PolygonVertexIndex", vec![Prop::Ints(body_poly.clone())], vec![]),
        ]),
        n("Model", vec![Prop::Int(300), class_name("Body", "Model"), s("Mesh")], vec![]),
        n("Deformer", vec![Prop::Int(310), class_name("BodySkin", "Deformer"), s("Skin")], vec![]),
        n("Deformer", vec![Prop::Int(311), class_name("ClHips", "SubDeformer"), s("Cluster")], vec![
            n("Indexes", vec![Prop::Ints(vec![0, 1, 4, 5])], vec![]),
            n("Weights", vec![Prop::Floats(vec![1.0, 1.0, 1.0, 1.0])], vec![]),
            n("Transform", vec![Prop::Floats(mat_t(0.0, 0.0, 0.0))], vec![]),
            n("TransformLink", vec![Prop::Floats(mat_t(0.0, 100.0, 0.0))], vec![]),
        ]),
        n("Deformer", vec![Prop::Int(312), class_name("ClSpine", "SubDeformer"), s("Cluster")], vec![
            n("Indexes", vec![Prop::Ints(vec![2, 3, 6, 7])], vec![]),
            n("Weights", vec![Prop::Floats(vec![0.5, 0.5, 0.5, 0.5])], vec![]),
            n("Transform", vec![Prop::Floats(mat_t(0.0, 0.0, 0.0))], vec![]),
            n("TransformLink", vec![Prop::Floats(mat_t(0.0, 150.0, 0.0))], vec![]),
        ]),
        n("Deformer", vec![Prop::Int(313), class_name("ClHead", "SubDeformer"), s("Cluster")], vec![
            n("Indexes", vec![Prop::Ints(vec![2, 3, 6, 7])], vec![]),
            n("Weights", vec![Prop::Floats(vec![0.5, 0.5, 0.5, 0.5])], vec![]),
            n("Transform", vec![Prop::Floats(mat_t(0.0, 0.0, 0.0))], vec![]),
            n("TransformLink", vec![Prop::Floats(mat_tr(0.0, 190.0, 0.0, 90.0))], vec![]),
        ]),
        // Non-bone group Props(400) -> unskinned Crate(401, geom 402)
        n("Model", vec![Prop::Int(400), class_name("Props", "Model"), s("Null")], vec![]),
        n("Geometry", vec![Prop::Int(402), class_name("Crate", "Geometry"), s("Mesh")], vec![
            n("Vertices", vec![Prop::Floats(crate_verts)], vec![]),
            n("PolygonVertexIndex", vec![Prop::Ints(crate_poly)], vec![]),
        ]),
        n("Model", vec![Prop::Int(401), class_name("Crate", "Model"), s("Mesh")], vec![
            n("Properties70", vec![], vec![p70("Lcl Translation", [300.0, 0.0, 0.0])]),
        ]),
    ];

    let mut conns = vec![
        // Hierarchy
        n("C", vec![s("OO"), Prop::Int(100), Prop::Int(0)], vec![]),
        n("C", vec![s("OO"), Prop::Int(101), Prop::Int(100)], vec![]),
        n("C", vec![s("OO"), Prop::Int(102), Prop::Int(101)], vec![]),
        n("C", vec![s("OO"), Prop::Int(103), Prop::Int(102)], vec![]),
        n("C", vec![s("OO"), Prop::Int(201), Prop::Int(101)], vec![]),
        n("C", vec![s("OO"), Prop::Int(202), Prop::Int(102)], vec![]),
        n("C", vec![s("OO"), Prop::Int(203), Prop::Int(103)], vec![]),
        n("C", vec![s("OO"), Prop::Int(300), Prop::Int(100)], vec![]),
        n("C", vec![s("OO"), Prop::Int(301), Prop::Int(300)], vec![]),
        n("C", vec![s("OO"), Prop::Int(310), Prop::Int(301)], vec![]),
        n("C", vec![s("OO"), Prop::Int(311), Prop::Int(310)], vec![]),
        n("C", vec![s("OO"), Prop::Int(312), Prop::Int(310)], vec![]),
        n("C", vec![s("OO"), Prop::Int(313), Prop::Int(310)], vec![]),
        n("C", vec![s("OO"), Prop::Int(101), Prop::Int(311)], vec![]),
        n("C", vec![s("OO"), Prop::Int(102), Prop::Int(312)], vec![]),
        n("C", vec![s("OO"), Prop::Int(103), Prop::Int(313)], vec![]),
        n("C", vec![s("OO"), Prop::Int(400), Prop::Int(0)], vec![]),
        n("C", vec![s("OO"), Prop::Int(401), Prop::Int(400)], vec![]),
        n("C", vec![s("OO"), Prop::Int(402), Prop::Int(401)], vec![]),
    ];

    if multi_mesh {
        objs.extend([
            n("Geometry", vec![Prop::Int(501), class_name("Armor", "Geometry"), s("Mesh")], vec![
                n("Vertices", vec![Prop::Floats(body_verts)], vec![]),
                n("PolygonVertexIndex", vec![Prop::Ints(body_poly)], vec![]),
            ]),
            n("Model", vec![Prop::Int(500), class_name("Armor", "Model"), s("Mesh")], vec![]),
            n("Deformer", vec![Prop::Int(510), class_name("ArmorSkin", "Deformer"), s("Skin")], vec![]),
            n("Deformer", vec![Prop::Int(511), class_name("ClArmorSpine", "SubDeformer"), s("Cluster")], vec![
                n("Indexes", vec![Prop::Ints(vec![0, 1, 2, 3, 4, 5, 6, 7])], vec![]),
                n("Weights", vec![Prop::Floats(vec![1.0; 8])], vec![]),
                n("Transform", vec![Prop::Floats(mat_t(0.0, 0.0, 0.0))], vec![]),
                n("TransformLink", vec![Prop::Floats(mat_t(0.0, 150.0, 0.0))], vec![]),
            ]),
        ]);
        conns.extend([
            n("C", vec![s("OO"), Prop::Int(500), Prop::Int(100)], vec![]),
            n("C", vec![s("OO"), Prop::Int(501), Prop::Int(500)], vec![]),
            n("C", vec![s("OO"), Prop::Int(510), Prop::Int(501)], vec![]),
            n("C", vec![s("OO"), Prop::Int(511), Prop::Int(510)], vec![]),
            n("C", vec![s("OO"), Prop::Int(102), Prop::Int(511)], vec![]),
        ]);
    }

    let top = vec![
        n("GlobalSettings", vec![], vec![
            n("Properties70", vec![], vec![
                n("P", vec![s("UnitScaleFactor"), s("double"), s("Number"), s(""), Prop::Float(1.0)], vec![]),
            ]),
        ]),
        n("Objects", vec![], objs),
        n("Connections", vec![], conns),
    ];
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[0x1a, 0x00]);
    out.extend_from_slice(&7400u32.to_le_bytes());
    for t in &top {
        write(t, &mut out);
    }
    out.extend_from_slice(&[0; 13]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigged_fbx_parses_bones_and_encodes_v4_skinned_mesh() {
        let nodes = import(&sample_rigged(false)).expect("import rigged FBX");
        let by_name = |name: &str| nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("missing {name}"));

        assert_eq!(by_name("Armature").kind, NodeKind::Group);
        assert_eq!(by_name("Hips").kind, NodeKind::Bone);
        assert_eq!(by_name("Spine").kind, NodeKind::Bone);
        assert_eq!(by_name("Head").kind, NodeKind::Bone);
        assert_eq!(by_name("Body").kind, NodeKind::Mesh);
        assert_eq!(by_name("Props").kind, NodeKind::Group);
        assert_eq!(by_name("Crate").kind, NodeKind::Mesh);

        // Verify world rest positions in studs (100 cm = 1 stud).
        assert!((by_name("Hips").world_pos - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-4);
        assert!((by_name("Spine").world_pos - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-4);
        assert!((by_name("Head").world_pos - Vec3::new(0.0, 1.9, 0.0)).length() < 1e-4);

        // Skinned Body encodes as Roblox v4.00 and round-trips through mesh::parse + parse_for_upload.
        let body_g = by_name("Body").mesh.as_ref().unwrap();
        assert!(body_g.skin.is_some());
        let encoded = encode_mesh(body_g);
        assert!(encoded.starts_with(b"version 4.00\n"));
        let parsed = crate::mesh::parse(&encoded).expect("parse v4.00 skinned mesh");
        let (uploaded, _) = crate::mesh::parse_for_upload(&encoded).expect("parse_for_upload v4.00 skinned mesh");
        assert_eq!(parsed.positions.len(), body_g.positions.len());
        let skin = uploaded.skin.expect("parsed Skin");
        let bone_names: Vec<&str> = skin.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(bone_names, vec!["Hips", "Spine", "Head"]);
        assert_eq!(skin.bones[0].parent, None);
        assert_eq!(skin.bones[1].parent, Some(0));
        assert_eq!(skin.bones[2].parent, Some(1));
        assert!((skin.bones[0].pos - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-4);
        assert!((skin.bones[1].pos - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-4);
        assert!((skin.bones[2].pos - Vec3::new(0.0, 1.9, 0.0)).length() < 1e-4);
        // Every vertex's weights sum to 255 (1.0).
        assert!(skin.vertex_weights.iter().all(|w| w.iter().map(|&x| x as u32).sum::<u32>() == 255));

        // Unskinned Crate stays version 2.00.
        let crate_g = by_name("Crate").mesh.as_ref().unwrap();
        assert!(crate_g.skin.is_none());
        assert!(encode_mesh(crate_g).starts_with(b"version 2.00\n"));
    }

    #[test]
    fn mesh_v4_skinned_partitions_more_than_26_bones_into_subsets() {
        let num_bones = 35usize;
        let mut bones = Vec::with_capacity(num_bones);
        for i in 0..num_bones {
            bones.push(MeshSkinBone {
                name: format!("Bone_{i}"),
                parent: i.checked_sub(1),
                pos: Vec3::new(0.0, i as f32 * 0.1, 0.0),
                rot: Mat3::IDENTITY,
            });
        }
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut uvs = Vec::new();
        let mut corner_bones = Vec::new();
        let mut corner_weights = Vec::new();
        for i in 0..num_bones {
            let y = i as f32 * 0.1;
            positions.extend_from_slice(&[
                Vec3::new(0.0, y, 0.0),
                Vec3::new(1.0, y, 0.0),
                Vec3::new(0.0, y + 0.1, 0.0),
            ]);
            normals.extend_from_slice(&[Vec3::Z; 3]);
            uvs.extend_from_slice(&[Vec2::ZERO; 3]);
            for _ in 0..3 {
                corner_bones.push([i as u16, 0, 0, 0]);
                corner_weights.push([255, 0, 0, 0]);
            }
        }
        let g = Geometry {
            positions,
            normals,
            uvs,
            skin: Some(MeshSkin { bones, corner_bones, corner_weights }),
        };
        let encoded = mesh_v4_skinned(&g).expect("encode 35-bone mesh");
        let (parsed, _) = crate::mesh::parse_for_upload(&encoded).expect("35-bone v4 mesh parses for upload");
        let skin = parsed.skin.expect("skin");
        assert_eq!(skin.bones.len(), num_bones);
        for i in 0..num_bones {
            assert_eq!(skin.corner_bones[i * 3][0], i as u16);
            assert!((skin.corner_weights[i * 3][0] - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn sample_round_trip() {
        let nodes = import(&sample([200.0, 100.0, 300.0], [500.0, 0.0, 0.0])).unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].name, "Pack");
        assert!(nodes[0].mesh.is_none());
        assert_eq!(nodes[1].parent, Some(0));
        let g = nodes[1].mesh.as_ref().unwrap();
        assert_eq!(g.positions.len(), 36);
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in &g.positions {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        assert!(((hi - lo) - Vec3::new(2.0, 1.0, 3.0)).abs().max_element() < 1e-4);
        assert!(
            (((hi + lo) * 0.5) - Vec3::new(-5.0, 0.0, 0.0))
                .abs()
                .max_element()
                < 1e-4
        );
    }

    #[test]
    fn geometric_offset_applies_only_to_owner_mesh_and_negative_scale_flips_winding() {
        let mut parent_props = HashMap::new();
        parent_props.insert(
            "Lcl Translation".into(),
            vec![Prop::Float(0.0), Prop::Float(100.0), Prop::Float(0.0)],
        );
        parent_props.insert(
            "GeometricTranslation".into(),
            vec![Prop::Float(200.0), Prop::Float(0.0), Prop::Float(0.0)],
        );
        parent_props.insert(
            "GeometricScaling".into(),
            vec![Prop::Float(2.0), Prop::Float(1.0), Prop::Float(1.0)],
        );
        let parent_local = local_matrix(&parent_props);
        let parent_geom = parent_local * geometric_matrix(&parent_props);
        // Child inherits `parent_local` only, never `GeometricTranslation`/`GeometricScaling`.
        let child_p = parent_local.transform_point3(DVec3::ZERO);
        let mesh_p = parent_geom.transform_point3(DVec3::new(10.0, 0.0, 0.0));
        assert!((child_p - DVec3::new(0.0, 100.0, 0.0)).length() < 1e-9);
        assert!((mesh_p - DVec3::new(220.0, 100.0, 0.0)).length() < 1e-9);

        // Build a minimal single-triangle Geometry node mirrored by negative X scale.
        let g = Node {
            name: "Geometry".into(),
            props: vec![],
            kids: vec![
                Node {
                    name: "Vertices".into(),
                    props: vec![Prop::Floats(vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0])],
                    kids: vec![],
                },
                Node {
                    name: "PolygonVertexIndex".into(),
                    props: vec![Prop::Ints(vec![0, 1, -3])],
                    kids: vec![],
                },
            ],
        };
        let mirror = DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0));
        let out = geometry(&g, mirror, None);
        assert_eq!(out.positions.len(), 3);
        let face_n = (out.positions[1] - out.positions[0])
            .cross(out.positions[2] - out.positions[0])
            .normalize();
        // Original triangle faced +Z; mirrored across X with winding preserved must still face +Z.
        assert!(face_n.z > 0.99, "expected outward +Z normal after mirror, got {face_n:?}");
    }

    /// Every Place A gun pack on this machine: each imported piece matches
    /// the size and (180°-turned) centre Shared/GunMeshes recorded for it.
    /// (Mag pieces, placed from a separate mag model, are left out: dingo,
    /// kuda, vesper and vmp's disagree about X rotation and no Studio import
    /// says which side is right.)
    #[test]
    fn place_a_all_gun_packs() {
        let home = crate::paths::home();
        let root = home.join("code/active/games/roblox/T7Zombies");
        let Ok(spec) = std::fs::read_to_string(root.join("src/Shared/GunMeshes.luau")) else {
            crate::test_files::skip("the gun packs");
            return;
        };
        let v3 = |s: &str| -> Vec3 {
            let n: Vec<f32> = s.split(',').map(|x| x.trim().parse().unwrap()).collect();
            Vec3::new(n[0], n[1], n[2])
        };
        let mut bad = Vec::new();
        let mut checked = 0;
        let mut model = String::new();
        let mut nodes: Option<Vec<ImportNode>> = None;
        for line in spec.lines() {
            let t = line.trim();
            if let Some(name) = t.strip_suffix("{").and_then(|x| x.split_once(" = { pack")).map(|x| x.0) {
                model = name.trim().to_string();
                let p = root.join(format!("tools/guns/out/gun_mesh/fbx/pack_{model}.fbx"));
                nodes = std::fs::read(&p).ok().map(|b| import(&b).unwrap());
                continue;
            }
            let (Some(nodes), true) = (&nodes, t.starts_with("{ \"")) else {
                continue;
            };
            let piece = t.split('"').nth(1).unwrap();
            if t.split('"').nth(3) == Some("mag") {
                continue;
            }
            let vecs: Vec<&str> = t.split("Vector3.new(").skip(1).map(|s| s.split(')').next().unwrap()).collect();
            let (centre, size) = (v3(vecs[0]), v3(vecs[1]));
            let Some(n) = nodes.iter().find(|n| n.name == piece) else {
                bad.push(format!("{model}/{piece}: missing"));
                continue;
            };
            let g = n.mesh.as_ref().unwrap();
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for p in &g.positions {
                lo = lo.min(*p);
                hi = hi.max(*p);
            }
            let want_c = Vec3::new(-centre.x, centre.y, -centre.z);
            let (gs, gc) = (hi - lo, (hi + lo) * 0.5);
            if (gs - size).abs().max_element() > 2e-3 || (gc - want_c).abs().max_element() > 2e-3 {
                bad.push(format!("{model}/{piece}: size {gs} want {size}, centre {gc} want {want_c}"));
            }
            checked += 1;
        }
        assert!(bad.is_empty(), "{checked} checked; {}", bad.join("\n"));
    }

    /// Place A' sample gun pack, when it's on this machine: the imported
    /// pieces match the centres and sizes its generator recorded.
    #[test]
    fn place_a_sample_pack() {
        let path = crate::paths::home()
            .join("code/active/games/roblox/T7Zombies/tools/guns/out/gun_mesh/fbx/pack_argus.fbx");
        let Ok(bytes) = std::fs::read(&path) else {
            crate::test_files::skip("the sample gun pack");
            return;
        };
        let nodes = import(&bytes).unwrap();
        assert_eq!(nodes.len(), 18);
        let first = nodes.iter().find(|n| n.name == "argus__01").unwrap();
        let g = first.mesh.as_ref().unwrap();
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in &g.positions {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let size = hi - lo;
        let centre = (hi + lo) * 0.5;
        // Shared/GunMeshes: argus__01 centre (-0.00122, 0.29795, -0.54663), size (0.13553, 0.42168, 1.25919),
        // in gun space; the upload is that turned 180° about Y.
        assert!(
            (size - Vec3::new(0.13553, 0.42168, 1.25919))
                .abs()
                .max_element()
                < 1e-3,
            "{size}"
        );
        assert!(
            (centre - Vec3::new(0.00122, 0.29795, 0.54663))
                .abs()
                .max_element()
                < 1e-3,
            "{centre}"
        );
    }
}
