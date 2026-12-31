//! Replacing one of the person's files without ever leaving it half written:
//! a full disk, a crash or a power cut during a save keeps the old file.

use std::io;
use std::path::Path;

/// Writes `bytes` as the new content of `path`: a copy beside it first, on the
/// disk for good, then renamed over it. When that isn't possible (a folder that
/// takes no new file, a device), the file is written in place.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(target_arch = "wasm32")]
    {
        std::fs::write(path, bytes)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // A link stays one: what it points at is replaced.
        let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let old = std::fs::metadata(path).ok();
        if old.is_some() {
            // Renaming would get past a file that may not be written.
            std::fs::OpenOptions::new().write(true).open(path)?;
        }
        if old.as_ref().is_some_and(|m| !m.is_file()) {
            return std::fs::write(path, bytes);
        }
        let (temp, file) = match create_beside(path) {
            Ok(new) => new,
            // Writing in place would cut the old file first.
            Err(e) if matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) => return Err(e),
            Err(_) => return std::fs::write(path, bytes),
        };
        if let Err(e) = write_all_synced(file, bytes) {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        if let Some(m) = old {
            let _ = std::fs::set_permissions(&temp, m.permissions());
        }
        if std::fs::rename(&temp, path).is_err() {
            // (Windows: another program has the file open.)
            std::fs::File::create(path)
                .and_then(|f| write_all_synced(f, bytes))
                .map_err(|e| io::Error::new(e.kind(), format!("{e}. The new version is in {}", temp.display())))?;
            let _ = std::fs::remove_file(&temp);
        }
        #[cfg(unix)]
        if let Some(dir) = path.parent().and_then(|d| std::fs::File::open(d).ok()) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

/// A new file in the folder of `path`: a rename can't cross file systems.
#[cfg(not(target_arch = "wasm32"))]
fn create_beside(path: &Path) -> io::Result<(std::path::PathBuf, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    for _ in 0..32 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".rustudio-save-{}-{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate temporary save file"))
}

#[cfg(not(target_arch = "wasm32"))]
fn write_all_synced(mut file: std::fs::File, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::io::Read;

    /// A folder of its own, removed at the end.
    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rustudio-replace-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> =
                std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_new_file_and_a_replaced_one_leave_nothing_beside() {
        let dir = Folder::new("new");
        let place = dir.0.join("place.rbxl");
        replace_file(&place, b"first").unwrap();
        replace_file(&place, b"2nd").unwrap();
        assert_eq!(std::fs::read(&place).unwrap(), b"2nd");
        assert_eq!(dir.names(), ["place.rbxl"]);
    }

    /// The old bytes are never cut or overwritten, so nothing that stops the
    /// write can lose them.
    #[cfg(unix)]
    #[test]
    fn the_old_content_is_whole_until_the_new_one_takes_its_place() {
        let dir = Folder::new("whole");
        let place = dir.0.join("place.rbxl");
        std::fs::write(&place, b"the whole old place").unwrap();
        let mut old = std::fs::File::open(&place).unwrap();
        replace_file(&place, b"new").unwrap();
        let mut kept = Vec::new();
        old.read_to_end(&mut kept).unwrap();
        assert_eq!(kept, b"the whole old place");
        assert_eq!(std::fs::read(&place).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_and_the_file_mode_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Folder::new("link");
        let real = dir.0.join("real.rbxl");
        let link = dir.0.join("link.rbxl");
        std::fs::write(&real, b"old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("real.rbxl", &link).unwrap();
        replace_file(&link, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn a_read_only_file_is_refused() {
        let dir = Folder::new("locked");
        let place = dir.0.join("place.rbxl");
        std::fs::write(&place, b"old").unwrap();
        let writable = std::fs::metadata(&place).unwrap().permissions();
        let mut locked = writable.clone();
        locked.set_readonly(true);
        std::fs::set_permissions(&place, locked).unwrap();
        // (An administrator may write it anyway.)
        if std::fs::OpenOptions::new().write(true).open(&place).is_err() {
            assert!(replace_file(&place, b"new").is_err());
            assert_eq!(std::fs::read(&place).unwrap(), b"old");
        }
        std::fs::set_permissions(&place, writable).unwrap();
        assert_eq!(dir.names(), ["place.rbxl"]);
    }
}
