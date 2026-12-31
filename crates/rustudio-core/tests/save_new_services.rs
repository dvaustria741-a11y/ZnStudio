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

/// An INST chunk says whether its class is a service: Studio makes a marked
/// one with GetService, and can't make a service any other way. Services
/// newer than the reflection database are marked too.
#[test]
fn a_service_the_database_does_not_know_is_saved_as_one() {
    let mut doc = Document::new_place();
    let root = doc.dom.root_ref();
    for class in ["CloudClientService", "NotYetKnownService"] {
        doc.dom.insert(
            root,
            InstanceBuilder::new(class).with_property("Limit", 5i32),
        );
    }
    let workspace = doc.workspace().unwrap();
    doc.dom
        .insert(workspace, InstanceBuilder::new("NotYetKnownPart"));

    let marks: std::collections::HashMap<_, _> = chunks(&doc.encode_all(false).unwrap())
        .into_iter()
        .filter(|(name, _)| name == "INST")
        .map(|(_, data)| {
            let end = 8 + data[4] as usize;
            (String::from_utf8(data[8..end].to_vec()).unwrap(), data[end])
        })
        .collect();
    for (class, mark) in [
        ("Workspace", 1),
        ("CloudClientService", 1),
        ("NotYetKnownService", 1),
        ("NotYetKnownPart", 0),
    ] {
        assert_eq!(marks.get(class), Some(&mark), "{class}");
    }
    // In a model there is no telling, and it holds no services.
    let mut model = WeakDom::new(InstanceBuilder::new("DataModel"));
    let part = model.insert(model.root_ref(), InstanceBuilder::new("NotYetKnownPart"));
    let mut file = Vec::new();
    doc::binary_to_writer(&mut file, &model, &[part]).unwrap();
    let (_, data) = chunks(&file)
        .into_iter()
        .find(|(name, _)| name == "INST")
        .unwrap();
    assert_eq!(data[8 + data[4] as usize], 0);
}
