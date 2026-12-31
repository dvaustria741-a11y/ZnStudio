//! The effect files the user chose: a list of what is in their folders.
//!
//! Includes and texture images are looked up in this list and nowhere
//! else, so an effect can't name a file outside the folders, whatever its
//! path says. Lookup ignores case, as on the systems effects are written on.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(u32);

#[derive(Clone, Debug)]
pub struct LibraryLimits {
    pub files: usize,
    pub depth: usize,
    pub file_bytes: u64,
}

impl Default for LibraryLimits {
    fn default() -> Self {
        LibraryLimits { files: 20_000, depth: 16, file_bytes: 4 << 20 }
    }
}

enum Source {
    Disk(PathBuf),
    Memory(Vec<u8>),
}

struct Entry {
    root: u32,
    /// Path inside the folder, with `/`.
    path: String,
    source: Source,
}

#[derive(Default)]
pub struct Library {
    /// The folders, with links resolved.
    roots: Vec<PathBuf>,
    entries: Vec<Entry>,
    /// (folder, path in lower case) to file.
    by_path: HashMap<(u32, String), FileId>,
    /// File name in lower case to the files called that, in path order.
    by_name: HashMap<String, Vec<FileId>>,
    max_file_bytes: u64,
    /// The effect files read so far: one scan sees one version of each.
    texts: Mutex<HashMap<FileId, Arc<[u8]>>>,
    /// More files or folders than the limits allow: some are left out.
    pub truncated: bool,
}

/// Files an effect can use.
const EXTENSIONS: [&str; 10] = ["fx", "fxh", "png", "jpg", "jpeg", "dds", "bmp", "tga", "hdr", "cube"];

fn extension(path: &str) -> String {
    path.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase())
}

fn is_text(path: &str) -> bool {
    matches!(extension(path).as_str(), "fx" | "fxh")
}

impl Library {
    /// Lists the effect files under `folders`. A folder that can't be read
    /// is left out.
    pub fn scan(folders: &[PathBuf], limits: &LibraryLimits) -> Library {
        let mut lib = Library { max_file_bytes: limits.file_bytes, ..Library::default() };
        for folder in folders {
            let Ok(root) = std::fs::canonicalize(folder) else { continue };
            if !root.is_dir() || lib.roots.contains(&root) {
                continue;
            }
            let index = lib.roots.len() as u32;
            lib.roots.push(root.clone());
            let mut seen = HashSet::new();
            let mut todo = vec![(root.clone(), String::new(), 0)];
            while let Some((dir, prefix, depth)) = todo.pop() {
                // (a link back up would go round for ever)
                if !seen.insert(dir.clone()) {
                    continue;
                }
                let Ok(items) = std::fs::read_dir(&dir) else { continue };
                for item in items.flatten() {
                    let name = item.file_name();
                    let Some(name) = name.to_str().filter(|n| !n.starts_with('.')) else { continue };
                    let Some(real) = std::fs::canonicalize(item.path()).ok().filter(|p| p.starts_with(&root)) else {
                        continue;
                    };
                    let path = format!("{prefix}{name}");
                    if real.is_dir() {
                        if depth + 1 >= limits.depth || seen.len() + todo.len() >= limits.files {
                            lib.truncated = true;
                        } else {
                            todo.push((real, path + "/", depth + 1));
                        }
                    } else if EXTENSIONS.contains(&extension(name).as_str()) {
                        if lib.entries.len() >= limits.files {
                            lib.truncated = true;
                            break;
                        }
                        lib.entries.push(Entry { root: index, path, source: Source::Disk(real) });
                    }
                }
            }
        }
        lib.index();
        lib
    }

    /// A library of files given by path and content, as one folder.
    pub fn from_memory<P: Into<String>, B: Into<Vec<u8>>>(files: impl IntoIterator<Item = (P, B)>) -> Library {
        let mut lib = Library { max_file_bytes: LibraryLimits::default().file_bytes, ..Library::default() };
        for (path, bytes) in files {
            lib.entries.push(Entry { root: 0, path: path.into(), source: Source::Memory(bytes.into()) });
        }
        lib.index();
        lib
    }

    fn index(&mut self) {
        self.entries.sort_by(|a, b| (a.root, &a.path).cmp(&(b.root, &b.path)));
        for (i, e) in self.entries.iter().enumerate() {
            let lower = e.path.to_ascii_lowercase();
            let name = lower.rsplit('/').next().unwrap_or_default().to_owned();
            let id = FileId(i as u32);
            self.by_name.entry(name).or_default().push(id);
            // (two names that differ in case only: the first one)
            self.by_path.entry((e.root, lower)).or_insert(id);
        }
    }

    /// The `.fx` files, in path order.
    pub fn effects(&self) -> impl Iterator<Item = FileId> + '_ {
        let fx = |(_, e): &(usize, &Entry)| extension(&e.path) == "fx";
        self.entries.iter().enumerate().filter(fx).map(|(i, _)| FileId(i as u32))
    }

    /// The path of a file inside its folder.
    pub fn path(&self, id: FileId) -> &str {
        self.entries.get(id.0 as usize).map_or("", |e| &e.path)
    }

    /// The name presets know an effect by: its file name.
    pub fn file_name(&self, id: FileId) -> &str {
        self.path(id).rsplit('/').next().unwrap_or_default()
    }

    /// Where a file is on disk.
    pub fn disk_path(&self, id: FileId) -> Option<&Path> {
        match &self.entries.get(id.0 as usize)?.source {
            Source::Disk(p) => Some(p),
            Source::Memory(_) => None,
        }
    }

    /// The file listed for a path on disk.
    pub fn find_disk(&self, path: &Path) -> Option<FileId> {
        let of = |e: &Entry| matches!(&e.source, Source::Disk(p) if p == path);
        self.entries.iter().position(of).map(|i| FileId(i as u32))
    }

    /// The file with a path as [`Library::path`] gives it.
    pub fn find(&self, path: &str) -> Option<FileId> {
        self.entries.iter().position(|e| e.path == path).map(|i| FileId(i as u32))
    }

    pub fn read(&self, id: FileId) -> Result<Arc<[u8]>, String> {
        let e = self.entries.get(id.0 as usize).ok_or("not in the effect folders")?;
        if !is_text(&e.path) {
            return self.load(e).map(Into::into);
        }
        if let Some(text) = self.texts().get(&id) {
            return Ok(text.clone());
        }
        let text: Arc<[u8]> = self.load(e)?.into();
        Ok(self.texts().entry(id).or_insert(text).clone())
    }

    fn texts(&self) -> std::sync::MutexGuard<'_, HashMap<FileId, Arc<[u8]>>> {
        self.texts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Goes on with the text `old` has of a file, whatever is on disk now.
    pub fn keep(&self, old: &Library, path: &Path) {
        let text = old.find_disk(path).and_then(|id| old.texts().get(&id).cloned());
        if let (Some(id), Some(text)) = (self.find_disk(path), text) {
            self.texts().insert(id, text);
        }
    }

    fn load(&self, e: &Entry) -> Result<Vec<u8>, String> {
        let path = match &e.source {
            Source::Memory(bytes) if bytes.len() as u64 > self.max_file_bytes => return Err(self.too_large()),
            Source::Memory(bytes) => return Ok(bytes.clone()),
            Source::Disk(path) => path,
        };
        // (it may have become a link to somewhere else since the scan)
        let real = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
        if !self.roots.get(e.root as usize).is_some_and(|root| real.starts_with(root)) {
            return Err("it is outside the effect folders".into());
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        let file = std::fs::File::open(real).map_err(|e| e.to_string())?;
        // (images are bounded by what decodes them)
        let max = if is_text(&e.path) { self.max_file_bytes } else { 256 << 20 };
        file.take(max + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > max {
            return Err(self.too_large());
        }
        Ok(bytes)
    }

    fn too_large(&self) -> String {
        format!("it is larger than {} KiB", self.max_file_bytes >> 10)
    }

    /// The file an `#include` in `from`, or a texture's `source`, names:
    /// next to the file, then from the top of a folder, then anywhere in
    /// one. None for paths that lead out of the folders.
    pub fn resolve(&self, from: FileId, name: &str) -> Option<FileId> {
        let name = name.replace('\\', "/").to_ascii_lowercase();
        if name.starts_with('/') || name.contains(':') {
            return None;
        }
        let entry = self.entries.get(from.0 as usize)?;
        let lower = entry.path.to_ascii_lowercase();
        let dir = lower.rsplit_once('/').map_or("", |(d, _)| d);
        if let Some(path) = join(dir, &name) {
            if let Some(id) = self.by_path.get(&(entry.root, path)) {
                return Some(*id);
            }
        }
        let path = join("", &name)?;
        let folders = self.entries.last().map_or(0, |e| e.root + 1);
        let order = std::iter::once(entry.root).chain((0..folders).filter(|r| *r != entry.root));
        for root in order.clone() {
            if let Some(id) = self.by_path.get(&(root, path.clone())) {
                return Some(*id);
            }
        }
        let same_name = self.by_name.get(path.rsplit('/').next()?)?;
        let tail = format!("/{path}");
        let fits = |id: &&FileId| self.path(**id).to_ascii_lowercase().ends_with(&tail);
        let in_root = |root: u32| {
            same_name.iter().filter(move |id| self.entries[id.0 as usize].root == root).find(fits).copied()
        };
        order.into_iter().find_map(in_root)
    }
}

/// `dir` and `name` as one path without `.` and `..`; None when it would
/// leave the folder.
fn join(dir: &str, name: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(paths: &[&str]) -> Library {
        Library::from_memory(paths.iter().map(|p| (*p, *p)))
    }

    fn found(l: &Library, from: &str, name: &str) -> Option<String> {
        let from = (0..l.entries.len() as u32).map(FileId).find(|i| l.path(*i) == from).unwrap();
        l.resolve(from, name).map(|i| l.path(i).to_owned())
    }

    #[test]
    fn includes_ignore_case_and_prefer_the_nearest_file() {
        let l = lib(&["Shaders/A.fx", "Shaders/ReShade.fxh", "Shaders/Sub/B.fx", "Shaders/Sub/ReShade.fxh", "Textures/lut.png"]);
        assert_eq!(found(&l, "Shaders/A.fx", "Reshade.fxh").as_deref(), Some("Shaders/ReShade.fxh"));
        assert_eq!(found(&l, "Shaders/Sub/B.fx", "ReShade.fxh").as_deref(), Some("Shaders/Sub/ReShade.fxh"));
        assert_eq!(found(&l, "Shaders/Sub/B.fx", "..\\reshade.fxh").as_deref(), Some("Shaders/ReShade.fxh"));
        assert_eq!(found(&l, "Shaders/A.fx", "LUT.png").as_deref(), Some("Textures/lut.png"));
        assert_eq!(found(&l, "Shaders/A.fx", "Sub/ReShade.fxh").as_deref(), Some("Shaders/Sub/ReShade.fxh"));
    }

    #[test]
    fn no_path_leads_out_of_the_folders() {
        let l = lib(&["Shaders/A.fx", "etc/passwd.fxh"]);
        for name in ["../../etc/passwd", "/etc/passwd.fxh", "C:\\etc\\passwd.fxh", "..", "", "\\\\host\\x.fxh"] {
            assert_eq!(found(&l, "Shaders/A.fx", name), None, "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("rustudio-reshade-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("fx/sub")).unwrap();
        std::fs::write(dir.join("secret.fxh"), "secret").unwrap();
        std::fs::write(dir.join("fx/a.fx"), "a").unwrap();
        std::fs::write(dir.join("fx/later.fxh"), "b").unwrap();
        std::os::unix::fs::symlink(dir.join("secret.fxh"), dir.join("fx/leak.fxh")).unwrap();
        std::os::unix::fs::symlink(dir.join("fx"), dir.join("fx/sub/loop")).unwrap();
        let l = Library::scan(&[dir.join("fx")], &LibraryLimits::default());
        let paths: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a.fx", "later.fxh"]);
        // Swapped for a link after the scan: refused when read.
        let later = l.resolve(FileId(0), "later.fxh").unwrap();
        std::fs::remove_file(dir.join("fx/later.fxh")).unwrap();
        std::os::unix::fs::symlink(dir.join("secret.fxh"), dir.join("fx/later.fxh")).unwrap();
        assert!(l.read(later).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scan_sees_one_version_of_a_file_and_can_keep_an_older_one() {
        let dir = std::env::temp_dir().join(format!("rustudio-reshade-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = std::fs::canonicalize(&dir).unwrap().join("a.fx");
        std::fs::write(&path, "good").unwrap();
        let scan = || Library::scan(&[dir.clone()], &LibraryLimits::default());
        let old = scan();
        assert_eq!(&*old.read(FileId(0)).unwrap(), b"good");
        std::fs::write(&path, "broken").unwrap();
        assert_eq!(&*old.read(FileId(0)).unwrap(), b"good");
        let new = scan();
        assert_eq!(&*new.read(FileId(0)).unwrap(), b"broken");
        new.keep(&old, &path);
        assert_eq!(&*new.read(FileId(0)).unwrap(), b"good");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
