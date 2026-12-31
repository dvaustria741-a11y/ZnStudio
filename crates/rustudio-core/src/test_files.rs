//! What tests see of the machine they run on. A test binary that calls
//! [`isolate_tests!`](crate::isolate_tests) at its crate root has an empty
//! home of its own instead of the user's: no settings, no asset cache and no
//! Roblox Studio install, so a test does the same work on every machine.
//! `RUSTUDIO_TEST_REAL_FILES=1` runs the tests with the user's files.
//! (The network stays on: Play tests download the default animations.)
//!
//! The app never calls any of this: [`home`] stays None there.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Set to 1, tests use the user's own files.
pub const REAL_FILES: &str = "RUSTUDIO_TEST_REAL_FILES";

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// The home folder of an isolated test binary (made by whoever writes to it);
/// None in the app.
pub(crate) fn home() -> Option<&'static Path> {
    HOME.get().map(PathBuf::as_path)
}

/// Keeps the user's files from the tests of the crate that calls it. One line
/// at the crate root, under `#[cfg(test)]` in a library:
/// `rustudio_core::isolate_tests!();`. It runs before `main`, so it holds for
/// every test, whichever starts first.
#[macro_export]
macro_rules! isolate_tests {
    () => {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        #[used]
        #[cfg_attr(target_os = "linux", link_section = ".init_array")]
        #[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func,mod_init_funcs")]
        #[cfg_attr(windows, link_section = ".CRT$XCU")]
        static ISOLATE_TESTS: extern "C" fn() = $crate::test_files::isolate;
    };
}

/// What [`isolate_tests!`](crate::isolate_tests) runs.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub extern "C" fn isolate() {
    /// Variables that lead to the user's files. (A test may still set them
    /// for itself: they are taken away before the first test starts.)
    const USER_FILES: [&str; 6] = [
        "RUSTUDIO_STUDIO_DIR",
        "RUSTUDIO_CONTENT_DIR",
        "RUSTUDIO_BUILTIN_PLUGINS_DIR",
        "RUSTUDIO_CACHE_DIR",
        "RUSTUDIO_LOCAL_ASSETS",
        "RUSTUDIO_SETTINGS_FILE",
    ];
    /// Switches against what an app that finds an empty home does: download
    /// Studio, ask for updates, look in the keyring.
    const OFF: [&str; 3] = ["RUSTUDIO_NO_STUDIO_FETCH", "RUSTUDIO_NO_UPDATE_CHECK", "RUSTUDIO_NO_KEYRING"];
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> std::ffi::c_int;
    }
    extern "C" fn remove_home() {
        if let Some(home) = home() {
            let _ = std::fs::remove_dir_all(home);
        }
    }
    if std::env::var_os(REAL_FILES).is_some_and(|v| v == "1") {
        return;
    }
    for var in USER_FILES {
        std::env::remove_var(var);
    }
    for var in OFF {
        std::env::set_var(var, "1");
    }
    let own = std::env::temp_dir().join(format!("rustudio-tests-{}", std::process::id()));
    // The `dirs` crate and other processes read these. (paths.rs asks `home`.)
    #[cfg(unix)]
    {
        // GPU drivers keep their shader cache: a new one takes long to fill.
        if let (Some(user), None) = (std::env::var_os("HOME"), std::env::var_os("XDG_CACHE_HOME")) {
            std::env::set_var("XDG_CACHE_HOME", Path::new(&user).join(".cache"));
        }
        for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            std::env::remove_var(var);
        }
        std::env::set_var("HOME", &own);
    }
    let _ = HOME.set(own);
    // SAFETY: `remove_home` is never unloaded.
    unsafe { atexit(remove_home) };
}

/// Says that the running test leaves something out because this run has no
/// `needs`. (Straight to stderr: the harness shows what a test prints only
/// when it fails.)
pub fn skip(needs: &str) {
    use std::io::Write;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("a test");
    // (one write, so that lines of tests running at once don't mix)
    let line = format!("SKIPPED {name}: needs {needs} ({REAL_FILES}=1 lets tests use this machine's files)\n");
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Whether the running test has a Studio install to read; says so if not.
pub fn has_studio() -> bool {
    let found = crate::default_scripts::studio_dir().is_some();
    if !found {
        skip("a Roblox Studio install");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_have_no_files_of_the_user() {
        if std::env::var_os(REAL_FILES).is_some_and(|v| v == "1") {
            return;
        }
        let own = home().expect("isolated");
        assert!(own.starts_with(std::env::temp_dir()));
        use crate::paths;
        for dir in [paths::home(), paths::data(), paths::config(), paths::state(), paths::cache(), paths::pictures()] {
            assert!(dir.starts_with(own), "{}", dir.display());
        }
    }
}
