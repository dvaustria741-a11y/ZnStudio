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

fn open(bytes: &[u8]) -> Document {
    Document::from_place_bytes(bytes, "Test".into()).expect("the file opens")
}

/// What a file says about itself (the META chunk, `<Meta>` in XML) is kept in
/// both formats. Studio's own files say ExplicitAutoJoints there.
#[test]
fn the_metadata_of_a_file_is_saved() {
    let meta = [
        &1u32.to_le_bytes()[..],
        &text(b"ExplicitAutoJoints"),
        &text(b"true"),
    ]
    .concat();
    let folder = InstanceBuilder::new("Folder");
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let folder = dom.insert(dom.root_ref(), folder);
    let mut plain = Vec::new();
    doc::binary_to_writer(&mut plain, &dom, &[folder]).unwrap();
    // The chunk comes first, after the 32 bytes of the header.
    let chunk = [
        &b"META"[..],
        &[0; 4],
        &(meta.len() as u32).to_le_bytes(),
        &[0; 4],
        &meta,
    ]
    .concat();
    let binary = [&plain[..32], &chunk, &plain[32..]].concat();
    let xml = br#"<roblox version="4">
        <Meta name="ExplicitAutoJoints">true</Meta>
        <Item class="Folder" referent="A"><Properties><string name="Name">F</string></Properties></Item>
    </roblox>"#;
    for (from, file) in [("binary", &binary[..]), ("XML", &xml[..])] {
        let doc = open(file);
        let saved = chunks(&doc.encode_all(false).unwrap());
        assert_eq!(saved[0], ("META".to_string(), meta.clone()), "from {from}");
        let saved = String::from_utf8(doc.encode_all(true).unwrap()).unwrap();
        assert!(
            saved.contains(r#"<Meta name="ExplicitAutoJoints">true</Meta>"#),
            "from {from}"
        );
        // Publishing takes this path.
        let mut published = Vec::new();
        doc.save_snapshot_async()
            .encode_binary(&mut published)
            .unwrap();
        assert_eq!(chunks(&published)[0].0, "META", "from {from}");
    }
    // A file without any gets none.
    let saved = chunks(&open(&plain).encode_all(false).unwrap());
    assert!(saved.iter().all(|(name, _)| name != "META"));
}
