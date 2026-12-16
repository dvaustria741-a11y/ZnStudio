//! Per-DataModel EditableService accounting. The renderer's image store also
//! contains video frames and other worlds, so its size cannot answer this.
//! Studio 0.750 evidence and feature switches in .
use super::*;
use rustudio_core::{client_flags::Flags, engine_flags::engine_variable};

#[derive(Clone, Copy)]
pub(super) struct Rates {
    max: u64,
    pub(super) resizable: u64,
    triangle: u64,
    quads: bool,
}

impl Rates {
    fn new(flags: Option<&Flags>, place: i64, ram_mib: u64) -> Self {
        let setting = |name| {
            flags
                .and_then(|f| f.int(name, place))
                .or_else(|| engine_variable(name)?.parse().ok())
                .expect("editable budget flag in engine-flag-defaults.json")
        };
        let int = |name| setting(name).max(0) as u64;
        let flag = |name| {
            flags
                .and_then(|f| f.flag(name, place))
                .unwrap_or_else(|| engine_variable(name) == Some("true"))
        };
        // Studio sign-extends the 32-bit threshold before an unsigned
        // comparison. In particular, -1 keeps the low tier on every device.
        let threshold = setting("SimEditableMemoryBudgetThreshold")
            .clamp(i32::MIN as i64, i32::MAX as i64);
        let high = ram_mib > threshold as u64;
        let revised = flag("EditableMeshFixedSizeTriangleCost");
        Self {
            max: int(if high {
                "SimEditableMemoryBudgetHigh"
            } else {
                "SimEditableMemoryBudgetLow"
            }),
            resizable: if revised {
                mech::EDITABLE_RESIZABLE_BYTES_V2
            } else {
                int("SimEditableMemoryBudgetUnfixedEM")
            },
            triangle: if revised {
                mech::EDITABLE_TRIANGLE_BYTES_V2
            } else {
                mech::EDITABLE_TRIANGLE_BYTES
            },
            quads: flag("SimEditableMeshQuads14"),
        }
    }

    pub(super) fn mesh_cost(self, mesh: &Mesh, fixed: bool) -> u64 {
        if !fixed {
            return self.resizable;
        }
        mesh.faces
            .iter()
            .map(|(_, face)| match face.v.len() {
                3 => self.triangle,
                4 if self.quads => 2 * self.triangle,
                _ => 0,
            })
            .sum()
    }
}

#[cfg(any(target_os = "android", test))]
fn android_memory_override(flags: Option<&Flags>, place: i64) -> Option<u64> {
    let mib = flags?.int("DebugFakeTotalMemoryAvailableMB", place)?;
    i32::try_from(mib).ok().filter(|&n| n > 0).map(|n| n as u64)
}

#[cfg(target_os = "android")]
fn android_physical_bytes() -> Option<u64> {
    // SAFETY: Both sysconf identifiers are supplied by the target libc.
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let size = unsafe { libc::sysconf(libc::_SC_PAGE_SIZE) };
    physical_page_bytes(pages, size)
}

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
fn physical_page_bytes(pages: libc::c_long, size: libc::c_long) -> Option<u64> {
    // Widen before multiplying, including in a 32-bit Android process.
    u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(size).ok()?)
        .filter(|&n| n != 0)
}

#[cfg(any(windows, test))]
#[repr(C)]
#[derive(Default)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_physical: u64,
    available_physical: u64,
    total_page_file: u64,
    available_page_file: u64,
    total_virtual: u64,
    available_virtual: u64,
    available_extended_virtual: u64,
}

#[cfg(windows)]
fn windows_physical_bytes() -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    // SAFETY: The repr(C) record has the Windows layout and length.
    (unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0).then_some(status.total_physical)
}

fn physical_mib(bytes: Option<u64>) -> u64 {
    // Studio's GlobalMemoryStatusEx failure path reads as zero.
    bytes.unwrap_or_default() >> 20
}

fn ram_mib() -> u64 {
    static TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| {
        #[cfg(target_os = "linux")]
        let bytes = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| rustudio_render::gpu_caps::parse_meminfo_total_bytes(&s));
        #[cfg(target_os = "android")]
        let bytes = android_physical_bytes()
            .or_else(rustudio_render::gpu_caps::android_total_ram_bytes);
        #[cfg(target_os = "ios")]
        let bytes = rustudio_core::platform::ios_total_ram_bytes();
        #[cfg(all(target_vendor = "apple", not(target_os = "ios")))]
        let bytes = {
            let mut ram = 0u64;
            let mut size = std::mem::size_of_val(&ram);
            // SAFETY: hw.memsize writes one u64 to the supplied buffer.
            let result = unsafe {
                libc::sysctlbyname(
                    c"hw.memsize".as_ptr(),
                    (&raw mut ram).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (result == 0).then_some(ram)
        };
        #[cfg(windows)]
        let bytes = windows_physical_bytes();
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple",
            windows
        )))]
        let bytes = None::<u64>;
        physical_mib(bytes)
    })
}

#[derive(Default)]
pub(crate) struct Budget {
    rates: Option<Rates>,
    used: u64,
    charges: HashMap<Ref, u64>,
    // Private Wrap display snapshots have no EditableService charge.
    // Retain their ids for release on collection and World teardown.
    pub(super) shown: HashMap<Ref, String>,
    pub(super) projections: HashMap<Ref, transfer::Projection>,
}

impl Budget {
    // Actor VMs share this state with the serial World. Resolve flags once
    // for the place on its first charged allocation.
    fn rates(w: &mut World) -> Option<Rates> {
        if w.mode == RunMode::Edit || w.side == Side::Server {
            return None;
        }
        if w.editable_budget.rates.is_none() {
            let d = w.d();
            let place = match d.prop(d.dom.root_ref(), "PlaceId") {
                Some(Variant::Int64(id)) => id,
                _ => 0,
            };
            let flags = rustudio_core::client_flags::current();
            #[cfg(target_os = "android")]
            let memory = android_memory_override(flags.as_deref(), place).unwrap_or_else(ram_mib);
            #[cfg(not(target_os = "android"))]
            let memory = ram_mib();
            w.editable_budget.rates = Some(Rates::new(flags.as_deref(), place, memory));
        }
        w.editable_budget.rates
    }

    pub(super) fn admit(
        lua: &Lua,
        method: &str,
        object: bool,
        cost: impl FnOnce(Rates) -> u64,
    ) -> mlua::Result<Option<u64>> {
        let mut w = world(lua)?;
        let Some(rates) = Self::rates(&mut w) else {
            return Ok(Some(0));
        };
        // The object-copy and blank image paths skip registration too.
        if (object || method == "CreateEditableImage") && security::has_roblox_script(lua) {
            return Ok(Some(0));
        }
        let bytes = cost(rates);
        if !Self::fits(&mut w, rates.max, bytes) {
            let requested = match method {
                "CreateEditableImage" => "empty EditableImage",
                "CreateEditableMesh" => "empty EditableMesh",
                "CreateEditableImageAsync" => "EditableImage",
                _ => "EditableMesh",
            };
            let prefix = if object && method == "CreateEditableImageAsync" {
                "AssetService:CreateEditableImageAsync: "
            } else {
                ""
            };
            w.output.push((Level::Warn, format!("{prefix}Failed to create {requested} that was requested due to reaching memory budget limits.")));
            return Ok(None);
        }
        Ok(Some(bytes))
    }

    // WrapDeformer checks its triangle cost even for elevated scripts,
    // then reports failure through the async method's error callback.
    pub(super) fn admit_wrap(lua: &Lua, triangles: usize) -> mlua::Result<u64> {
        let mut w = world(lua)?;
        let Some(rates) = Self::rates(&mut w) else { return Ok(0) };
        let bytes = triangles as u64 * rates.triangle;
        if !Self::fits(&mut w, rates.max, bytes) {
            return Err(rt_err("Can't create EditableMesh, not enough memory budget!"));
        }
        Ok(bytes)
    }

    // Prune changed projections on demand before declining an allocation.
    // Ordinary allocations and frame updates need no invalidation scan.
    fn fits(w: &mut World, limit: u64, bytes: u64) -> bool {
        if bytes > limit.saturating_sub(w.editable_budget.used) && !w.editable_budget.projections.is_empty() {
            let stale: Vec<_> = w.editable_budget.projections.iter()
                .filter_map(|(&r, p)| (!p.valid(w.d(), r)).then_some(r)).collect();
            for r in stale {
                w.editable_budget.discard_projection(r);
            }
        }
        bytes <= limit.saturating_sub(w.editable_budget.used)
    }

    pub(super) fn cache_projection(&mut self, r: Ref, projection: transfer::Projection) {
        self.discard_projection(r);
        self.used += projection.bytes;
        self.projections.insert(r, projection);
    }

    pub(super) fn discard_projection(&mut self, r: Ref) {
        if let Some(p) = self.projections.remove(&r) {
            self.used -= p.bytes;
        }
    }

    pub(super) fn register(&mut self, r: Ref, bytes: u64) {
        self.used += bytes;
        self.charges.insert(r, bytes);
    }

    pub(super) fn release(&mut self, r: Ref) {
        if let Some(bytes) = self.charges.get_mut(&r) {
            self.used -= std::mem::take(bytes);
        }
    }

    pub(crate) fn has_assets(&self) -> bool {
        !self.charges.is_empty() || !self.shown.is_empty() || !self.projections.is_empty()
    }

    pub(crate) fn collect(&mut self, r: Ref) {
        self.discard_projection(r);
        if let Some(id) = self.shown.remove(&r) {
            forget_shown(r, &id);
        }
        if let Some(bytes) = self.charges.remove(&r) {
            self.used -= bytes;
            forget_asset(r);
        }
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        for (&part, id) in &self.shown {
            forget_shown(part, id);
        }
        for r in self.charges.keys() {
            forget_asset(*r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(mode: RunMode, side: Side) -> Runtime {
        let rt = Runtime::new().unwrap();
        let mut d = Document::new_place();
        d.ensure_services();
        let mut w = World::new(d, mode);
        w.side = side;
        w.editable_budget.rates = Some(Rates::new(None, 0, 4096));
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt
    }

    fn sweep(rt: &Runtime) {
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        rt.collect(&|_| false, 10000);
    }

    const WRAP_SETUP: &str = r#"
        local a = game:GetService("AssetService")
        local mesh = assert(a:CreateEditableMesh())
        local a0 = mesh:AddVertex(Vector3.zero)
        local b = mesh:AddVertex(Vector3.xAxis)
        local c = mesh:AddVertex(Vector3.yAxis)
        local d = mesh:AddVertex(Vector3.zAxis)
        local other = mesh:AddVertex(Vector3.zero)
        local first = mesh:AddTriangle(a0, b, c)
        local second = mesh:AddTriangle(other, d, b)
        mesh:AddTriangle(c, b, d)
        mesh:AddTriangle(a0, c, d)
        mesh:SetUV(mesh:GetFaceUVs(first)[1], Vector2.new(0.25, 0.5))
        mesh:SetUV(mesh:GetFaceUVs(second)[1], Vector2.new(0.75, 0.5))
        mesh:AddUV(Vector2.one)
        source = Content.fromObject(mesh)
        body = a:CreateMeshPartAsync(source)
        body.Parent = workspace
        local target = Instance.new("WrapTarget", body)
        target.CageMeshContent = source
        deformer = Instance.new("WrapDeformer", body)
        deformer:SetCageMeshContent(source)
    "#;

    fn wrap_setup(rt: &Runtime) {
        // The reference WrapTarget.CageMeshContent is plugin-writable.
        // Only fixture construction needs this identity.
        security::with_main_identity(&rt.lua, security::PLUGIN_IDENT, || {
            rt.lua.load(WRAP_SETUP).exec().unwrap();
        });
    }

    #[test]
    fn editable_wrap_charges_only_results_and_releases_snapshots() {
        for triangle in [1024, 524] {
            let rt = session(RunMode::Play, Side::Client);
            let base = 10 << 20;
            let limit = base + 4 * triangle;
            {
                let mut w = world(&rt.lua).unwrap();
                let rates = w.editable_budget.rates.as_mut().unwrap();
                rates.max = limit;
                rates.triangle = triangle;
            }
            wrap_setup(&rt);
            let part = opt_inst(&rt.lua.globals().get::<Value>("body").unwrap()).unwrap();
            let deformer = opt_inst(&rt.lua.globals().get::<Value>("deformer").unwrap()).unwrap();
            let key = (world(&rt.lua).unwrap().d().id, deformer);
            let cage_binding = || {
                let bindings = CAGE_DEFORMERS.lock().unwrap_or_else(|e| e.into_inner());
                bindings.as_ref()?.by_deformer.get(&key).copied()
            };
            assert!(cage_binding().is_some());
            let before = shown_mesh(part).unwrap();
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, base);
            rt.lua.load(r#"
                result = assert(deformer:CreateEditableMeshAsync())
                assert(result.FixedSize and #result:GetVertices() == 4 and #result:GetFaces() == 4)
                assert(not pcall(function() result:AddVertex(Vector3.one) end))
                local faces = result:GetFaces()
                assert(result:GetFaceVertices(faces[1])[1] == result:GetFaceVertices(faces[2])[1])
                assert(result:GetUV(result:GetFaceUVs(faces[1])[1]) == Vector2.new(0.25, 0.5))
                assert(result:GetUV(result:GetFaceUVs(faces[2])[1]) == Vector2.new(0.75, 0.5))
                assert(#result:GetUVs() == 5)
                local ok, err = pcall(function() deformer:CreateEditableMeshAsync() end)
                assert(not ok and tostring(err) == "WrapDeformer:CreateEditableMeshAsync(): Can't create EditableMesh, not enough memory budget!", tostring(err))
                deformer:SetCageMeshContent(source)
                assert(deformer:GetDeformedCFrameAsync(CFrame.identity) == CFrame.identity)
                assert(not pcall(function() deformer:GetDeformedCFrameAsync({ Position = body }) end))
            "#).exec().unwrap();
            let after = shown_mesh(part).unwrap();
            assert_ne!(before, after);
            assert!(rustudio_core::assets::generated(&before).is_none());
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, limit);
            rt.lua.load(r#"
                result:Destroy()
                result:Destroy()
                deformer:CreateEditableMeshAsync()
            "#).exec().unwrap();
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, limit);
            sweep(&rt);
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, base);
            drop(rt.leave());
            assert!(cage_binding().is_none());
            assert!(shown_mesh(part).is_none());
            assert!(rustudio_core::assets::generated(&after).is_none());
        }
    }

    #[test]
    fn editable_wrap_target_inverse_coverage_lifetime_and_budget() {
        let rt = session(RunMode::Play, Side::Client);
        security::with_main_identity(&rt.lua, security::PLUGIN_IDENT, || {
            rt.lua.load(r#"
                local assets = game:GetService("AssetService")
                local mesh = assets:CreateEditableMesh()
                local v, u = {}, {}
                for i, p in {Vector2.zero, Vector2.xAxis, Vector2.one, Vector2.yAxis} do
                    v[i] = mesh:AddVertex(Vector3.new(p.X - 0.5, p.Y - 0.5, 0))
                    u[i] = mesh:AddUV(p)
                end
                for _, k in {{1, 2, 3}, {1, 3, 4}} do
                    local f = mesh:AddTriangle(v[k[1]], v[k[2]], v[k[3]])
                    mesh:SetFaceUVs(f, {u[k[1]], u[k[2]], u[k[3]]})
                end
                local part = assets:CreateMeshPartAsync(Content.fromObject(mesh))
                local cage = assets:CreateEditableMeshAsync(Content.fromObject(mesh), {FixedSize=false})
                for _, id in cage:GetUVs() do
                    local p = cage:GetUV(id)
                    cage:SetUV(id, Vector2.new(1 - p.Y, p.X))
                end
                target = Instance.new("WrapTarget", part)
                transfer = Instance.new("WrapTextureTransfer")
                texture = assets:CreateEditableImage({Size=Vector2.new(4,4)})
                local data = buffer.create(64)
                for i=0,15 do
                    buffer.writeu8(data, i*4, i%4 * 60)
                    buffer.writeu8(data, i*4+1, math.floor(i/4)*60)
                    buffer.writeu8(data, i*4+3, 255)
                end
                texture:WritePixelsBuffer(Vector2.zero, texture.Size, data)
                function project() return target:CreateTextureInTargetSpaceAsync(texture, transfer) end
                function rejects(text)
                    local ok, err = pcall(project)
                    assert(not ok and tostring(err):find(text, 1, true), tostring(err))
                end
                rejects("DataModel is null.")
                part.Parent = workspace
                target.Parent = part
                rejects("Failed to fetch required mesh data.")
                target.CageMeshContent = Content.fromObject(cage)
                assert(not pcall(function() target:CreateTextureInTargetSpaceAsync(texture, part) end))
                assert(not pcall(function() target:CreateTextureInTargetSpaceAsync(texture, nil) end))
                assert(not pcall(function() target:CreateTextureInTargetSpaceAsync(nil, transfer) end))
            "#).exec().unwrap();
        });
        let used = || world(&rt.lua).unwrap().editable_budget.used;
        let base = used();
        let limit = |max| world(&rt.lua).unwrap().editable_budget.rates.as_mut().unwrap().max = max;
        limit(base + 63);
        rt.lua.load(r#"rejects("memory budget exceeded")"#).exec().unwrap();
        assert_eq!(used(), base);
        limit(base + 64);
        rt.lua.load(r#"
            function check()
                local out = project()
                assert(out ~= texture and out.Size == texture.Size)
                local data = out:ReadPixelsBuffer(Vector2.zero, out.Size)
                for i=0,15 do
                    local r = ({180,150,90,30})[math.floor(i/4)+1]
                    local g = ({30,90,150,180})[i%4+1]
                    assert(buffer.readu8(data,i*4) == r, "bad red at "..i.." got "..buffer.readu8(data,i*4))
                    assert(buffer.readu8(data,i*4+1) == g)
                    assert(buffer.readu8(data,i*4+3) == 255)
                end
                return out
            end
            result = check()
            rejects("memory budget exceeded")
        "#).exec().unwrap();
        assert_eq!(used(), base + 64);
        rt.lua.load(r#"
            result:Destroy()
            transfer.ReferenceCageMeshContent = target.CageMeshContent
            check():Destroy()
            transfer.UVMinBound = Vector2.new(0.5, 0)
            transfer.UVMaxBound = Vector2.one
            local image = project()
            local data = image:ReadPixelsBuffer(Vector2.zero, image.Size)
            for y=0,3 do
                local a = buffer.readu8(data, y*16+3)
                assert(a == ({223,159,96,32})[y+1], "bad alpha "..a)
            end
            image:Destroy()
            transfer.UVMinBound = Vector2.one
            rejects("TextureCageProjection failed to produce any output images.")
            assert(buffer.readu8(texture:ReadPixelsBuffer(Vector2.zero, texture.Size), 0) == 0)
        "#).exec().unwrap();
        assert_eq!(used(), base);
        drop(rt.leave());
    }

    #[test]
    fn editable_wrap_texture_projection_charge_and_invalidation() {
        let rt = session(RunMode::Play, Side::Client);
        security::with_main_identity(&rt.lua, security::PLUGIN_IDENT, || {
            rt.lua.load(r#"
                local A = game:GetService("AssetService")
                local m = A:CreateEditableMesh()
                local a = m:AddVertex(Vector3.new(-1, -1, 0))
                local b = m:AddVertex(Vector3.new(1, -1, 0))
                local c = m:AddVertex(Vector3.new(1, 1, 0))
                local d = m:AddVertex(Vector3.new(-1, 1, 0))
                local f = m:AddTriangle(a, b, c)
                local g = m:AddTriangle(a, c, d)
                local u = m:GetFaceUVs(f)
                m:SetUV(u[1], Vector2.yAxis)
                m:SetUV(u[2], Vector2.one)
                m:SetUV(u[3], Vector2.xAxis)
                m:SetUV(m:GetFaceUVs(g)[3], Vector2.zero)
                local source = Content.fromObject(m)
                local body = A:CreateMeshPartAsync(source)
                body.Parent = workspace
                local target = Instance.new("WrapTarget", body)
                local decal = Instance.new("Decal", body)
                transfer = Instance.new("WrapTextureTransfer", decal)
                local cage = A:CreateEditableMeshAsync(source)
                target.CageMeshContent = Content.fromObject(cage)
                transfer.ReferenceCageMeshContent = Content.fromObject(cage)
                -- A direct render mesh projection would paint nothing.
                for _,id in m:GetUVs() do m:SetUV(id, Vector2.zero) end
                local img = A:CreateEditableImage({Size=Vector2.new(8,8)})
                local dec = A:CreateEditableImage({Size=Vector2.new(2,2)})
                dec:DrawRectangle(Vector2.zero, dec.Size, Color3.new(1,0,0), 0, Enum.ImageCombineType.Overwrite)
                local box = {Direction=-Vector3.zAxis, Position=Vector3.zAxis, Size=Vector3.new(1,1,4), Up=Vector3.yAxis}
                local br = {Decal=dec, ColorBlendType=Enum.ImageCombineType.Overwrite,
                    AlphaBlendType=Enum.ImageAlphaType.Default, BlendIntensity=1, FadeAngle=90}
                function prepare() transfer:PrepareProjectionMeshDataAsync() end
                function draw() img:DrawImageProjected(transfer, box, br) end
                function sample() img:SampleImageProjected(transfer, dec, box, br) end
                function sample_nil() img:SampleImageProjected(nil, dec, box, br) end
                function count_red()
                    local data = img:ReadPixelsBuffer(Vector2.zero, img.Size)
                    local n = 0
                    for i=0,63 do
                        if buffer.readu8(data, i*4) == 255 then n+=1 end
                    end
                    return n
                end
                function remove() decal:Destroy() transfer = nil end
            "#).exec().unwrap();
        });
        let transfer = opt_inst(&rt.lua.globals().get::<Value>("transfer").unwrap()).unwrap();
        let used = || world(&rt.lua).unwrap().editable_budget.used;
        let base = used();
        let full = base + 2 * mech::EDITABLE_TRIANGLE_BYTES;
        let limit = |max| world(&rt.lua).unwrap().editable_budget.rates.as_mut().unwrap().max = max;
        limit(full - 1);
        rt.lua.load(r#"
            local valid, message = pcall(sample_nil)
            assert(not valid and tostring(message):find("sourceMesh is nil", 1, true), tostring(message))
            for _,f in {draw, sample} do
                local ok, err = pcall(f)
                assert(not ok and tostring(err):find("projection data is not prepared", 1, true), tostring(err))
            end
            local ok, err = pcall(prepare)
            assert(not ok and tostring(err):find("EditableMesh memory budget exceeded", 1, true), tostring(err))
        "#).exec().unwrap();
        assert_eq!(used(), base);
        limit(full);
        rt.lua.load("prepare()").exec().unwrap();
        let triangles = || transfer::cached(&mut world(&rt.lua).unwrap(), transfer).unwrap();
        let first = triangles();
        rt.lua.load(r#"
            prepare()
            draw()
            assert(count_red() == 16)
            sample()
            assert(count_red() == 64)
        "#).exec().unwrap();
        assert!(Arc::ptr_eq(&first, &triangles()));
        assert_eq!(used(), full);
        rt.lua.load(r#"
            transfer.UVMaxBound = Vector2.one * 2
            assert(not pcall(draw))
            prepare()
        "#).exec().unwrap();
        assert!(!Arc::ptr_eq(&first, &triangles()));
        assert_eq!(used(), full);
        rt.lua.load(r#"
            transfer.UVMaxBound = Vector2.zero
            local image = assert(game:GetService("AssetService"):CreateEditableImage({Size=Vector2.one}))
            image:Destroy()
            assert(not pcall(sample))
            assert(not pcall(prepare))
            transfer.UVMaxBound = Vector2.one
            prepare()
            remove()
        "#).exec().unwrap();
        sweep(&rt);
        assert_eq!(used(), base);
        assert!(world(&rt.lua).unwrap().editable_budget.projections.is_empty());
    }

    #[test]
    fn editable_wrap_fixed_in_edit_and_requires_a_datamodel() {
        for mode in [RunMode::Edit, RunMode::Run] {
            let rt = session(mode, Side::Server);
            wrap_setup(&rt);
            rt.lua.globals().set("editing", mode == RunMode::Edit).unwrap();
            rt.lua.load(r#"
                local m = assert(deformer:CreateEditableMeshAsync())
                assert(m.FixedSize)
                assert(not pcall(function() m:AddVertex(Vector3.one) end))
                m:SetPosition(m:GetVertices()[1], Vector3.one)
                local copy = game:GetService("AssetService"):CreateEditableMeshAsync(Content.fromObject(m))
                assert(copy.FixedSize)
                local ok = pcall(function() copy:AddVertex(Vector3.one) end)
                assert(ok == editing)
                body.Parent = nil
                local ok, err = pcall(function() deformer:CreateEditableMeshAsync() end)
                assert(not ok and tostring(err):find("child of the DataModel", 1, true), tostring(err))
            "#).exec().unwrap();
            sweep(&rt);
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 0);
        }
    }

    #[test]
    fn editable_fixed_guards_and_dictionary_options() {
        let rt = session(RunMode::Play, Side::Client);
        rt.lua.load(r#"
            local a = game:GetService("AssetService")
            local m = a:CreateEditableMesh({FixedSize = true})
            assert(not m.FixedSize)
            local v = m:AddVertex(Vector3.zero)
            local b = m:AddBone({Name="B", CFrame=CFrame.identity, Virtual=false})
            local c = Content.fromObject(m)
            local fixed = a:CreateEditableMeshAsync(c)
            assert(fixed.FixedSize and fixed:GetBoneName(b) == "B")
            fixed:SetPosition(v, Vector3.xAxis)
            assert(fixed:GetPosition(v) == Vector3.xAxis)
            local function fails(f, expected)
                local ok, msg = pcall(f)
                assert(not ok and tostring(msg):find(expected, 1, true), tostring(msg))
            end
            fails(function() fixed:AddBone({Name="C", CFrame=CFrame.identity, Virtual=false}) end, "fixed-size")
            fails(function() fixed:RemoveBone(b) end, "fixed-size")
            fails(function() fixed:AddVertex(Vector3.zero) end, "fixed-size")
            fails(function() fixed:Clear() end, "fixed-size")
            assert(#fixed:GetBones() == 1 and #fixed:GetVertices() == 1)
            local copy = a:CreateEditableMeshAsync(c,{FixedSize=false})
            copy:RemoveBone(b)
            assert(#copy:GetBones() == 0)
            fails(function() a:CreateEditableMesh({FixedSize=1}) end, "FixedSize Val should be a bool")
            fails(function() a:CreateEditableMeshAsync(c,{FixedSize="no"}) end, "FixedSize Val should be a bool")
            fails(function() a:CreateEditableImage({Size=1}) end, "Size Val should be a Vector2")
            local image = a:CreateEditableImage({Size=Vector2.new(1024.9, 1.2)})
            assert(image.Size == Vector2.new(1024, 1))
            fails(function() a:CreateEditableImageAsync(Content.fromObject(image), {Size=true}) end, "Size Val should be a Vector2")
            fails(function() a:CreateEditableImage({Size=Vector2.new(1,1025)}) end, "less than 1024")
            fails(function() a:CreateEditableImage({Size=Vector2.new(0/0,1)}) end, "positive")
        "#).exec().unwrap();
    }

    #[test]
    fn editable_studio_edit_and_server_modes() {
        for mode in [RunMode::Edit, RunMode::Run] {
            let rt = session(mode, Side::Server);
            rt.lua
                .globals()
                .set("editing", mode == RunMode::Edit)
                .unwrap();
            rt.lua
                .load(
                    r#"
                local a = game:GetService("AssetService")
                local m = a:CreateEditableMesh()
                local fixed = a:CreateEditableMeshAsync(Content.fromObject(m))
                assert(fixed.FixedSize)
                assert(pcall(function() fixed:AddVertex(Vector3.one) end) == editing)
                local function image(x) return a:CreateEditableImage({Size=Vector2.new(x,1)}) end
                assert(pcall(image, 2048) == editing and not pcall(image, 2049))
                local meshes = {}
                for i = 1,6 do meshes[i] = assert(a:CreateEditableMesh()) end
            "#,
                )
                .exec()
                .unwrap();
            assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 0);
        }
    }

    #[test]
    fn editable_budget_memory_status_and_physical_byte_boundaries() {
        assert_eq!(std::mem::size_of::<MemoryStatusEx>(), 64);
        assert_eq!(std::mem::offset_of!(MemoryStatusEx, total_physical), 8);
        let limit = |bytes| Rates::new(None, 0, physical_mib(bytes)).max;
        assert_eq!(limit(None), 25 << 20);
        assert_eq!(limit(Some((3073 << 20) - 1)), 25 << 20);
        assert_eq!(limit(Some(3073 << 20)), 50 << 20);
        assert_eq!(limit(Some(8 << 30)), 50 << 20);
    }

    #[test]
    fn editable_budget_signed_threshold_and_place_flags() {
        let flags = Flags::parse(br#"{
            "DFIntSimEditableMemoryBudgetThreshold": -1,
            "DFIntSimEditableMemoryBudgetThreshold_PlaceFilter": "2048;17",
            "DFIntSimEditableMemoryBudgetLow": 123,
            "DFIntSimEditableMemoryBudgetHigh": 456,
            "FIntDebugFakeTotalMemoryAvailableMB": 0,
            "FIntDebugFakeTotalMemoryAvailableMB_PlaceFilter": "2049;17"
        }"#).unwrap();
        let limit = |place, memory| Rates::new(Some(&flags), place, memory).max;
        assert_eq!(limit(0, 8192), 123);
        assert_eq!(limit(17, 2048), 123);
        assert_eq!(limit(17, 2049), 456);
        assert_eq!(android_memory_override(None, 17), None);
        assert_eq!(android_memory_override(Some(&flags), 0), None);
        assert_eq!(android_memory_override(Some(&flags), 17), Some(2049));
        let large = Flags::parse(br#"{
            "DFIntSimEditableMemoryBudgetThreshold": 4294967296,
            "FIntDebugFakeTotalMemoryAvailableMB": 4294967297
        }"#).unwrap();
        assert_eq!(Rates::new(Some(&large), 0, 8192).max, 25 << 20);
        assert_eq!(android_memory_override(Some(&large), 0), None);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn editable_budget_physical_pages_and_failures() {
        assert_eq!(physical_page_bytes(1 << 21, 4096), Some(8 << 30));
        assert_eq!(physical_page_bytes(1 << 19, 16384), Some(8 << 30));
        assert_eq!(physical_page_bytes(-1, 4096), None);
        assert_eq!(physical_page_bytes(1 << 21, -1), None);
        assert_eq!(physical_page_bytes(0, 4096), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(physical_page_bytes(libc::c_long::MAX, 4096), None);
    }

    #[test]
    fn editable_budget_threshold_rollouts_and_quads() {
        let low = Rates::new(None, 0, 3072);
        let high = Rates::new(None, 0, 3073);
        assert_eq!((low.max, high.max), (25 << 20, 50 << 20));
        assert_eq!((low.resizable, low.triangle), (10 << 20, 1024));
        let flags = Flags::parse(br#"{"FFlagEditableMeshFixedSizeTriangleCost":true,"FFlagSimEditableMeshQuads14":true,"DFIntSimEditableMemoryBudgetHigh":42}"#).unwrap();
        let revised = Rates::new(Some(&flags), 0, 3073);
        assert_eq!(
            (revised.max, revised.resizable, revised.triangle),
            (42, 10480000, 524)
        );
        let mut m = Mesh::default();
        let vertices = [Vec3::ZERO, Vec3::X, Vec3::ONE, Vec3::Y].map(|p| m.add_vertex(p));
        m.add_face(&vertices).unwrap();
        m.add_face(&vertices[..3]).unwrap();
        assert_eq!(low.mesh_cost(&m, true), 1024);
        assert_eq!(revised.mesh_cost(&m, true), 3 * 524);
    }

    #[test]
    fn editable_budget_shared_between_types_isolated_between_worlds() {
        let rt = session(RunMode::Play, Side::Client);
        rt.lua.load(r#"
            local a = game:GetService("AssetService")
            local meshes = {}
            for i=1,5 do meshes[i] = assert(a:CreateEditableMesh()) end
            local m = meshes[1]
            m:AddTriangle(m:AddVertex(Vector3.zero), m:AddVertex(Vector3.xAxis), m:AddVertex(Vector3.yAxis))
            assert(a:CreateEditableImage({Size=Vector2.one}) == nil)
            assert(a:CreateEditableMeshAsync(Content.fromObject(m)) == nil)
            assert(a:CreateEditableMesh() == nil)
            meshes[5]:Destroy()
            meshes[5]:Destroy()
            local fixed = assert(a:CreateEditableMeshAsync(Content.fromObject(m)))
            assert(a:CreateEditableMesh() == nil)
            fixed:Destroy()
            local image = assert(a:CreateEditableImage({Size=Vector2.one}))
            assert(a:CreateEditableMesh() == nil)
            image:Destroy()
            assert(a:CreateEditableMesh())
        "#).exec().unwrap();
        assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 50 << 20);
        let peer = session(RunMode::Play, Side::Client);
        peer.lua
            .load(r#"assert(game:GetService("AssetService"):CreateEditableMesh())"#)
            .exec()
            .unwrap();
        assert_eq!(world(&peer.lua).unwrap().editable_budget.used, 10 << 20);
        sweep(&rt);
        assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 0);
    }

    #[test]
    fn editable_collection_preserves_content_and_reclaims_orphans() {
        let rt = session(RunMode::Play, Side::Client);
        rt.lua
            .load(
                r#"
            local a = game:GetService("AssetService")
            local image = a:CreateEditableImage({Size=Vector2.new(2,2)})
            held = Content.fromObject(image)
            local copy = a:CreateEditableImageAsync(held)
            copy:WritePixelsBuffer(Vector2.zero,Vector2.one,buffer.fromstring("abcd"))
            assert(buffer.readu32(image:ReadPixelsBuffer(Vector2.zero,Vector2.one),0) == 0)
            label = Instance.new("ImageLabel")
            label.ImageContent = Content.fromObject(copy)
        "#,
            )
            .exec()
            .unwrap();
        sweep(&rt);
        assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 32);
        rt.lua
            .load(
                r#"
            assert(held.Object.Size == Vector2.new(2,2))
            assert(label.ImageContent.Object.Size == Vector2.new(2,2))
            held = nil
            cloned = label:Clone()
            label.Image = ""
        "#,
            )
            .exec()
            .unwrap();
        sweep(&rt);
        assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 16);
        rt.lua
            .load(r#"cloned.ImageContent = Content.none"#)
            .exec()
            .unwrap();
        sweep(&rt);
        assert_eq!(world(&rt.lua).unwrap().editable_budget.used, 0);
    }
}
