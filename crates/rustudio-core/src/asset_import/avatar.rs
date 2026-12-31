//! Read only embedded GLB buffers from Auto Setup. A result must never
//! resolve a sibling path or load external resources on the user's machine.
use super::*;
use serde_json::Value;

struct Scene<'a> {
    json: &'a Value,
    buffers: [Vec<u8>; 1],
    views: &'a [Value],
    accessors: &'a [Value],
    nodes: &'a [Value],
    world: Vec<Mat4>,
    parents: Vec<Option<usize>>,
    reg_images: HashMap<usize, String>,
    reg_mr: HashMap<usize, (String, String)>,
}

fn index(v: &Value) -> Result<usize, String> {
    v.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| "Invalid GLB index.".into())
}

impl<'a> Scene<'a> {
    fn new(json: &'a Value, bin: &[u8]) -> Result<Self, String> {
        let nodes = json["nodes"].as_array().ok_or("Missing GLB nodes.")?;
        if nodes.len() > 16384
            || json["buffers"].as_array().map(Vec::len) != Some(1)
            || !json["buffers"][0]["uri"].is_null()
        {
            return Err("Expected one self-contained avatar GLB.".into());
        }
        let mut parents = vec![None; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            for child in node["children"].as_array().into_iter().flatten() {
                if parents
                    .get_mut(index(child)?)
                    .ok_or("Invalid GLB child.")?
                    .replace(i)
                    .is_some()
                {
                    return Err("Duplicate GLB parent.".into());
                }
            }
        }
        let mut world = vec![Mat4::IDENTITY; nodes.len()];
        let mut stack: Vec<_> = (0..nodes.len()).filter(|&i| parents[i].is_none()).collect();
        let mut count = 0;
        while let Some(i) = stack.pop() {
            let local = gltf_node_matrix(&nodes[i]);
            world[i] = parents[i].map_or(local, |p| world[p] * local);
            if !world[i].is_finite() {
                return Err("Invalid GLB transform.".into());
            }
            count += 1;
            for child in nodes[i]["children"].as_array().into_iter().flatten() {
                stack.push(index(child)?);
            }
        }
        if count != nodes.len() {
            return Err("Cyclic GLB hierarchy.".into());
        }
        Ok(Self {
            json,
            buffers: [bin.to_vec()],
            views: json["bufferViews"].as_array().ok_or("Missing GLB views.")?,
            accessors: json["accessors"]
                .as_array()
                .ok_or("Missing GLB accessors.")?,
            nodes,
            world,
            parents,
            reg_images: HashMap::new(),
            reg_mr: HashMap::new(),
        })
    }

    fn vec3(&self, attr: &Value) -> Result<Vec<Vec3>, String> {
        let idx = index(attr)?;
        if self.accessors.get(idx).is_none_or(|a| a["type"] != "VEC3") {
            return Err("Expected GLB VEC3.".into());
        }
        gltf_read_vec3(&self.buffers, self.views, self.accessors, idx)
            .filter(|v| v.iter().all(|p| p.is_finite()))
            .ok_or_else(|| "Invalid GLB vector data.".into())
    }
}

/// Import Auto Setup's embedded avatar into one detached model.
pub fn import_avatar_glb(data: &[u8]) -> Result<WeakDom, String> {
    let (json, bin) = parse_glb(data)?;
    let mut scene = Scene::new(&json, bin.ok_or("Missing GLB binary data.")?)?;
    scene.import(true)
}

/// Validate and inspect Auto Setup's embedded avatar into a detached model
/// without registering meshes or textures into the global generated asset store.
pub fn import_avatar_glb_without_register(data: &[u8]) -> Result<WeakDom, String> {
    let (json, bin) = parse_glb(data)?;
    let mut scene = Scene::new(&json, bin.ok_or("Missing GLB binary data.")?)?;
    scene.import(false)
}

use crate::math::Xform;

// Auto Setup exports in studs, facing +Z. Rotate the skeleton and mesh
// together to Roblox's -Z front, including the axes of local pose offsets.
const AXES: Vec3 = Vec3::new(-1., 1., -1.);
fn frame(m: Mat4) -> Xform {
    let basis = Mat3::from_diagonal(AXES);
    Xform {
        pos: m.w_axis.truncate() * AXES,
        rot: basis * Mat3::from_mat4(m) * basis,
    }
    .orthonormalized()
}

fn name(n: &Value) -> Result<&str, String> {
    n["name"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| "Missing GLB name.".into())
}

impl Scene<'_> {
    fn geometry(&self, node: usize, prim: &Value) -> Result<fbx::Geometry, String> {
        if prim["mode"].as_u64().unwrap_or(4) != 4 {
            return Err("Expected avatar triangles.".into());
        }
        let attrs = &prim["attributes"];
        let positions = self.vec3(&attrs["POSITION"])?;
        let normals = self.vec3(&attrs["NORMAL"])?;
        let uvs = if attrs["TEXCOORD_0"].is_null() {
            vec![Vec2::ZERO; positions.len()]
        } else {
            gltf_read_vec2(
                &self.buffers,
                self.views,
                self.accessors,
                index(&attrs["TEXCOORD_0"])?,
            )
            .ok_or("Invalid avatar UVs.")?
        };
        let indices = if prim["indices"].is_null() {
            (0..positions.len()).collect()
        } else {
            gltf_read_indices(
                &self.buffers,
                self.views,
                self.accessors,
                index(&prim["indices"])?,
            )
            .ok_or("Invalid avatar indices.")?
        };
        if indices.is_empty()
            || indices.len() % 3 != 0
            || indices.len() > 3_000_000
            || normals.len() != positions.len()
            || uvs.len() != positions.len()
            || indices.iter().any(|&i| i >= positions.len())
            || uvs.iter().any(|v| !v.is_finite())
        {
            return Err("Invalid avatar triangles.".into());
        }
        let world = self.world[node];
        let world_rot = Mat3::from_mat4(world);
        if world_rot.determinant().abs() <= 1e-12 {
            return Err("Singular avatar transform.".into());
        }
        let normal = world_rot.inverse().transpose();
        if !normal.is_finite() {
            return Err("Singular avatar transform.".into());
        }
        let mut g = fbx::Geometry {
            positions: Vec::with_capacity(indices.len()),
            normals: Vec::with_capacity(indices.len()),
            uvs: Vec::with_capacity(indices.len()),
            skin: None,
        };
        for &i in &indices {
            g.positions
                .push(AXES * world.transform_point3(positions[i]));
            g.normals
                .push(AXES * (normal * normals[i]).normalize_or_zero());
            g.uvs.push(uvs[i]);
        }
        if !self.nodes[node]["skin"].is_null() {
            let skin = &self.json["skins"][index(&self.nodes[node]["skin"])?];
            g.skin = Some(self.skin(skin, attrs, &indices, world)?);
        } else if !attrs["JOINTS_0"].is_null() || !attrs["WEIGHTS_0"].is_null() {
            return Err("Avatar is missing its skin.".into());
        }
        Ok(g)
    }

    fn skin(
        &self,
        skin: &Value,
        attrs: &Value,
        indices: &[usize],
        world: Mat4,
    ) -> Result<fbx::MeshSkin, String> {
        let joints = skin["joints"].as_array().ok_or("Missing skin joints.")?;
        if joints.is_empty() || joints.len() > 1024 {
            return Err("Invalid avatar joint count.".into());
        }
        let bind = index(&skin["inverseBindMatrices"])?;
        let (bytes, count, stride, kind) =
            gltf_accessor_layout(&self.buffers, self.views, self.accessors, bind, 64)
                .ok_or("Invalid inverse bind matrices.")?;
        if kind != 5126 || count != joints.len() || self.accessors[bind]["type"] != "MAT4" {
            return Err("Mismatched avatar bind matrices.".into());
        }
        let mut joint_nodes = Vec::with_capacity(joints.len());
        let mut ids = HashMap::with_capacity(joints.len());
        for (id, j) in joints.iter().enumerate() {
            let n = index(j)?;
            if n >= self.nodes.len() {
                return Err("Invalid skin joint.".into());
            }
            if ids.insert(n, id).is_some() {
                return Err("Duplicate skin joint.".into());
            }
            joint_nodes.push(n);
        }
        let mut out = fbx::MeshSkin {
            bones: Vec::with_capacity(joints.len()),
            corner_bones: Vec::with_capacity(indices.len()),
            corner_weights: Vec::with_capacity(indices.len()),
        };
        for (id, &n) in joint_nodes.iter().enumerate() {
            let joint = &self.nodes[n];
            let mut parent = None;
            let mut cur = self.parents[n];
            while let Some(p) = cur {
                if let Some(&pid) = ids.get(&p) {
                    parent = Some(pid);
                    break;
                }
                cur = self.parents[p];
            }
            let m = Mat4::from_cols_array(&std::array::from_fn(|k| {
                let start = id * stride + k * 4;
                f32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
            }));
            if !m.is_finite() || m.determinant().abs() <= 1e-12 {
                return Err("Invalid avatar bind pose.".into());
            }
            let pose = frame(world * m.inverse());
            if !pose.pos.is_finite() || !pose.rot.is_finite() {
                return Err("Invalid avatar bind pose.".into());
            }
            out.bones.push(fbx::MeshSkinBone {
                name: name(joint)?.into(),
                parent,
                pos: pose.pos,
                rot: pose.rot,
            });
        }
        let layout = |key: &str| -> Result<_, String> {
            let i = index(&attrs[key])?;
            let a = self.accessors.get(i).ok_or("Missing skin accessor.")?;
            let width = match a["componentType"].as_u64() {
                Some(5121) => 1,
                Some(5123) => 2,
                Some(5126) if key == "WEIGHTS_0" => 4,
                _ => return Err("Unsupported skin attribute.".into()),
            };
            if a["type"] != "VEC4" {
                return Err("Expected skin VEC4.".into());
            }
            gltf_accessor_layout(&self.buffers, self.views, self.accessors, i, width * 4)
                .ok_or_else(|| "Invalid skin accessor.".into())
        };
        let (jb, jc, js, jt) = layout("JOINTS_0")?;
        let (wb, wc, ws, wt) = layout("WEIGHTS_0")?;
        for &i in indices {
            if i >= jc || i >= wc {
                return Err("Missing vertex skin weights.".into());
            }
            let j = &jb[i * js..];
            let w = &wb[i * ws..];
            let bone: [u16; 4] = std::array::from_fn(|k| {
                if jt == 5121 {
                    j[k] as u16
                } else {
                    u16::from_le_bytes([j[2 * k], j[2 * k + 1]])
                }
            });
            let weights: [f32; 4] = std::array::from_fn(|k| match wt {
                5121 => w[k] as f32 / 255.,
                5123 => u16::from_le_bytes([w[2 * k], w[2 * k + 1]]) as f32 / 65535.,
                _ => f32::from_le_bytes(w[4 * k..4 * k + 4].try_into().unwrap()),
            });
            let sum = weights.iter().sum::<f32>();
            if !sum.is_finite()
                || sum <= 0.
                || weights.iter().any(|w| *w < 0.)
                || bone.iter().any(|&id| id as usize >= joints.len())
            {
                return Err("Invalid vertex skin weights.".into());
            }
            // Round cumulative weights to conserve exactly 255 per vertex.
            let mut total = 0.;
            let mut used = 0;
            let quant = weights.map(|v| {
                total += v;
                let next = (total / sum * 255.).round() as u8;
                let q = next - used;
                used = next;
                q
            });
            out.corner_bones.push(bone);
            out.corner_weights.push(quant);
        }
        Ok(out)
    }
}

impl Scene<'_> {
    // Each frame after Neutral names a control or an authored combination.
    // Roblox stores combinations as residuals after applying their subsets.
    fn face(&self, extras: &Value, root: usize) -> Result<mesh::Facs, String> {
        if extras["Frame0"] != "Neutral" {
            return Err("Missing neutral facial pose.".into());
        }
        let mut frames = Vec::new();
        for i in 1..=1024 {
            let Some(label) = extras[format!("Frame{i}")].as_str() else {
                break;
            };
            frames.push((i, label.split('_').collect::<Vec<_>>()));
        }
        if frames.is_empty() || frames.iter().any(|(_, c)| c.len() > 3 || c.contains(&"")) {
            return Err("Invalid facial pose labels.".into());
        }
        frames.sort_by_key(|(_, v)| v.len());
        let mut f = mesh::Facs {
            cols: frames.len(),
            ..Default::default()
        };
        let mut keys = Vec::new();
        for (_, labels) in &frames {
            if labels.len() == 1 {
                f.controls.push(labels[0].to_string());
            }
            let ids = labels
                .iter()
                .map(|s| {
                    f.controls
                        .iter()
                        .position(|v| v == s)
                        .map(|i| i as u16)
                        .ok_or("Unknown facial combination.")
                })
                .collect::<Result<Vec<_>, _>>()?;
            match ids.as_slice() {
                [a, b] => f.two.push([*a, *b]),
                [a, b, c] => f.three.push([*a, *b, *c]),
                _ => {}
            }
            keys.push(ids);
        }
        let subsets: Vec<Vec<usize>> = keys
            .iter()
            .map(|key| {
                keys.iter()
                    .enumerate()
                    .filter(|(_, s)| s.len() < key.len() && s.iter().all(|id| key.contains(id)))
                    .map(|(i, _)| i)
                    .collect()
            })
            .collect();
        let animation = &self.json["animations"][0];
        let mut channels = HashMap::new();
        for ch in animation["channels"]
            .as_array()
            .ok_or("Missing facial animation.")?
        {
            let target = &ch["target"];
            let sampler = &animation["samplers"][index(&ch["sampler"])?];
            let output = index(&sampler["output"])?;
            if self.accessors.get(output).and_then(|a| a["count"].as_u64())
                != Some((f.cols + 1) as u64)
            {
                return Err("Facial pose samples do not match frame labels.".into());
            }
            channels.insert(
                (
                    index(&target["node"])?,
                    target["path"].as_str().unwrap_or(""),
                ),
                output,
            );
        }
        for n in self.descendants(root) {
            let rot = channels
                .get(&(n, "rotation"))
                .map(|&idx| {
                    if !self.accessors.get(idx).is_some_and(|a| a["type"] == "VEC4") {
                        return Err("Expected GLB VEC4.");
                    }
                    gltf_read_quat(&self.buffers, self.views, self.accessors, idx)
                        .ok_or("Invalid facial rotations.")
                })
                .transpose()?;
            let pos = channels
                .get(&(n, "translation"))
                .map(|&idx| self.vec3(&Value::from(idx)))
                .transpose()?;
            if rot.is_none() && pos.is_none() {
                continue;
            }
            let (t, q) = gltf_node_rest_tr(&self.nodes[n]);
            let sample = |i: usize| {
                frame(Mat4::from_rotation_translation(
                    rot.as_ref().map_or(q, |v| v[i]),
                    pos.as_ref().map_or(t, |v| v[i]),
                ))
            };
            let neutral = sample(0);
            f.bones.push(name(&self.nodes[n])?.into());
            let start = f.mats[0].len();
            for (k, (i, _)) in frames.iter().enumerate() {
                let delta = neutral.to_local(&sample(*i));
                let (x, y, z) = Quat::from_mat3(&delta.rot).to_euler(glam::EulerRot::XYZ);
                let p = delta.pos;
                for (mat, value) in f.mats.iter_mut().zip([
                    p.x,
                    p.y,
                    p.z,
                    x.to_degrees(),
                    y.to_degrees(),
                    z.to_degrees(),
                ]) {
                    if !value.is_finite() {
                        return Err("Invalid facial pose.".into());
                    }
                    mat.push(value - subsets[k].iter().map(|i| mat[start + i]).sum::<f32>());
                }
            }
        }
        if f.bones.is_empty() {
            return Err("No animated facial joints.".into());
        }
        Ok(f)
    }

    fn descendants(&self, root: usize) -> Vec<usize> {
        let mut result = Vec::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            result.push(i);
            if let Some(children) = self.nodes[i]["children"].as_array() {
                stack.extend(children.iter().rev().filter_map(|v| index(v).ok()));
            }
        }
        result
    }
}

fn at(pos: Vec3) -> Xform {
    Xform {
        pos,
        rot: Mat3::IDENTITY,
    }
}

fn joint_name(part: &str) -> Option<&'static str> {
    Some(match part {
        "LowerTorso" => "Root",
        "UpperTorso" => "Waist",
        "Head" => "Neck",
        "LeftUpperArm" => "LeftShoulder",
        "LeftLowerArm" => "LeftElbow",
        "LeftHand" => "LeftWrist",
        "RightUpperArm" => "RightShoulder",
        "RightLowerArm" => "RightElbow",
        "RightHand" => "RightWrist",
        "LeftUpperLeg" => "LeftHip",
        "LeftLowerLeg" => "LeftKnee",
        "LeftFoot" => "LeftAnkle",
        "RightUpperLeg" => "RightHip",
        "RightLowerLeg" => "RightKnee",
        "RightFoot" => "RightAnkle",
        _ => return None,
    })
}

impl<'a> Scene<'a> {
    fn image_index(&self, texture: &Value) -> Result<usize, String> {
        let t = &self.json["textures"][index(&texture["index"])?];
        index(&t["source"])
    }

    fn image_bytes(&self, img_idx: usize) -> Result<Vec<u8>, String> {
        let image = &self.json["images"][img_idx];
        if let Some(uri) = image["uri"].as_str() {
            return decode_data_uri(uri).ok_or_else(|| "Expected an embedded texture.".into());
        }
        gltf_buffer_view_slice(&self.buffers, self.views, index(&image["bufferView"])?)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "Invalid avatar texture.".into())
    }

    fn image_uri(&mut self, texture: &Value, register: bool) -> Result<String, String> {
        let img_idx = self.image_index(texture)?;
        if let Some(uri) = self.reg_images.get(&img_idx) {
            return Ok(uri.clone());
        }
        let data = self.image_bytes(img_idx)?;
        let uri = if register {
            register_uri("avatar.tex", data)
        } else {
            String::new()
        };
        self.reg_images.insert(img_idx, uri.clone());
        Ok(uri)
    }

    fn mr_uris(&mut self, texture: &Value, register: bool) -> Result<(String, String), String> {
        let img_idx = self.image_index(texture)?;
        if let Some(pair) = self.reg_mr.get(&img_idx) {
            return Ok(pair.clone());
        }
        let data = self.image_bytes(img_idx)?;
        let pair = if register {
            let pixels = texture::decode(&data).map_err(|_| "Invalid avatar material.")?;
            let rough = encode_channel_png(&pixels, 1).ok_or("Invalid material channel.")?;
            let metal = encode_channel_png(&pixels, 2).ok_or("Invalid material channel.")?;
            (
                register_uri("avatar.tex", rough),
                register_uri("avatar.tex", metal),
            )
        } else {
            if !texture::is_supported_image(&data) {
                return Err("Invalid avatar material.".into());
            }
            (String::new(), String::new())
        };
        self.reg_mr.insert(img_idx, pair.clone());
        Ok(pair)
    }

    fn material(
        &mut self,
        prim: &Value,
        dom: &mut WeakDom,
        part: Ref,
        register: bool,
    ) -> Result<(), String> {
        if prim["material"].is_null() {
            return Ok(());
        }
        let json = self.json;
        let material = &json["materials"][index(&prim["material"])?];
        let pbr = &material["pbrMetallicRoughness"];
        if let Some(c) = pbr["baseColorFactor"].as_array().filter(|c| c.len() >= 3) {
            let v = |k: usize| linear_to_srgb(c[k].as_f64().unwrap_or(1.) as f32);
            dom.get_by_ref_mut(part).unwrap().properties.insert(
                rbx_dom_weak::ustr("Color"),
                Variant::Color3(Color3::new(v(0), v(1), v(2))),
            );
        }
        let mut maps = Vec::new();
        for (property, t) in [
            ("ColorMap", &pbr["baseColorTexture"]),
            ("NormalMap", &material["normalTexture"]),
        ] {
            if !t.is_null() {
                maps.push((property, self.image_uri(t, register)?));
            }
        }
        let mr = &pbr["metallicRoughnessTexture"];
        if !mr.is_null() {
            let (rough, metal) = self.mr_uris(mr, register)?;
            maps.push(("RoughnessMap", rough));
            maps.push(("MetalnessMap", metal));
        }
        if !maps.is_empty() {
            let mut sa = InstanceBuilder::new("SurfaceAppearance");
            for (key, uri) in maps {
                sa = sa.with_property(key, Variant::ContentId(ContentId::from(uri)));
            }
            dom.insert(part, sa);
        }
        Ok(())
    }

    fn primitive(&self, n: usize) -> Result<&'a Value, String> {
        let mesh = &self.json["meshes"][index(&self.nodes[n]["mesh"])?];
        let primitives = mesh["primitives"].as_array().ok_or("Missing GLB mesh.")?;
        if primitives.len() != 1 {
            return Err("Expected one primitive per Auto Setup mesh.".into());
        }
        Ok(&primitives[0])
    }

    fn import(&mut self, register: bool) -> Result<WeakDom, String> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model").with_name("Auto Setup"),
        );
        let mut parts = HashMap::new();
        let mut bones = HashMap::new();
        let mut cages = Vec::new();
        let mut markers = Vec::new();
        let nodes = self.nodes;
        for (i, node) in nodes.iter().enumerate() {
            let label = name(node)?;
            if node["mesh"].is_null() {
                bones.insert(label, i);
                continue;
            }
            if let Some(part) = label.strip_suffix("_OuterCage") {
                cages.push((part, i));
                continue;
            }
            if let Some(att) = label.strip_suffix("_Att") {
                markers.push((att, i));
                continue;
            }
            let key = label.strip_suffix("_Geo").unwrap_or(label);
            let prim = self.primitive(i)?;
            let geometry = self.geometry(i, prim)?;
            let (center, size) = bounds_of(&geometry.positions);
            let head = node["extras"]["RootFaceJoint"].as_str();
            let bytes = if let Some(root) = head {
                let joint = self
                    .nodes
                    .iter()
                    .position(|n| n["name"] == root)
                    .ok_or("Missing root face joint.")?;
                let facs = self.face(&node["extras"], joint)?;
                mesh::encode_dynamic_head(&geometry, &facs)?
            } else if geometry.skin.is_some() {
                fbx::mesh_v4_skinned(&geometry).ok_or("Invalid avatar skin.")?
            } else {
                fbx::mesh_v2(&geometry)
            };
            let uri = if register {
                register_uri("avatar.mesh", bytes)
            } else {
                String::new()
            };
            let part = dom.insert(
                model,
                mesh_part_builder(key, &uri, None, center, size, [1.; 3], 0.)
                    .with_property("HasSkinnedMesh", geometry.skin.is_some()),
            );
            self.material(prim, &mut dom, part, register)?;
            if parts.insert(key, (part, at(center))).is_some() {
                return Err(format!("Duplicate avatar part {key}."));
            }
            if head.is_some() {
                dom.insert(part, InstanceBuilder::new("FaceControls"));
            }
        }
        if parts.is_empty() {
            return Err("No avatar geometry in GLB.".into());
        }
        for (key, i) in cages {
            let &(part, pose) = parts
                .get(key)
                .ok_or_else(|| format!("Unmatched avatar cage {key}."))?;
            let cage = self.geometry(i, self.primitive(i)?)?;
            let (center, _) = bounds_of(&cage.positions);
            let id = if register {
                register_uri("avatar-cage.mesh", fbx::mesh_v2(&cage))
            } else {
                String::new()
            };
            dom.insert(
                part,
                InstanceBuilder::new("WrapTarget")
                    .with_name(format!("{key}WrapTarget"))
                    .with_property("CageMeshId", Variant::ContentId(ContentId::from(id)))
                    .with_property("CageOrigin", pose.to_local(&at(center)).to_cframe())
                    .with_property("ImportOrigin", at(-center).to_cframe()),
            );
        }
        for (att, i) in markers {
            let parent = self.parents[i].ok_or("Missing attachment parent.")?;
            let parent_name = name(&self.nodes[parent])?;
            let parent_key = parent_name.strip_suffix("_Geo").unwrap_or(parent_name);
            let &(part, pose) = parts
                .get(parent_key)
                .ok_or("Unknown attachment part.")?;
            dom.insert(
                part,
                InstanceBuilder::new("Attachment")
                    .with_name(format!("{att}Attachment"))
                    .with_property("CFrame", pose.to_local(&frame(self.world[i])).to_cframe()),
            );
        }
        // A split R15 uses the joints as attachment frames. Only additional
        // chains (including facial joints) remain as Bone instances.
        let mut hosts = HashMap::new();
        for (&key, &(part, pose)) in &parts {
            if let Some(&n) = bones.get(key) {
                hosts.insert(n, (part, pose));
                if let Some(joint) = joint_name(key) {
                    dom.insert(
                        part,
                        InstanceBuilder::new("Attachment")
                            .with_name(format!("{joint}RigAttachment"))
                            .with_property(
                                "CFrame",
                                pose.to_local(&frame(self.world[n])).to_cframe(),
                            ),
                    );
                }
            }
        }
        for root in (0..self.nodes.len())
            .filter(|&n| self.parents[n].is_none() && self.nodes[n]["mesh"].is_null())
        {
            for n in self.descendants(root) {
                if hosts.contains_key(&n) || !self.nodes[n]["mesh"].is_null() {
                    continue;
                }
                let host = self.parents[n]
                    .and_then(|p| hosts.get(&p).copied())
                    .or_else(|| (parts.len() == 1).then(|| *parts.values().next().unwrap()));
                let Some((parent, base)) = host else { continue };
                let xf = frame(self.world[n]);
                let r = dom.insert(
                    parent,
                    InstanceBuilder::new("Bone")
                        .with_name(name(&self.nodes[n])?)
                        .with_property("CFrame", base.to_local(&xf).to_cframe()),
                );
                hosts.insert(n, (r, xf));
            }
        }
        Ok(dom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
        let mut bin = Vec::<u8>::new();
        let mut views = Vec::new();
        let mut accessors = Vec::new();
        let mut add = |ty: &str, kind: u32, count: usize, bytes: Vec<u8>| {
            accessors.push(
                json!({"type":ty,"componentType":kind,"count":count,"bufferView":views.len()}),
            );
            views.push(json!({"buffer":0,"byteOffset":bin.len(),"byteLength":bytes.len()}));
            bin.extend(bytes);
        };
        let floats = |values: &[f32]| {
            values
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        add(
            "VEC3",
            5126,
            3,
            floats(&[0., 0., 0., 1., 0., 0., 0., 1., 1.]),
        );
        add("VEC3", 5126, 3, floats(&[0., 0., 1.].repeat(3)));
        add("VEC4", 5121, 3, vec![0; 12]);
        add("VEC4", 5121, 3, [255, 0, 0, 0].repeat(3));
        add("MAT4", 5126, 1, floats(&Mat4::IDENTITY.to_cols_array()));
        add(
            "VEC3",
            5126,
            4,
            floats(&[0., 0., 0., 1., 0., 0., 0., 2., 0., 3., 4., 5.]),
        );
        add("SCALAR", 5126, 4, floats(&[0., 1., 2., 3.]));
        let mut json = json!({
            "asset":{"version":"2.0"},"buffers":[{"byteLength":bin.len()}],
            "accessors":accessors,"bufferViews":views,
            "nodes":[
                {"name":"Head","children":[1,4]},
                {"name":"DynamicHead"},
                {"name":"Head_Geo","mesh":0,"skin":0,"extras":{"RootFaceJoint":"DynamicHead","Frame0":"Neutral","Frame1":"JawDrop","Frame2":"Pucker","Frame3":"JawDrop_Pucker"}},
                {"name":"Head_OuterCage","mesh":1,"translation":[1.,0.,0.]},
                {"name":"Hat_Att","mesh":1,"translation":[0.,1.,0.]}
            ],
            "meshes":[
                {"primitives":[{"attributes":{"POSITION":0,"NORMAL":1,"JOINTS_0":2,"WEIGHTS_0":3}}]},
                {"primitives":[{"attributes":{"POSITION":0,"NORMAL":1}}]}
            ],
            "skins":[{"joints":[1],"inverseBindMatrices":4}],
            "animations":[{"channels":[{"target":{"node":1,"path":"translation"},"sampler":0}],"samplers":[{"input":6,"output":5}]}]
        });
        edit(&mut json);
        let mut text = serde_json::to_vec(&json).unwrap();
        text.resize(text.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF\x02\0\0\0".to_vec();
        glb.extend(((28 + text.len() + bin.len()) as u32).to_le_bytes());
        glb.extend((text.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(text);
        glb.extend((bin.len() as u32).to_le_bytes());
        glb.extend(b"BIN\0");
        glb.extend(bin);
        glb
    }

    #[test]
    fn imports_skin_cage_markers_and_combination_poses() {
        let dom = import_avatar_glb(&fixture(|_| {})).unwrap();
        let model = dom.root().children()[0];
        let doc = doc::Document::from_weak_dom(dom);
        let head = doc.find_child(model, "MeshPart").unwrap();
        for child in ["HatAttachment", "DynamicHead", "FaceControls"] {
            assert!(doc.find_named(head, child).is_some(), "{child}");
        }
        let wrap = doc.find_child(head, "WrapTarget").unwrap();
        let Some(Variant::CFrame(cf)) = doc.prop(wrap, "CageOrigin") else {
            panic!()
        };
        assert_eq!(cf.position.x, -1.);
        let id = doc::content_string(doc.prop(head, "MeshId")).unwrap();
        let bytes = assets::generated(&id).unwrap();
        assert!(mesh::parse(&bytes).unwrap().skin.is_some());
        let f = mesh::parse_mesh_facs(&bytes).unwrap();
        assert_eq!(
            mesh::pose(&f, &|c| f32::from(c == "JawDrop"))[0].1,
            [-1., 0., 0.]
        );
        assert_eq!(mesh::pose(&f, &|_| 1.)[0].1, [-3., 4., -5.]);
    }

    #[test]
    fn rejects_external_buffers_cycles_and_incomplete_rigs() {
        for bytes in [
            fixture(|v| v["buffers"][0]["uri"] = json!("file:///missing")),
            fixture(|v| v["nodes"][1]["children"] = json!([0])),
            fixture(|v| v["accessors"][2]["count"] = json!(1)),
            fixture(|v| v["skins"][0]["joints"] = json!([99])),
            fixture(|v| v["accessors"][5]["count"] = json!(3)),
            fixture(|v| v["nodes"][2]["extras"]["Frame3"] = json!("JawDrop_Unknown")),
        ] {
            assert!(import_avatar_glb(&bytes).is_err());
        }
    }

    #[test]
    fn imports_reversed_skin_joints_across_non_joint_intermediate() {
        let mut bin = Vec::<u8>::new();
        let mut views = Vec::new();
        let mut accessors = Vec::new();
        let mut add = |ty: &str, kind: u32, count: usize, bytes: Vec<u8>| {
            accessors.push(
                json!({"type":ty,"componentType":kind,"count":count,"bufferView":views.len()}),
            );
            views.push(json!({"buffer":0,"byteOffset":bin.len(),"byteLength":bytes.len()}));
            bin.extend(bytes);
        };
        let floats = |values: &[f32]| {
            values
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        add("VEC3", 5126, 3, floats(&[0., 0., 0., 1., 0., 0., 0., 1., 1.]));
        add("VEC3", 5126, 3, floats(&[0., 0., 1.].repeat(3)));
        add("VEC4", 5121, 3, vec![0; 12]);
        add("VEC4", 5121, 3, [255, 0, 0, 0].repeat(3));
        let mut mats = floats(&Mat4::IDENTITY.to_cols_array());
        mats.extend(floats(&Mat4::IDENTITY.to_cols_array()));
        add("MAT4", 5126, 2, mats);
        // Hierarchy: RootJoint (0) -> NonJointGroup (1) -> ChildJoint (2).
        // Skin lists joints in REVERSED order: [ChildJoint(2), RootJoint(0)].
        // Also test _Geo parent lookup for Hat_Att under Head_Geo (3).
        let json = json!({
            "asset":{"version":"2.0"},"buffers":[{"byteLength":bin.len()}],
            "accessors":accessors,"bufferViews":views,
            "nodes":[
                {"name":"RootJoint","children":[1]},
                {"name":"NonJointGroup","children":[2]},
                {"name":"ChildJoint"},
                {"name":"Head_Geo","mesh":0,"skin":0,"children":[4]},
                {"name":"Hat_Att","mesh":1,"translation":[0.,1.,0.]}
            ],
            "meshes":[
                {"primitives":[{"attributes":{"POSITION":0,"NORMAL":1,"JOINTS_0":2,"WEIGHTS_0":3}}]},
                {"primitives":[{"attributes":{"POSITION":0,"NORMAL":1}}]}
            ],
            "skins":[{"joints":[2,0],"inverseBindMatrices":4}]
        });
        let mut text = serde_json::to_vec(&json).unwrap();
        text.resize(text.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF\x02\0\0\0".to_vec();
        glb.extend(((28 + text.len() + bin.len()) as u32).to_le_bytes());
        glb.extend((text.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(text);
        glb.extend((bin.len() as u32).to_le_bytes());
        glb.extend(b"BIN\0");
        glb.extend(bin);

        let dom = import_avatar_glb(&glb).unwrap();
        let model = dom.root().children()[0];
        let doc = doc::Document::from_weak_dom(dom);
        let head = doc.find_child(model, "MeshPart").unwrap();
        assert!(doc.find_named(head, "HatAttachment").is_some());
        let id = doc::content_string(doc.prop(head, "MeshId")).unwrap();
        let bytes = assets::generated(&id).unwrap();
        let skin = mesh::parse(&bytes).unwrap().skin.unwrap();
        assert_eq!(skin.bones.len(), 2);
        assert_eq!(skin.bones[0].name, "ChildJoint");
        assert_eq!(skin.bones[0].parent, Some(1));
        assert_eq!(skin.bones[1].name, "RootJoint");
        assert_eq!(skin.bones[1].parent, None);

        // Dry-run import should produce the same hierarchy without registering meshes.
        let dry = import_avatar_glb_without_register(&glb).unwrap();
        let dry_doc = doc::Document::from_weak_dom(dry);
        let dry_head = dry_doc.find_child(dry_doc.dom.root().children()[0], "MeshPart").unwrap();
        assert!(doc::content_string(dry_doc.prop(dry_head, "MeshId")).unwrap_or_default().is_empty());
    }
}
