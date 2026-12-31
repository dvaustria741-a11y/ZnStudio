//! Which overhead names and health bars walls hide (Humanoid.NameOcclusion).
//!
//! From Roblox's documentation (Humanoid.NameOcclusion, Enum.NameOcclusion,
//! the Character name/health display guide):
//! - the local player's Humanoid decides for every name, and each name's own
//!   Humanoid only when the local player has none. (The guide shows it as
//!   each name's own property instead; the two reference pages agree.)
//! - a name is hidden while its character's Head is behind a solid part.
//!   Parts above Transparency 0.99, and Models with a Humanoid, hide nothing.
//! - EnemyOcclusion hides only the names of players on another Team. Someone
//!   without a team, and an NPC, counts as an enemy (estimate).
//!
//! `Gui::draw` notes the names on screen that need a line of sight, and the
//! view casts for those alone before its next draw. A name that comes on
//! screen is therefore drawn one frame later.

use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::{self, Document};
use rustudio_core::math::Ray;
use rustudio_core::{mech, mesh_bvh, terrain, terrain_store};
use rustudio_physics::query_shapes;
use rustudio_render::scene::{content_string, enum_u32, f32_of, xform_of, Scene, ScenePart};

use super::Gui;

const NO_OCCLUSION: u32 = 0;
const ENEMY_OCCLUSION: u32 = 1;
const OCCLUDE_ALL: u32 = 2;

/// A Humanoid's NameOcclusion (OccludeAll by default, as in Studio's
/// reflection data).
pub(super) fn occlusion(d: &Document, hum: Ref) -> u32 {
    enum_u32(d.prop(hum, "NameOcclusion")).unwrap_or(OCCLUDE_ALL)
}

/// Whether walls hide the name of a character of `team` from a viewer of `mine`.
pub(super) fn occludes(mode: u32, mine: Option<[f32; 3]>, team: Option<[f32; 3]>) -> bool {
    match mode {
        NO_OCCLUSION => false,
        ENEMY_OCCLUSION => mine.is_none() || mine != team,
        _ => true,
    }
}

#[derive(Default)]
pub(super) struct NameSight {
    /// (Humanoid, Head) of the names the last draw had to ask about.
    pub(super) wanted: Vec<(Ref, Ref)>,
    /// The Humanoids whose Head the last casts reached.
    seen: Vec<Ref>,
}

impl NameSight {
    /// Whether `hum`'s Head was in sight; asks for its next cast.
    pub(super) fn sees(&mut self, hum: Ref, head: Ref) -> bool {
        self.wanted.push((hum, head));
        self.seen.contains(&hum)
    }
}

impl Gui {
    /// Casts from the camera at `eye` to the Head of every name the last
    /// draw asked about. Before each `draw` of a Play view.
    pub fn sight_names(&mut self, d: &Document, scene: &Scene, eye: Vec3) {
        let sight = self.name_sight.get_or_insert_with(NameSight::default);
        sight.seen.clear();
        if sight.wanted.is_empty() {
            return;
        }
        let _p = rustudio_core::bench::scope("name_sight");
        let grid = terrain::Voxels::smooth_grid_bytes(&d.dom)
            .and_then(Result::ok)
            .and_then(terrain_store::resolve)
            .and_then(Result::ok);
        for (hum, head) in std::mem::take(&mut sight.wanted) {
            let Some(at) = xform_of(d, head).map(|x| x.pos) else { continue };
            let blocked = part_between(d, scene, eye, at)
                || grid.as_ref().is_some_and(|g| g.read(|v| terrain_between(v, eye, at)));
            if !blocked {
                sight.seen.push(hum);
            }
        }
    }
}

/// Whether a visible part, no character's, stands between `eye` and `at`.
fn part_between(d: &Document, scene: &Scene, eye: Vec3, at: Vec3) -> bool {
    let len = (at - eye).length();
    if !(len > 1e-3) {
        return false;
    }
    let ray = Ray { origin: eye, dir: (at - eye) / len };
    let mut blocked = false;
    scene.raycast_candidates(ray.origin, ray.dir, len, |_, part, max_t| {
        if !blocked {
            blocked = meets(d, part, &ray).is_some_and(|t| t < len)
                && f32_of(d.prop(part.r, "Transparency")).unwrap_or(0.0) <= mech::NAME_SIGHT_CLEAR
                && !of_character(d, part.r);
        }
        // (nothing is left to find once one part blocks)
        if blocked { 0.0 } else { max_t }
    });
    blocked
}

/// Where `ray` enters a part's shape: a mesh's triangles once they are
/// loaded (estimate: Roblox may cast against its collision shape), else its box.
fn meets(d: &Document, part: &ScenePart, ray: &Ray) -> Option<f32> {
    let xf = xform_of(d, part.r)?;
    let size = part.size;
    let boxed = ray.enter_obb(&xf, size)?;
    let class = d.class_of(part.r)?;
    if class == "MeshPart" || doc::is_a(&class, "PartOperation") {
        let id = if class == "MeshPart" {
            content_string(d.prop(part.r, "MeshId"))
        } else {
            rustudio_core::mesh::union_mesh(d, part.r).map(|m| m.id)
        };
        let Some((id, mesh)) = id.filter(|i| !i.is_empty()).and_then(|i| mesh_bvh::for_mesh(&i).map(|m| (i, m))) else {
            return Some(boxed);
        };
        let turn = xf.rot.transpose();
        let scale = size.max(Vec3::splat(1e-4));
        let from = turn * (ray.origin - xf.pos) - mesh_bvh::union_offset(&id) * size;
        return mesh.ray_normal(from / scale, (turn * ray.dir) / scale).map(|h| h.0);
    }
    match query_shapes::kind_of(d, part.r, &class) {
        query_shapes::BOX => Some(boxed),
        kind => query_shapes::ray_part(&xf, size, kind, ray.origin, ray.dir).map(|h| h.0),
    }
}

/// Whether `part` is in a Model with a Humanoid.
fn of_character(d: &Document, part: Ref) -> bool {
    let mut at = part;
    while let Some(i) = d.dom.get_by_ref(at) {
        if i.class == "Model"
            && i.children().iter().any(|c| d.dom.get_by_ref(*c).is_some_and(|c| c.class == "Humanoid"))
        {
            return true;
        }
        at = i.parent();
    }
    false
}

/// Whether solid terrain stands between `eye` and `at` (not when the camera
/// itself is in it).
fn terrain_between(v: &terrain::Voxels, eye: Vec3, at: Vec3) -> bool {
    let len = (at - eye).length();
    let steps = (len / mech::NAME_SIGHT_TERRAIN_STEP) as usize;
    let cells = v.sampler();
    let solid = |p: Vec3| {
        let [x, y, z] = terrain::Voxels::world_to_cell(p.to_array());
        let (material, share) = cells.get(x, y, z);
        material != 0 && !terrain::is_water(material) && share >= 0.5
    };
    steps > 0 && !solid(eye) && (1..steps).any(|i| solid(eye.lerp(at, i as f32 / steps as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Variant, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn part(name: &str, at: Vec3, size: Vec3) -> InstanceBuilder {
        InstanceBuilder::new("Part")
            .with_name(name)
            .with_property("CFrame", Variant::CFrame(CFrame::new(Vector3::new(at.x, at.y, at.z), Matrix3::identity())))
            .with_property("Size", Variant::Vector3(Vector3::new(size.x, size.y, size.z)))
    }

    fn character(d: &mut Document, parent: Ref, at: Vec3) -> (Ref, Ref, Ref) {
        let model = d.insert(parent, InstanceBuilder::new("Model").with_name("Watchman"));
        let head = d.insert(model, part("Head", at, Vec3::new(2.0, 1.0, 1.0)));
        let hum = d.insert(model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        (model, hum, head)
    }

    /// The names drawn by a view that casts, draws, casts and draws.
    fn names(gui: &mut Gui, d: &mut Document, cam: &rustudio_render::camera::Camera) -> bool {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ctx = egui::Context::default();
        let mut store = rustudio_core::assets::AssetStore::default();
        let mut scene = Scene::default();
        scene.sync(d);
        gui.sync_roots(d);
        for _ in 0..2 {
            gui.sight_names(d, &scene, cam.pos);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut painter = ui.painter().clone();
                painter.set_clip_rect(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    super::super::DrawIn {
                        render_state: None,
                        doc: d,
                        cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: super::super::Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
        }
        gui.drawn > 0
    }

    #[test]
    fn walls_hide_names_as_name_occlusion_says() {
        let mut d = Document::new_place();
        let ws = d.workspace().expect("workspace");
        let cam = rustudio_render::camera::Camera::default();
        let ahead = |studs: f32| cam.pos + cam.forward() * studs;
        let (model, hum, _) = character(&mut d, ws, ahead(20.0));
        let mut gui = Gui::default();
        assert!(names(&mut gui, &mut d, &cam), "nothing in the way");

        let wall = d.insert(ws, part("Wall", ahead(10.0), Vec3::splat(4.0)));
        assert!(!names(&mut gui, &mut d, &cam), "OccludeAll is the default");
        let set = |d: &mut Document, r: Ref, mode: u32| {
            d.set_prop_live(r, "NameOcclusion".into(), Variant::Enum(Enum::from_u32(mode)))
        };
        set(&mut d, hum, NO_OCCLUSION);
        assert!(names(&mut gui, &mut d, &cam), "without a viewer the name's own Humanoid decides");
        set(&mut d, hum, OCCLUDE_ALL);
        d.set_prop_live(wall, "Transparency".into(), Variant::Float32(1.0));
        assert!(names(&mut gui, &mut d, &cam), "an invisible part hides nothing");
        d.set_prop_live(wall, "Transparency".into(), Variant::Float32(0.9));
        assert!(!names(&mut gui, &mut d, &cam), "a part you can see does");

        // The viewer's Humanoid decides once there is one.
        let root = d.dom.root_ref();
        let players = d
            .find_child(root, "Players")
            .unwrap_or_else(|| d.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let player = |d: &mut Document, name: &str, character: Ref, team: u16| {
            let p = d.insert(players, InstanceBuilder::new("Player").with_name(name));
            d.set_prop_live(p, "Character".into(), Variant::Ref(character));
            d.set_prop_live(p, "Neutral".into(), Variant::Bool(false));
            let colour = rbx_dom_weak::types::BrickColor::from_number(team).unwrap();
            d.set_prop_live(p, "TeamColor".into(), Variant::BrickColor(colour));
            p
        };
        let (mine, my_hum, _) = character(&mut d, ws, ahead(-10.0));
        let me = player(&mut d, "Me", mine, 21);
        d.set_prop_live(players, "LocalPlayer".into(), Variant::Ref(me));
        let other = player(&mut d, "Other", model, 21);
        set(&mut d, my_hum, NO_OCCLUSION);
        assert!(names(&mut gui, &mut d, &cam), "the viewer's NoOcclusion shows every name");
        set(&mut d, my_hum, ENEMY_OCCLUSION);
        assert!(names(&mut gui, &mut d, &cam), "a teammate's name shows");
        let blue = rbx_dom_weak::types::BrickColor::from_number(23).unwrap();
        d.set_prop_live(other, "TeamColor".into(), Variant::BrickColor(blue));
        assert!(!names(&mut gui, &mut d, &cam), "an enemy's doesn't");
    }

    #[test]
    fn characters_and_curved_corners_hide_no_name() {
        let mut d = Document::new_place();
        let ws = d.workspace().expect("workspace");
        let cam = rustudio_render::camera::Camera::default();
        let right = cam.forward().cross(Vec3::Y).normalize();
        character(&mut d, ws, cam.pos + cam.forward() * 20.0);
        let mut gui = Gui::default();
        // Another character's body, in a folder of its own.
        let (body, ..) = character(&mut d, ws, cam.pos + cam.forward() * 500.0);
        let armour = d.insert(body, InstanceBuilder::new("Model").with_name("Armour"));
        d.insert(armour, part("Plate", cam.pos + cam.forward() * 8.0, Vec3::splat(3.0)));
        assert!(names(&mut gui, &mut d, &cam), "a character in front hides nothing");
        // A ball whose box is on the line of sight and whose surface isn't.
        let ball = part("Ball", cam.pos + cam.forward() * 10.0 + right * 2.6 + Vec3::Y * 2.0, Vec3::splat(5.0))
            .with_property("Shape", Variant::Enum(Enum::from_u32(0)));
        d.insert(ws, ball);
        assert!(names(&mut gui, &mut d, &cam), "the line passes beside the ball");
    }

    #[test]
    fn hills_hide_names_and_water_does_not() {
        let mut v = terrain::Voxels::empty();
        v.fill_box([4, 0, 0], [5, 3, 3], 6);
        let (eye, at) = (Vec3::new(0.0, 6.0, 6.0), Vec3::new(60.0, 6.0, 6.0));
        assert!(terrain_between(&v, eye, at));
        assert!(!terrain_between(&v, eye + Vec3::Y * 40.0, at + Vec3::Y * 40.0), "above the hill");
        let mut v = terrain::Voxels::empty();
        v.fill_box([4, 0, 0], [5, 3, 3], terrain::WATER);
        assert!(!terrain_between(&v, eye, at));
    }
}
