//! The fullscreen Blender viewer's engine: the scene geometry the add-on
//! pushes, an orbit/fly camera, and a small multi-threaded software renderer
//! that draws it on a baseplate.
//!
//! The camera is adapted from RuForma Studio's `camera.rs`
//! (https://github.com/imnotnathan99-dev/RuForma-Studio, GPL-3.0): Z is up
//! like in Blender, one orbit target, smooth animated moves between views.
//!
//! Why not Blender's own pictures? A streamed JPEG cannot be moved without a
//! round trip to Blender for every drag. The geometry is sent once per change
//! instead and drawn here, so the camera moves at the speed of the finger.
//! The pure-CPU renderer keeps this independent of the editor's wgpu scene.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, OnceLock};

use glam::{Mat4, Vec2, Vec3};

/// Most triangles a scene may carry (the add-on cuts at 150k).
pub const MAX_TRIS: usize = 600_000;
const MAX_RAW: u64 = 64 << 20;

// ------------------------------------------------------------------------------------------------ scene

/// An image from the scene (sRGB, bottom row first, like Blender's own pixels).
#[derive(Debug)]
pub struct Tex {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
}

/// Textures the viewer already holds, by the id the add-on gave them.
pub type TexCache = HashMap<u64, Arc<Tex>>;

impl Tex {
    /// Bilinear, repeating; returns linear colour.
    pub fn sample(&self, u: f32, v: f32) -> Vec3 {
        let lut = decode_lut();
        let fu = (u - u.floor()) * self.w as f32 - 0.5;
        let fv = (v - v.floor()) * self.h as f32 - 0.5;
        let (x0, y0) = (fu.floor(), fv.floor());
        let (tx, ty) = (fu - x0, fv - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let at = |x: i64, y: i64| {
            let x = x.rem_euclid(self.w as i64) as usize;
            let y = y.rem_euclid(self.h as i64) as usize;
            let o = (y * self.w + x) * 3;
            Vec3::new(lut[self.rgb[o] as usize], lut[self.rgb[o + 1] as usize], lut[self.rgb[o + 2] as usize])
        };
        let top = at(x0, y0).lerp(at(x0 + 1, y0), tx);
        let bot = at(x0, y0 + 1).lerp(at(x0 + 1, y0 + 1), tx);
        top.lerp(bot, ty)
    }
}

/// Triangle soup in Blender world space: three vertices and three normals per
/// triangle, one colour per triangle.
#[derive(Debug)]
pub struct Scene {
    pub pos: Vec<Vec3>,
    pub nrm: Vec<Vec3>,
    pub col: Vec<[u8; 3]>,
    /// Triangles in the Blender scene (more than `tris()` when it was cut).
    pub seen: u32,
    pub cut: bool,
    pub min: Vec3,
    pub max: Vec3,
    /// Three (u, v) per triangle, empty when nothing is textured.
    pub uv: Vec<[f32; 2]>,
    /// Per triangle: index into `tex`, or 255 for the flat colour.
    pub tid: Vec<u8>,
    pub tex: Vec<Arc<Tex>>,
    /// Some image was referenced by id only and is not in the cache: ask for a full push.
    pub missing_tex: bool,
}

impl Scene {
    pub fn tris(&self) -> usize {
        self.col.len()
    }

    pub fn empty() -> Scene {
        Scene { pos: vec![], nrm: vec![], col: vec![], seen: 0, cut: false, min: Vec3::ZERO, max: Vec3::ZERO, uv: vec![], tid: vec![], tex: vec![], missing_tex: false }
    }

    /// Centre and radius of the bounds (a unit sphere for an empty scene).
    pub fn center_radius(&self) -> (Vec3, f32) {
        if self.col.is_empty() {
            return (Vec3::ZERO, 1.0);
        }
        let c = (self.min + self.max) * 0.5;
        (c, ((self.max - self.min).length() * 0.5).max(0.05))
    }

    /// Reads the add-on's `pack_scene` output (zlib around the `ZSM1` layout).
    pub fn decode(zlib: &[u8]) -> Result<Scene, String> {
        Scene::decode_with(zlib, &mut TexCache::new())
    }

    /// Like `decode`; images sent by id only are taken from `cache`, and new ones are added to it
    /// (afterwards it holds exactly the images this scene uses).
    pub fn decode_with(zlib: &[u8], cache: &mut TexCache) -> Result<Scene, String> {
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(zlib)
            .take(MAX_RAW)
            .read_to_end(&mut raw)
            .map_err(|e| format!("scene data: {e}"))?;
        if raw.len() < 16 || &raw[..4] != b"ZSM1" {
            return Err("not a ZenStudio scene".into());
        }
        let rd = |o: usize| u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        let n = rd(4) as usize;
        let seen = rd(8);
        let flags = rd(12);
        if n > MAX_TRIS {
            return Err(format!("scene has {n} triangles (limit {MAX_TRIS})"));
        }
        let need = 16 + n * 36 + n * 9 + n * 3;
        let textured = flags & 2 != 0;
        if raw.len() < need || (!textured && raw.len() != need) {
            return Err(format!("scene is {} bytes, expected {need}", raw.len()));
        }
        let (po, no, co) = (16, 16 + n * 36, 16 + n * 36 + n * 9);
        let f = |o: usize| f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        let mut pos = Vec::with_capacity(n * 3);
        let mut nrm = Vec::with_capacity(n * 3);
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for i in 0..n * 3 {
            let o = po + i * 12;
            let mut p = Vec3::new(f(o), f(o + 4), f(o + 8));
            if !p.is_finite() {
                p = Vec3::ZERO;
            }
            lo = lo.min(p);
            hi = hi.max(p);
            pos.push(p);
            let q = no + i * 3;
            let v = Vec3::new(raw[q] as i8 as f32, raw[q + 1] as i8 as f32, raw[q + 2] as i8 as f32);
            nrm.push(if v.length_squared() > 1e-6 { v.normalize() } else { Vec3::Z });
        }
        let col = (0..n).map(|i| [raw[co + i * 3], raw[co + i * 3 + 1], raw[co + i * 3 + 2]]).collect();
        if n == 0 {
            lo = Vec3::ZERO;
            hi = Vec3::ZERO;
        }
        let (mut uv, mut tid, mut tex, mut missing_tex) = (vec![], vec![], vec![], false);
        if textured && n > 0 {
            let bad = || "texture section is cut short".to_string();
            let mut o = need;
            let take = |o: &mut usize, k: usize| -> Result<usize, String> {
                let s = *o;
                *o = s.checked_add(k).filter(|e| *e <= raw.len()).ok_or_else(|| bad())?;
                Ok(s)
            };
            let at = take(&mut o, 4)?;
            let count = rd(at) as usize;
            if count > 64 {
                return Err(format!("{count} textures (limit 64)"));
            }
            let mut fresh = TexCache::new();
            let mut ids = Vec::with_capacity(count);
            for _ in 0..count {
                let h = take(&mut o, 12)?;
                let id = u64::from_le_bytes(raw[h..h + 8].try_into().unwrap());
                let (w, hh) = (u16::from_le_bytes([raw[h + 8], raw[h + 9]]) as usize, u16::from_le_bytes([raw[h + 10], raw[h + 11]]) as usize);
                if w == 0 || hh == 0 {
                    ids.push((id, cache.get(&id).cloned()));
                } else {
                    let b = take(&mut o, w * hh * 3)?;
                    let t = Arc::new(Tex { w, h: hh, rgb: raw[b..b + w * hh * 3].to_vec() });
                    fresh.insert(id, t.clone());
                    ids.push((id, Some(t)));
                }
            }
            let t0 = take(&mut o, n)?;
            tid = raw[t0..t0 + n].to_vec();
            let u0 = take(&mut o, n * 3 * 8)?;
            uv = (0..n * 3).map(|i| [f(u0 + i * 8), f(u0 + i * 8 + 4)]).collect();
            // Slots whose image we do not have draw flat.
            for (i, (_, t)) in ids.iter().enumerate() {
                if t.is_none() {
                    missing_tex = true;
                    for x in tid.iter_mut().filter(|x| **x as usize == i) {
                        *x = 255;
                    }
                }
            }
            for x in tid.iter_mut() {
                if *x != 255 && *x as usize >= ids.len() {
                    *x = 255;
                }
            }
            // Keep the cache to exactly what this scene references; missing slots stay empty.
            let keep: TexCache = ids.iter().filter_map(|(id, t)| t.clone().map(|t| (*id, t))).collect();
            *cache = keep;
            tex = ids.into_iter().map(|(_, t)| t.unwrap_or_else(|| Arc::new(Tex { w: 1, h: 1, rgb: vec![200, 200, 200] }))).collect();
        } else {
            cache.clear();
        }
        Ok(Scene { pos, nrm, col, seen, cut: flags & 1 != 0, min: lo, max: hi, uv, tid, tex, missing_tex })
    }
}

// ------------------------------------------------------------------------------------------------ camera

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub target: Vec3,
    pub dist: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub ortho: bool,
    pub fov: f32,
    /// Where an animated move is heading: target, distance, yaw, pitch.
    goal: Option<(Vec3, f32, f32, f32)>,
}

impl Default for Camera {
    fn default() -> Self {
        Camera { target: Vec3::ZERO, dist: 8.0, yaw: -0.9, pitch: 0.42, ortho: false, fov: 0.90, goal: None }
    }
}

impl Camera {
    pub fn forward(&self) -> Vec3 {
        let (sp, cp) = self.pitch.sin_cos();
        let (sy, cy) = self.yaw.sin_cos();
        -Vec3::new(cp * cy, cp * sy, sp)
    }
    pub fn right(&self) -> Vec3 {
        let (s, c) = self.yaw.sin_cos();
        Vec3::new(-s, c, 0.0)
    }
    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }
    pub fn eye(&self) -> Vec3 {
        self.target - self.forward() * self.dist
    }
    pub fn view(&self) -> Mat4 {
        Mat4::look_to_rh(self.eye(), self.forward(), self.up())
    }
    pub fn near(&self) -> f32 {
        (self.dist * 0.01).clamp(0.002, 1.0)
    }
    /// World units per pixel at distance `d` from the eye, for a view `h` pixels tall.
    pub fn px(&self, d: f32, h: f32) -> f32 {
        let d = if self.ortho { self.dist } else { d.max(0.01) };
        2.0 * d * (self.fov * 0.5).tan() / h.max(1.0)
    }

    pub fn orbit(&mut self, d: Vec2) {
        self.goal = None;
        self.yaw -= d.x * 0.0075;
        self.pitch = (self.pitch + d.y * 0.0075).clamp(-1.5607, 1.5607);
    }
    pub fn pan(&mut self, d: Vec2, h: f32) {
        self.goal = None;
        let k = self.px(self.dist, h);
        self.target += (self.up() * d.y - self.right() * d.x) * k;
    }
    pub fn zoom(&mut self, f: f32) {
        self.goal = None;
        self.dist = (self.dist * f).clamp(0.02, 20000.0);
    }
    /// Joystick or keys: x = strafe, y = forward, z = up, over the ground plane.
    pub fn fly(&mut self, v: Vec3, dt: f32) {
        if v == Vec3::ZERO {
            return;
        }
        self.goal = None;
        let f = Vec3::new(-self.yaw.cos(), -self.yaw.sin(), 0.0);
        self.target += (self.right() * v.x + f * v.y + Vec3::Z * v.z) * dt * self.dist.max(0.5) * 1.9;
    }
    /// Glides to a look direction (shortest way round in yaw).
    pub fn look_from(&mut self, yaw: f32, pitch: f32) {
        let mut y = yaw;
        while y - self.yaw > std::f32::consts::PI {
            y -= std::f32::consts::TAU;
        }
        while y - self.yaw < -std::f32::consts::PI {
            y += std::f32::consts::TAU;
        }
        let g = self.goal.unwrap_or((self.target, self.dist, 0.0, 0.0));
        self.goal = Some((g.0, g.1, y, pitch));
    }
    /// Glides to a view of the whole scene from the current direction.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        let d = radius / (self.fov * 0.5).sin().max(0.2) * 1.15;
        let g = self.goal.unwrap_or((center, d, self.yaw, self.pitch));
        self.goal = Some((center, d.clamp(0.05, 20000.0), g.2, g.3));
    }
    /// Jumps to a framed view (the first scene that arrives).
    pub fn frame_now(&mut self, center: Vec3, radius: f32) {
        self.frame(center, radius);
        if let Some((t, d, y, p)) = self.goal.take() {
            self.target = t;
            self.dist = d;
            self.yaw = y;
            self.pitch = p;
        }
    }
    pub fn animating(&self) -> bool {
        self.goal.is_some()
    }
    /// Advances an animated move; true while one is running.
    pub fn step(&mut self, dt: f32) -> bool {
        let Some((t, d, y, p)) = self.goal else { return false };
        let k = 1.0 - (-dt * 11.0).exp();
        self.target += (t - self.target) * k;
        self.dist += (d - self.dist) * k;
        self.yaw += (y - self.yaw) * k;
        self.pitch += (p - self.pitch) * k;
        let done = (t - self.target).length() < 1e-3 * self.dist.max(1.0)
            && (d - self.dist).abs() < 1e-3 * d.max(1.0)
            && (y - self.yaw).abs() < 1e-3
            && (p - self.pitch).abs() < 1e-3;
        if done {
            self.target = t;
            self.dist = d;
            self.yaw = y;
            self.pitch = p;
            self.goal = None;
        }
        true
    }
}

// ------------------------------------------------------------------------------------------------ renderer

#[derive(Clone, Copy)]
pub struct Opts {
    pub w: usize,
    pub h: usize,
    /// Samples per pixel along each axis (1 or 2).
    pub ss: usize,
    pub threads: usize,
    pub ground: bool,
}

pub struct Image {
    pub w: usize,
    pub h: usize,
    /// RGBA, 8 bits each.
    pub rgba: Vec<u8>,
}

struct Tri {
    x: [f32; 3],
    y: [f32; 3],
    d: [f32; 3],
    n: [Vec3; 3],
    uv: [Vec2; 3],
    /// Texture slot, 255 = flat colour `c`.
    tex: u8,
    c: Vec3,
    inv_area: f32,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
}

#[derive(Clone, Copy)]
struct Lights {
    key: Vec3,
    key_half: Vec3,
    fill: Vec3,
    up: Vec3,
}

fn decode_lut() -> &'static [f32; 256] {
    static L: OnceLock<[f32; 256]> = OnceLock::new();
    L.get_or_init(|| {
        let mut t = [0.0; 256];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (i as f32 / 255.0).powf(2.2);
        }
        t
    })
}

fn encode_lut() -> &'static [u8; 1024] {
    static L: OnceLock<[u8; 1024]> = OnceLock::new();
    L.get_or_init(|| {
        let mut t = [0u8; 1024];
        for (i, v) in t.iter_mut().enumerate() {
            *v = ((i as f32 / 1023.0).powf(1.0 / 2.2) * 255.0 + 0.5).min(255.0) as u8;
        }
        t
    })
}

#[inline]
fn enc(x: f32) -> u8 {
    encode_lut()[(x.clamp(0.0, 1.0) * 1023.0) as usize]
}

#[inline]
fn pack(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16 | 0xFF00_0000
}

#[inline]
fn pack_display(c: Vec3) -> u32 {
    pack((c.x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8, (c.y.clamp(0.0, 1.0) * 255.0 + 0.5) as u8, (c.z.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

fn shade(n: Vec3, alb: Vec3, l: &Lights) -> u32 {
    let hemi = 0.5 + 0.5 * n.dot(l.up);
    let amb = Vec3::new(0.30, 0.31, 0.34).lerp(Vec3::new(0.58, 0.64, 0.74), hemi) * 0.62;
    let kd = n.dot(l.key).max(0.0);
    let fd = n.dot(l.fill).max(0.0);
    let nh = n.dot(l.key_half).max(0.0);
    let n4 = (nh * nh) * (nh * nh);
    let n16 = (n4 * n4) * (n4 * n4);
    let spec = 0.12 * n16 * kd.min(1.0).sqrt();
    let lit = alb * (amb + Vec3::splat(0.95 * kd) + Vec3::new(0.62, 0.70, 0.85) * (0.22 * fd)) + Vec3::splat(spec);
    pack(enc(lit.x), enc(lit.y), enc(lit.z))
}

fn setup(scene: &Scene, cam: &Camera, rw: usize, rh: usize) -> (Vec<Tri>, Lights) {
    let view = cam.view();
    let aspect = rw as f32 / rh as f32;
    let tan_h = (cam.fov * 0.5).tan();
    let (fy, fx) = (1.0 / tan_h, 1.0 / (tan_h * aspect));
    let oh = cam.dist * tan_h; // orthographic half height
    let near = if cam.ortho { f32::MIN } else { cam.near() };
    let up_v = view.transform_vector3(Vec3::Z).normalize_or_zero();
    let key = Vec3::new(-0.35, 0.65, 0.68).normalize();
    let lights = Lights {
        key,
        key_half: (key + Vec3::Z).normalize(),
        fill: Vec3::new(0.55, -0.25, 0.45).normalize(),
        up: up_v,
    };
    let vp: Vec<Vec3> = scene.pos.iter().map(|p| view.transform_point3(*p)).collect();
    let vn: Vec<Vec3> = scene.nrm.iter().map(|n| view.transform_vector3(*n)).collect();
    let lut = decode_lut();
    let (fw, fh) = (rw as f32, rh as f32);
    let mut out = Vec::with_capacity(scene.tris());
    for t in 0..scene.tris() {
        let ix = [3 * t, 3 * t + 1, 3 * t + 2];
        let alb = Vec3::new(lut[scene.col[t][0] as usize], lut[scene.col[t][1] as usize], lut[scene.col[t][2] as usize]);
        // Both sides are drawn: a normal that points away from the eye is turned round.
        let avg = (vn[ix[0]] + vn[ix[1]] + vn[ix[2]]) * (1.0 / 3.0);
        let to_eye = if cam.ortho { Vec3::Z } else { -((vp[ix[0]] + vp[ix[1]] + vp[ix[2]]) * (1.0 / 3.0)) };
        let flip = if avg.dot(to_eye) < 0.0 { -1.0 } else { 1.0 };
        let tri_tex = if scene.tid.is_empty() { 255 } else { scene.tid[t] };
        let tuv = |i: usize| if tri_tex == 255 { Vec2::ZERO } else { Vec2::from(scene.uv[ix[i]]) };
        let uvs = [tuv(0), tuv(1), tuv(2)];
        let mut poly = [(Vec3::ZERO, Vec3::ZERO, Vec2::ZERO); 4];
        let mut m = 0;
        for i in 0..3 {
            let (p0, n0, t0) = (vp[ix[i]], vn[ix[i]] * flip, uvs[i]);
            let (p1, n1, t1) = (vp[ix[(i + 1) % 3]], vn[ix[(i + 1) % 3]] * flip, uvs[(i + 1) % 3]);
            let (in0, in1) = (-p0.z >= near, -p1.z >= near);
            if in0 {
                poly[m] = (p0, n0, t0);
                m += 1;
            }
            if in0 != in1 {
                let k = (-near - p0.z) / (p1.z - p0.z);
                poly[m] = (p0.lerp(p1, k), n0.lerp(n1, k), t0.lerp(t1, k));
                m += 1;
            }
        }
        if m < 3 {
            continue;
        }
        let mut sx = [0.0f32; 4];
        let mut sy = [0.0f32; 4];
        let mut sd = [0.0f32; 4];
        for i in 0..m {
            let p = poly[i].0;
            let d = -p.z;
            sd[i] = d;
            if cam.ortho {
                sx[i] = (p.x / (oh * aspect) * 0.5 + 0.5) * fw;
                sy[i] = (0.5 - p.y / oh * 0.5) * fh;
            } else {
                let id = 1.0 / d.max(1e-6);
                sx[i] = (p.x * fx * id * 0.5 + 0.5) * fw;
                sy[i] = (0.5 - p.y * fy * id * 0.5) * fh;
            }
        }
        for k in 1..m - 1 {
            let (a, b, c) = (0, k, k + 1);
            let area = (sx[b] - sx[a]) * (sy[c] - sy[a]) - (sx[c] - sx[a]) * (sy[b] - sy[a]);
            if !(area.abs() > 1e-5) || !area.is_finite() {
                continue;
            }
            let xs = [sx[a], sx[b], sx[c]];
            let ys = [sy[a], sy[b], sy[c]];
            let x0 = xs[0].min(xs[1]).min(xs[2]).floor().max(0.0) as i32;
            let x1 = xs[0].max(xs[1]).max(xs[2]).ceil().min(fw - 1.0) as i32;
            let y0 = ys[0].min(ys[1]).min(ys[2]).floor().max(0.0) as i32;
            let y1 = ys[0].max(ys[1]).max(ys[2]).ceil().min(fh - 1.0) as i32;
            if x0 > x1 || y0 > y1 {
                continue;
            }
            out.push(Tri {
                x: xs,
                y: ys,
                d: [sd[a], sd[b], sd[c]],
                n: [poly[a].1, poly[b].1, poly[c].1],
                uv: [poly[a].2, poly[b].2, poly[c].2],
                tex: tri_tex,
                c: alb,
                inv_area: 1.0 / area,
                x0,
                x1,
                y0,
                y1,
            });
        }
    }
    (out, lights)
}

/// Draws the triangles that touch rows `row0..row0 + rows` of one band.
fn raster_band(tris: &[Tri], texs: &[Arc<Tex>], lights: &Lights, persp: bool, w: usize, row0: usize, col: &mut [u32], depth: &mut [f32]) {
    let rows = col.len() / w;
    let (r0, r1) = (row0 as i32, (row0 + rows) as i32 - 1);
    const EPS: f32 = -1e-4;
    for t in tris {
        if t.y1 < r0 || t.y0 > r1 {
            continue;
        }
        let (x0, y0, ax, ay) = (t.x[0], t.y[0], t.x[1] - t.x[0], t.y[1] - t.y[0]);
        let (bx, by) = (t.x[2] - x0, t.y[2] - y0);
        let ia = t.inv_area;
        let id = [1.0 / t.d[0].max(1e-6), 1.0 / t.d[1].max(1e-6), 1.0 / t.d[2].max(1e-6)];
        for y in t.y0.max(r0)..=t.y1.min(r1) {
            let py = y as f32 + 0.5 - y0;
            let base = (y as usize - row0) * w;
            for x in t.x0..=t.x1 {
                let px = x as f32 + 0.5 - x0;
                let b1 = (px * by - py * bx) * ia;
                let b2 = (py * ax - px * ay) * ia;
                let b0 = 1.0 - b1 - b2;
                if b0 < EPS || b1 < EPS || b2 < EPS {
                    continue;
                }
                let i = base + x as usize;
                let (z, w0, w1, w2);
                if persp {
                    let inv = b0 * id[0] + b1 * id[1] + b2 * id[2];
                    z = 1.0 / inv;
                    w0 = b0 * id[0] * z;
                    w1 = b1 * id[1] * z;
                    w2 = b2 * id[2] * z;
                } else {
                    z = b0 * t.d[0] + b1 * t.d[1] + b2 * t.d[2];
                    (w0, w1, w2) = (b0, b1, b2);
                }
                if z >= depth[i] {
                    continue;
                }
                depth[i] = z;
                let n = (t.n[0] * w0 + t.n[1] * w1 + t.n[2] * w2).normalize_or_zero();
                let alb = match texs.get(t.tex as usize) {
                    Some(tx) => {
                        let uv = t.uv[0] * w0 + t.uv[1] * w1 + t.uv[2] * w2;
                        tx.sample(uv.x, uv.y)
                    }
                    None => t.c,
                };
                col[i] = shade(n, alb, lights);
            }
        }
    }
}

// ----- the baseplate and the sky

struct Ground {
    eye: Vec3,
    fwd: Vec3,
    right: Vec3,
    up: Vec3,
    ortho: bool,
    tx: f32,
    ty: f32,
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    /// Grid spacing (a tenth of the heavy lines).
    s: f32,
    /// Half size of the plate.
    half: f32,
}

const HORIZON: Vec3 = Vec3::new(0.72, 0.79, 0.88);
const ZENITH: Vec3 = Vec3::new(0.30, 0.48, 0.76);
const NADIR: Vec3 = Vec3::new(0.20, 0.25, 0.33);
const PLATE: Vec3 = Vec3::new(0.40, 0.41, 0.43);

fn sky(dz: f32) -> Vec3 {
    if dz >= 0.0 {
        HORIZON.lerp(ZENITH, dz.sqrt().min(1.0))
    } else {
        (HORIZON * 0.92).lerp(NADIR, (-dz).sqrt().min(1.0))
    }
}

/// Smooth grid lines of spacing `s`, fading out when they get denser than the pixels.
fn grid(u: f32, v: f32, s: f32, fw: f32) -> f32 {
    let du = ((u / s + 0.5).rem_euclid(1.0) - 0.5).abs() * s;
    let dv = ((v / s + 0.5).rem_euclid(1.0) - 0.5).abs() * s;
    let a = (1.0 - du.min(dv) / (fw * 1.15)).clamp(0.0, 1.0);
    a * (1.0 - fw / (s * 0.45)).clamp(0.0, 1.0)
}

impl Ground {
    /// Colour of the sky or baseplate seen through pixel (x, y), and how far away the plate is
    /// (view depth; infinity if the ray misses it).
    fn at(&self, x: usize, y: usize) -> (Vec3, f32) {
        let nx = (x as f32 + 0.5) / self.w * 2.0 - 1.0;
        let ny = 1.0 - (y as f32 + 0.5) / self.h * 2.0;
        let (org, dir) = if self.ortho {
            (self.eye + self.right * (nx * self.ox) + self.up * (ny * self.oy), self.fwd)
        } else {
            (self.eye, self.fwd + self.right * (nx * self.tx) + self.up * (ny * self.ty))
        };
        let len = dir.length();
        let dzn = dir.z / len;
        let miss = || (sky(dzn), f32::INFINITY);
        if dir.z.abs() < 1e-6 {
            return miss();
        }
        let t = -org.z / dir.z;
        if t <= 0.0 {
            return miss();
        }
        let hit = org + dir * t;
        let (u, v) = (hit.x, hit.y);
        let reach = u.abs().max(v.abs());
        if reach > self.half {
            return miss();
        }
        let px = if self.ortho { 2.0 * self.oy / self.h } else { t * 2.0 * self.ty / self.h * len };
        let fw = px / dzn.abs().max(0.1);
        let ray = if self.ortho { t } else { t * len };
        if org.z < 0.0 {
            // From underneath the plate is see-through: only faint grid lines over the sky, so the
            // model stays visible while orbiting low.
            let lines = grid(u, v, self.s, px / dzn.abs().max(0.1)) * 0.16 + grid(u, v, self.s * 10.0, px / dzn.abs().max(0.1)) * 0.30;
            return (sky(dzn).lerp(Vec3::splat(0.92), lines), f32::INFINITY);
        }
        let mut c = PLATE;
        {
            let major = self.s * 10.0;
            let par = ((u / major).floor() + (v / major).floor()).rem_euclid(2.0);
            let cell = (1.0 - fw / (major * 0.4)).clamp(0.0, 1.0);
            c += Vec3::splat(0.014 * par * cell);
            c = c.lerp(Vec3::new(0.50, 0.51, 0.54), grid(u, v, self.s, fw) * 0.55);
            c = c.lerp(Vec3::new(0.66, 0.68, 0.72), grid(u, v, major, fw) * 0.85);
            let ax = (1.0 - v.abs() / (fw * 1.6)).clamp(0.0, 1.0);
            let ay = (1.0 - u.abs() / (fw * 1.6)).clamp(0.0, 1.0);
            c = c.lerp(Vec3::new(0.86, 0.26, 0.26), ax * 0.9);
            c = c.lerp(Vec3::new(0.42, 0.78, 0.30), ay * 0.9);
        }
        let edge = self.half - reach;
        if edge < fw * 3.0 {
            c = c.lerp(Vec3::new(0.19, 0.20, 0.23), (1.0 - edge / (fw * 3.0)).clamp(0.0, 1.0));
        }
        let fog = (1.0 - (-ray / (self.half * 1.05)).exp()) * 0.92;
        (c.lerp(HORIZON, fog), t)
    }
}

fn ground_for(cam: &Camera, rw: usize, rh: usize, radius: f32) -> Ground {
    let aspect = rw as f32 / rh as f32;
    let tan_h = (cam.fov * 0.5).tan();
    let oh = cam.dist * tan_h;
    // Spacing that fits the model: a tenth of its size, rounded to a power of ten.
    let s = 10f32.powf((radius.max(1e-3) / 8.0).log10().round()).clamp(1e-3, 1e4);
    Ground {
        eye: cam.eye(),
        fwd: cam.forward(),
        right: cam.right(),
        up: cam.up(),
        ortho: cam.ortho,
        tx: tan_h * aspect,
        ty: tan_h,
        ox: oh * aspect,
        oy: oh,
        w: rw as f32,
        h: rh as f32,
        s,
        half: s * 10.0 * 25.6,
    }
}

/// Draws the scene on its baseplate. `radius` is the scene's size (it sets the grid).
pub fn render(scene: &Scene, cam: &Camera, o: &Opts) -> Image {
    let ss = o.ss.clamp(1, 3);
    let (w, h) = (o.w.max(8), o.h.max(8));
    let (rw, rh) = (w * ss, h * ss);
    let (_, radius) = scene.center_radius();
    let (tris, lights) = setup(scene, cam, rw, rh);
    let ground = o.ground.then(|| ground_for(cam, rw, rh, radius.max(cam.dist * 0.05)));
    let mut col = vec![0u32; rw * rh];
    let mut depth = vec![f32::INFINITY; rw * rh];
    let bands = o.threads.clamp(1, 16).min((rh / 24).max(1));
    let band_rows = rh.div_ceil(bands);
    let persp = !cam.ortho;
    let run = |row0: usize, c: &mut [u32], d: &mut [f32]| {
        raster_band(&tris, &scene.tex, &lights, persp, rw, row0, c, d);
        let rows = c.len() / rw;
        for ry in 0..rows {
            for x in 0..rw {
                let i = ry * rw + x;
                match &ground {
                    Some(g) => {
                        let (gc, gt) = g.at(x, row0 + ry);
                        if d[i].is_infinite() || gt < d[i] {
                            c[i] = pack_display(gc);
                        }
                    }
                    None => {
                        if d[i].is_infinite() {
                            c[i] = pack_display(HORIZON);
                        }
                    }
                }
            }
        }
    };
    if bands <= 1 {
        run(0, &mut col, &mut depth);
    } else {
        std::thread::scope(|sc| {
            for (k, (c, d)) in col.chunks_mut(band_rows * rw).zip(depth.chunks_mut(band_rows * rw)).enumerate() {
                let run = &run;
                sc.spawn(move || run(k * band_rows, c, d));
            }
        });
    }
    let mut rgba = vec![0u8; w * h * 4];
    if ss == 1 {
        for (i, p) in col.iter().enumerate() {
            rgba[i * 4..i * 4 + 4].copy_from_slice(&p.to_le_bytes());
        }
    } else {
        let k = (ss * ss) as u32;
        for y in 0..h {
            for x in 0..w {
                let mut s = [0u32; 3];
                for sy in 0..ss {
                    for sx in 0..ss {
                        let p = col[(y * ss + sy) * rw + x * ss + sx];
                        s[0] += p & 255;
                        s[1] += (p >> 8) & 255;
                        s[2] += (p >> 16) & 255;
                    }
                }
                let o = (y * w + x) * 4;
                rgba[o] = (s[0] / k) as u8;
                rgba[o + 1] = (s[1] / k) as u8;
                rgba[o + 2] = (s[2] / k) as u8;
                rgba[o + 3] = 255;
            }
        }
    }
    Image { w, h, rgba }
}

// ------------------------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    const CUBE: &[u8] = include_bytes!("testdata/cube.zsm");

    fn px(img: &Image, x: usize, y: usize) -> [u8; 3] {
        let o = (y * img.w + x) * 4;
        [img.rgba[o], img.rgba[o + 1], img.rgba[o + 2]]
    }

    fn opts(w: usize, h: usize, ss: usize) -> Opts {
        Opts { w, h, ss, threads: 3, ground: true }
    }

    #[test]
    fn decodes_what_the_addon_packs() {
        let s = Scene::decode(CUBE).unwrap();
        assert_eq!((s.tris(), s.seen, s.cut), (12, 12, false));
        assert_eq!(s.pos.len(), 36);
        assert!((s.min - Vec3::new(-0.5, -0.5, 0.0)).length() < 1e-6 && (s.max - Vec3::new(0.5, 0.5, 1.0)).length() < 1e-6);
        assert!(s.nrm.iter().all(|n| (n.length() - 1.0).abs() < 1e-3));
        assert_eq!(s.col[0], [255, 128, 0]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Scene::decode(b"nope").is_err());
        let mut z = Vec::new();
        {
            use std::io::Write;
            let mut e = flate2::write::ZlibEncoder::new(&mut z, flate2::Compression::fast());
            e.write_all(b"ZSM1\x05\0\0\0\x05\0\0\0\0\0\0\0short").unwrap();
            e.finish().unwrap();
        }
        assert!(Scene::decode(&z).unwrap_err().contains("expected"));
    }

    #[test]
    fn the_cube_stands_on_the_plate_with_sky_above() {
        let s = Scene::decode(CUBE).unwrap();
        let mut cam = Camera::default();
        let (c, r) = s.center_radius();
        cam.frame_now(c, r);
        let img = render(&s, &cam, &opts(160, 90, 1));
        let mid = px(&img, 80, 45);
        assert!(mid[0] > mid[2] + 40, "cube should read orange, got {mid:?}");
        let top = px(&img, 80, 1);
        assert!(top[2] > top[0] + 20, "top of the frame should be sky, got {top:?}");
        let low = px(&img, 80, 88);
        assert!((low[0] as i32 - low[2] as i32).abs() < 40, "bottom should be the grey plate, got {low:?}");
    }

    #[test]
    fn camera_moves_change_the_picture_and_the_ground_is_still_there() {
        let s = Scene::decode(CUBE).unwrap();
        let mut cam = Camera::default();
        let (c, r) = s.center_radius();
        cam.frame_now(c, r);
        let a = render(&s, &cam, &opts(96, 54, 1));
        cam.orbit(Vec2::new(250.0, 0.0));
        cam.pan(Vec2::new(10.0, 4.0), 54.0);
        cam.zoom(0.7);
        let b = render(&s, &cam, &opts(96, 54, 1));
        assert_ne!(a.rgba, b.rgba);
        cam.pitch = -0.6; // looking up from under the plate: no panic, plain slab
        let u = render(&s, &cam, &opts(96, 54, 1));
        assert_eq!(u.rgba.len(), 96 * 54 * 4);
    }

    #[test]
    fn orthographic_supersampled_and_empty_scenes_render() {
        let s = Scene::decode(CUBE).unwrap();
        let mut cam = Camera { ortho: true, ..Camera::default() };
        let (c, r) = s.center_radius();
        cam.frame_now(c, r);
        let img = render(&s, &cam, &opts(64, 48, 2));
        assert_eq!((img.w, img.h, img.rgba.len()), (64, 48, 64 * 48 * 4));
        let empty = Scene::empty();
        let e = render(&empty, &Camera::default(), &opts(40, 30, 1));
        assert_eq!(e.rgba.len(), 40 * 30 * 4);
        // threads do not change the picture
        let one = render(&s, &cam, &Opts { threads: 1, ..opts(64, 48, 1) });
        let four = render(&s, &cam, &Opts { threads: 4, ..opts(64, 48, 1) });
        assert_eq!(one.rgba, four.rgba);
    }

    const TEXTURED: &[u8] = include_bytes!("testdata/textured.zsm");
    const SLIM: &[u8] = include_bytes!("testdata/textured_slim.zsm");

    #[test]
    fn a_textured_scene_keeps_its_images_and_uvs() {
        let mut cache = TexCache::new();
        let s = Scene::decode_with(TEXTURED, &mut cache).unwrap();
        assert_eq!((s.tris(), s.tex.len(), s.uv.len(), s.tid.len()), (14, 1, 42, 14));
        assert_eq!((s.tex[0].w, s.tex[0].h, cache.len()), (2, 2, 1));
        assert!(!s.missing_tex);
        assert_eq!(s.tid.iter().filter(|t| **t == 0).count(), 12, "the cube is textured");
        assert_eq!(s.tid.iter().filter(|t| **t == 255).count(), 2, "the plane stays flat");
        // 2x2 image: red, green / blue, white (bottom row first), repeating
        let red = s.tex[0].sample(0.25, 0.25);
        let white = s.tex[0].sample(0.75, 0.75);
        assert!(red.x > 0.99 && red.y < 0.01 && white.min_element() > 0.99);
        assert_eq!(s.tex[0].sample(0.25, 0.25), s.tex[0].sample(1.25, -0.75));
        // a later push that names the image by id only finds it in the cache
        let s2 = Scene::decode_with(SLIM, &mut cache).unwrap();
        assert!(!s2.missing_tex && s2.tid == s.tid);
        // without the cache the slots draw flat and a full push is wanted
        let s3 = Scene::decode(SLIM).unwrap();
        assert!(s3.missing_tex && s3.tid.iter().all(|t| *t == 255));
        // cut-short texture data is an error, not a panic
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(TEXTURED).read_to_end(&mut raw).unwrap();
        raw.truncate(raw.len() - 20);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, &raw).unwrap();
        assert!(Scene::decode(&z.finish().unwrap()).is_err());
    }

    #[test]
    fn textures_show_up_in_the_render() {
        let s = Scene::decode(TEXTURED).unwrap();
        let flat = Scene { tid: vec![255; s.tid.len()], ..Scene::decode(TEXTURED).unwrap() };
        let mut cam = Camera::default();
        let (c, r) = s.center_radius();
        cam.frame_now(c, r);
        let (a, b) = (render(&s, &cam, &opts(160, 120, 1)), render(&flat, &cam, &opts(160, 120, 1)));
        assert_ne!(a.rgba, b.rgba);
        let distinct = |img: &Image| {
            let mut set = std::collections::HashSet::new();
            for p in img.rgba.chunks(4) {
                set.insert([p[0] >> 5, p[1] >> 5, p[2] >> 5]);
            }
            set.len()
        };
        assert!(distinct(&a) > distinct(&b), "the image adds colours");
    }

    #[test]
    fn views_glide_and_stop() {
        let mut cam = Camera::default();
        cam.look_from(1.5, 0.2);
        cam.frame(Vec3::new(3.0, 0.0, 1.0), 2.0);
        assert!(cam.animating());
        let mut n = 0;
        while cam.step(0.016) {
            n += 1;
            assert!(n < 600, "the move must end");
        }
        assert!((cam.yaw - 1.5).abs() < 1e-3 && (cam.target.x - 3.0).abs() < 1e-2);
    }
}
