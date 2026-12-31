//! The MCP server's settings: on/off, port, token, the tool groups an agent
//! may use and which calls wait for the person's OK. Kept in
//! `$XDG_CONFIG_HOME/rustudio/mcp.json` (mode 0600: it holds the token) for
//! runs a person drives, like the Studio settings (`layout_store::enabled`);
//! `RUSTUDIO_MCP_SETTINGS=<file>` picks the file for any run. Test and
//! harness runs start from the defaults and only listen when
//! `RUSTUDIO_MCP=<port>` asks them to.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 44755;
/// Ports tried after the configured one when it is taken (another rustudio
/// window listens there).
pub const PORT_TRIES: u16 = 20;

/// What a tool does, for the panel's permission switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    /// Reads the place, Output, screenshots, Team Create status.
    Read,
    /// Changes the edit DataModel: properties, scripts, instances, Luau in
    /// edit, projects and models applied, plugins, undo.
    Edit,
    /// Play / Run / Stop, Luau in a Play DataModel, input, the camera.
    Play,
    /// Opens places (files, Roblox, Team Create) and saves copies.
    Places,
    /// Writes that reach a live Team Create server: any edit while the open
    /// place is live, committing / discarding script drafts.
    Live,
    /// Drives a connected Blender (Python, viewport, exports) and imports
    /// what it makes into the open place. Off until the person turns it on.
    Blender,
}

impl Group {
    pub const ALL: [Group; 6] = [Group::Read, Group::Edit, Group::Play, Group::Places, Group::Live, Group::Blender];

    pub fn key(self) -> &'static str {
        match self {
            Group::Read => "read",
            Group::Edit => "edit",
            Group::Play => "play",
            Group::Places => "places",
            Group::Live => "live",
            Group::Blender => "blender",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Group::Read => "Read the place",
            Group::Edit => "Edit the place",
            Group::Play => "Play and input",
            Group::Places => "Open and save places",
            Group::Live => "Live Team Create writes",
            Group::Blender => "Blender (3D models and VFX)",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Group::Read => "Explorer tree, properties, script source, Output, screenshots, profiler captures, Team Create status, Roblox badge info",
            Group::Edit => "Properties, scripts, instances, Luau in the edit DataModel, project folders and models, plugins, undo",
            Group::Play => "Play / Run / Stop, Luau on the Play server or client, keys and clicks, the camera",
            Group::Places => "Open a place file, a Roblox place or a Team Create session; save copies to files; upload assets and manage badges on Roblox",
            Group::Live => "Edits while the open place is a live Team Create session reach every collaborator; committing and discarding script drafts",
            Group::Blender => "Lets the AI run Python in a connected Blender, look at its viewport and bring exported models into this place. Turn on only when you want the AI to use Blender",
        }
    }
}

/// Which calls wait for the person to allow them in the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confirm {
    /// Nothing asks.
    Never,
    /// Writes to a live Team Create place ask.
    Live,
    /// Every call that changes something asks.
    Writes,
}

impl Confirm {
    pub fn label(self) -> &'static str {
        match self {
            Confirm::Never => "Never",
            Confirm::Live => "Live Team Create writes",
            Confirm::Writes => "Every write",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Groups {
    pub read: bool,
    pub edit: bool,
    pub play: bool,
    pub places: bool,
    pub live: bool,
    pub blender: bool,
}

impl Default for Groups {
    fn default() -> Self {
        // Live writes are off until the person turns them on.
        Groups { read: true, edit: true, play: true, places: true, live: false, blender: false }
    }
}

impl Groups {
    pub fn allows(&self, g: Group) -> bool {
        match g {
            Group::Read => self.read,
            Group::Edit => self.edit,
            Group::Play => self.play,
            Group::Places => self.places,
            Group::Live => self.live,
            Group::Blender => self.blender,
        }
    }

    pub fn get_mut(&mut self, g: Group) -> &mut bool {
        match g {
            Group::Read => &mut self.read,
            Group::Edit => &mut self.edit,
            Group::Play => &mut self.play,
            Group::Places => &mut self.places,
            Group::Live => &mut self.live,
            Group::Blender => &mut self.blender,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    pub enabled: bool,
    pub port: u16,
    /// Stable per-browser session id used for the Web MCP relay URL (`/__mcp/<session_id>`).
    pub session_id: String,
    /// Calls must carry `Authorization: Bearer <token>` (or OAuth 2.1 on Web).
    pub require_token: bool,
    pub token: String,
    pub groups: Groups,
    pub confirm: Confirm,
}

impl Default for McpSettings {
    fn default() -> Self {
        McpSettings {
            enabled: false,
            port: DEFAULT_PORT,
            session_id: String::new(),
            require_token: true,
            token: String::new(),
            groups: Groups::default(),
            confirm: Confirm::Live,
        }
    }
}

#[cfg(target_arch = "wasm32")]
const WEB_STORAGE_KEY: &str = "rustudio.mcp.settings.v1";

/// The settings file, when this run keeps settings.
pub fn path() -> Option<PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(p) = std::env::var_os("RUSTUDIO_MCP_SETTINGS") {
            return Some(PathBuf::from(p));
        }
        Some(rustudio_core::paths::config().join("rustudio").join("mcp.json"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

impl McpSettings {
    /// The saved settings (defaults when there are none), with a token (and
    /// web session id) made if there wasn't one.
    pub fn load(file: Option<&std::path::Path>) -> McpSettings {
        #[cfg(not(target_arch = "wasm32"))]
        let loaded = file
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| match serde_json::from_str::<McpSettings>(&t) {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("rustudio: ignoring the MCP settings ({e})");
                    None
                }
            });
        #[cfg(not(target_arch = "wasm32"))]
        let migrate = loaded.as_ref().is_some_and(|s| s.token.len() < 16 || s.session_id.len() < 12);
        #[cfg(not(target_arch = "wasm32"))]
        let mut s = loaded.unwrap_or_default();

        #[cfg(target_arch = "wasm32")]
        let mut s = {
            let _ = file;
            web_sys::window()
                .and_then(|w| w.local_storage().ok().flatten())
                .and_then(|st| st.get_item(WEB_STORAGE_KEY).ok().flatten())
                .and_then(|t| serde_json::from_str::<McpSettings>(&t).ok())
                .unwrap_or_default()
        };

        if s.token.len() < 16 {
            s.token = new_token();
        }
        if s.session_id.len() < 12 {
            s.session_id = new_session_id();
        }
        // Older native settings predate the relay. Persist a generated session
        // once so an already-configured remote client still works after restart.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(file) = file.filter(|_| migrate) {
            if let Err(e) = s.save(file) {
                eprintln!("rustudio: could not persist MCP settings migration ({e})");
            }
        }
        s
    }

    /// Whether `file` lacks this token or session id (no file yet, or one from
    /// before session ids). A file that can't be read is left as it is.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn identity_unsaved(&self, file: &std::path::Path) -> bool {
        match std::fs::read_to_string(file) {
            Ok(t) => serde_json::from_str::<McpSettings>(&t).is_ok_and(|kept| kept.token != self.token || kept.session_id != self.session_id),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(&self, file: &std::path::Path) -> Result<(), String> {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = file
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| std::ffi::OsString::from("mcp.json"));
        tmp_name.push(format!(".{}.{seq}.tmp", std::process::id()));
        let tmp = file.with_file_name(tmp_name);

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let write_res = opts
            .open(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", tmp.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", file.display()));
        }
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn save_web(&self) -> Result<(), String> {
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let storage = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .ok_or_else(|| "browser localStorage unavailable".to_string())?;
        storage
            .set_item(WEB_STORAGE_KEY, &text)
            .map_err(|e| format!("localStorage write failed: {e:?}"))
    }
}

fn fill_random(bytes: &mut [u8]) {
    #[cfg(target_arch = "wasm32")]
    {
        let ok = web_sys::window()
            .and_then(|w| w.crypto().ok())
            .and_then(|c| c.get_random_values_with_u8_array(bytes).ok())
            .is_some();
        if !ok {
            for b in bytes.iter_mut() {
                *b = (js_sys::Math::random() * 256.0) as u8;
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Read;
        let random = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(bytes))
            .is_ok();
        if !random {
            use sha2::Digest;
            let seed = format!(
                "{:?}{}{:p}",
                std::time::SystemTime::now(),
                std::process::id(),
                bytes.as_ptr()
            );
            let digest = sha2::Sha256::digest(seed.as_bytes());
            for (dst, src) in bytes.iter_mut().zip(digest.iter().cycle()) {
                *dst = *src;
            }
        }
    }
}

/// 32 hex digits from the system's random source.
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 16 hex digits for the Web MCP relay session URL.
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_live_writes_off_and_make_a_token() {
        let s = McpSettings::load(None);
        assert!(!s.enabled);
        assert!(s.groups.read && s.groups.edit && !s.groups.live);
        assert_eq!(s.confirm, Confirm::Live);
        assert_eq!(s.token.len(), 32);
        assert_ne!(s.token, new_token());
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-settings-{}", std::process::id()));
        let file = dir.join("mcp.json");
        let mut s = McpSettings::load(None);
        s.enabled = true;
        s.port = 45000;
        s.groups.live = true;
        s.confirm = Confirm::Writes;
        s.save(&file).unwrap();
        let back = McpSettings::load(Some(&file));
        assert_eq!(back, s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Unknown or missing keys fall back to defaults.
        std::fs::write(&file, r#"{"enabled": true, "future": 1}"#).unwrap();
        let partial = McpSettings::load(Some(&file));
        assert!(partial.enabled && partial.port == DEFAULT_PORT && partial.token.len() == 32);
        assert_eq!(partial, McpSettings::load(Some(&file)), "migration must keep the same relay URL and token");
        std::fs::write(&file, "{invalid").unwrap();
        let _ = McpSettings::load(Some(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{invalid");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Settings from before session ids got a new one, so a new address, at
    /// every start.
    #[test]
    fn an_address_made_for_old_settings_is_the_next_runs_too() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mcp.json");
        assert!(McpSettings::load(None).identity_unsaved(&file), "no file yet");
        std::fs::write(&file, r#"{"enabled": true, "token": "0123456789abcdef0123456789abcdef", "groups": {"live": true}}"#).unwrap();
        let run = || {
            let mut mcp = crate::mcp::Mcp::default();
            mcp.load_settings(Some(file.clone()));
            mcp.settings.clone()
        };
        let (first, second) = (run(), run());
        assert_eq!(first.session_id, second.session_id);
        assert_eq!(second.token, "0123456789abcdef0123456789abcdef");
        assert!(second.enabled && second.groups.live);
        // One that doesn't parse is the person's to repair.
        std::fs::write(&file, "{ broken").unwrap();
        run();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ broken");
        let _ = std::fs::remove_dir_all(dir);
    }
}
