//! Per-user folders. Linux (and the other XDG Unixes) keeps the layout
//! rustudio has always used (`~/.local/share`, `~/.config`, `~/.local/state`,
//! `~/.cache`); Windows and macOS use their own folders through `dirs` (on
//! Windows `%LOCALAPPDATA%` for data, state and cache, `%APPDATA%` for
//! config; on macOS `~/Library/Application Support` for data, config and
//! state, `~/Library/Caches` for caches), the same config folder
//! rustudio-account uses.
//!
//! iOS also uses `dirs` for internal data, config, state and caches in the app's
//! Library directory. User-facing folders (Projects, Screenshots, Addons,
//! Plugins, AutoSaves, Logs) live in `Documents/` so they are visible in the
//! Files app and openable via `shareddocuments://`.

#[cfg(any(target_os = "ios", test))]
use std::path::Path;
use std::path::PathBuf;

/// The user's home folder ("." when it can't be found). Tests have an empty
/// one of their own (test_files.rs), and the other folders here lie in it.
pub fn home() -> PathBuf {
    if let Some(own) = crate::test_files::home() {
        return own.to_path_buf();
    }
    #[cfg(target_arch = "wasm32")]
    return PathBuf::from("/rustudio");
    #[cfg(target_os = "android")]
    {
        if let Some(d) = crate::android_ffi::files_dir() {
            return d;
        }
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
    }
    #[cfg(all(unix, not(target_arch = "wasm32"), not(target_os = "android")))]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(all(not(unix), not(target_arch = "wasm32")))]
    let home = dirs::home_dir();
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    home.unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty() && crate::test_files::home().is_none())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(fallback))
}

/// A folder of the system's (`dirs`), or where it would be in the tests' own home.
#[cfg(not(any(target_arch = "wasm32", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
fn system(folder: fn() -> Option<PathBuf>, apple: &str, windows: &str) -> Option<PathBuf> {
    match crate::test_files::home() {
        Some(own) => Some(own.join(if cfg!(target_vendor = "apple") { apple } else { windows })),
        None => folder(),
    }
}

/// Shared data: `~/.local/share` on Linux. Not `$XDG_DATA_HOME`, so files
/// rustudio already put there (the content link, the Studio download) keep
/// being found.
pub fn data() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    return home().join("data");
    #[cfg(target_os = "android")]
    return home().join("data");
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return home().join(".local/share");
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    return system(dirs::data_local_dir, "Library/Application Support", "AppData/Local").unwrap_or_else(home);
}

/// Settings: `$XDG_CONFIG_HOME` or `~/.config` on Linux.
pub fn config() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    return home().join("config");
    #[cfg(target_os = "android")]
    return home().join("config");
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return xdg("XDG_CONFIG_HOME", ".config");
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    return system(dirs::config_dir, "Library/Application Support", "AppData/Roaming").unwrap_or_else(home);
}

/// State that outlives a run: `$XDG_STATE_HOME` or `~/.local/state` on Linux.
pub fn state() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    return home().join("state");
    #[cfg(target_os = "android")]
    return home().join("state");
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return xdg("XDG_STATE_HOME", ".local/state");
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    return system(dirs::data_local_dir, "Library/Application Support", "AppData/Local").unwrap_or_else(home);
}

/// Caches: `$XDG_CACHE_HOME` or `~/.cache` on Linux.
pub fn cache() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    return home().join("cache");
    #[cfg(target_os = "android")]
    return crate::android_ffi::cache_dir().unwrap_or_else(|| home().join("cache"));
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return xdg("XDG_CACHE_HOME", ".cache");
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    return system(dirs::cache_dir, "Library/Caches", "AppData/Local").unwrap_or_else(std::env::temp_dir);
}

/// Where screenshots go: `~/Pictures` on Linux, the Pictures folder elsewhere.
pub fn pictures() -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    return home().join("pictures");
    #[cfg(target_os = "ios")]
    return home().join("Documents/Screenshots");
    #[cfg(target_os = "android")]
    return home().join("screenshots");
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return home().join("Pictures");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    return system(dirs::picture_dir, "Pictures", "Pictures").unwrap_or_else(|| home().join("Pictures"));
}

/// User addons directory (`Documents/Addons` on iOS so it is visible in Files,
/// `<data>/rustudio/addons` elsewhere).
pub fn addons() -> PathBuf {
    #[cfg(target_os = "ios")]
    {
        static MIGRATED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let target = home().join("Documents/Addons");
        MIGRATED.get_or_init(|| migrate_dir_contents(&data().join("rustudio/addons"), &target));
        return target;
    }
    #[cfg(not(target_os = "ios"))]
    data().join("rustudio").join("addons")
}

/// Local Plugins directory (`Documents/Plugins` on iOS so it is visible in
/// Files, `<data>/rustudio/Plugins` elsewhere).
pub fn plugins() -> PathBuf {
    #[cfg(target_os = "ios")]
    {
        static MIGRATED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let target = home().join("Documents/Plugins");
        MIGRATED.get_or_init(|| migrate_dir_contents(&data().join("rustudio/Plugins"), &target));
        return target;
    }
    #[cfg(not(target_os = "ios"))]
    data().join("rustudio").join("Plugins")
}

/// Local Auto-Recovery directory (`Documents/AutoSaves` on iOS so recovery
/// files are accessible in Files, `<state>/rustudio/AutoSaves` elsewhere).
pub fn autosaves() -> PathBuf {
    #[cfg(target_os = "ios")]
    {
        static MIGRATED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let target = home().join("Documents/AutoSaves");
        MIGRATED.get_or_init(|| migrate_dir_contents(&state().join("rustudio/AutoSaves"), &target));
        return target;
    }
    #[cfg(not(target_os = "ios"))]
    state().join("rustudio").join("AutoSaves")
}

/// Diagnostic logs directory (`Android/data/.../files/Logs` on Android,
/// `Documents/Logs` on iOS, `<cache>/rustudio/logs` elsewhere).
pub fn logs() -> PathBuf {
    #[cfg(target_os = "android")]
    if let Some(ext) = crate::android_ffi::logs_dir() {
        return ext;
    }
    #[cfg(target_os = "ios")]
    {
        static MIGRATED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let target = home().join("Documents/Logs");
        MIGRATED.get_or_init(|| migrate_dir_contents(&cache().join("rustudio/logs"), &target));
        return target;
    }
    #[cfg(not(target_os = "ios"))]
    cache().join("rustudio").join("logs")
}

/// Moves entries from a legacy app-private directory into a user-visible
/// directory without overwriting any files that already exist in `target`.
#[cfg(any(target_os = "ios", test))]
fn migrate_dir_contents(legacy: &Path, target: &Path) {
    if legacy == target || !legacy.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(legacy) else {
        return;
    };
    let entries: Vec<_> = entries.flatten().collect();
    if entries.is_empty() {
        return;
    }
    if std::fs::create_dir_all(target).is_err() {
        return;
    }
    for entry in entries {
        let src = entry.path();
        let dst = target.join(entry.file_name());
        if dst.exists() {
            continue;
        }
        if std::fs::rename(&src, &dst).is_err() && copy_recursive(&src, &dst).is_ok() {
            if src.is_dir() {
                let _ = std::fs::remove_dir_all(&src);
            } else {
                let _ = std::fs::remove_file(&src);
            }
        }
    }
    let _ = std::fs::remove_dir(legacy);
}

#[cfg(any(target_os = "ios", test))]
fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst)?;
        Ok(())
    }
}

/// Roblox Studio installed on this Mac (`RobloxStudio.app` in /Applications
/// or ~/Applications): the folder holding `content/`, `ExtraContent/` and
/// `PlatformContent/`, laid out like the Windows install and the CDN
/// packages. None on other systems.
pub fn installed_studio() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") || crate::test_files::home().is_some() {
        return None;
    }
    [PathBuf::from("/Applications"), home().join("Applications")]
        .into_iter()
        .map(|a| a.join("RobloxStudio.app/Contents/Resources"))
        .find(|r| r.join("ExtraContent/scripts/PlayerScripts").is_dir() && r.join("content").is_dir())
}

/// Newest local Windows Roblox Studio install under `%LOCALAPPDATA%\Roblox\Versions`
/// that contains `BuiltInPlugins/Optimized_Embedded_Signature`. Kept separate
/// from [`installed_studio`] so `default_scripts::studio_dir()` continues to
/// prefer rustudio's up-to-date CDN download over an older local install.
pub fn windows_studio_install() -> Option<PathBuf> {
    if !cfg!(target_os = "windows") {
        return None;
    }
    let versions = data().join("Roblox/Versions");
    let rd = std::fs::read_dir(versions).ok()?;
    rd.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|r| r.join("BuiltInPlugins/Optimized_Embedded_Signature").is_dir())
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// A data file that ships with rustudio (`api-dump.json`), wherever this
/// build keeps it: next to the executable, in a macOS app bundle's
/// `Contents/Resources`, in `../share/rustudio` (an install prefix), else the
/// source tree it was built from (`cargo run`).
pub fn resource(name: &str) -> PathBuf {
    #[cfg(target_os = "android")]
    {
        if let Some(dir) = crate::android_ffi::resource_dir() {
            let p = dir.join(name);
            if p.exists() {
                return p;
            }
        }
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.canonicalize().ok())
        .and_then(|e| e.parent().map(std::path::Path::to_path_buf));
    if let Some(dir) = exe_dir {
        for p in [dir.join(name), dir.join("../Resources").join(name), dir.join("../share/rustudio").join(name)] {
            if p.is_file() {
                return p;
            }
        }
    }
    // (crates/rustudio-core: the root crate's folder, where api-dump.json is)
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_per_platform() {
        if cfg!(any(target_os = "macos", target_os = "ios")) {
            let lib = home().join("Library");
            assert_eq!(data(), lib.join("Application Support"));
            assert_eq!(config(), lib.join("Application Support"));
            assert_eq!(state(), lib.join("Application Support"));
            assert_eq!(cache(), lib.join("Caches"));
            if cfg!(target_os = "ios") {
                assert_eq!(pictures(), home().join("Documents/Screenshots"));
                assert_eq!(addons(), home().join("Documents/Addons"));
                assert_eq!(plugins(), home().join("Documents/Plugins"));
                assert_eq!(autosaves(), home().join("Documents/AutoSaves"));
                assert_eq!(logs(), home().join("Documents/Logs"));
            }
        } else if cfg!(target_os = "android") {
            assert_eq!(data(), home().join("data"));
        } else if cfg!(unix) {
            assert_eq!(data(), home().join(".local/share"));
        }
    }

    #[test]
    fn migrate_dir_contents_moves_and_preserves_existing() {
        let base = std::env::temp_dir().join(format!("rustudio-migrate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let legacy = base.join("legacy");
        let target = base.join("target");
        std::fs::create_dir_all(legacy.join("my-addon")).unwrap();
        std::fs::write(legacy.join("my-addon/addon.toml"), "id = \"a\"").unwrap();
        std::fs::write(legacy.join("keep.txt"), "legacy").unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "newer").unwrap();

        migrate_dir_contents(&legacy, &target);

        assert_eq!(
            std::fs::read_to_string(target.join("my-addon/addon.toml")).unwrap(),
            "id = \"a\""
        );
        // Existing target file must not be overwritten.
        assert_eq!(std::fs::read_to_string(target.join("keep.txt")).unwrap(), "newer");
        assert!(!legacy.join("my-addon").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn api_dump_found() {
        assert!(resource("api-dump.json").is_file());
    }
}
