use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::doc::Document;

/// Audio objects that point at another instance.
const REFERENCES: &[(&str, &str)] = &[
    ("AudioDeviceInput", "Player"),
    ("AudioDeviceOutput", "Player"),
    ("AudioEmitter", "PositionInstance"),
    ("AudioListener", "PositionInstance"),
    ("AudioWindSynthesizer", "PositionInstance"),
    ("CompressorSoundEffect", "SideChain"),
    ("Sound", "SoundGroup"),
    ("Wire", "SourceInstance"),
    ("Wire", "TargetInstance"),
];

/// What each of them points at, by name: each has a target of its own.
fn targets(d: &Document) -> Vec<String> {
    let named = |name: &str| d.dom.descendants().find(|i| i.name == name).map(|i| i.referent());
    let target = |class: &str, property: &str| -> Option<Ref> {
        match d.prop(named(&format!("{class}.{property}"))?, property)? {
            Variant::Ref(r) => Some(r),
            _ => None,
        }
    };
    REFERENCES
        .iter()
        .map(|(c, p)| target(c, p).and_then(|r| d.dom.get_by_ref(r)).map_or("nothing".into(), |i| i.name.clone()))
        .collect()
}

/// They are read from both formats and written back to both, whether the
/// target comes before or after them in the file.
#[test]
fn audio_references_survive_loading_and_saving() {
    let mut items = String::new();
    for (i, (class, property)) in REFERENCES.iter().enumerate() {
        let target = match *property {
            "Player" => "Player",
            "SoundGroup" => "SoundGroup",
            _ => "Part",
        };
        let user = format!(
            r#"<Item class="{class}" referent="U{i}"><Properties><string name="Name">{class}.{property}</string><Ref name="{property}">T{i}</Ref></Properties></Item>"#
        );
        let target =
            format!(r#"<Item class="{target}" referent="T{i}"><Properties><string name="Name">target {i}</string></Properties></Item>"#);
        items += &if i % 2 == 0 { user + &target } else { target + &user };
    }
    let xml = format!(
        r#"<roblox version="4"><Item class="Workspace" referent="W"><Properties><string name="Name">Workspace</string></Properties>{items}</Item></roblox>"#
    );
    let dir = std::env::temp_dir().join(format!("rustudio-audio-references-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let expected: Vec<String> = (0..REFERENCES.len()).map(|i| format!("target {i}")).collect();
    let mut file = dir.join("0.rbxlx");
    std::fs::write(&file, xml).unwrap();
    // xml -> binary -> binary -> xml -> xml
    for (step, format) in ["rbxl", "rbxl", "rbxlx", "rbxlx"].iter().enumerate() {
        let mut d = Document::open(&file).unwrap();
        assert_eq!(targets(&d), expected, "read from {}", file.display());
        file = dir.join(format!("{}.{format}", step + 1));
        d.save_to(&file).unwrap();
    }
    assert_eq!(targets(&Document::open(&file).unwrap()), expected);
    std::fs::remove_dir_all(dir).unwrap();
}
