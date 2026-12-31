use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rustudio_core::doc::Document;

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

/// A Content can be an instance of the place (`Content.fromObject`). A binary
/// file has it; the form Roblox gives it in XML isn't known, so there it is
/// saved empty and Output says where, instead of a panic that loses the save.
#[test]
fn a_content_made_of_an_object_does_not_stop_an_xml_save() {
    use rbx_dom_weak::types::Content;
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let gui = dom.insert(dom.root_ref(), InstanceBuilder::new("StarterGui"));
    let target = dom.insert(gui, InstanceBuilder::new("Folder").with_name("Target"));
    let label = InstanceBuilder::new("ImageLabel").with_name("Picture");
    let label = dom.insert(
        gui,
        label.with_property("ImageContent", Content::from_referent(target)),
    );
    let uri = InstanceBuilder::new("ImageLabel").with_name("Other");
    dom.insert(
        gui,
        uri.with_property("ImageContent", Content::from_uri("rbxassetid://5")),
    );
    let doc = Document::from_template_dom(dom, "Test".into());

    let xml = doc.encode_all(true).unwrap();
    let said: Vec<_> = rustudio_core::studio_content::take_messages();
    let said: Vec<_> = said
        .iter()
        .filter(|(_, text)| text.contains("StarterGui.Picture.ImageContent"))
        .collect();
    assert_eq!(said.len(), 1, "one line in Output");
    assert!(!said[0].1.contains("Other"));

    let contents = |file: &[u8]| {
        let back = Document::decode(file).unwrap();
        let gui = root_child(&back, "StarterGui");
        let kids = back.get_by_ref(gui).unwrap().children().to_vec();
        assert_eq!(kids.len(), 3);
        [1, 2].map(|i| match value(&back, kids[i], "ImageContent") {
            Some(Variant::Content(c)) => (
                c.as_object() == Some(kids[0]),
                c.as_uri().map(str::to_string),
            ),
            other => panic!("{other:?}"),
        })
    };
    let other = (false, Some("rbxassetid://5".to_string()));
    assert_eq!(contents(&xml), [(false, None), other.clone()]);
    assert_eq!(
        contents(&doc.encode_all(false).unwrap()),
        [(true, None), other],
        "the binary file has it"
    );
    let kept = value(&doc.dom, label, "ImageContent");
    assert_eq!(
        kept,
        Some(Variant::Content(Content::from_referent(target))),
        "the open place too"
    );
}

/// Whatever the element is called, a file with an object in a Content opens.
#[test]
fn an_xml_place_with_an_object_in_a_content_opens() {
    let xml = br#"<roblox version="4">
        <Item class="ImageLabel" referent="A"><Properties>
            <string name="Name">Picture</string>
            <Content name="ImageContent"><Ref>B</Ref></Content>
            <float name="ImageTransparency">0.5</float>
        </Properties></Item>
        <Item class="Folder" referent="B"><Properties><string name="Name">Target</string></Properties></Item>
    </roblox>"#;
    let dom = Document::decode(xml).unwrap();
    assert_eq!(dom.root().children().len(), 2);
    let label = root_child(&dom, "ImageLabel");
    assert_eq!(
        value(&dom, label, "ImageTransparency"),
        Some(Variant::Float32(0.5))
    );
    assert_eq!(
        value(&dom, label, "ImageContent"),
        Some(Variant::Content(rbx_dom_weak::types::Content::none()))
    );
}
