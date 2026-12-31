//! The folders and what is known about them, presets and the marker, with
//! effects written for these tests. No GPU.

use super::*;

const COMMON: &str = "texture BackTex : COLOR; sampler Back { Texture = BackTex; };
void VS(uint id : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD)
{ uv = float2(id == 2 ? 2 : 0, id == 1 ? 2 : 0); pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1); }\n";

fn effect(name: &str, by: &str) -> String {
    format!(
        "#include \"Common.fxh\"\n#ifndef HOW\n#define HOW 1\n#endif\nuniform float By = 1.0;
        float4 PS(float4 p : SV_Position, float2 uv : TEXCOORD) : SV_Target {{ return tex2D(Back, uv) * By * {by}; }}
        technique {name} {{ pass {{ VertexShader = VS; PixelShader = PS; }} }}\n"
    )
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("rustudio-effects-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = Folder(std::fs::canonicalize(&dir).unwrap());
        f.write("Common.fxh", COMMON);
        f
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The worker's thread, by hand.
fn lister(f: &Folder, preset: &str) -> Lister {
    Lister {
        ctx: egui::Context::default(),
        news: Arc::default(),
        folders: vec![f.0.clone()],
        preset: Arc::new(Preset::parse(preset)),
        all: true,
        catalog: Catalog::default(),
        watcher: None,
        events: std::sync::mpsc::channel().0,
    }
}

fn get<'a>(l: &'a Lister, file: &str) -> &'a Arc<EffectInfo> {
    l.catalog.effect(file).unwrap()
}

#[test]
fn only_what_a_change_concerns_is_compiled_again() {
    let f = Folder::new("change");
    f.write("Own.fxh", "#define OWN 1\n");
    f.write("A.fx", &effect("A", "1"));
    f.write("B.fx", &format!("#include \"Own.fxh\"\n{}", effect("B", "OWN")));
    let mut l = lister(&f, "");
    l.rescan();
    let (a, b) = (get(&l, "A.fx").clone(), get(&l, "B.fx").clone());
    assert_eq!((a.errors(), b.errors()), (0, 0), "{:?} {:?}", a.diagnostics, b.diagnostics);
    f.write("Own.fxh", "#define OWN 2\n");
    l.rescan();
    assert!(Arc::ptr_eq(&a, get(&l, "A.fx")));
    assert_ne!(b.content, get(&l, "B.fx").content);
    // A definition of one effect concerns that one.
    l.preset = Arc::new(Preset::parse("[A.fx]\nPreprocessorDefinitions=HOW=5\n"));
    let b = get(&l, "B.fx").clone();
    l.compile(l.catalog.library.clone().unwrap());
    assert!(get(&l, "A.fx").definitions.contains(&("HOW".into(), "5".into())));
    assert!(Arc::ptr_eq(&b, get(&l, "B.fx")));
}

#[test]
fn a_bad_edit_keeps_the_last_good_version() {
    let f = Folder::new("bad");
    f.write("A.fx", &effect("A", "1"));
    let mut l = lister(&f, "Techniques=A@A.fx");
    l.rescan();
    let good = get(&l, "A.fx").content;
    f.write("A.fx", "float4 broken(");
    l.rescan();
    let now = get(&l, "A.fx");
    assert!(now.is_old && now.errors() > 0 && now.effect.is_some());
    assert_eq!(now.content, good, "nothing to rebuild");
    // What is compiled for the view now, say for a new size, is the old text.
    let library = l.catalog.library.clone().unwrap();
    let id = library.effects().next().unwrap();
    assert!(fx::compile(&library, id, &reshade::options(&library, &l.preset, id, [64, 64])).effect.is_some());
    f.write("A.fx", &effect("A", "2"));
    l.rescan();
    let now = get(&l, "A.fx");
    assert!(!now.is_old && now.errors() == 0 && now.content != good);
}

#[test]
fn techniques_keep_their_order_and_absent_ones_their_place() {
    let f = Folder::new("rows");
    f.write("A.fx", &effect("A", "1"));
    f.write("B.fx", &effect("B", "1"));
    let mut l = lister(&f, "");
    l.rescan();
    let preset = "Techniques=Gone@Gone.fx,B@B.fx\nTechniqueSorting=Gone@Gone.fx,B@B.fx,A@A.fx\n";
    let mut e = Effects::default();
    (e.catalog, e.preset) = (l.catalog.clone(), Arc::new(Preset::parse(preset)));
    let names = |e: &Effects| e.rows().iter().map(|r| (r.name.clone(), r.on)).collect::<Vec<_>>();
    assert_eq!(names(&e), [("B".to_owned(), true), ("A".to_owned(), false)]);
    let mut rows = e.rows();
    rows.swap(0, 1);
    rows[0].on = true;
    e.set_rows(&rows);
    assert_eq!(names(&e), [("A".to_owned(), true), ("B".to_owned(), true)]);
    assert!(e.preset().is_enabled("Gone", "Gone.fx"));
}

#[test]
fn a_marker_is_found_only_when_its_rustudio_is_gone() {
    let f = Folder::new("marker");
    let path = f.0.join(MARKER_FILE);
    assert_eq!(Marker::left_behind(&path), None);
    let m = Marker::leave(path.clone(), vec!["Slow@Slow.fx".into()]).unwrap();
    // Another rustudio starts meanwhile.
    assert_eq!(Marker::left_behind(&path), None);
    assert!(Marker::leave(path.clone(), vec!["Other@O.fx".into()]).is_none());
    // Done in good order.
    drop(m);
    assert!(!path.exists());
    // Gone down with the GPU.
    Marker::leave(path.clone(), vec!["Slow@Slow.fx".into(), "B@B.fx".into()]).unwrap().stay();
    assert_eq!(Marker::left_behind(&path), Some(vec!["Slow@Slow.fx".to_owned(), "B@B.fx".to_owned()]));
    assert!(!path.exists());
}

#[test]
fn the_worker_notices_a_saved_file_and_ends_when_dropped() {
    let f = Folder::new("watch");
    f.write("A.fx", &effect("A", "1"));
    let w = Worker::new(egui::Context::default(), vec![f.0.clone()], Arc::default()).unwrap();
    w.list_all();
    let wait = |is: &dyn Fn(&Catalog) -> bool| {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if w.news().is_some_and(|c| c.loading.is_none() && is(&c)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    assert!(wait(&|c| c.effects.len() == 1));
    f.write("B.fx", &effect("B", "1"));
    assert!(wait(&|c| c.effects.len() == 2));
    let news = Arc::downgrade(&w.news);
    drop(w);
    let until = Instant::now() + Duration::from_secs(20);
    while news.strong_count() > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(news.strong_count(), 0);
}

#[test]
fn a_missing_effect_appearing_or_disappearing_rebuilds_the_renderer() {
    for preset in ["Techniques=A@A.fx", "Techniques=A"] {
        let f = Folder::new("reload");
        let mut l = lister(&f, preset);
        let mut e = Effects::default();
        e.preset = l.preset.clone();
        l.rescan();
        e.update_catalog(l.catalog.clone());
        assert!(!e.rebuild);

        f.write("A.fx", &effect("A", "1"));
        l.rescan();
        e.update_catalog(l.catalog.clone());
        assert!(e.rows()[0].on && e.rebuild);
        e.running = e.active_files();
        e.rebuild = false;
        l.rescan();
        e.update_catalog(l.catalog.clone());
        assert!(!e.rebuild, "unchanged files");
        std::fs::remove_file(f.0.join("A.fx")).unwrap();
        l.rescan();
        e.update_catalog(l.catalog.clone());
        assert!(e.rebuild, "the effect disappeared");
    }
}
