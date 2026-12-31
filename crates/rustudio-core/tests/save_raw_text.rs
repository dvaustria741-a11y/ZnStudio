use rbx_dom_weak::types::{ContentId, Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rustudio_core::doc::{self, Document};

/// The chunks of a binary file: 4 bytes of name, the compressed and plain
/// lengths, 4 bytes of zero, the data (LZ4, or plain at compressed length 0).
fn chunks(file: &[u8]) -> Vec<(String, Vec<u8>)> {
    let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let (mut at, mut all) = (32, Vec::new());
    while at < file.len() {
        let (packed, len) = (word(at + 4), word(at + 8));
        let end = at + 16 + if packed == 0 { len } else { packed };
        let data = &file[at + 16..end];
        let data = if packed == 0 {
            data.to_vec()
        } else {
            lz4_flex::block::decompress(data, len).unwrap()
        };
        all.push((
            String::from_utf8_lossy(&file[at..at + 4]).into_owned(),
            data,
        ));
        at = end;
    }
    all
}

fn text(bytes: &[u8]) -> Vec<u8> {
    [&(bytes.len() as u32).to_le_bytes()[..], bytes].concat()
}

fn root_child(dom: &WeakDom, class: &str) -> Ref {
    let found = dom
        .root()
        .children()
        .iter()
        .find(|r| dom.get_by_ref(**r).unwrap().class == class);
    *found.unwrap_or_else(|| panic!("a {class}"))
}

/// Roblox's strings are bytes, not always UTF-8 (packed data in a
/// StringValue, a script in another encoding). They are saved as they were,
/// also after an edit elsewhere, a copy and an undo.
#[test]
fn text_that_is_not_utf8_is_saved_byte_for_byte() {
    // Lone and cut-off bytes, and the characters that stand for such bytes in
    // the editor (U+10FE80 to U+10FEFF) themselves.
    let raw = b"\xff\x00caf\xe9 \xe2\x82|\xf4\x8f\xba\x80|\xf0\x9f\x98\x80 ok\x80";
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let stand_in = "N".repeat(raw.len());
    for (class, property, value) in [
        ("StringValue", "Value", Variant::String(stand_in.clone())),
        ("Script", "Source", Variant::String(stand_in.clone())),
        ("Sound", "SoundId", ContentId::from(stand_in.clone()).into()),
    ] {
        let instance = InstanceBuilder::new(class).with_name(&stand_in);
        dom.insert(dom.root_ref(), instance.with_property(property, value));
    }
    // (Not compressed, to put the bytes where the texts are.)
    let plain = doc::binary_serializer().compression_type(rbx_binary::CompressionType::None);
    let mut file = Vec::new();
    plain
        .serialize(&mut file, &dom, dom.root().children())
        .unwrap();
    while let Some(at) = file
        .windows(raw.len())
        .position(|w| w.iter().all(|b| *b == b'N'))
    {
        file[at..at + raw.len()].copy_from_slice(raw);
    }
    let mut doc = Document::from_place_bytes(&file, "Test".into()).expect("the file opens");
    let string = root_child(&doc.dom, "StringValue");
    assert!(doc
        .dom
        .get_by_ref(string)
        .unwrap()
        .name
        .ends_with("|\u{1f600} ok\u{10fe80}"));
    doc.duplicate(&[string]);
    doc.undo();
    doc.redo();

    let saved = chunks(&doc.encode_all(false).unwrap());
    let times = |property: &str, bytes: &[u8]| -> usize {
        let start = text(property.as_bytes());
        let whole = text(bytes);
        let columns = saved
            .iter()
            .filter(|(name, data)| name == "PROP" && data[4..].starts_with(&start));
        columns
            .map(|(_, data)| data.windows(whole.len()).filter(|w| *w == whole).count())
            .sum()
    };
    assert_eq!(times("Value", raw), 2, "the StringValue and its copy");
    assert_eq!(times("Name", raw), 4);
    assert_eq!((times("Source", raw), times("AudioContent", raw)), (1, 1));
}
