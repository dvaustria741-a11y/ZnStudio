use rbx_dom_weak::types::{Ref, SharedString, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use rustudio_core::doc::{self, Document};

fn value(dom: &WeakDom, r: Ref, name: &str) -> Option<Variant> {
    dom.get_by_ref(r)
        .unwrap()
        .properties
        .get(&ustr(name))
        .cloned()
}

/// XML has no way to hold most control characters: Studio writes them as
/// `&#1;`, which a strict parser refuses, and so does the raw byte. A place
/// that has one in a text opens again with the text whole.
#[test]
fn control_characters_in_an_xml_place_are_kept() {
    // (The last one is written as CDATA, for the space at its end.)
    let texts = [
        "one\r\ntwo",
        "a\u{1}b\0c\u{1b}[0m\u{fffe}\u{ffff}&#1;<",
        "\u{2}",
        "print(\"\u{1}\")\r\n\t\u{8} ",
    ];
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    for text in texts {
        dom.insert(
            root,
            InstanceBuilder::new("StringValue")
                .with_name(text)
                .with_property("Value", text),
        );
    }
    let roots = dom.root().children().to_vec();
    let mut file = Vec::new();
    doc::xml_to_writer(&dom, &roots, &mut file).unwrap();
    let written = String::from_utf8_lossy(&file);
    assert!(written.contains("a&#1;b&#0;c&#27;[0m") && written.contains("one&#13;\ntwo"));

    let back = Document::decode(&file).expect("rustudio opens what it saved");
    assert_eq!(back.root().children().len(), texts.len());
    for (r, text) in back.root().children().iter().zip(texts) {
        assert_eq!(back.get_by_ref(*r).unwrap().name, text);
        assert_eq!(
            value(&back, *r, "Value"),
            Some(Variant::String(text.into()))
        );
    }
}

/// A file whose lines end in CRLF (a git checkout on Windows) has them inside
/// its wrapped base64 too, where they are only layout. In a text they are part
/// of the value.
#[test]
fn a_carriage_return_in_base64_is_layout() {
    // "Hello, world" and "shared bytes", each on two lines.
    let xml = r#"<roblox version="4">
  <Item class="MeshPart" referent="A">
    <Properties>
      <string name="Name">Mesh</string>
      <BinaryString name="PhysicsData"><![CDATA[SGVsbG8s
IHdvcmxk]]></BinaryString>
      <SharedString name="PhysicalConfigData">a2V5</SharedString>
    </Properties>
  </Item>
  <Item class="Script" referent="B">
    <Properties>
      <string name="Name">Script</string>
      <ProtectedString name="Source"><![CDATA[print(1)
print(2)
]]></ProtectedString>
    </Properties>
  </Item>
  <SharedStrings>
    <SharedString md5="a2V5"><![CDATA[c2hhcmVk
IGJ5dGVz]]></SharedString>
  </SharedStrings>
</roblox>"#;
    let dom = Document::decode(xml.replace('\n', "\r\n").as_bytes()).expect("the file opens");
    let [mesh, script] = dom.root().children() else {
        panic!("two instances")
    };
    assert_eq!(
        value(&dom, *mesh, "PhysicsData"),
        Some(Variant::BinaryString(b"Hello, world".to_vec().into()))
    );
    assert_eq!(
        value(&dom, *mesh, "PhysicalConfigData"),
        Some(Variant::SharedString(SharedString::new(
            b"shared bytes".to_vec()
        )))
    );
    assert_eq!(
        value(&dom, *script, "Source"),
        Some(Variant::String("print(1)\r\nprint(2)\r\n".into()))
    );
}
