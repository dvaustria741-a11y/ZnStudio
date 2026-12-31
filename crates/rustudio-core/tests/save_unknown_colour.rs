use rbx_dom_weak::types::{Color3uint8, Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rustudio_core::doc::{self, Document};

fn root_child(dom: &WeakDom, class: &str) -> Ref {
    let found = dom
        .root()
        .children()
        .iter()
        .find(|r| dom.get_by_ref(**r).unwrap().class == class);
    *found.unwrap_or_else(|| panic!("a {class}"))
}

fn value(dom: &WeakDom, r: Ref, name: &str) -> Option<Variant> {
    dom.get_by_ref(r)
        .unwrap()
        .properties
        .get(&ustr(name))
        .cloned()
}

/// A property the reflection database doesn't know, whose values are three
/// bytes of colour (value type 0x1a, as `Part.Color3uint8` has): the place
/// opens, and the colour is saved.
#[test]
fn an_unknown_byte_colour_opens_and_is_saved() {
    let colour = Variant::Color3uint8(Color3uint8::new(10, 20, 30));
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let folder = InstanceBuilder::new("Folder").with_property("NotYetKnownColor", colour.clone());
    let folder = dom.insert(dom.root_ref(), folder);
    let mut file = Vec::new();
    doc::binary_to_writer(&mut file, &dom, &[folder]).unwrap();

    let doc = Document::from_place_bytes(&file, "Test".into()).expect("the file opens");
    for xml in [false, true] {
        let back = Document::decode(&doc.encode_all(xml).unwrap()).unwrap();
        let folder = root_child(&back, "Folder");
        assert_eq!(
            value(&back, folder, "NotYetKnownColor"),
            Some(colour.clone()),
            "xml: {xml}"
        );
    }
}
