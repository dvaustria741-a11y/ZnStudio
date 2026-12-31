use rbx_dom_weak::types::{Enum, Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rustudio_core::doc::{self, Document};

fn value(dom: &WeakDom, r: Ref, name: &str) -> Option<Variant> {
    dom.get_by_ref(r)
        .unwrap()
        .properties
        .get(&ustr(name))
        .cloned()
}

/// A binary file has a property for every instance of a class or for none:
/// the instances without it get the value the editor shows for them. Before,
/// a new Decal beside one of Studio's got ResampleMode 4294967295, an item
/// the enum doesn't have.
#[test]
fn a_binary_save_gives_an_instance_the_value_the_editor_shows_for_it() {
    let number = |n: u32| Variant::Enum(Enum::from_u32(n));
    for (class, name, set, expected) in [
        // Newer than the reflection database (API dump, Studio 0.750). The
        // enum's first item is an estimate of the default: Default, or the
        // inherited one.
        ("Decal", "ResampleMode", number(1), number(0)),
        ("ScreenGui", "InputSinkEnabled", number(1), number(0)),
        ("ParticleEmitter2D", "EmissionMode", number(1), number(0)),
        // Measured in Studio (`doc::constructor_default`).
        (
            "SurfaceAppearance",
            "SurfaceSlot",
            Variant::Int32(4),
            Variant::Int32(-1),
        ),
        ("AdGui", "Face", number(1), number(5)),
        (
            "AdGui",
            "ResetOnSpawn",
            Variant::Bool(false),
            Variant::Bool(true),
        ),
        (
            "AudioDeviceInput",
            "Active",
            Variant::Bool(true),
            Variant::Bool(false),
        ),
    ] {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let roots = [
            dom.insert(
                root,
                InstanceBuilder::new(class).with_property(name, set.clone()),
            ),
            dom.insert(root, InstanceBuilder::new(class)),
        ];
        let mut file = Vec::new();
        doc::binary_to_writer(&mut file, &dom, &roots).unwrap();
        let back = Document::decode(&file).unwrap();
        let values: Vec<_> = back
            .root()
            .children()
            .iter()
            .map(|r| value(&back, *r, name))
            .collect();
        assert_eq!(values, [Some(set), Some(expected)], "{class}.{name}");
    }
}
