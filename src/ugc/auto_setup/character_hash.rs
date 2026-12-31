//! Run the installed Studio character serializer on an isolated snapshot.
//! Only the utility module is required. No plug-in entry scripts are started.
use super::{named, Document, Ref, WeakDom};
use rustudio_core::core_scripts;
use rustudio_engine::runtime::{inst_value, security, RunMode, Runtime, World};

pub(super) fn compute(dom: &WeakDom, root: Ref) -> Result<String, String> {
    let path = core_scripts::builtin_plugins_dir()
        .ok_or("Studio built-ins unavailable")?
        .join("AvatarCompatibilityPreviewer.rbxm");
    let patch = core_scripts::read(&path)?;
    let mut doc = Document::new_place();
    let model = dom.clone_multiple_into_external(&[root], &mut doc.dom)[0];
    doc.dom.transfer_within(model, doc.default_parent());
    let (modules, refs) = patch
        .dom
        .clone_multiple_into_external_mapped(patch.dom.root().children(), &mut doc.dom);
    let plugin = modules
        .into_iter()
        .find(|r| {
            doc.dom
                .get_by_ref(*r)
                .is_some_and(|i| i.name == "AvatarCompatibilityPreviewer")
        })
        .ok_or("Missing AvatarCompatibilityPreviewer")?;
    let mut module = plugin;
    for name in ["Src", "Util", "CharacterHashUtils"] {
        module =
            named(&doc.dom, module, name).ok_or_else(|| format!("Missing Studio module {name}"))?;
    }
    let mut world = World::new(doc, RunMode::Edit);
    let mods = std::sync::Arc::make_mut(&mut world.core_scripts.modules);
    for (r, code) in patch.bytecode {
        if let Some(id) = refs.get(&r) {
            mods.insert(*id, code.into());
        }
    }
    let rt = Runtime::new()?;
    rt.enter(world);
    struct LeaveGuard<'a>(&'a Runtime);
    impl Drop for LeaveGuard<'_> {
        fn drop(&mut self) {
            self.0.leave();
        }
    }
    let _leave = LeaveGuard(&rt);
    let run = || -> mlua::Result<String> {
        rt.bind_globals()?;
        rt.lua
            .load(
                r#"
            local module, model = ...
            local utils = require(module)
            local context = utils.computeHashSerializeContext({model}, {
                ignoreUniformScaleChanges=false, ignoreAccessories=true,
            })
            return utils.hashCharacter(model, context)
        "#,
            )
            .call((inst_value(&rt.lua, module)?, inst_value(&rt.lua, model)?))
    };
    let result = security::with_main_identity(&rt.lua, security::BUILTIN_PLUGIN, run)
        .map_err(|e| e.to_string());
    drop(_leave);
    let hash = result?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Studio returned an invalid character hash.".into());
    }
    Ok(hash)
}

#[test]
#[ignore = "requires the Studio AvatarCompatibilityPreviewer built-in"]
fn installed_hash() {
    use super::{ustr, ContentId, InstanceBuilder, Variant};
    let (mut doc, model, mesh) = super::tests::source();
    let hash = compute(&doc.dom, model).unwrap();
    assert_eq!(
        hash,
        "75def0d673feb74e7bb0d7dbd9b03d33826bd436c9a7c5bcd43a93ec7d1f152c"
    );
    doc.dom.insert(
        model,
        InstanceBuilder::new("Accessory")
            .with_child(InstanceBuilder::new("MeshPart").with_name("Handle")),
    );
    assert_eq!(compute(&doc.dom, model).unwrap(), hash);
    doc.dom.get_by_ref_mut(mesh).unwrap().properties.insert(
        ustr("MeshId"),
        Variant::ContentId(ContentId::from("rbxassetid://9876")),
    );
    assert_ne!(compute(&doc.dom, model).unwrap(), hash);
}
