//! The user's ReShade effects: which folders, which preset, on or off.
//!
//! [`Effects`] sits in [`crate::game::Game`], so the editor, a play test on
//! its own and the player all show a game with the same effects; the panel
//! (src/reshade_panel.rs) only changes what is here. With effects off and no
//! panel open there is no thread, no file watcher and nothing on the GPU.
//!
//! A worker thread lists the folders and compiles every effect once for its
//! techniques, controls and errors (the [`Catalog`]), and again what a saved
//! file changes. What runs is compiled by `rustudio_render::reshade`.
//!
//! Saved with rustudio's settings as `reshade`; the preset being edited is
//! `reshade-preset.ini` next to them. Neither is read in test runs.
//! `RUSTUDIO_RESHADE_PATH` and `RUSTUDIO_RESHADE_PRESET` give effects for
//! one run instead, and save nothing.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};

use eframe::egui_wgpu;
use rustudio_core::rustudio_settings;
use rustudio_core::time::{Duration, Instant};
use rustudio_render::render::Renderer;
use rustudio_render::reshade::{self, fx, Config, Status};
use serde::{Deserialize, Serialize};

use fx::{Annotations, Diagnostic, Library, LibraryLimits, Preset, Severity};

const SETTINGS_KEY: &str = "reshade";
const PRESET_FILE: &str = "reshade-preset.ini";
const MARKER_FILE: &str = "reshade-starting.txt";
/// A preset is written this long after its last change.
const SAVE_AFTER: Duration = Duration::from_millis(600);
/// Effects that ran this long don't hang the GPU.
const PROVEN_AFTER: Duration = Duration::from_secs(4);
/// The picture size the catalog compiles for; only defaults depend on it.
const CATALOG_SIZE: [u32; 2] = [1920, 1080];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    on: bool,
    folders: Vec<PathBuf>,
    /// The file the preset came from or was saved to.
    preset: Option<PathBuf>,
}

/// An effect file as the panel shows it.
pub struct EffectInfo {
    /// The name presets know it by.
    pub file: String,
    /// Its path inside the folder, and on disk.
    pub shown: String,
    pub path: PathBuf,
    /// None: it doesn't compile. After a bad edit, the last good version.
    pub effect: Option<fx::Effect>,
    pub diagnostics: Vec<Diagnostic>,
    /// Definitions it has a default for, with the values used.
    pub definitions: Vec<(String, String)>,
    /// `effect` is an older version: the file has errors now.
    pub is_old: bool,
    given: Vec<(String, String)>,
    /// What it is made of, to see which files a change concerns.
    sources: Vec<PathBuf>,
    content: u64,
}

impl EffectInfo {
    pub fn errors(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.severity == Severity::Error).count()
    }

    pub fn uses_depth(&self) -> bool {
        self.effect.as_ref().is_some_and(|e| e.reads_depth())
    }
}

/// What is in the folders.
#[derive(Clone, Default)]
pub struct Catalog {
    pub library: Option<Arc<Library>>,
    /// In path order.
    pub effects: Vec<Arc<EffectInfo>>,
    /// Effects compiled so far, and how many there are.
    pub loading: Option<(usize, usize)>,
    /// Folders that can't be read.
    pub missing: Vec<PathBuf>,
}

impl Catalog {
    pub fn effect(&self, file: &str) -> Option<&Arc<EffectInfo>> {
        self.effects.iter().find(|e| e.file == file)
    }
}

/// A technique in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub file: String,
    pub on: bool,
}

impl Row {
    /// As presets name it.
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.file)
    }
}

#[derive(Default)]
pub struct Effects {
    started: bool,
    saved: Saved,
    /// From the environment: nothing is saved.
    is_given: bool,
    preset: Arc<Preset>,
    /// The preset differs from its file.
    pub is_changed: bool,
    save_at: Option<Instant>,
    worker: Option<Worker>,
    catalog: Catalog,
    /// The techniques or how they are compiled changed.
    rebuild: bool,
    new_values: bool,
    /// Whether the renderer has been given effects.
    is_pushed: bool,
    /// Content of the running effects' files when they were given.
    running: HashMap<String, u64>,
    marker: Option<Marker>,
    /// Techniques that ran without trouble since the start.
    proven: HashSet<String>,
    /// Techniques that were starting when rustudio last ended.
    pub blamed: Vec<String>,
    unsupported: Option<&'static str>,
    status: Option<Status>,
    problems: Vec<reshade::Problem>,
    pub panel_open: bool,
}

impl Effects {
    fn start(&mut self) {
        self.started = true;
        if let Some(c) = Config::from_env() {
            self.is_given = true;
            self.saved.on = true;
            self.saved.folders =
                std::env::split_paths(&std::env::var_os("RUSTUDIO_RESHADE_PATH").unwrap_or_default()).collect();
            self.preset = c.preset;
            self.rebuild = true;
            return;
        }
        if let Some(v) = rustudio_settings::saved_value(SETTINGS_KEY) {
            match serde_json::from_value(v) {
                Ok(s) => self.saved = s,
                Err(e) => log::warn!(target: "rustudio::reshade", "ignoring the saved effect settings: {e}"),
            }
        }
        let read = |p: PathBuf| std::fs::read_to_string(p).ok();
        if let Some(text) = rustudio_settings::beside(PRESET_FILE).and_then(read) {
            self.preset = Arc::new(Preset::parse(&text));
            let file = self.saved.preset.clone().and_then(read);
            self.is_changed = file.is_some_and(|t| Preset::parse(&t) != *self.preset);
        }
        self.rebuild = true;
        if let Some(path) = rustudio_settings::beside(MARKER_FILE) {
            if let Some(names) = Marker::left_behind(&path) {
                log::warn!(target: "rustudio::reshade", "effects are off: rustudio ended while these were starting: {}", names.join(", "));
                self.blamed = names;
                self.saved.on = false;
                self.save_settings();
            }
        }
    }

    // ------------------------------------------------------------ settings

    fn save_settings(&self) {
        if !self.is_given {
            let v = serde_json::to_value(&self.saved).ok().filter(|_| self.saved != Saved::default());
            rustudio_settings::set(SETTINGS_KEY, v);
        }
    }

    pub fn is_on(&self) -> bool {
        self.saved.on
    }

    pub fn set_on(&mut self, on: bool) {
        self.saved.on = on;
        self.rebuild = true;
        if on {
            self.blamed.clear();
        }
        self.save_settings();
    }

    pub fn folders(&self) -> &[PathBuf] {
        &self.saved.folders
    }

    pub fn add_folder(&mut self, folder: PathBuf) {
        if !self.saved.folders.contains(&folder) {
            self.saved.folders.push(folder);
            self.folders_changed();
        }
    }

    pub fn remove_folder(&mut self, index: usize) {
        self.saved.folders.remove(index);
        self.folders_changed();
    }

    fn folders_changed(&mut self) {
        self.save_settings();
        self.rebuild = true;
        self.tell(Message::Folders(self.saved.folders.clone()));
    }

    pub fn reload(&mut self) {
        self.tell(Message::Reload);
    }

    fn tell(&mut self, m: Message) {
        if let Some(w) = &self.worker {
            let _ = w.to.send(m);
        }
    }

    // -------------------------------------------------------------- preset

    pub fn preset(&self) -> &Preset {
        &self.preset
    }

    pub fn preset_file(&self) -> Option<&Path> {
        self.saved.preset.as_deref()
    }

    fn preset_changed(&mut self) -> &mut Preset {
        self.is_changed = true;
        self.save_at = Some(Instant::now() + SAVE_AFTER);
        Arc::make_mut(&mut self.preset)
    }

    pub fn load_preset(&mut self, file: Option<PathBuf>) -> Result<(), String> {
        let text = match &file {
            Some(f) => std::fs::read_to_string(f).map_err(|e| format!("couldn't read {}: {e}", f.display()))?,
            None => String::new(),
        };
        *self.preset_changed() = Preset::parse(&text);
        self.is_changed = false;
        self.saved.preset = file;
        self.save_settings();
        self.definitions_changed();
        Ok(())
    }

    pub fn save_preset(&mut self, file: PathBuf) -> Result<(), String> {
        write_whole(&file, &self.saved_text()).map_err(|e| format!("couldn't write {}: {e}", file.display()))?;
        self.is_changed = false;
        self.saved.preset = Some(file);
        self.save_settings();
        Ok(())
    }

    /// The preset as it is written: without values marked `nosave`.
    fn saved_text(&self) -> String {
        let mut p = (*self.preset).clone();
        for e in &self.catalog.effects {
            for u in e.effect.iter().flat_map(|x| &x.uniforms).filter(|u| u.annotations.flag("nosave")) {
                p.remove(&e.file, &u.name);
            }
        }
        p.to_string()
    }

    fn autosave(&mut self) {
        self.save_at = None;
        let Some(path) = rustudio_settings::beside(PRESET_FILE).filter(|_| !self.is_given) else { return };
        if let Err(e) = write_whole(&path, &self.saved_text()) {
            log::warn!(target: "rustudio::reshade", "couldn't write {}: {e}", path.display());
        }
    }

    // ---------------------------------------------------------- techniques

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Every technique in the order they run.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for e in &self.catalog.effects {
            for t in e.effect.iter().flat_map(|x| &x.techniques) {
                if seen.insert((&t.name, &e.file)) {
                    let on = reshade::is_on(&self.preset, t, &e.file);
                    rows.push(Row { name: t.name.clone(), file: e.file.clone(), on });
                }
            }
        }
        rows.sort_by_cached_key(|r| self.preset.order(&r.name, &r.file).map_or((1, 0), |i| (0, i)));
        rows
    }

    /// The techniques in a new order or with others on.
    pub fn set_rows(&mut self, rows: &[Row]) {
        let mut all: Vec<_> = rows.iter().map(|r| (r.name.clone(), r.file.clone(), r.on)).collect();
        // Ones whose folder isn't here now keep their place in the preset.
        let listed: Vec<String> = ["TechniqueSorting", "Techniques"]
            .iter()
            .flat_map(|k| self.preset.get("", k).unwrap_or_default())
            .cloned()
            .collect();
        for t in listed {
            let Some((name, file)) = t.split_once('@') else { continue };
            if !all.iter().any(|a| a.0 == name && a.1 == file) {
                all.push((name.to_owned(), file.to_owned(), self.preset.is_enabled(name, file)));
            }
        }
        self.preset_changed().set_techniques(&all);
        self.rebuild = true;
    }

    pub fn set_uniform(&mut self, file: &str, u: &fx::Uniform, bits: &[u32]) {
        self.preset_changed().set_uniform(file, &u.name, &u.ty, bits);
        self.new_values = true;
    }

    pub fn reset_uniform(&mut self, file: &str, name: &str) {
        self.preset_changed().remove(file, name);
        self.new_values = true;
    }

    /// Changes a preprocessor definition of an effect; None: its default.
    pub fn set_definition(&mut self, file: &str, name: &str, value: Option<&str>) {
        let mut list = self.preset.definitions(file);
        list.retain(|d| d.0 != name);
        list.extend(value.map(|v| (name.to_owned(), v.to_owned())));
        self.preset_changed().set_definitions(file, &list);
        self.definitions_changed();
    }

    fn definitions_changed(&mut self) {
        self.rebuild = true;
        self.tell(Message::Preset(self.preset.clone()));
    }

    // --------------------------------------------------------------- state

    /// Why there are no effects here at all.
    pub fn unsupported(&self) -> Option<&'static str> {
        self.unsupported
    }

    /// How the running effects are doing; None while none run.
    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    /// What the renderer has to say about the running effects.
    pub fn problems(&self) -> &[reshade::Problem] {
        &self.problems
    }

    /// Once a frame, before the views are drawn.
    pub fn tick(&mut self, ctx: &egui::Context, renderer: Option<&mut Renderer>, rs: Option<&egui_wgpu::RenderState>) {
        let (Some(renderer), Some(rs)) = (renderer, rs) else { return };
        if !self.started {
            self.start();
            if rs.adapter.get_info().backend == egui_wgpu::wgpu::Backend::Gl {
                self.unsupported = Some(
                    "Effects need Vulkan, DirectX 12 or Metal. rustudio is drawing with OpenGL now; \
                     Studio Settings > Rendering > Graphics Mode picks another.",
                );
            }
        }
        if self.save_at.is_some_and(|t| t <= Instant::now()) {
            self.autosave();
        }
        let is_wanted = self.saved.on && self.unsupported.is_none() && !self.saved.folders.is_empty();
        let is_needed = is_wanted || (self.panel_open && self.unsupported.is_none());
        if !is_needed {
            if self.worker.take().is_some() || self.is_pushed {
                self.catalog = Catalog::default();
                self.stop(renderer, rs);
            }
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::new(ctx.clone(), self.saved.folders.clone(), self.preset.clone());
        }
        if let Some(w) = &self.worker {
            if self.panel_open {
                w.list_all();
            }
            if let Some(new) = w.news() {
                self.update_catalog(new);
            }
        }
        if !is_wanted {
            self.stop(renderer, rs);
            return;
        }
        let Some(library) = self.catalog.library.clone() else { return };
        if self.rebuild {
            self.push(renderer, rs, library);
            ctx.request_repaint();
        } else if std::mem::take(&mut self.new_values) {
            if let Some(r) = renderer.reshade() {
                r.set_values(self.preset.clone());
            }
            ctx.request_repaint();
        }
        self.follow(renderer);
    }

    fn push(&mut self, renderer: &mut Renderer, rs: &egui_wgpu::RenderState, library: Arc<Library>) {
        (self.rebuild, self.new_values) = (false, false);
        let config = Config { library, preset: self.preset.clone() };
        let names = self.running_names();
        let fresh: Vec<String> = names.into_iter().filter(|n| !self.proven.contains(n)).collect();
        self.marker = None;
        if let (false, false, Some(path)) = (fresh.is_empty(), self.is_given, rustudio_settings::beside(MARKER_FILE)) {
            self.marker = Marker::leave(path, fresh);
        }
        match renderer.reshade().filter(|_| config.runs()) {
            Some(r) => r.set_config(config),
            None => renderer.set_reshade(rs, Some(config)),
        }
        self.is_pushed = renderer.reshade().is_some();
        self.running = self.active_files();
    }

    /// Techniques the preset turns on, as it names them.
    fn running_names(&self) -> Vec<String> {
        let on = self.preset.get("", "Techniques").unwrap_or_default();
        on.iter().filter(|t| !t.is_empty()).cloned().collect()
    }

    /// Match the renderer's file selection, including older presets that
    /// only name a technique. A missing file can appear on a later scan.
    fn active_files(&self) -> HashMap<String, u64> {
        let mut files = HashMap::new();
        for e in &self.catalog.effects {
            if self.preset.uses_file(&e.file) {
                files.entry(e.file.clone()).or_insert(e.content);
            }
        }
        files
    }

    fn update_catalog(&mut self, catalog: Catalog) {
        self.catalog = catalog;
        // A partial scan has yet to report some of the running files. The
        // renderer keeps its previous configuration until the scan completes.
        if self.catalog.loading.is_none() {
            self.rebuild |= self.active_files() != self.running;
        }
    }

    fn stop(&mut self, renderer: &mut Renderer, rs: &egui_wgpu::RenderState) {
        if std::mem::take(&mut self.is_pushed) {
            renderer.set_reshade(rs, None);
        }
        self.marker = None;
        self.status = None;
        self.problems.clear();
        self.rebuild = true;
    }

    /// Reads back how the renderer gets on with them.
    fn follow(&mut self, renderer: &mut Renderer) {
        let Some(r) = renderer.reshade() else {
            self.status = None;
            return;
        };
        self.status = Some(r.status());
        if self.problems.len() != r.problems().len() || !self.problems.iter().eq(r.problems()) {
            self.problems = r.problems().to_vec();
        }
        r.inputs.panel_open = self.panel_open;
        if self.marker.is_some() && r.is_proven(PROVEN_AFTER) {
            self.proven.extend(self.marker.take().into_iter().flat_map(|m| m.names.clone()));
        }
        let expired = r.take_expired();
        if !expired.is_empty() {
            let mut rows = self.rows();
            for row in rows.iter_mut().filter(|r| expired.contains(&r.id())) {
                row.on = false;
            }
            self.set_rows(&rows);
        }
    }

    /// The mouse and keys in a view, for effects that ask for them.
    pub fn point(ctx: &egui::Context, view: egui::Rect, renderer: &mut Renderer) {
        let Some(r) = renderer.reshade() else { return };
        let is_typing = ctx.egui_wants_keyboard_input();
        ctx.input(|i| {
            let scale = i.pixels_per_point;
            let to = &mut r.inputs;
            if let Some(p) = i.pointer.latest_pos() {
                let at = (p - view.min) * scale;
                to.mouse = [at.x, at.y];
            }
            let moved = i.pointer.delta() * scale;
            to.mouse_delta = [moved.x, moved.y];
            to.wheel = i.smooth_scroll_delta.y / 50.0;
            use egui::PointerButton as B;
            let bits = |held: &dyn Fn(B) -> bool| {
                let all = [B::Primary, B::Secondary, B::Middle, B::Extra1, B::Extra2];
                all.iter().enumerate().fold(0, |bits, (n, b)| bits | u8::from(held(*b)) << n)
            };
            to.buttons = bits(&|b| i.pointer.button_down(b));
            to.buttons_pressed = bits(&|b| i.pointer.button_pressed(b));
            to.keys.clear();
            to.keys_pressed.clear();
            if !is_typing {
                to.keys.extend(i.keys_down.iter().filter_map(|k| key_code(*k)));
                let pressed = |e: &egui::Event| match e {
                    egui::Event::Key { key, pressed: true, repeat: false, .. } => key_code(*key),
                    _ => None,
                };
                to.keys_pressed.extend(i.events.iter().filter_map(pressed));
            }
        });
    }
}

impl Drop for Effects {
    fn drop(&mut self) {
        if self.save_at.is_some() {
            self.autosave();
        }
        // (when the GPU took rustudio down, the marker stays for the next start)
        if std::thread::panicking() || rustudio_render::gpu_health::lost().is_some() {
            if let Some(m) = self.marker.take() {
                m.stay();
            }
        }
    }
}

/// The Windows virtual key code effects name a key by.
fn key_code(key: egui::Key) -> Option<u32> {
    use egui::Key as K;
    let name = key.name().as_bytes();
    Some(match (key, name) {
        (_, [c @ (b'0'..=b'9' | b'A'..=b'Z')]) => u32::from(*c),
        (_, [b'F', n @ ..]) if !n.is_empty() => 0x6F + std::str::from_utf8(n).ok()?.parse::<u32>().ok()?,
        (K::Backspace, _) => 0x08,
        (K::Tab, _) => 0x09,
        (K::Enter, _) => 0x0D,
        (K::Escape, _) => 0x1B,
        (K::Space, _) => 0x20,
        (K::PageUp, _) => 0x21,
        (K::PageDown, _) => 0x22,
        (K::End, _) => 0x23,
        (K::Home, _) => 0x24,
        (K::ArrowLeft, _) => 0x25,
        (K::ArrowUp, _) => 0x26,
        (K::ArrowRight, _) => 0x27,
        (K::ArrowDown, _) => 0x28,
        (K::Insert, _) => 0x2D,
        (K::Delete, _) => 0x2E,
        _ => return None,
    })
}

fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("ini.tmp");
    std::fs::write(&part, text)?;
    std::fs::rename(&part, path)
}

// ------------------------------------------------------------------- marker

/// A file that is there while techniques start. Found at the next start, it
/// means rustudio ended before they had run for a few seconds: a GPU that
/// hangs takes the program with it.
struct Marker {
    path: PathBuf,
    names: Vec<String>,
    /// Locked while this rustudio lives: another one leaves it alone.
    file: Option<std::fs::File>,
}

impl Marker {
    fn leave(path: PathBuf, names: Vec<String>) -> Option<Marker> {
        std::fs::create_dir_all(path.parent()?).ok()?;
        let mut file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path).ok()?;
        // (another rustudio is starting effects: one marker is enough)
        file.try_lock().ok()?;
        file.set_len(0).ok()?;
        file.write_all(names.join("\n").as_bytes()).ok()?;
        file.sync_all().ok()?;
        Some(Marker { path, names, file: Some(file) })
    }

    /// The techniques in a marker nobody holds any more; it is removed.
    fn left_behind(path: &Path) -> Option<Vec<String>> {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path).ok()?;
        file.try_lock().ok()?;
        let text = std::io::read_to_string(&file).ok()?;
        drop(file);
        let _ = std::fs::remove_file(path);
        let names: Vec<String> = text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
        (!names.is_empty()).then_some(names)
    }

    fn stay(mut self) {
        self.path = PathBuf::new();
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        self.file = None;
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// ------------------------------------------------------------------- worker

enum Message {
    Folders(Vec<PathBuf>),
    Preset(Arc<Preset>),
    /// Compile every effect (the panel shows them), not only those that run.
    All,
    Reload,
    /// Something in a folder changed.
    Disk,
    /// (the watcher holds a sender too: the channel doesn't close by itself)
    Quit,
}

struct Worker {
    to: Sender<Message>,
    all: std::cell::Cell<bool>,
    news: Arc<Mutex<Option<Catalog>>>,
}

impl Worker {
    fn new(ctx: egui::Context, folders: Vec<PathBuf>, preset: Arc<Preset>) -> Option<Worker> {
        let (to, from) = std::sync::mpsc::channel();
        let news = Arc::new(Mutex::new(None));
        let mut lister = Lister {
            ctx,
            news: news.clone(),
            folders,
            preset,
            all: false,
            catalog: Catalog::default(),
            watcher: None,
            events: to.clone(),
        };
        let spawned = std::thread::Builder::new().name("rustudio-reshade-files".into()).spawn(move || {
            lister.watch();
            lister.rescan();
            while lister.next(&from) {}
        });
        spawned.map_err(|e| log::warn!(target: "rustudio::reshade", "no thread for effect files: {e}")).ok()?;
        Some(Worker { to, all: std::cell::Cell::new(false), news })
    }

    fn list_all(&self) {
        if !self.all.replace(true) {
            let _ = self.to.send(Message::All);
        }
    }

    fn news(&self) -> Option<Catalog> {
        self.news.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.to.send(Message::Quit);
    }
}

struct Lister {
    ctx: egui::Context,
    news: Arc<Mutex<Option<Catalog>>>,
    folders: Vec<PathBuf>,
    preset: Arc<Preset>,
    all: bool,
    catalog: Catalog,
    watcher: Option<notify::RecommendedWatcher>,
    events: Sender<Message>,
}

impl Lister {
    /// Waits for work and does it. False: nobody wants the results.
    fn next(&mut self, from: &Receiver<Message>) -> bool {
        let Ok(first) = from.recv() else { return false };
        let (mut rescan, mut watch, mut quit) = (false, false, false);
        let mut take = |m, me: &mut Self| match m {
            Message::Folders(f) => {
                (rescan, watch) = (true, true);
                me.folders = f;
            }
            Message::Preset(p) => me.preset = p,
            Message::All => me.all = true,
            Message::Reload | Message::Disk => rescan = true,
            Message::Quit => quit = true,
        };
        let is_disk = matches!(first, Message::Disk);
        take(first, self);
        // An editor writes a file in several steps: wait until it is quiet.
        let quiet = Duration::from_millis(if is_disk { rustudio_core::mech::PROJECT_DEBOUNCE_MS as u64 } else { 0 });
        loop {
            match from.recv_timeout(quiet) {
                Ok(m) => take(m, self),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
        if quit {
            return false;
        }
        if watch {
            self.watch();
        }
        if rescan {
            self.rescan();
        } else if let Some(library) = self.catalog.library.clone() {
            self.compile(library);
        }
        true
    }

    fn watch(&mut self) {
        use notify::Watcher;
        self.watcher = None;
        let to = self.events.clone();
        let made = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
            if e.is_ok_and(|e| !matches!(e.kind, notify::EventKind::Access(_))) {
                let _ = to.send(Message::Disk);
            }
        });
        match made {
            Ok(mut w) => {
                for f in &self.folders {
                    if let Err(e) = w.watch(f, notify::RecursiveMode::Recursive) {
                        log::warn!(target: "rustudio::reshade", "can't watch {}: {e}", f.display());
                    }
                }
                self.watcher = Some(w);
            }
            Err(e) => log::warn!(target: "rustudio::reshade", "changed effects are not noticed: {e}"),
        }
    }

    fn rescan(&mut self) {
        let library = Arc::new(Library::scan(&self.folders, &LibraryLimits::default()));
        self.catalog.missing = self.folders.iter().filter(|f| std::fs::read_dir(f).is_err()).cloned().collect();
        self.compile(library);
    }

    /// Brings the catalog up to date with `library` and the preset.
    fn compile(&mut self, library: Arc<Library>) {
        let old = std::mem::take(&mut self.catalog.effects);
        let old_library = self.catalog.library.replace(library.clone());
        let mut old: HashMap<PathBuf, Arc<EffectInfo>> = old.into_iter().map(|e| (e.path.clone(), e)).collect();
        let runs = |file: &str| self.preset.uses_file(file);
        // Those that run come first: a preset shows sooner.
        let mut todo: Vec<fx::FileId> = library.effects().collect();
        todo.sort_by_key(|id| !runs(library.file_name(*id)));
        if !self.all {
            todo.retain(|id| runs(library.file_name(*id)));
        }
        let (count, mut told) = (todo.len(), Instant::now());
        let mut kept = Vec::new();
        for (n, id) in todo.into_iter().enumerate() {
            let Some(path) = library.disk_path(id).map(Path::to_path_buf) else { continue };
            let options = reshade::options(&library, &self.preset, id, CATALOG_SIZE);
            let before = old.remove(&path);
            let is_same = |e: &Arc<EffectInfo>| {
                e.given == options.definitions && e.errors() == 0 && e.content == content(&library, &e.sources)
            };
            let info = match before {
                Some(e) if is_same(&e) => e,
                before => {
                    let mut new = describe(&library, id, path, &options);
                    let good = before.filter(|b| new.effect.is_none() && b.effect.is_some());
                    if let Some(b) = good {
                        // The last version that worked goes on running.
                        kept.push(b.clone());
                        (new.effect, new.is_old) = (b.effect.clone(), true);
                        new.content = b.content;
                        new.sources = b.sources.iter().chain(&new.sources).cloned().collect();
                        new.definitions.clone_from(&b.definitions);
                    }
                    Arc::new(new)
                }
            };
            self.catalog.effects.push(info);
            // (a long list fills while it is read)
            if n + 1 < count && told.elapsed() > Duration::from_millis(150) {
                told = Instant::now();
                self.catalog.loading = Some((n + 1, count));
                self.publish();
            }
        }
        if let Some(old) = old_library {
            for path in kept.iter().flat_map(|e| &e.sources) {
                library.keep(&old, path);
            }
        }
        self.catalog.loading = None;
        self.publish();
    }

    fn publish(&self) {
        let mut catalog = self.catalog.clone();
        catalog.effects.sort_by(|a, b| a.shown.cmp(&b.shown));
        *self.news.lock().unwrap_or_else(|e| e.into_inner()) = Some(catalog);
        self.ctx.request_repaint();
    }
}

/// Compiles an effect for what it says about itself.
fn describe(library: &Library, id: fx::FileId, path: PathBuf, options: &fx::Options) -> EffectInfo {
    let mut c = fx::compile(library, id, options);
    let mut sources: Vec<PathBuf> = c.files.iter().filter_map(|f| library.disk_path(*f)).map(Path::to_path_buf).collect();
    if let Some(e) = &mut c.effect {
        for wgsl in [&mut e.vertex_wgsl, &mut e.pixel_wgsl, &mut e.compute_wgsl] {
            *wgsl = String::new();
        }
        let images = e.textures.iter().filter_map(|t| library.resolve(id, t.annotations.text("source")));
        sources.extend(images.filter_map(|i| library.disk_path(i)).map(Path::to_path_buf));
    }
    EffectInfo {
        file: library.file_name(id).to_owned(),
        shown: library.path(id).to_owned(),
        path,
        effect: c.effect,
        diagnostics: c.diagnostics,
        definitions: c.definitions,
        is_old: false,
        given: options.definitions.clone(),
        content: content(library, &sources),
        sources,
    }
}

/// A number for the content of files: text as the library has it, images by
/// when they were written.
fn content(library: &Library, files: &[PathBuf]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for f in files {
        f.hash(&mut h);
        let is_text = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("fx") || e.eq_ignore_ascii_case("fxh"));
        if is_text {
            library.find_disk(f).and_then(|id| library.read(id).ok()).hash(&mut h);
        } else {
            std::fs::metadata(f).ok().map(|m| (m.len(), m.modified().ok())).hash(&mut h);
        }
    }
    h.finish()
}

#[cfg(test)]
#[path = "reshade_tests.rs"]
mod tests;
