use rbx_dom_weak::types::{Attributes, BinaryString, Ref, Variant};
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

/// Attributes with a value type the reader doesn't know stay as bytes. The
/// Lighting of an older place has its style worked out on opening, and that
/// is noted in an attribute: it must not take the place of those bytes.
#[test]
fn lighting_attributes_that_cannot_be_read_are_saved_as_they_were() {
    // One attribute "Mine" of the type 0x7f.
    let bytes = BinaryString::from(b"\x01\0\0\0\x04\0\0\0Mine\x7f\x01\x02\x03".to_vec());
    let lighting = |attributes: Variant| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Lighting").with_property("Attributes", attributes),
        );
        dom
    };
    let dom = lighting(bytes.clone().into());
    let mut file = Vec::new();
    doc::binary_to_writer(&mut file, &dom, dom.root().children()).unwrap();
    let doc = Document::from_place_bytes(&file, "Test".into()).unwrap();
    let back = Document::decode(&doc.encode_all(false).unwrap()).unwrap();
    let kept = value(&back, root_child(&back, "Lighting"), "Attributes");
    assert_eq!(kept, Some(Variant::BinaryString(bytes)));

    // Those that can be read are kept beside the note.
    let mut attributes = Attributes::new();
    attributes.insert("Mine".into(), Variant::Bool(true));
    let doc = Document::from_template_dom(lighting(attributes.into()), "Test".into());
    let Some(Variant::Attributes(kept)) =
        value(&doc.dom, root_child(&doc.dom, "Lighting"), "Attributes")
    else {
        panic!("Lighting has attributes")
    };
    assert_eq!(
        (kept.get("Mine"), kept.len()),
        (Some(&Variant::Bool(true)), 2)
    );
}
