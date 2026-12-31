//! Bring-Your-Own-Key (BYOK) LLM providers for Rustudio AI Assistant.
//!
//! Supports:
//! - Anthropic Messages API (`claude-sonnet-4-6`, `claude-opus-4-6`, `claude-haiku-4-5`, or any custom model)
//! - OpenAI & multiple OpenAI-compatible providers (Chat Completions `/chat/completions` and Responses `/responses`)
//! - Google Gemini (`gemini-2.5-pro`, `gemini-2.5-flash`, `gemini-3-flash-preview`, or any custom model)
//!
//! Works on BOTH native desktop (`ureq` streaming) and browser `wasm32` (`window.fetch` SSE streaming).
//! API keys are persisted separately from chat threads (with `0600` permissions on Unix) and never logged.

use std::collections::{HashMap, HashSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as J};

use rustudio_account::assistant::{
    ApiMessage, ContentBlock, StreamEvent, StreamMetadata, ToolDefinition,
};

pub const LOWER_INFERENCE_REFERRAL_URL: &str = "https://lowerinference.com/r/gse3zysh";
pub const LOWER_INFERENCE_BASE_URL: &str = "https://api.lowerinference.com/v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssistantProvider {
    #[default]
    Roblox,
    Anthropic,
    OpenAI,
    Gemini,
    Custom,
}

impl AssistantProvider {
    pub const ALL: [Self; 5] = [
        Self::Roblox,
        Self::Anthropic,
        Self::OpenAI,
        Self::Gemini,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Roblox => "Roblox",
            Self::Anthropic => "Anthropic",
            Self::OpenAI => "OpenAI",
            Self::Gemini => "Gemini",
            Self::Custom => "OpenAI-Compatible",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Roblox => "Roblox Assistant",
            Self::Anthropic => "Anthropic",
            Self::OpenAI => "OpenAI / Compatible",
            Self::Gemini => "Google Gemini",
            Self::Custom => "OpenAI-Compatible Provider",
        }
    }

    pub fn env_var(self) -> Option<&'static str> {
        match self {
            Self::Roblox | Self::Custom => None,
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::OpenAI => Some("OPENAI_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
        }
    }

    pub fn is_byok(self) -> bool {
        !matches!(self, Self::Roblox)
    }
}

/// Identifies a specific configured BYOK provider (either a built-in provider or a
/// user-added OpenAI-compatible provider by its stable ID).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProviderKey {
    Anthropic,
    OpenAI,
    Gemini,
    Custom(String),
}

impl ProviderKey {
    pub fn provider_kind(&self) -> AssistantProvider {
        match self {
            Self::Anthropic => AssistantProvider::Anthropic,
            Self::OpenAI => AssistantProvider::OpenAI,
            Self::Gemini => AssistantProvider::Gemini,
            Self::Custom(_) => AssistantProvider::Custom,
        }
    }
}

/// Wire API format for OpenAI and OpenAI-compatible endpoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiApiMode {
    #[default]
    ChatCompletions,
    Responses,
}

impl OpenAiApiMode {
    pub const ALL: [Self; 2] = [Self::ChatCompletions, Self::Responses];

    pub fn label(self) -> &'static str {
        match self {
            Self::ChatCompletions => "Chat Completions (/chat/completions)",
            Self::Responses => "Responses (/responses)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ChatCompletions => "Chat Completions",
            Self::Responses => "Responses",
        }
    }

    pub fn endpoint_suffix(self) -> &'static str {
        match self {
            Self::ChatCompletions => "/chat/completions",
            Self::Responses => "/responses",
        }
    }
}

/// Reasoning / thinking effort level requested from supporting models.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    #[default]
    Auto,
    Off,
    Low,
    Medium,
    High,
    Max,
}

impl ReasoningEffort {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Off,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Max,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Max => "Max",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Med",
            Self::High => "High",
            Self::Max => "Max",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "Use the model's default reasoning",
            Self::Off => "Disable thinking / reasoning",
            Self::Low => "Fast replies with light reasoning",
            Self::Medium => "Balanced reasoning depth and speed",
            Self::High => "Deeper reasoning for harder tasks",
            Self::Max => "Maximum reasoning effort (where supported)",
        }
    }
}

/// A user-defined OpenAI-compatible provider entry (e.g., OpenRouter, DeepSeek, Ollama, vLLM).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomOpenAiProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub api_mode: OpenAiApiMode,
}

impl Default for CustomOpenAiProvider {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            api_mode: OpenAiApiMode::ChatCompletions,
        }
    }
}

impl CustomOpenAiProvider {
    pub fn display_name(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        let url = self.base_url.trim();
        if !url.is_empty() {
            let no_scheme = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            if let Some(host) = no_scheme.split('/').next().filter(|h| !h.is_empty()) {
                return host.to_string();
            }
        }
        "OpenAI-Compatible".to_string()
    }
}

/// Normalizes an OpenAI-compatible base URL, stripping trailing slashes and any pasted
/// `/chat/completions` or `/responses` suffix so both requests and `/models` resolve cleanly.
pub fn normalize_openai_base_url(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/responses"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    if s.is_empty() {
        "https://api.openai.com/v1".to_string()
    } else {
        s
    }
}

fn is_local_openai_url(base_url: &str, allow_any_http: bool) -> bool {
    let base = base_url.trim().to_ascii_lowercase();
    if base.starts_with("http://localhost")
        || base.starts_with("http://127.0.0.1")
        || base.starts_with("http://[::1]")
        || base.starts_with("http://0.0.0.0")
        || base.starts_with("http://10.")
        || base.starts_with("http://192.168.")
        || base.starts_with("http://172.")
    {
        return true;
    }
    allow_any_http && base.starts_with("http://")
}

/// One model discovered dynamically from a provider's `/models` endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// Best-known context window (tokens) for a provider + model ID when `/models` does not report one.
pub fn known_context_window(provider: AssistantProvider, model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    match provider {
        AssistantProvider::Roblox => 128_000,
        AssistantProvider::Anthropic => {
            if m.contains("1m") {
                1_000_000
            } else {
                200_000
            }
        }
        AssistantProvider::Gemini => {
            if m.contains("1.5-pro") {
                2_097_152
            } else {
                1_048_576
            }
        }
        AssistantProvider::OpenAI | AssistantProvider::Custom => {
            if m.contains("gpt-4.1") {
                1_047_576
            } else if m.contains("gpt-5") {
                400_000
            } else if m.starts_with("o1")
                || m.starts_with("o3")
                || m.starts_with("o4")
                || m.contains("/o1")
                || m.contains("/o3")
                || m.contains("/o4")
            {
                200_000
            } else if m.contains("claude") {
                200_000
            } else if m.contains("gemini") {
                1_048_576
            } else if m.contains("deepseek") {
                128_000
            } else if m.contains("gpt-4o") || m.contains("gpt-4-turbo") {
                128_000
            } else if m.contains("qwen") || m.contains("llama-3") || m.contains("mistral") {
                131_072
            } else if m.starts_with("gpt-4") {
                8_192
            } else {
                128_000
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ByokConfig {
    pub provider: AssistantProvider,
    pub anthropic_api_key: String,
    pub anthropic_model: String,
    pub openai_api_key: String,
    pub openai_model: String,
    pub openai_base_url: String,
    pub openai_api_mode: OpenAiApiMode,
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub active_custom_provider_id: String,
    pub custom_providers: Vec<CustomOpenAiProvider>,
    pub reasoning_effort: ReasoningEffort,
}

impl Default for ByokConfig {
    fn default() -> Self {
        Self {
            provider: AssistantProvider::Roblox,
            anthropic_api_key: String::new(),
            anthropic_model: String::new(),
            openai_api_key: String::new(),
            openai_model: String::new(),
            openai_base_url: "https://api.openai.com/v1".into(),
            openai_api_mode: OpenAiApiMode::ChatCompletions,
            gemini_api_key: String::new(),
            gemini_model: String::new(),
            active_custom_provider_id: String::new(),
            custom_providers: Vec::new(),
            reasoning_effort: ReasoningEffort::Auto,
        }
    }
}

impl ByokConfig {
    pub fn active_provider_key(&self) -> Option<ProviderKey> {
        match self.provider {
            AssistantProvider::Roblox => None,
            AssistantProvider::Anthropic => Some(ProviderKey::Anthropic),
            AssistantProvider::OpenAI => Some(ProviderKey::OpenAI),
            AssistantProvider::Gemini => Some(ProviderKey::Gemini),
            AssistantProvider::Custom => {
                if !self.active_custom_provider_id.is_empty()
                    && self
                        .custom_providers
                        .iter()
                        .any(|p| p.id == self.active_custom_provider_id)
                {
                    Some(ProviderKey::Custom(self.active_custom_provider_id.clone()))
                } else {
                    self.custom_providers
                        .first()
                        .map(|p| ProviderKey::Custom(p.id.clone()))
                }
            }
        }
    }

    pub fn all_byok_keys(&self) -> Vec<ProviderKey> {
        let mut keys = vec![
            ProviderKey::Anthropic,
            ProviderKey::OpenAI,
            ProviderKey::Gemini,
        ];
        for p in &self.custom_providers {
            if !p.id.is_empty() {
                keys.push(ProviderKey::Custom(p.id.clone()));
            }
        }
        keys
    }

    pub fn custom_provider(&self, id: &str) -> Option<&CustomOpenAiProvider> {
        self.custom_providers.iter().find(|p| p.id == id)
    }

    pub fn custom_provider_mut(&mut self, id: &str) -> Option<&mut CustomOpenAiProvider> {
        self.custom_providers.iter_mut().find(|p| p.id == id)
    }

    pub fn add_custom_provider(&mut self) -> String {
        let mut next = self.custom_providers.len() + 1;
        let id = loop {
            let cand = format!("custom-{next}");
            if !self.custom_providers.iter().any(|p| p.id == cand) {
                break cand;
            }
            next += 1;
        };
        self.custom_providers.push(CustomOpenAiProvider {
            id: id.clone(),
            name: format!("Custom Provider {next}"),
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            api_mode: OpenAiApiMode::ChatCompletions,
        });
        id
    }

    /// Returns `true` if LowerInference is already configured as the OpenAI base
    /// URL or as one of the custom OpenAI-compatible providers.
    pub fn has_lower_inference_provider(&self) -> bool {
        self.openai_base_url
            .to_ascii_lowercase()
            .contains("lowerinference.com")
            || self.custom_providers.iter().any(|p| {
                p.base_url
                    .to_ascii_lowercase()
                    .contains("lowerinference.com")
            })
    }

    /// Adds a pre-filled LowerInference OpenAI-compatible provider entry (or
    /// returns the existing entry's ID if one already points to lowerinference.com).
    pub fn add_lower_inference_provider(&mut self) -> String {
        if let Some(existing) = self.custom_providers.iter().find(|p| {
            p.base_url
                .to_ascii_lowercase()
                .contains("lowerinference.com")
        }) {
            return existing.id.clone();
        }
        let id = if !self.custom_providers.iter().any(|p| p.id == "lowerinference") {
            "lowerinference".to_string()
        } else {
            let mut next = 2usize;
            loop {
                let cand = format!("lowerinference-{next}");
                if !self.custom_providers.iter().any(|p| p.id == cand) {
                    break cand;
                }
                next += 1;
            }
        };
        self.custom_providers.push(CustomOpenAiProvider {
            id: id.clone(),
            name: "LowerInference".into(),
            base_url: LOWER_INFERENCE_BASE_URL.into(),
            api_key: String::new(),
            model: String::new(),
            api_mode: OpenAiApiMode::ChatCompletions,
        });
        id
    }

    pub fn remove_custom_provider(&mut self, id: &str) {
        self.custom_providers.retain(|p| p.id != id);
        if self.provider == AssistantProvider::Custom && self.active_custom_provider_id == id {
            self.active_custom_provider_id.clear();
            if let Some(next_key) = self
                .all_byok_keys()
                .into_iter()
                .find(|k| self.has_credentials_for_key(k))
            {
                self.select_provider_key(Some(&next_key), None);
            } else {
                self.provider = AssistantProvider::Roblox;
            }
        }
    }

    pub fn select_provider_key(&mut self, key: Option<&ProviderKey>, model: Option<String>) {
        match key {
            None => {
                self.provider = AssistantProvider::Roblox;
            }
            Some(ProviderKey::Anthropic) => {
                self.provider = AssistantProvider::Anthropic;
                if let Some(m) = model {
                    self.anthropic_model = m;
                }
            }
            Some(ProviderKey::OpenAI) => {
                self.provider = AssistantProvider::OpenAI;
                if let Some(m) = model {
                    self.openai_model = m;
                }
            }
            Some(ProviderKey::Gemini) => {
                self.provider = AssistantProvider::Gemini;
                if let Some(m) = model {
                    self.gemini_model = m;
                }
            }
            Some(ProviderKey::Custom(id)) => {
                self.provider = AssistantProvider::Custom;
                self.active_custom_provider_id = id.clone();
                if let Some(m) = model {
                    if let Some(p) = self.custom_provider_mut(id) {
                        p.model = m;
                    }
                }
            }
        }
    }

    pub fn active_provider_label(&self) -> String {
        match self.active_provider_key() {
            Some(key) => self.provider_label(&key),
            None => AssistantProvider::Roblox.label().to_string(),
        }
    }

    pub fn provider_label(&self, key: &ProviderKey) -> String {
        match key {
            ProviderKey::Anthropic => AssistantProvider::Anthropic.label().to_string(),
            ProviderKey::OpenAI => AssistantProvider::OpenAI.label().to_string(),
            ProviderKey::Gemini => AssistantProvider::Gemini.label().to_string(),
            ProviderKey::Custom(id) => self
                .custom_provider(id)
                .map(CustomOpenAiProvider::display_name)
                .unwrap_or_else(|| AssistantProvider::Custom.label().to_string()),
        }
    }

    pub fn active_model(&self) -> &str {
        match self.provider {
            AssistantProvider::Roblox => "auto",
            AssistantProvider::Anthropic => self.anthropic_model.trim(),
            AssistantProvider::OpenAI => self.openai_model.trim(),
            AssistantProvider::Gemini => self.gemini_model.trim(),
            AssistantProvider::Custom => self
                .custom_provider(&self.active_custom_provider_id)
                .or_else(|| self.custom_providers.first())
                .map(|p| p.model.trim())
                .unwrap_or(""),
        }
    }

    pub fn model_for_key(&self, key: &ProviderKey) -> &str {
        match key {
            ProviderKey::Anthropic => self.anthropic_model.trim(),
            ProviderKey::OpenAI => self.openai_model.trim(),
            ProviderKey::Gemini => self.gemini_model.trim(),
            ProviderKey::Custom(id) => self
                .custom_provider(id)
                .map(|p| p.model.trim())
                .unwrap_or(""),
        }
    }

    pub fn set_model_for_key(&mut self, key: &ProviderKey, model: String) {
        match key {
            ProviderKey::Anthropic => self.anthropic_model = model,
            ProviderKey::OpenAI => self.openai_model = model,
            ProviderKey::Gemini => self.gemini_model = model,
            ProviderKey::Custom(id) => {
                if let Some(p) = self.custom_provider_mut(id) {
                    p.model = model;
                }
            }
        }
    }

    /// Whether `key` has a configured API key (or local OpenAI-compatible URL).
    pub fn has_credentials_for_key(&self, key: &ProviderKey) -> bool {
        match key {
            ProviderKey::Anthropic | ProviderKey::Gemini => {
                self.effective_api_key_for_key(key).is_some()
            }
            ProviderKey::OpenAI => {
                self.effective_api_key_for_key(key).is_some()
                    || is_local_openai_url(&self.openai_base_url, false)
            }
            ProviderKey::Custom(id) => self.custom_provider(id).is_some_and(|p| {
                let has_url = !p.base_url.trim().is_empty();
                has_url
                    && (!p.api_key.trim().is_empty()
                        || is_local_openai_url(&p.base_url, true))
            }),
        }
    }

    /// Stable fingerprint of a provider's credentials + endpoint, used to detect key edits.
    pub fn credential_fingerprint_for_key(&self, key: &ProviderKey) -> String {
        let api_key = self.effective_api_key_for_key(key).unwrap_or_default();
        let tail: String = api_key.chars().rev().take(8).collect();
        match key {
            ProviderKey::OpenAI => {
                format!(
                    "{}|{}|{}",
                    normalize_openai_base_url(&self.openai_base_url),
                    api_key.len(),
                    tail
                )
            }
            ProviderKey::Custom(id) => {
                let base = self
                    .custom_provider(id)
                    .map(|p| normalize_openai_base_url(&p.base_url))
                    .unwrap_or_default();
                format!("custom:{id}|{base}|{}|{tail}", api_key.len())
            }
            ProviderKey::Anthropic | ProviderKey::Gemini => {
                format!("{}|{tail}", api_key.len())
            }
        }
    }

    /// Returns the effective API key for `key` (saved config, or env var fallback on native).
    pub fn effective_api_key_for_key(&self, key: &ProviderKey) -> Option<String> {
        let saved = match key {
            ProviderKey::Anthropic => self.anthropic_api_key.trim(),
            ProviderKey::OpenAI => self.openai_api_key.trim(),
            ProviderKey::Gemini => self.gemini_api_key.trim(),
            ProviderKey::Custom(id) => self
                .custom_provider(id)
                .map(|p| p.api_key.trim())
                .unwrap_or(""),
        };
        if !saved.is_empty() {
            return Some(saved.to_string());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(var) = key.provider_kind().env_var() {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    pub fn has_env_key(&self, provider: AssistantProvider) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(var) = provider.env_var() {
            return std::env::var(var).is_ok_and(|v| !v.trim().is_empty());
        }
        let _ = provider;
        false
    }

    /// Whether the active BYOK provider has credentials and a selected model.
    pub fn is_byok_ready(&self) -> bool {
        self.active_provider_key()
            .is_some_and(|k| self.has_credentials_for_key(&k) && !self.active_model().is_empty())
    }

    pub fn short_pill_label(&self) -> String {
        match self.provider {
            AssistantProvider::Roblox => "Roblox".into(),
            _ => {
                let m = self.active_model();
                if m.is_empty() {
                    return format!("Select {} model", self.active_provider_label());
                }
                let tail = m.rsplit('/').next().unwrap_or(m);
                if tail.chars().count() > 24 {
                    let mut s: String = tail.chars().take(23).collect();
                    s.push('…');
                    s
                } else {
                    tail.to_string()
                }
            }
        }
    }

    pub fn load() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(p) = config_path() else {
                return Self::default();
            };
            let Ok(raw) = std::fs::read_to_string(p) else {
                return Self::default();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let Some(raw) = rustudio_account::store::load_str("rustudio_assistant_byok_v1") else {
                return Self::default();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }
    }

    pub fn save(&self) {
        let Ok(json_str) = serde_json::to_string_pretty(self) else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(p) = config_path() else { return };
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&p, json_str).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            rustudio_account::store::save_str("rustudio_assistant_byok_v1", &json_str);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn config_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("rustudio").join("assistant_byok.json"))
}

/// Builds a concise, high-signal system prompt for BYOK models with full Rustudio MCP access.
pub fn build_byok_system_prompt(plan_mode: bool) -> String {
    let mode_guidance = if plan_mode {
        "You are currently in PLAN mode (read-only). Inspect the place thoroughly using read tools, ask clarifying questions with `ask_questions` if needed, and present a clear implementation plan using `finalize_plan` (and `update_plan`). Do not attempt mutating actions."
    } else {
        "You are in AGENT mode with FULL Rustudio MCP tool access. You can inspect the DataModel, read/grep/edit scripts (`multi_edit` or `set_source`), create/modify/clone/move/delete instances (`create_instance`, `set_properties`, `clone_instance`, `move_instance`, `delete_instances`), run Luau in Edit/Server/Client (`run_luau`), start/stop Play & Run sessions (`play`, `stop`), move the camera (`set_camera`), capture viewport screenshots (`screenshot`), read Output logs (`read_output`), run live MicroProfiler captures (`capture_profile`), manage Team Create drafts, and (when signed in to Roblox) search/insert Creator Store assets (`search_asset`, `insert_asset`) as well as generate 3D assets directly with Roblox AI (`generate_procedural_model`, `generate_mesh`, `generate_material`, `generate_texture`)."
    };
    format!(
        "You are an expert Roblox game development AI assistant embedded inside Rustudio (a native Roblox Studio editor).\n\
         {mode_guidance}\n\n\
         Guidelines:\n\
         - Always inspect the place before making assumptions about existing instances or scripts.\n\
         - Prefer `multi_edit` for surgical edits to existing scripts, and `set_properties` / `create_instance` / `run_luau` for 3D scene edits.\n\
         - Use Luau best practices (strict types where helpful, `task.wait`/`task.spawn`, proper client/server separation, `ReplicatedStorage` RemoteEvents/RemoteFunctions).\n\
         - After making visual or gameplay changes, you can verify with `screenshot`, `play`, and `read_output`.\n\
         - Keep responses clear, concise, and grounded in what you actually observed from tool outputs."
    )
}

// ---------------------------------------------------------------------------
// Provider Request Builders
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SseProtocol {
    Anthropic,
    OpenAiChat,
    OpenAiResponses,
    Gemini,
}

struct PreparedRequest {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    model_name: String,
    protocol: SseProtocol,
    provider_label: String,
}

fn prepare_request(
    cfg: &ByokConfig,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
) -> Result<PreparedRequest, String> {
    let model = cfg.active_model().to_string();
    let effort = cfg.reasoning_effort;
    let key = cfg
        .active_provider_key()
        .ok_or("BYOK request called with Roblox provider")?;
    let provider_label = cfg.provider_label(&key);

    match &key {
        ProviderKey::Anthropic => {
            let api_key = cfg
                .effective_api_key_for_key(&key)
                .ok_or("Missing Anthropic API key. Open Assistant settings to add it.")?;
            let body = build_anthropic_body(&model, system, messages, tools, effort);
            #[allow(unused_mut)]
            let mut headers = vec![
                ("x-api-key".into(), api_key),
                ("anthropic-version".into(), "2023-06-01".into()),
                ("content-type".into(), "application/json".into()),
            ];
            #[cfg(target_arch = "wasm32")]
            headers.push(("anthropic-dangerous-direct-browser-access".into(), "true".into()));
            Ok(PreparedRequest {
                url: "https://api.anthropic.com/v1/messages".into(),
                headers,
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
                protocol: SseProtocol::Anthropic,
                provider_label,
            })
        }
        ProviderKey::OpenAI | ProviderKey::Custom(_) => {
            let (raw_base, api_mode) = match &key {
                ProviderKey::OpenAI => (cfg.openai_base_url.as_str(), cfg.openai_api_mode),
                ProviderKey::Custom(id) => {
                    let p = cfg
                        .custom_provider(id)
                        .ok_or("Selected custom OpenAI-compatible provider no longer exists.")?;
                    (p.base_url.as_str(), p.api_mode)
                }
                _ => unreachable!(),
            };
            let base = normalize_openai_base_url(raw_base);
            let api_key = cfg.effective_api_key_for_key(&key);
            let (body, protocol) = match api_mode {
                OpenAiApiMode::ChatCompletions => (
                    build_openai_body(&model, system, messages, tools, effort),
                    SseProtocol::OpenAiChat,
                ),
                OpenAiApiMode::Responses => (
                    build_openai_responses_body(&model, system, messages, tools, effort),
                    SseProtocol::OpenAiResponses,
                ),
            };
            #[allow(unused_mut)]
            let mut headers = vec![("Content-Type".into(), "application/json".into())];
            if let Some(k) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {k}")));
            }
            Ok(PreparedRequest {
                url: format!("{base}{}", api_mode.endpoint_suffix()),
                headers,
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
                protocol,
                provider_label,
            })
        }
        ProviderKey::Gemini => {
            let api_key = cfg
                .effective_api_key_for_key(&key)
                .ok_or("Missing Google Gemini API key. Open Assistant settings to add it.")?;
            let body = build_gemini_body(&model, system, messages, tools, effort);
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse"
            );
            Ok(PreparedRequest {
                url,
                headers: vec![
                    ("x-goog-api-key".into(), api_key),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
                protocol: SseProtocol::Gemini,
                provider_label,
            })
        }
    }
}

fn openai_reasoning_effort_str(model: &str, effort: ReasoningEffort) -> Option<&'static str> {
    let m = model.trim().to_ascii_lowercase();
    let is_o_series = m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("/o1")
        || m.contains("/o3")
        || m.contains("/o4");
    match effort {
        ReasoningEffort::Auto => None,
        ReasoningEffort::Off => {
            if is_o_series {
                None
            } else {
                Some("none")
            }
        }
        ReasoningEffort::Low => Some("low"),
        ReasoningEffort::Medium => Some("medium"),
        ReasoningEffort::High => Some("high"),
        ReasoningEffort::Max => {
            if m.contains("gpt-5") || m.contains("codex") {
                Some("xhigh")
            } else {
                Some("high")
            }
        }
    }
}

fn build_anthropic_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    effort: ReasoningEffort,
) -> J {
    let mut api_msgs: Vec<J> = Vec::new();
    for msg in messages {
        let mut content: Vec<J> = Vec::new();
        for blk in &msg.content {
            match blk {
                ContentBlock::Text { text } => {
                    if !text.is_empty() {
                        content.push(json!({ "type": "text", "text": text }));
                    }
                }
                ContentBlock::Thinking { thinking, signature } => {
                    if !thinking.is_empty() && !signature.is_empty() {
                        content.push(json!({
                            "type": "thinking",
                            "thinking": thinking,
                            "signature": signature
                        }));
                    }
                }
                ContentBlock::ToolUse { id, name, input, .. } => {
                    content.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input
                    }));
                }
                ContentBlock::ToolResult {
                    id,
                    content: items,
                    is_error,
                    ..
                } => {
                    let mut tr_blocks = Vec::new();
                    for item in items {
                        if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                            if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                let mime = item
                                    .get("mimeType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("image/jpeg");
                                tr_blocks.push(json!({
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": mime,
                                        "data": data
                                    }
                                }));
                            }
                        } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                            tr_blocks.push(json!({ "type": "text", "text": t }));
                        }
                    }
                    if tr_blocks.is_empty() {
                        tr_blocks.push(json!({ "type": "text", "text": "OK" }));
                    }
                    content.push(json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": tr_blocks,
                        "is_error": is_error.unwrap_or(false)
                    }));
                }
                ContentBlock::Image { mime_type, data } => {
                    content.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": data
                        }
                    }));
                }
            }
        }
        if !content.is_empty() {
            api_msgs.push(json!({ "role": msg.role, "content": content }));
        }
    }

    let api_tools: Vec<J> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema
            })
        })
        .collect();

    let m_lc = model.trim().to_ascii_lowercase();
    let is_adaptive_claude = m_lc.contains("4-6") || m_lc.contains("4.6");
    let max_tokens: u32 = match effort {
        ReasoningEffort::Auto | ReasoningEffort::Off => 8192,
        ReasoningEffort::Low => {
            if is_adaptive_claude {
                16_384
            } else {
                10_240
            }
        }
        ReasoningEffort::Medium => 16_384,
        ReasoningEffort::High => 24_576,
        ReasoningEffort::Max => {
            if is_adaptive_claude {
                32_768
            } else {
                40_960
            }
        }
    };

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "stream": true,
        "system": system,
        "messages": api_msgs,
    });
    match effort {
        ReasoningEffort::Auto => {}
        ReasoningEffort::Off => {
            body["thinking"] = json!({ "type": "disabled" });
        }
        ReasoningEffort::Low | ReasoningEffort::Medium | ReasoningEffort::High | ReasoningEffort::Max => {
            if is_adaptive_claude {
                let eff = match effort {
                    ReasoningEffort::Low => "low",
                    ReasoningEffort::Medium => "medium",
                    ReasoningEffort::High => "high",
                    ReasoningEffort::Max => "max",
                    _ => "medium",
                };
                body["thinking"] = json!({ "type": "adaptive" });
                body["output_config"] = json!({ "effort": eff });
            } else {
                let budget: u32 = match effort {
                    ReasoningEffort::Low => 2_048,
                    ReasoningEffort::Medium => 8_192,
                    ReasoningEffort::High => 16_384,
                    ReasoningEffort::Max => 32_768,
                    _ => 8_192,
                };
                body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            }
        }
    }
    if !api_tools.is_empty() {
        body["tools"] = json!(api_tools);
    }
    body
}

fn build_openai_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    effort: ReasoningEffort,
) -> J {
    let mut api_msgs: Vec<J> = Vec::new();
    if !system.trim().is_empty() {
        api_msgs.push(json!({ "role": "system", "content": system }));
    }

    for msg in messages {
        if msg.role == "assistant" {
            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => text_parts.push(text.as_str()),
                    ContentBlock::ToolUse { id, name, input, .. } => {
                        let args_str = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
                        tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": args_str }
                        }));
                    }
                    _ => {}
                }
            }
            let mut m = json!({ "role": "assistant" });
            let joined = text_parts.join("\n");
            if !joined.is_empty() {
                m["content"] = json!(joined);
            } else if !tool_calls.is_empty() {
                m["content"] = J::Null;
            }
            if !tool_calls.is_empty() {
                m["tool_calls"] = json!(tool_calls);
            }
            if m.get("content").is_some() || m.get("tool_calls").is_some() {
                api_msgs.push(m);
            }
        } else {
            let mut user_parts: Vec<J> = Vec::new();
            let mut tool_msgs: Vec<J> = Vec::new();
            let mut followup_images: Vec<J> = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => {
                        user_parts.push(json!({ "type": "text", "text": text }));
                    }
                    ContentBlock::Image { mime_type, data } => {
                        user_parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime_type};base64,{data}") }
                        }));
                    }
                    ContentBlock::ToolResult { id, content, .. } => {
                        let mut text_lines = Vec::new();
                        for item in content {
                            match item.get("type").and_then(|v| v.as_str()) {
                                Some("text") => {
                                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                        text_lines.push(t.to_string());
                                    }
                                }
                                Some("image") => {
                                    if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                        let mime = item
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/jpeg");
                                        followup_images.push(json!({
                                            "type": "image_url",
                                            "image_url": { "url": format!("data:{mime};base64,{data}") }
                                        }));
                                        text_lines.push("[Viewport screenshot attached in following image]".into());
                                    }
                                }
                                _ => {}
                            }
                        }
                        let joined = if text_lines.is_empty() {
                            "OK".into()
                        } else {
                            text_lines.join("\n")
                        };
                        tool_msgs.push(json!({
                            "role": "tool",
                            "tool_call_id": id,
                            "content": joined
                        }));
                    }
                    _ => {}
                }
            }
            api_msgs.extend(tool_msgs);
            if !followup_images.is_empty() {
                let mut parts = vec![json!({
                    "type": "text",
                    "text": "Here is the captured viewport screenshot from the tool call above:"
                })];
                parts.extend(followup_images);
                api_msgs.push(json!({ "role": "user", "content": parts }));
            }
            if !user_parts.is_empty() {
                if user_parts.len() == 1 && user_parts[0].get("type").and_then(|v| v.as_str()) == Some("text") {
                    api_msgs.push(json!({
                        "role": "user",
                        "content": user_parts[0]["text"]
                    }));
                } else {
                    api_msgs.push(json!({ "role": "user", "content": user_parts }));
                }
            }
        }
    }

    let api_tools: Vec<J> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": api_msgs,
    });
    if let Some(eff) = openai_reasoning_effort_str(model, effort) {
        body["reasoning_effort"] = json!(eff);
    }
    if !api_tools.is_empty() {
        body["tools"] = json!(api_tools);
    }
    body
}

fn build_openai_responses_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    effort: ReasoningEffort,
) -> J {
    let mut input_items: Vec<J> = Vec::new();

    for msg in messages {
        if msg.role == "assistant" {
            let mut text_parts = Vec::new();
            let mut fn_calls = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => {
                        text_parts.push(text.as_str());
                    }
                    ContentBlock::ToolUse {
                        id, name, input, ..
                    } => {
                        let args_str = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
                        fn_calls.push(json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": args_str
                        }));
                    }
                    _ => {}
                }
            }
            let joined = text_parts.join("\n");
            if !joined.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": joined }]
                }));
            }
            input_items.extend(fn_calls);
        } else {
            let mut user_parts: Vec<J> = Vec::new();
            let mut tool_outputs: Vec<J> = Vec::new();
            let mut followup_images: Vec<J> = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => {
                        user_parts.push(json!({ "type": "input_text", "text": text }));
                    }
                    ContentBlock::Image { mime_type, data } => {
                        user_parts.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:{mime_type};base64,{data}")
                        }));
                    }
                    ContentBlock::ToolResult { id, content, .. } => {
                        let mut text_lines = Vec::new();
                        for item in content {
                            match item.get("type").and_then(|v| v.as_str()) {
                                Some("text") => {
                                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                        text_lines.push(t.to_string());
                                    }
                                }
                                Some("image") => {
                                    if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                        let mime = item
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/jpeg");
                                        followup_images.push(json!({
                                            "type": "input_image",
                                            "image_url": format!("data:{mime};base64,{data}")
                                        }));
                                        text_lines.push(
                                            "[Viewport screenshot attached in following image]"
                                                .into(),
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                        let joined = if text_lines.is_empty() {
                            "OK".into()
                        } else {
                            text_lines.join("\n")
                        };
                        tool_outputs.push(json!({
                            "type": "function_call_output",
                            "call_id": id,
                            "output": joined
                        }));
                    }
                    _ => {}
                }
            }
            input_items.extend(tool_outputs);
            if !followup_images.is_empty() {
                let mut parts = vec![json!({
                    "type": "input_text",
                    "text": "Here is the captured viewport screenshot from the tool call above:"
                })];
                parts.extend(followup_images);
                input_items.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": parts
                }));
            }
            if !user_parts.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": user_parts
                }));
            }
        }
    }

    let api_tools: Vec<J> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "stream": true,
        "input": input_items,
    });
    if !system.trim().is_empty() {
        body["instructions"] = json!(system);
    }
    if let Some(eff) = openai_reasoning_effort_str(model, effort) {
        body["reasoning"] = json!({ "effort": eff });
    }
    if !api_tools.is_empty() {
        body["tools"] = json!(api_tools);
    }
    body
}

fn build_gemini_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    effort: ReasoningEffort,
) -> J {
    let mut contents: Vec<J> = Vec::new();
    for msg in messages {
        let role = if msg.role == "assistant" { "model" } else { "user" };
        let mut parts: Vec<J> = Vec::new();
        for blk in &msg.content {
            match blk {
                ContentBlock::Text { text } if !text.is_empty() => {
                    parts.push(json!({ "text": text }));
                }
                ContentBlock::Image { mime_type, data } => {
                    parts.push(json!({
                        "inlineData": { "mimeType": mime_type, "data": data }
                    }));
                }
                ContentBlock::ToolUse {
                    name,
                    input,
                    thought_signature,
                    ..
                } => {
                    let mut p = json!({
                        "functionCall": { "name": name, "args": input }
                    });
                    if let Some(sig) = thought_signature {
                        if !sig.is_empty() {
                            p["thoughtSignature"] = json!(sig);
                        }
                    }
                    parts.push(p);
                }
                ContentBlock::ToolResult { name, content, .. } => {
                    let mut text_parts = Vec::new();
                    let mut extra_imgs = Vec::new();
                    for item in content {
                        match item.get("type").and_then(|v| v.as_str()) {
                            Some("text") => {
                                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                    text_parts.push(t.to_string());
                                }
                            }
                            Some("image") => {
                                if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                    let mime = item
                                        .get("mimeType")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("image/jpeg");
                                    extra_imgs.push(json!({
                                        "inlineData": { "mimeType": mime, "data": data }
                                    }));
                                }
                            }
                            _ => {}
                        }
                    }
                    let joined = if text_parts.is_empty() {
                        "OK".into()
                    } else {
                        text_parts.join("\n")
                    };
                    parts.push(json!({
                        "functionResponse": {
                            "name": name,
                            "response": { "result": joined }
                        }
                    }));
                    parts.extend(extra_imgs);
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            contents.push(json!({ "role": role, "parts": parts }));
        }
    }

    let mut body = json!({ "contents": contents });
    if !system.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if effort != ReasoningEffort::Auto {
        let m_lc = model.trim().to_ascii_lowercase();
        let thinking_cfg = if m_lc.contains("gemini-3") {
            match effort {
                ReasoningEffort::Off => json!({ "thinkingLevel": "MINIMAL" }),
                ReasoningEffort::Low => json!({ "thinkingLevel": "LOW", "includeThoughts": true }),
                ReasoningEffort::Medium => {
                    json!({ "thinkingLevel": "MEDIUM", "includeThoughts": true })
                }
                ReasoningEffort::High | ReasoningEffort::Max => {
                    json!({ "thinkingLevel": "HIGH", "includeThoughts": true })
                }
                ReasoningEffort::Auto => unreachable!(),
            }
        } else {
            match effort {
                ReasoningEffort::Off => json!({ "thinkingBudget": 0 }),
                ReasoningEffort::Low => json!({ "thinkingBudget": 1024, "includeThoughts": true }),
                ReasoningEffort::Medium => {
                    json!({ "thinkingBudget": 8192, "includeThoughts": true })
                }
                ReasoningEffort::High => {
                    json!({ "thinkingBudget": 16384, "includeThoughts": true })
                }
                ReasoningEffort::Max => {
                    json!({ "thinkingBudget": 24576, "includeThoughts": true })
                }
                ReasoningEffort::Auto => unreachable!(),
            }
        };
        body["generationConfig"] = json!({ "thinkingConfig": thinking_cfg });
    }
    if !tools.is_empty() {
        let decls: Vec<J> = tools
            .iter()
            .map(|t| {
                let mut decl = json!({
                    "name": t.name,
                    "description": t.description,
                });
                let params = sanitize_gemini_schema(&t.input_schema);
                if !is_empty_gemini_object(&params) {
                    decl["parameters"] = params;
                }
                decl
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
    }
    body
}

fn normalize_gemini_type(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "string" => Some("string"),
        "number" => Some("number"),
        "integer" => Some("integer"),
        "boolean" => Some("boolean"),
        "array" => Some("array"),
        "object" => Some("object"),
        _ => None,
    }
}

fn infer_gemini_type_from_values(values: &[J]) -> &'static str {
    if values.is_empty() {
        return "string";
    }
    if values.iter().all(J::is_string) {
        "string"
    } else if values.iter().all(|v| v.is_i64() || v.is_u64()) {
        "integer"
    } else if values.iter().all(J::is_number) {
        "number"
    } else if values.iter().all(J::is_boolean) {
        "boolean"
    } else if values.iter().all(J::is_array) {
        "array"
    } else if values.iter().all(J::is_object) {
        "object"
    } else {
        "string"
    }
}

fn format_schema_value(v: &J) -> String {
    match v {
        J::String(s) => s.clone(),
        J::Number(n) => n.to_string(),
        J::Bool(b) => b.to_string(),
        J::Null => "null".into(),
        other => other.to_string(),
    }
}

fn contains_value_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = haystack[idx..]
            .chars()
            .next()
            .map_or(haystack.len(), |c| idx + c.len_utf8());
    }
    false
}

fn append_allowed_values_note(description: &mut Option<String>, values: &[J]) {
    if values.is_empty() {
        return;
    }
    let formatted: Vec<String> = values.iter().map(format_schema_value).collect();
    if let Some(desc) = description.as_deref() {
        if formatted.iter().all(|v| contains_value_token(desc, v)) {
            return;
        }
    }
    let note = if formatted.len() == 1 {
        format!("Allowed value: {}.", formatted[0])
    } else {
        format!("Allowed values: {}.", formatted.join(", "))
    };
    let merged = match description.as_deref().map(str::trim_end) {
        Some(d) if !d.is_empty() => {
            if d.ends_with('.') || d.ends_with('!') || d.ends_with('?') {
                format!("{d} {note}")
            } else {
                format!("{d}. {note}")
            }
        }
        _ => note,
    };
    *description = Some(merged);
}

fn is_empty_gemini_object(schema: &J) -> bool {
    let Some(map) = schema.as_object() else {
        return false;
    };
    let is_obj_or_untyped = match map.get("type").and_then(|v| v.as_str()) {
        Some(t) => t.eq_ignore_ascii_case("object"),
        None => true,
    };
    if !is_obj_or_untyped {
        return false;
    }
    match map.get("properties") {
        None => true,
        Some(J::Object(props)) => props.is_empty(),
        Some(_) => false,
    }
}

/// Normalizes JSON Schema for Gemini's strict OpenAPI 3.0 `Schema` subset
/// (`google.ai.generativelanguage.v1beta.Schema`):
/// - Unwraps `oneOf` / `anyOf` and union `type` arrays.
/// - Strips unsupported JSON Schema keywords (`additionalProperties`, `$schema`, `default`,
///   `const`, `minimum`, `maximum`, etc.) via an explicit allowlist.
/// - Guarantees `enum` only appears on `string` schemas with non-empty string elements
///   (Gemini REST API rejects non-string `enum` values with HTTP 400); non-string enums
///   are stripped and their allowed values are preserved in `description`.
/// - Strips empty `properties` / `required` on objects and ensures `array` schemas have `items`.
pub fn sanitize_gemini_schema(v: &J) -> J {
    match v {
        J::Object(map) => {
            if let Some(variants) = map
                .get("oneOf")
                .or_else(|| map.get("anyOf"))
                .and_then(|x| x.as_array())
            {
                if !variants.is_empty() {
                    let has_null = variants.iter().any(|b| {
                        b.get("type")
                            .and_then(|t| t.as_str())
                            .is_some_and(|s| s.eq_ignore_ascii_case("null"))
                    });
                    let chosen = variants
                        .iter()
                        .find(|b| {
                            !b.get("type")
                                .and_then(|t| t.as_str())
                                .is_some_and(|s| s.eq_ignore_ascii_case("null"))
                        })
                        .unwrap_or(&variants[0]);
                    let mut branch = sanitize_gemini_schema(chosen);
                    if let Some(bobj) = branch.as_object_mut() {
                        if !bobj.contains_key("description") {
                            if let Some(desc) = map.get("description").and_then(|d| d.as_str()) {
                                if !desc.is_empty() {
                                    bobj.insert("description".into(), json!(desc));
                                }
                            }
                        }
                        if has_null && !bobj.contains_key("nullable") {
                            bobj.insert("nullable".into(), json!(true));
                        }
                    }
                    return branch;
                }
            }

            let mut nullable = map.get("nullable").and_then(|b| b.as_bool());
            let mut resolved_type: Option<&'static str> = match map.get("type") {
                Some(J::String(s)) => {
                    if s.eq_ignore_ascii_case("null") {
                        nullable = Some(true);
                        Some("string")
                    } else {
                        normalize_gemini_type(s)
                    }
                }
                Some(J::Array(arr)) => {
                    if arr
                        .iter()
                        .filter_map(|x| x.as_str())
                        .any(|s| s.eq_ignore_ascii_case("null"))
                    {
                        nullable = Some(true);
                    }
                    let first = arr
                        .iter()
                        .filter_map(|x| x.as_str())
                        .filter(|s| !s.eq_ignore_ascii_case("null"))
                        .find_map(normalize_gemini_type)
                        .unwrap_or("string");
                    Some(first)
                }
                _ => None,
            };

            let mut description = map
                .get("description")
                .and_then(|d| d.as_str())
                .map(str::to_string);
            let format = map
                .get("format")
                .and_then(|f| f.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let clean_props = map
                .get("properties")
                .and_then(|p| p.as_object())
                .map(|pm| {
                    let mut out_props = serde_json::Map::new();
                    for (pk, pv) in pm {
                        out_props.insert(pk.clone(), sanitize_gemini_schema(pv));
                    }
                    out_props
                })
                .filter(|pm| !pm.is_empty());

            let clean_items = map.get("items").map(sanitize_gemini_schema);

            // Gemini Schema.enum is `repeated string` and only valid on STRING schemas.
            let mut clean_enum: Option<Vec<J>> = None;
            if let Some(ev) = map.get("enum") {
                if let Some(arr) = ev.as_array() {
                    let all_strings = !arr.is_empty() && arr.iter().all(J::is_string);
                    if resolved_type.is_none() {
                        if all_strings {
                            resolved_type = Some("string");
                            clean_enum = Some(arr.clone());
                        } else {
                            resolved_type = Some(infer_gemini_type_from_values(arr));
                            append_allowed_values_note(&mut description, arr);
                        }
                    } else if resolved_type == Some("string") && all_strings {
                        clean_enum = Some(arr.clone());
                    } else {
                        append_allowed_values_note(&mut description, arr);
                    }
                }
            } else if let Some(cv) = map.get("const") {
                if cv.is_string() && matches!(resolved_type, None | Some("string")) {
                    resolved_type = Some("string");
                    clean_enum = Some(vec![cv.clone()]);
                } else {
                    if resolved_type.is_none() {
                        resolved_type =
                            Some(infer_gemini_type_from_values(std::slice::from_ref(cv)));
                    }
                    append_allowed_values_note(&mut description, std::slice::from_ref(cv));
                }
            }

            if resolved_type.is_none() {
                if clean_props.is_some() {
                    resolved_type = Some("object");
                } else if clean_items.is_some() {
                    resolved_type = Some("array");
                }
            }

            let mut out = serde_json::Map::new();
            if let Some(ty) = resolved_type {
                out.insert("type".into(), json!(ty));
            }
            if let Some(fmt) = format {
                if matches!(resolved_type, Some("string" | "integer" | "number")) {
                    out.insert("format".into(), json!(fmt));
                }
            }
            if let Some(desc) = description {
                if !desc.is_empty() {
                    out.insert("description".into(), json!(desc));
                }
            }
            if let Some(n) = nullable {
                out.insert("nullable".into(), json!(n));
            }

            match resolved_type {
                Some("string") => {
                    if let Some(en) = clean_enum {
                        out.insert("enum".into(), J::Array(en));
                    }
                    for k in ["minLength", "maxLength"] {
                        if let Some(val) = map.get(k).filter(|v| v.is_i64() || v.is_u64()) {
                            out.insert(k.into(), val.clone());
                        }
                    }
                    if let Some(pat) = map.get("pattern").and_then(|v| v.as_str()) {
                        out.insert("pattern".into(), json!(pat));
                    }
                }
                Some("array") => {
                    out.insert(
                        "items".into(),
                        clean_items.unwrap_or_else(|| json!({ "type": "string" })),
                    );
                    for k in ["minItems", "maxItems"] {
                        if let Some(val) = map.get(k).filter(|v| v.is_i64() || v.is_u64()) {
                            out.insert(k.into(), val.clone());
                        }
                    }
                }
                Some("object") => {
                    if let Some(props) = clean_props {
                        if let Some(req) = map.get("required").and_then(|r| r.as_array()) {
                            let mut seen = HashSet::new();
                            let clean_req: Vec<J> = req
                                .iter()
                                .filter_map(|r| r.as_str())
                                .filter(|name| props.contains_key(*name) && seen.insert(*name))
                                .map(|name| json!(name))
                                .collect();
                            if !clean_req.is_empty() {
                                out.insert("required".into(), J::Array(clean_req));
                            }
                        }
                        out.insert("properties".into(), J::Object(props));
                    }
                }
                _ => {}
            }

            J::Object(out)
        }
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Incremental SSE -> StreamEvent Parsers (shared by native & wasm32)
// ---------------------------------------------------------------------------

pub struct SseDecoder {
    protocol: SseProtocol,
    model_name: String,
    started: bool,
    // OpenAI / Gemini tracking
    text_open: bool,
    thinking_open: bool,
    openai_tools: HashMap<usize, usize>, // tool index -> content_id
    responses_tools_by_item_id: HashMap<String, usize>, // item_id -> content_id
    responses_open_tools: HashSet<usize>,
    responses_tool_saw_delta: HashSet<usize>,
    responses_next_cid: usize,
    gemini_next_cid: usize,
    saw_tool_call: bool,
    finished: bool,
    line_buf: String,
}

impl SseDecoder {
    pub fn new(protocol: SseProtocol, model_name: String) -> Self {
        Self {
            protocol,
            model_name,
            started: false,
            text_open: false,
            thinking_open: false,
            openai_tools: HashMap::new(),
            responses_tools_by_item_id: HashMap::new(),
            responses_open_tools: HashSet::new(),
            responses_tool_saw_delta: HashSet::new(),
            responses_next_cid: 200,
            gemini_next_cid: 10,
            saw_tool_call: false,
            finished: false,
            line_buf: String::new(),
        }
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(StreamEvent::MessageStart {
                metadata: StreamMetadata {
                    model_name: Some(self.model_name.clone()),
                    agentic_mode: Some(false),
                },
            });
        }
        let s = String::from_utf8_lossy(bytes);
        self.line_buf.push_str(&s);
        while let Some(nl) = self.line_buf.find('\n') {
            let line = self.line_buf[..nl].trim_end_matches('\r').to_string();
            self.line_buf.drain(..=nl);
            self.handle_line(&line, &mut out);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.line_buf.trim().is_empty() {
            let rem = std::mem::take(&mut self.line_buf);
            self.handle_line(rem.trim(), &mut out);
        }
        if !self.finished {
            self.close_open_blocks(&mut out);
            out.push(StreamEvent::MessageDelta {
                stop_reason: Some(if self.saw_tool_call {
                    "tool_use".into()
                } else {
                    "message_end".into()
                }),
            });
            out.push(StreamEvent::MessageStop);
            self.finished = true;
        }
        out
    }

    fn close_open_blocks(&mut self, out: &mut Vec<StreamEvent>) {
        if self.thinking_open {
            self.thinking_open = false;
            out.push(StreamEvent::ContentEnd { content_id: 1 });
        }
        if self.text_open {
            self.text_open = false;
            out.push(StreamEvent::ContentEnd { content_id: 0 });
        }
        let mut tool_cids: Vec<usize> = self
            .openai_tools
            .values()
            .copied()
            .chain(self.responses_open_tools.iter().copied())
            .collect();
        tool_cids.sort_unstable();
        tool_cids.dedup();
        self.openai_tools.clear();
        self.responses_open_tools.clear();
        for cid in tool_cids {
            out.push(StreamEvent::ContentEnd { content_id: cid });
        }
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<StreamEvent>) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return;
        };
        if data.is_empty() {
            return;
        }
        if data == "[DONE]" {
            if !self.finished {
                self.close_open_blocks(out);
                out.push(StreamEvent::MessageDelta {
                    stop_reason: Some(if self.saw_tool_call {
                        "tool_use".into()
                    } else {
                        "message_end".into()
                    }),
                });
                out.push(StreamEvent::MessageStop);
                self.finished = true;
            }
            return;
        }
        let Ok(v) = serde_json::from_str::<J>(data) else {
            return;
        };
        match self.protocol {
            SseProtocol::Anthropic => self.handle_anthropic(&v, out),
            SseProtocol::OpenAiChat => self.handle_openai(&v, out),
            SseProtocol::OpenAiResponses => self.handle_openai_responses(&v, out),
            SseProtocol::Gemini => self.handle_gemini(&v, out),
        }
    }

    fn handle_anthropic(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    let base = u.get("input_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
                    let cache_create = u
                        .get("cache_creation_input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    let cache_read = u
                        .get("cache_read_input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    let total_in = base + cache_create + cache_read;
                    if total_in > 0 {
                        out.push(StreamEvent::Usage {
                            input_tokens: Some(total_in),
                            output_tokens: u.get("output_tokens").and_then(|n| n.as_u64()),
                            cache_read_tokens: (cache_read > 0).then_some(cache_read),
                        });
                    }
                }
            }
            "content_block_start" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                let cb = v.get("content_block").unwrap_or(&J::Null);
                let kind = cb.get("type").and_then(|s| s.as_str()).unwrap_or("").to_string();
                if kind == "tool_use" {
                    self.saw_tool_call = true;
                }
                out.push(StreamEvent::ContentStart {
                    content_id: cid,
                    block_type: kind,
                    tool_id: cb.get("id").and_then(|s| s.as_str()).map(str::to_string),
                    tool_name: cb.get("name").and_then(|s| s.as_str()).map(str::to_string),
                    thought_signature: None,
                });
            }
            "content_block_delta" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                let d = v.get("delta").unwrap_or(&J::Null);
                match d.get("type").and_then(|s| s.as_str()).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = d.get("text").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::TextDelta {
                                content_id: cid,
                                text: t.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = d.get("thinking").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::ThinkingDelta {
                                content_id: cid,
                                thinking: t.to_string(),
                                signature: None,
                            });
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = d.get("signature").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::ThinkingDelta {
                                content_id: cid,
                                thinking: String::new(),
                                signature: Some(sig.to_string()),
                            });
                        }
                    }
                    "input_json_delta" => {
                        if let Some(j) = d.get("partial_json").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::JsonDelta {
                                content_id: cid,
                                json_delta: j.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                out.push(StreamEvent::ContentEnd { content_id: cid });
            }
            "message_delta" => {
                if let Some(u) = v.get("usage") {
                    let out_toks = u.get("output_tokens").and_then(|n| n.as_u64());
                    let in_toks = u.get("input_tokens").and_then(|n| n.as_u64());
                    if out_toks.is_some() || in_toks.is_some() {
                        out.push(StreamEvent::Usage {
                            input_tokens: in_toks,
                            output_tokens: out_toks,
                            cache_read_tokens: u
                                .get("cache_read_input_tokens")
                                .and_then(|n| n.as_u64())
                                .filter(|&n| n > 0),
                        });
                    }
                }
                let sr = v
                    .pointer("/delta/stop_reason")
                    .and_then(|s| s.as_str())
                    .map(|s| if s == "tool_use" { "tool_use" } else { "message_end" }.to_string());
                out.push(StreamEvent::MessageDelta { stop_reason: sr });
            }
            "message_stop" => {
                out.push(StreamEvent::MessageStop);
                self.finished = true;
            }
            "error" => {
                let code = v
                    .pointer("/error/type")
                    .and_then(|s| s.as_str())
                    .unwrap_or("anthropic_error")
                    .to_string();
                let msg = v
                    .pointer("/error/message")
                    .and_then(|s| s.as_str())
                    .unwrap_or("Anthropic API error")
                    .to_string();
                out.push(StreamEvent::Error { code, message: msg });
                self.finished = true;
            }
            _ => {}
        }
    }

    fn handle_openai(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(|s| s.as_str())
                .unwrap_or("OpenAI API error")
                .to_string();
            out.push(StreamEvent::Error {
                code: "openai_error".into(),
                message: msg,
            });
            self.finished = true;
            return;
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt_tokens = u.get("prompt_tokens").and_then(|n| n.as_u64());
            let completion_tokens = u.get("completion_tokens").and_then(|n| n.as_u64());
            let cache_read = u
                .pointer("/prompt_tokens_details/cached_tokens")
                .or_else(|| u.get("prompt_cache_hit_tokens"))
                .and_then(|n| n.as_u64())
                .filter(|&n| n > 0);
            if prompt_tokens.is_some() || completion_tokens.is_some() {
                out.push(StreamEvent::Usage {
                    input_tokens: prompt_tokens,
                    output_tokens: completion_tokens,
                    cache_read_tokens: cache_read,
                });
            }
        }
        let Some(choice) = v.pointer("/choices/0") else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(r) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(|s| s.as_str())
            {
                if !r.is_empty() {
                    if !self.thinking_open {
                        self.thinking_open = true;
                        out.push(StreamEvent::ContentStart {
                            content_id: 1,
                            block_type: "thinking".into(),
                            tool_id: None,
                            tool_name: None,
                            thought_signature: None,
                        });
                    }
                    out.push(StreamEvent::ThinkingDelta {
                        content_id: 1,
                        thinking: r.to_string(),
                        signature: None,
                    });
                }
            }
            if let Some(t) = delta.get("content").and_then(|s| s.as_str()) {
                if !t.is_empty() {
                    if !self.text_open {
                        self.text_open = true;
                        out.push(StreamEvent::ContentStart {
                            content_id: 0,
                            block_type: "text".into(),
                            tool_id: None,
                            tool_name: None,
                            thought_signature: None,
                        });
                    }
                    out.push(StreamEvent::TextDelta {
                        content_id: 0,
                        text: t.to_string(),
                    });
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|a| a.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                    let cid = if let Some(&existing) = self.openai_tools.get(&idx) {
                        existing
                    } else {
                        let cid = 100 + idx;
                        self.openai_tools.insert(idx, cid);
                        self.saw_tool_call = true;
                        let id = tc
                            .get("id")
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_oai_{idx}"));
                        let name = tc
                            .pointer("/function/name")
                            .and_then(|s| s.as_str())
                            .map(str::to_string);
                        out.push(StreamEvent::ContentStart {
                            content_id: cid,
                            block_type: "tool_use".into(),
                            tool_id: Some(id),
                            tool_name: name,
                            thought_signature: None,
                        });
                        cid
                    };
                    if let Some(args) = tc.pointer("/function/arguments").and_then(|s| s.as_str()) {
                        if !args.is_empty() {
                            out.push(StreamEvent::JsonDelta {
                                content_id: cid,
                                json_delta: args.to_string(),
                            });
                        }
                    }
                }
            }
        }
        if let Some(fr) = choice.get("finish_reason").and_then(|s| s.as_str()) {
            if !fr.is_empty() {
                self.close_open_blocks(out);
                out.push(StreamEvent::MessageDelta {
                    stop_reason: Some(if fr == "tool_calls" || self.saw_tool_call {
                        "tool_use".into()
                    } else {
                        "message_end".into()
                    }),
                });
            }
        }
    }

    fn responses_lookup_tool_cid(&self, v: &J) -> Option<usize> {
        if let Some(item_id) = v.get("item_id").and_then(|s| s.as_str()) {
            if let Some(&cid) = self.responses_tools_by_item_id.get(item_id) {
                return Some(cid);
            }
        }
        if let Some(idx) = v.get("output_index").and_then(|n| n.as_u64()) {
            if let Some(&cid) = self.openai_tools.get(&(idx as usize)) {
                return Some(cid);
            }
        }
        None
    }

    fn handle_openai_responses(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        let ev_type = v.get("type").and_then(|s| s.as_str()).unwrap_or("");
        match ev_type {
            "response.output_text.delta" => {
                if let Some(t) = v.get("delta").and_then(|s| s.as_str()) {
                    if !t.is_empty() {
                        if !self.text_open {
                            self.text_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 0,
                                block_type: "text".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::TextDelta {
                            content_id: 0,
                            text: t.to_string(),
                        });
                    }
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(t) = v.get("delta").and_then(|s| s.as_str()) {
                    if !t.is_empty() {
                        if !self.thinking_open {
                            self.thinking_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 1,
                                block_type: "thinking".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::ThinkingDelta {
                            content_id: 1,
                            thinking: t.to_string(),
                            signature: None,
                        });
                    }
                }
            }
            "response.output_item.added" => {
                let Some(item) = v.get("item") else {
                    return;
                };
                if item.get("type").and_then(|s| s.as_str()) == Some("function_call") {
                    let out_idx = v.get("output_index").and_then(|n| n.as_u64()).map(|n| n as usize);
                    let item_id = item.get("id").and_then(|s| s.as_str()).map(str::to_string);
                    let cid = self.responses_next_cid;
                    self.responses_next_cid += 1;
                    if let Some(idx) = out_idx {
                        self.openai_tools.insert(idx, cid);
                    }
                    if let Some(id_str) = item_id {
                        self.responses_tools_by_item_id.insert(id_str, cid);
                    }
                    self.responses_open_tools.insert(cid);
                    self.saw_tool_call = true;
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_resp_{cid}"));
                    let name = item.get("name").and_then(|s| s.as_str()).map(str::to_string);
                    out.push(StreamEvent::ContentStart {
                        content_id: cid,
                        block_type: "tool_use".into(),
                        tool_id: Some(call_id),
                        tool_name: name,
                        thought_signature: None,
                    });
                    if let Some(args) = item.get("arguments").and_then(|s| s.as_str()) {
                        if !args.is_empty() {
                            self.responses_tool_saw_delta.insert(cid);
                            out.push(StreamEvent::JsonDelta {
                                content_id: cid,
                                json_delta: args.to_string(),
                            });
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let Some(delta) = v.get("delta").and_then(|s| s.as_str()) else {
                    return;
                };
                if delta.is_empty() {
                    return;
                }
                if let Some(cid) = self.responses_lookup_tool_cid(v) {
                    self.responses_tool_saw_delta.insert(cid);
                    out.push(StreamEvent::JsonDelta {
                        content_id: cid,
                        json_delta: delta.to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(cid) = self.responses_lookup_tool_cid(v) {
                    if !self.responses_tool_saw_delta.contains(&cid) {
                        if let Some(args) = v.get("arguments").and_then(|s| s.as_str()) {
                            if !args.is_empty() {
                                self.responses_tool_saw_delta.insert(cid);
                                out.push(StreamEvent::JsonDelta {
                                    content_id: cid,
                                    json_delta: args.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            "response.output_item.done" => {
                let Some(item) = v.get("item") else {
                    return;
                };
                if item.get("type").and_then(|s| s.as_str()) == Some("function_call") {
                    let existing_cid = item
                        .get("id")
                        .and_then(|s| s.as_str())
                        .and_then(|id| self.responses_tools_by_item_id.get(id).copied())
                        .or_else(|| {
                            v.get("output_index")
                                .and_then(|n| n.as_u64())
                                .and_then(|idx| self.openai_tools.get(&(idx as usize)).copied())
                        });
                    let cid = if let Some(cid) = existing_cid {
                        if !self.responses_tool_saw_delta.contains(&cid) {
                            if let Some(args) = item.get("arguments").and_then(|s| s.as_str()) {
                                if !args.is_empty() {
                                    self.responses_tool_saw_delta.insert(cid);
                                    out.push(StreamEvent::JsonDelta {
                                        content_id: cid,
                                        json_delta: args.to_string(),
                                    });
                                }
                            }
                        }
                        cid
                    } else {
                        let cid = self.responses_next_cid;
                        self.responses_next_cid += 1;
                        self.saw_tool_call = true;
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_resp_{cid}"));
                        let name = item.get("name").and_then(|s| s.as_str()).map(str::to_string);
                        out.push(StreamEvent::ContentStart {
                            content_id: cid,
                            block_type: "tool_use".into(),
                            tool_id: Some(call_id),
                            tool_name: name,
                            thought_signature: None,
                        });
                        if let Some(args) = item.get("arguments").and_then(|s| s.as_str()) {
                            if !args.is_empty() {
                                out.push(StreamEvent::JsonDelta {
                                    content_id: cid,
                                    json_delta: args.to_string(),
                                });
                            }
                        }
                        cid
                    };
                    if self.responses_open_tools.remove(&cid) {
                        out.push(StreamEvent::ContentEnd { content_id: cid });
                    } else if existing_cid.is_none() {
                        out.push(StreamEvent::ContentEnd { content_id: cid });
                    }
                    if let Some(idx) = v.get("output_index").and_then(|n| n.as_u64()) {
                        self.openai_tools.remove(&(idx as usize));
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(u) = v.pointer("/response/usage").filter(|u| u.is_object()) {
                    let input_tokens = u
                        .get("input_tokens")
                        .or_else(|| u.get("prompt_tokens"))
                        .and_then(|n| n.as_u64());
                    let output_tokens = u
                        .get("output_tokens")
                        .or_else(|| u.get("completion_tokens"))
                        .and_then(|n| n.as_u64());
                    let cache_read = u
                        .pointer("/input_tokens_details/cached_tokens")
                        .and_then(|n| n.as_u64())
                        .filter(|&n| n > 0);
                    if input_tokens.is_some() || output_tokens.is_some() {
                        out.push(StreamEvent::Usage {
                            input_tokens,
                            output_tokens,
                            cache_read_tokens: cache_read,
                        });
                    }
                }
                if !self.finished {
                    self.close_open_blocks(out);
                    out.push(StreamEvent::MessageDelta {
                        stop_reason: Some(if self.saw_tool_call {
                            "tool_use".into()
                        } else {
                            "message_end".into()
                        }),
                    });
                    out.push(StreamEvent::MessageStop);
                    self.finished = true;
                }
            }
            "response.failed" | "error" => {
                let msg = v
                    .pointer("/response/error/message")
                    .or_else(|| v.pointer("/error/message"))
                    .or_else(|| v.get("message"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("OpenAI Responses API error")
                    .to_string();
                out.push(StreamEvent::Error {
                    code: "openai_responses_error".into(),
                    message: msg,
                });
                self.finished = true;
            }
            _ => {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    let msg = err
                        .get("message")
                        .and_then(|s| s.as_str())
                        .unwrap_or("OpenAI Responses API error")
                        .to_string();
                    out.push(StreamEvent::Error {
                        code: "openai_responses_error".into(),
                        message: msg,
                    });
                    self.finished = true;
                }
            }
        }
    }

    fn handle_gemini(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(|s| s.as_str())
                .unwrap_or("Gemini API error")
                .to_string();
            out.push(StreamEvent::Error {
                code: "gemini_error".into(),
                message: msg,
            });
            self.finished = true;
            return;
        }
        if let Some(um) = v.get("usageMetadata") {
            let prompt_tokens = um.get("promptTokenCount").and_then(|n| n.as_u64());
            let cand = um.get("candidatesTokenCount").and_then(|n| n.as_u64());
            let thoughts = um.get("thoughtsTokenCount").and_then(|n| n.as_u64()).unwrap_or(0);
            let output_tokens = cand.map(|c| c + thoughts).or_else(|| (thoughts > 0).then_some(thoughts));
            let cache_read = um
                .get("cachedContentTokenCount")
                .and_then(|n| n.as_u64())
                .filter(|&n| n > 0);
            if prompt_tokens.is_some() || output_tokens.is_some() {
                out.push(StreamEvent::Usage {
                    input_tokens: prompt_tokens,
                    output_tokens,
                    cache_read_tokens: cache_read,
                });
            }
        }
        let Some(parts) = v.pointer("/candidates/0/content/parts").and_then(|p| p.as_array()) else {
            return;
        };
        for part in parts {
            let is_thought = part.get("thought").and_then(|b| b.as_bool()).unwrap_or(false);
            if let Some(t) = part.get("text").and_then(|s| s.as_str()) {
                if !t.is_empty() {
                    if is_thought {
                        if !self.thinking_open {
                            self.thinking_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 1,
                                block_type: "thinking".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::ThinkingDelta {
                            content_id: 1,
                            thinking: t.to_string(),
                            signature: None,
                        });
                    } else {
                        if !self.text_open {
                            self.text_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 0,
                                block_type: "text".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::TextDelta {
                            content_id: 0,
                            text: t.to_string(),
                        });
                    }
                }
            }
            if let Some(fc) = part.get("functionCall") {
                let name = fc.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let sig = part
                    .get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
                let cid = self.gemini_next_cid;
                self.gemini_next_cid += 1;
                self.saw_tool_call = true;
                let call_id = format!("call_gem_{cid}");
                out.push(StreamEvent::ContentStart {
                    content_id: cid,
                    block_type: "tool_use".into(),
                    tool_id: Some(call_id),
                    tool_name: Some(name),
                    thought_signature: sig,
                });
                let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "{}".into());
                out.push(StreamEvent::JsonDelta {
                    content_id: cid,
                    json_delta: args_json,
                });
                out.push(StreamEvent::ContentEnd { content_id: cid });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Native (`ureq`) Streaming Execution
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub fn stream_turn_native<F>(
    cfg: &ByokConfig,
    system: &str,
    messages: Vec<ApiMessage>,
    tools: &[ToolDefinition],
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(StreamEvent),
{
    use std::io::Read;
    use std::sync::atomic::Ordering;

    let PreparedRequest {
        url,
        headers,
        body,
        model_name,
        protocol,
        provider_label,
    } = prepare_request(cfg, system, &messages, tools)?;
    // Release cloned message history immediately before network I/O & streaming.
    drop(messages);

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .http_status_as_error(false)
        .build()
        .new_agent();

    const TRANSIENT_BACKOFF_MS: [u64; 2] = [600, 1500];
    let mut attempt = 0usize;
    let resp = loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut req = agent.post(&url);
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send(body.as_slice())
            .map_err(|e| format!("{provider_label} request failed: {e}"))?;

        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            break resp;
        }
        let err_body = resp.into_body().read_to_string().unwrap_or_default();
        if matches!(status, 503 | 529) && attempt < TRANSIENT_BACKOFF_MS.len() {
            let delay_ms = TRANSIENT_BACKOFF_MS[attempt];
            attempt += 1;
            let mut waited = 0u64;
            while waited < delay_ms {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let step = (delay_ms - waited).min(50);
                std::thread::sleep(std::time::Duration::from_millis(step));
                waited += step;
            }
            continue;
        }
        let short: String = err_body.trim().chars().take(320).collect();
        return Err(format!("{provider_label} HTTP {status}: {short}"));
    };
    // Free the serialized JSON request buffer before entering the SSE read loop
    // so multi-hundred-KB prompts/screenshots do not sit in RAM while streaming.
    drop(body);
    drop(headers);
    drop(url);

    let mut reader = resp.into_body().into_reader();
    let mut decoder = SseDecoder::new(protocol, model_name);
    let mut buf = [0u8; 4096];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for ev in decoder.push_bytes(&buf[..n]) {
                    on_event(ev);
                }
            }
            Err(e) => {
                return Err(format!("{provider_label} stream interrupted: {e}"));
            }
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        for ev in decoder.finish() {
            on_event(ev);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Browser (`wasm32`) Streaming Execution via `window.fetch` + `ReadableStream`
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
pub async fn stream_turn_web<F>(
    cfg: &ByokConfig,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(StreamEvent),
{
    use std::sync::atomic::Ordering;
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;

    let prep = prepare_request(cfg, system, messages, tools)?;
    let win = web_sys::window().ok_or("No browser window")?;
    let fetch_fn = js_sys::Reflect::get(&win, &JsValue::from_str("fetch"))
        .map_err(|_| "window.fetch unavailable")?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "window.fetch is not a function")?;

    let init = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&init, &"method".into(), &"POST".into());
    let hdrs = js_sys::Object::new();
    for (k, v) in &prep.headers {
        let _ = js_sys::Reflect::set(&hdrs, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let _ = js_sys::Reflect::set(&init, &"headers".into(), &hdrs.into());
    let body_str = String::from_utf8_lossy(&prep.body).into_owned();
    let _ = js_sys::Reflect::set(&init, &"body".into(), &JsValue::from_str(&body_str));

    let resp_promise = fetch_fn
        .call2(&win, &JsValue::from_str(&prep.url), &init.into())
        .map_err(|e| format!("{} fetch failed: {e:?}", prep.provider_label))?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "fetch did not return a Promise")?;
    let resp = JsFuture::from(resp_promise)
        .await
        .map_err(|e| format!("{} network error (CORS or offline?): {e:?}", prep.provider_label))?;

    let status = js_sys::Reflect::get(&resp, &"status".into())
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u16;
    if !(200..300).contains(&status) {
        let err_txt = if let Ok(tf) = js_sys::Reflect::get(&resp, &"text".into())
            .and_then(|f| f.dyn_into::<js_sys::Function>())
        {
            if let Ok(p) = tf.call0(&resp).and_then(|v| v.dyn_into::<js_sys::Promise>()) {
                JsFuture::from(p)
                    .await
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let short: String = err_txt.trim().chars().take(320).collect();
        return Err(format!("{} HTTP {status}: {short}", prep.provider_label));
    }

    let mut decoder = SseDecoder::new(prep.protocol, prep.model_name);
    let body = js_sys::Reflect::get(&resp, &"body".into()).unwrap_or(JsValue::NULL);
    if !body.is_null() && !body.is_undefined() {
        let get_reader = js_sys::Reflect::get(&body, &"getReader".into())
            .map_err(|_| "body.getReader missing")?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| "body.getReader not a function")?;
        let reader = get_reader
            .call0(&body)
            .map_err(|e| format!("getReader failed: {e:?}"))?;
        let read_fn = js_sys::Reflect::get(&reader, &"read".into())
            .map_err(|_| "reader.read missing")?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| "reader.read not a function")?;

        loop {
            if cancel.load(Ordering::Relaxed) {
                if let Ok(cf) = js_sys::Reflect::get(&reader, &"cancel".into())
                    .and_then(|f| f.dyn_into::<js_sys::Function>())
                {
                    let _ = cf.call0(&reader);
                }
                return Ok(());
            }
            let p = read_fn
                .call0(&reader)
                .map_err(|e| format!("reader.read failed: {e:?}"))?
                .dyn_into::<js_sys::Promise>()
                .map_err(|_| "reader.read did not return Promise")?;
            let chunk_obj = JsFuture::from(p)
                .await
                .map_err(|e| format!("{} stream read error: {e:?}", prep.provider_label))?;
            let done = js_sys::Reflect::get(&chunk_obj, &"done".into())
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if done {
                break;
            }
            if let Ok(val) = js_sys::Reflect::get(&chunk_obj, &"value".into()) {
                if !val.is_null() && !val.is_undefined() {
                    let arr = js_sys::Uint8Array::new(&val);
                    let mut bytes = vec![0u8; arr.length() as usize];
                    arr.copy_to(&mut bytes);
                    for ev in decoder.push_bytes(&bytes) {
                        on_event(ev);
                    }
                }
            }
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        for ev in decoder.finish() {
            on_event(ev);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Dynamic Model Discovery (`/models` APIs on both native & wasm32)
// ---------------------------------------------------------------------------

fn prepare_models_request(
    cfg: &ByokConfig,
    key: &ProviderKey,
) -> Result<(String, Vec<(String, String)>, bool), String> {
    match key {
        ProviderKey::Anthropic => {
            let api_key = cfg
                .effective_api_key_for_key(key)
                .ok_or("No Anthropic API key configured")?;
            #[allow(unused_mut)]
            let mut headers = vec![
                ("x-api-key".into(), api_key),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            #[cfg(target_arch = "wasm32")]
            headers.push(("anthropic-dangerous-direct-browser-access".into(), "true".into()));
            Ok((
                "https://api.anthropic.com/v1/models?limit=100".into(),
                headers,
                false,
            ))
        }
        ProviderKey::OpenAI => {
            let base = normalize_openai_base_url(&cfg.openai_base_url);
            let is_official_openai = base.to_ascii_lowercase().contains("api.openai.com");
            let mut headers = Vec::new();
            if let Some(k) = cfg.effective_api_key_for_key(key) {
                headers.push(("Authorization".into(), format!("Bearer {k}")));
            }
            Ok((format!("{base}/models"), headers, is_official_openai))
        }
        ProviderKey::Custom(id) => {
            let prov = cfg
                .custom_provider(id)
                .ok_or("Custom OpenAI-compatible provider not found")?;
            if prov.base_url.trim().is_empty() {
                return Err("Enter a base URL to fetch models".into());
            }
            let base = normalize_openai_base_url(&prov.base_url);
            let is_official_openai = base.to_ascii_lowercase().contains("api.openai.com");
            let mut headers = Vec::new();
            if let Some(k) = cfg.effective_api_key_for_key(key) {
                headers.push(("Authorization".into(), format!("Bearer {k}")));
            }
            Ok((format!("{base}/models"), headers, is_official_openai))
        }
        ProviderKey::Gemini => {
            let api_key = cfg
                .effective_api_key_for_key(key)
                .ok_or("No Gemini API key configured")?;
            Ok((
                "https://generativelanguage.googleapis.com/v1beta/models?pageSize=200".into(),
                vec![("x-goog-api-key".into(), api_key)],
                false,
            ))
        }
    }
}

pub fn parse_models_response(
    provider: AssistantProvider,
    body: &str,
    is_official_openai: bool,
) -> Result<Vec<ModelOption>, String> {
    let v: J = serde_json::from_str(body)
        .map_err(|e| format!("Invalid {} models response: {e}", provider.label()))?;
    match provider {
        AssistantProvider::Roblox => Ok(Vec::new()),
        AssistantProvider::Anthropic => {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'data' in Anthropic models response")?;
            let mut out = Vec::new();
            for item in arr {
                let Some(id) = item.get("id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let display_name = item
                    .get("display_name")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("inputTokenLimit")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_input_tokens"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                out.push(ModelOption {
                    id: id.to_string(),
                    display_name,
                    context_window,
                });
            }
            Ok(out)
        }
        AssistantProvider::OpenAI | AssistantProvider::Custom => {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'data' in OpenAI models response")?;
            let mut rows: Vec<(i64, ModelOption)> = Vec::new();
            for item in arr {
                let Some(id) = item.get("id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if is_official_openai && is_non_chat_openai_model(id) {
                    continue;
                }
                let created = item.get("created").and_then(|n| n.as_i64()).unwrap_or(0);
                let display_name = item
                    .get("name")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("context_length")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_context_length"))
                    .or_else(|| item.pointer("/top_provider/context_length"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                rows.push((
                    created,
                    ModelOption {
                        id: id.to_string(),
                        display_name,
                        context_window,
                    },
                ));
            }
            // Newest models first, then alphabetical by ID.
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
            Ok(rows.into_iter().map(|(_, m)| m).collect())
        }
        AssistantProvider::Gemini => {
            let arr = v
                .get("models")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'models' in Gemini models response")?;
            let mut out = Vec::new();
            for item in arr {
                let supports_gen = item
                    .get("supportedGenerationMethods")
                    .and_then(|m| m.as_array())
                    .is_some_and(|methods| {
                        methods
                            .iter()
                            .any(|x| x.as_str() == Some("generateContent"))
                    });
                if !supports_gen {
                    continue;
                }
                let Some(raw_name) = item.get("name").and_then(|s| s.as_str()) else {
                    continue;
                };
                let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                if id.is_empty() {
                    continue;
                }
                let display_name = item
                    .get("displayName")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("inputTokenLimit")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_input_tokens"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                out.push(ModelOption {
                    id: id.to_string(),
                    display_name,
                    context_window,
                });
            }
            // Prefer newest Gemini models near the top.
            out.reverse();
            Ok(out)
        }
    }
}

fn is_non_chat_openai_model(id: &str) -> bool {
    let lc = id.to_ascii_lowercase();
    const SKIP: &[&str] = &[
        "whisper",
        "tts-",
        "dall-e",
        "text-embedding",
        "embedding",
        "moderation",
        "babbage",
        "davinci",
        "gpt-image",
        "sora",
        "transcribe",
        "realtime",
        "audio-preview",
        "search-preview",
    ];
    SKIP.iter().any(|k| lc.contains(k))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_models_native(
    cfg: &ByokConfig,
    key: &ProviderKey,
) -> Result<Vec<ModelOption>, String> {
    let label = cfg.provider_label(key);
    let (url, headers, is_official_openai) = prepare_models_request(cfg, key)?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut req = agent.get(&url);
    for (k, v) in &headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req
        .call()
        .map_err(|e| format!("Failed to list {label} models: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.into_body().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        let short: String = body.trim().chars().take(180).collect();
        return Err(format!("{label} HTTP {status}: {short}"));
    }
    parse_models_response(key.provider_kind(), &body, is_official_openai)
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_models_web(
    cfg: &ByokConfig,
    key: &ProviderKey,
) -> Result<Vec<ModelOption>, String> {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;

    let label = cfg.provider_label(key);
    let (url, headers, is_official_openai) = prepare_models_request(cfg, key)?;
    let win = web_sys::window().ok_or("No browser window")?;
    let fetch_fn = js_sys::Reflect::get(&win, &JsValue::from_str("fetch"))
        .map_err(|_| "window.fetch unavailable")?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "window.fetch is not a function")?;

    let init = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&init, &"method".into(), &"GET".into());
    let hdrs = js_sys::Object::new();
    for (k, v) in &headers {
        let _ = js_sys::Reflect::set(&hdrs, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let _ = js_sys::Reflect::set(&init, &"headers".into(), &hdrs.into());

    let p = fetch_fn
        .call2(&win, &JsValue::from_str(&url), &init.into())
        .map_err(|e| format!("{label} models fetch failed: {e:?}"))?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "fetch did not return Promise")?;
    let resp = JsFuture::from(p)
        .await
        .map_err(|e| format!("{label} network error: {e:?}"))?;
    let status = js_sys::Reflect::get(&resp, &"status".into())
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u16;
    let body = if let Ok(tf) = js_sys::Reflect::get(&resp, &"text".into())
        .and_then(|f| f.dyn_into::<js_sys::Function>())
    {
        if let Ok(tp) = tf.call0(&resp).and_then(|v| v.dyn_into::<js_sys::Promise>()) {
            JsFuture::from(tp)
                .await
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    if !(200..300).contains(&status) {
        let short: String = body.trim().chars().take(180).collect();
        return Err(format!("{label} HTTP {status}: {short}"));
    }
    parse_models_response(key.provider_kind(), &body, is_official_openai)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_gemini_schema_normalizes_union_types_and_oneof() {
        let raw = json!({
            "type": "object",
            "properties": {
                "plugin": { "type": ["string", "integer"] },
                "files": {
                    "type": "array",
                    "items": {
                        "oneOf": [
                            { "type": "string" },
                            { "type": "object", "properties": { "file": { "type": "string" } } }
                        ]
                    }
                }
            },
            "required": ["plugin"]
        });
        let clean = sanitize_gemini_schema(&raw);
        assert_eq!(clean["properties"]["plugin"]["type"], "string");
        assert_eq!(clean["properties"]["files"]["items"]["type"], "string");
    }

    fn assert_valid_gemini_schema(schema: &J, path: &str) {
        const ALLOWED_KEYS: &[&str] = &[
            "type",
            "format",
            "description",
            "nullable",
            "enum",
            "items",
            "minItems",
            "maxItems",
            "minLength",
            "maxLength",
            "pattern",
            "properties",
            "required",
        ];
        const VALID_TYPES: &[&str] = &[
            "string", "number", "integer", "boolean", "array", "object",
        ];

        let obj = schema
            .as_object()
            .unwrap_or_else(|| panic!("{path}: schema must be a JSON object, got {schema}"));

        for k in obj.keys() {
            assert!(
                ALLOWED_KEYS.contains(&k.as_str()),
                "{path}: disallowed Gemini Schema key {k:?} in {schema}"
            );
        }

        let ty = obj.get("type").map(|v| {
            let s = v
                .as_str()
                .unwrap_or_else(|| panic!("{path}: `type` must be a string, got {v}"));
            assert!(
                VALID_TYPES.contains(&s),
                "{path}: invalid Gemini `type` {s:?}"
            );
            s
        });

        if let Some(ev) = obj.get("enum") {
            assert_eq!(
                ty,
                Some("string"),
                "{path}: `enum` is only valid on `string` type, got type={ty:?} in {schema}"
            );
            let arr = ev
                .as_array()
                .unwrap_or_else(|| panic!("{path}: `enum` must be an array, got {ev}"));
            assert!(!arr.is_empty(), "{path}: `enum` must not be empty");
            for (i, item) in arr.iter().enumerate() {
                assert!(
                    item.is_string(),
                    "{path}.enum[{i}]: Gemini `enum` element must be a JSON string, got {item}"
                );
            }
        }

        if let Some(props_val) = obj.get("properties") {
            assert_eq!(
                ty,
                Some("object"),
                "{path}: `properties` is only valid on `object` type"
            );
            let props = props_val
                .as_object()
                .unwrap_or_else(|| panic!("{path}: `properties` must be an object"));
            assert!(
                !props.is_empty(),
                "{path}: `properties` must not be empty on `object` schema"
            );
            for (pk, pv) in props {
                assert_valid_gemini_schema(pv, &format!("{path}.properties.{pk}"));
            }
            if let Some(req_val) = obj.get("required") {
                let req = req_val
                    .as_array()
                    .unwrap_or_else(|| panic!("{path}: `required` must be an array"));
                assert!(!req.is_empty(), "{path}: `required` must not be empty");
                for r in req {
                    let name = r
                        .as_str()
                        .unwrap_or_else(|| panic!("{path}: `required` entry must be string"));
                    assert!(
                        props.contains_key(name),
                        "{path}: required property {name:?} missing from properties"
                    );
                }
            }
        } else {
            assert!(
                !obj.contains_key("required"),
                "{path}: `required` cannot appear without non-empty `properties`"
            );
        }

        if ty == Some("array") {
            let items = obj
                .get("items")
                .unwrap_or_else(|| panic!("{path}: `array` schema must include `items`"));
            assert_valid_gemini_schema(items, &format!("{path}.items"));
        } else {
            assert!(
                !obj.contains_key("items"),
                "{path}: `items` is only valid on `array` type"
            );
        }
    }

    #[test]
    fn sanitize_gemini_schema_strips_non_string_enums_and_preserves_allowed_values() {
        let raw = json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "enum": [10, 25, 50, 100],
                    "description": "Page size (default 50)"
                },
                "limit_already_described": {
                    "type": "integer",
                    "enum": [10, 25, 50, 100],
                    "description": "Page size: 10, 25, 50, or 100 (default 50)"
                },
                "scale": {
                    "type": "number",
                    "enum": [0.5, 1.0, 2.0]
                },
                "flag": {
                    "type": "boolean",
                    "enum": [true]
                },
                "mixed_on_string": {
                    "type": "string",
                    "enum": ["auto", 10, 25],
                    "description": "Mode."
                },
                "untyped_ints": {
                    "enum": [1, 2, 3]
                },
                "untyped_strings": {
                    "enum": ["Asc", "Desc"]
                },
                "upper_string_enum": {
                    "type": "STRING",
                    "enum": ["Edit", "Server"]
                },
                "empty_enum": {
                    "type": "string",
                    "enum": []
                },
                "string_values_on_int": {
                    "type": "integer",
                    "enum": ["10", "25"]
                }
            }
        });

        let clean = sanitize_gemini_schema(&raw);
        assert_valid_gemini_schema(&clean, "root");

        // Integer enum stripped, type kept, allowed values appended to description.
        assert_eq!(clean["properties"]["limit"]["type"], "integer");
        assert!(clean["properties"]["limit"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["limit"]["description"],
            "Page size (default 50). Allowed values: 10, 25, 50, 100."
        );

        // Already-described values are not duplicated.
        assert!(clean["properties"]["limit_already_described"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["limit_already_described"]["description"],
            "Page size: 10, 25, 50, or 100 (default 50)"
        );

        // Number and boolean enums stripped with descriptions added.
        assert_eq!(clean["properties"]["scale"]["type"], "number");
        assert!(clean["properties"]["scale"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["scale"]["description"],
            "Allowed values: 0.5, 1.0, 2.0."
        );

        assert_eq!(clean["properties"]["flag"]["type"], "boolean");
        assert!(clean["properties"]["flag"].get("enum").is_none());
        assert_eq!(clean["properties"]["flag"]["description"], "Allowed value: true.");

        // Mixed enum on string stripped; existing period respected.
        assert_eq!(clean["properties"]["mixed_on_string"]["type"], "string");
        assert!(clean["properties"]["mixed_on_string"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["mixed_on_string"]["description"],
            "Mode. Allowed values: auto, 10, 25."
        );

        // Untyped integer enum infers integer and strips enum.
        assert_eq!(clean["properties"]["untyped_ints"]["type"], "integer");
        assert!(clean["properties"]["untyped_ints"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["untyped_ints"]["description"],
            "Allowed values: 1, 2, 3."
        );

        // Valid string enums (untyped or uppercase type) are preserved.
        assert_eq!(clean["properties"]["untyped_strings"]["type"], "string");
        assert_eq!(
            clean["properties"]["untyped_strings"]["enum"],
            json!(["Asc", "Desc"])
        );
        assert_eq!(clean["properties"]["upper_string_enum"]["type"], "string");
        assert_eq!(
            clean["properties"]["upper_string_enum"]["enum"],
            json!(["Edit", "Server"])
        );

        // Empty enum and string-typed enum on integer are stripped.
        assert!(clean["properties"]["empty_enum"].get("enum").is_none());
        assert!(clean["properties"]["string_values_on_int"].get("enum").is_none());
    }

    #[test]
    fn sanitize_gemini_schema_handles_unsupported_keywords_const_anyof_and_empty_objects() {
        let raw = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Test",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "mode": {
                    "const": "strict",
                    "default": "strict"
                },
                "version": {
                    "const": 2,
                    "description": "Protocol version"
                },
                "nullable_anyof": {
                    "description": "Optional label",
                    "anyOf": [
                        { "type": "null" },
                        { "type": "string", "default": "hi" }
                    ]
                },
                "bare_array": {
                    "type": "array"
                },
                "empty_nested": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            },
            "required": ["mode", "nonexistent_prop"]
        });

        let clean = sanitize_gemini_schema(&raw);
        assert_valid_gemini_schema(&clean, "root");

        assert!(clean.get("$schema").is_none());
        assert!(clean.get("title").is_none());
        assert!(clean.get("additionalProperties").is_none());
        assert_eq!(clean["required"], json!(["mode"]));

        // String const becomes single-element string enum; default stripped.
        assert_eq!(clean["properties"]["mode"]["type"], "string");
        assert_eq!(clean["properties"]["mode"]["enum"], json!(["strict"]));
        assert!(clean["properties"]["mode"].get("const").is_none());
        assert!(clean["properties"]["mode"].get("default").is_none());

        // Non-string const infers integer and notes allowed value in description.
        assert_eq!(clean["properties"]["version"]["type"], "integer");
        assert!(clean["properties"]["version"].get("const").is_none());
        assert!(clean["properties"]["version"].get("enum").is_none());
        assert_eq!(
            clean["properties"]["version"]["description"],
            "Protocol version. Allowed value: 2."
        );

        // anyOf picks non-null branch, preserves parent description & nullable.
        assert_eq!(clean["properties"]["nullable_anyof"]["type"], "string");
        assert_eq!(clean["properties"]["nullable_anyof"]["nullable"], true);
        assert_eq!(
            clean["properties"]["nullable_anyof"]["description"],
            "Optional label"
        );
        assert!(clean["properties"]["nullable_anyof"].get("default").is_none());

        // Array without items receives fallback items schema.
        assert_eq!(clean["properties"]["bare_array"]["items"]["type"], "string");

        // Empty nested object strips empty properties & required.
        assert_eq!(clean["properties"]["empty_nested"]["type"], "object");
        assert!(clean["properties"]["empty_nested"].get("properties").is_none());
        assert!(clean["properties"]["empty_nested"].get("required").is_none());
    }

    #[test]
    fn gemini_function_declarations_valid_for_all_registered_tools() {
        let msgs = vec![ApiMessage {
            role: "user".into(),
            content: vec![ContentBlock::Text {
                text: "List tools".into(),
            }],
        }];

        let sample_skill = super::super::skills::Skill {
            name: "sample-skill".into(),
            description: "Sample skill description".into(),
            path: std::path::PathBuf::from("/tmp/sample-skill/SKILL.md"),
        };
        let mut all_tool_sets: Vec<(&str, Vec<ToolDefinition>)> = vec![
            (
                "byok_agent",
                super::super::tools::byok_tool_definitions(false, true),
            ),
            (
                "byok_plan",
                super::super::tools::byok_tool_definitions(true, true),
            ),
            (
                "assistant_agent",
                super::super::tools::tool_definitions(false),
            ),
            (
                "assistant_plan",
                super::super::tools::tool_definitions(true),
            ),
        ];
        if let Some(skill_tool) = super::super::skills::tool_definition(&[sample_skill]) {
            all_tool_sets.push(("skill_tool", vec![skill_tool]));
        }
        // Also verify a synthetic tool with an integer enum (regression guard for future tools).
        all_tool_sets.push((
            "synthetic_int_enum",
            vec![ToolDefinition {
                name: "synthetic_paged".into(),
                description: "Synthetic paged tool".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "limit": {
                            "type": "integer",
                            "enum": [10, 25, 50, 100],
                            "description": "Page size (default 50)"
                        }
                    }
                }),
            }],
        ));

        for (set_name, tools) in all_tool_sets {
            assert!(!tools.is_empty(), "{set_name}: expected non-empty tools");
            let body = build_gemini_body(
                "gemini-2.5-flash",
                "You are helpful.",
                &msgs,
                &tools,
                ReasoningEffort::Auto,
            );
            let decls = body["tools"][0]["functionDeclarations"]
                .as_array()
                .unwrap_or_else(|| panic!("{set_name}: missing functionDeclarations"));
            assert_eq!(decls.len(), tools.len(), "{set_name}: decl count mismatch");

            for (idx, decl) in decls.iter().enumerate() {
                let name = decl["name"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{set_name}[{idx}]: missing name"));
                assert!(!name.is_empty(), "{set_name}[{idx}]: empty name");
                assert!(
                    decl["description"].as_str().is_some_and(|d| !d.is_empty()),
                    "{set_name}.{name}: missing description"
                );
                if let Some(params) = decl.get("parameters") {
                    assert_eq!(
                        params.get("type").and_then(|v| v.as_str()),
                        Some("object"),
                        "{set_name}.{name}: top-level parameters must be object"
                    );
                    assert!(
                        params
                            .get("properties")
                            .and_then(|v| v.as_object())
                            .is_some_and(|p| !p.is_empty()),
                        "{set_name}.{name}: top-level parameters must have non-empty properties (otherwise omit parameters)"
                    );
                    assert_valid_gemini_schema(params, &format!("{set_name}.{name}.parameters"));
                }
            }

            // Parameterless tools in BYOK agent mode (e.g. session_info, undo, stop) omit `parameters`.
            if set_name == "byok_agent" {
                let session_info = decls
                    .iter()
                    .find(|d| d["name"] == "session_info")
                    .expect("byok_agent must include session_info");
                assert!(
                    session_info.get("parameters").is_none(),
                    "parameterless tool `session_info` should omit `parameters`"
                );
            }
        }
    }

    #[test]
    fn anthropic_sse_decoder_parses_text_and_tool_use() {
        let mut dec = SseDecoder::new(SseProtocol::Anthropic, "claude-sonnet-4-6".into());
        let sse = concat!(
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi!\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_tree\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"depth\\\":2}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let evs = dec.push_bytes(sse.as_bytes());
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::TextDelta { text, .. } if text == "Hi!")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ContentStart { block_type, tool_name: Some(n), .. } if block_type == "tool_use" && n == "get_tree")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageStop)));
    }

    #[test]
    fn openai_sse_decoder_parses_tool_calls() {
        let mut dec = SseDecoder::new(SseProtocol::OpenAiChat, "gpt-5.4".into());
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"run_luau\",\"arguments\":\"{\\\"code\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"print(1)\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4200,\"completion_tokens\":180,\"prompt_cache_hit_tokens\":3000}}\n\n",
            "data: [DONE]\n\n",
        );
        let evs = dec.push_bytes(sse.as_bytes());
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ContentStart { tool_name: Some(n), .. } if n == "run_luau")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageDelta { stop_reason: Some(s) } if s == "tool_use")));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::Usage {
                input_tokens: Some(4200),
                output_tokens: Some(180),
                cache_read_tokens: Some(3000),
            }
        )));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageStop)));
    }

    #[test]
    fn parse_models_response_handles_all_three_providers() {
        let ant = parse_models_response(
            AssistantProvider::Anthropic,
            r#"{"data":[{"id":"claude-sonnet-4-6","display_name":"Anthropic Sonnet 4.6"}]}"#,
            false,
        )
        .unwrap();
        assert_eq!(ant.len(), 1);
        assert_eq!(ant[0].id, "claude-sonnet-4-6");
        assert_eq!(ant[0].display_name, "Anthropic Sonnet 4.6");

        let oai = parse_models_response(
            AssistantProvider::OpenAI,
            r#"{"data":[{"id":"whisper-1","created":100},{"id":"gpt-4.1","created":200,"context_length":1047576},{"id":"gpt-5.4","created":300}]}"#,
            true,
        )
        .unwrap();
        assert_eq!(oai.len(), 2);
        assert_eq!(oai[0].id, "gpt-5.4");
        assert_eq!(oai[1].id, "gpt-4.1");
        assert_eq!(oai[1].context_window, Some(1_047_576));

        let gem = parse_models_response(
            AssistantProvider::Gemini,
            r#"{"models":[{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]},{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","inputTokenLimit":1048576,"supportedGenerationMethods":["generateContent"]}]}"#,
            false,
        )
        .unwrap();
        assert_eq!(gem.len(), 1);
        assert_eq!(gem[0].id, "gemini-2.5-flash");
        assert_eq!(gem[0].display_name, "Gemini 2.5 Flash");
        assert_eq!(gem[0].context_window, Some(1_048_576));
    }

    #[test]
    fn openai_responses_request_and_sse_decoder() {
        let mut cfg = ByokConfig::default();
        let custom_id = cfg.add_custom_provider();
        if let Some(p) = cfg.custom_provider_mut(&custom_id) {
            p.name = "My Proxy".into();
            p.base_url = "https://proxy.example.com/v1/responses".into();
            p.api_key = "sk-proxy-123".into();
            p.model = "gpt-5.4".into();
            p.api_mode = OpenAiApiMode::Responses;
        }
        cfg.select_provider_key(Some(&ProviderKey::Custom(custom_id.clone())), None);
        cfg.reasoning_effort = ReasoningEffort::High;

        let msgs = vec![
            ApiMessage {
                role: "user".into(),
                content: vec![ContentBlock::Text {
                    text: "Inspect Workspace".into(),
                }],
            },
            ApiMessage {
                role: "assistant".into(),
                content: vec![ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "get_tree".into(),
                    input: json!({ "depth": 2 }),
                    thought_signature: None,
                }],
            },
            ApiMessage {
                role: "user".into(),
                content: vec![ContentBlock::ToolResult {
                    id: "call_1".into(),
                    name: "get_tree".into(),
                    content: vec![json!({ "type": "text", "text": "Workspace" })],
                    is_error: Some(false),
                }],
            },
        ];
        let tools = vec![ToolDefinition {
            name: "get_tree".into(),
            description: "Read tree".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }];

        let prep = prepare_request(&cfg, "Be concise.", &msgs, &tools).unwrap();
        assert_eq!(prep.url, "https://proxy.example.com/v1/responses");
        assert_eq!(prep.protocol, SseProtocol::OpenAiResponses);
        assert_eq!(prep.provider_label, "My Proxy");
        let body: J = serde_json::from_slice(&prep.body).unwrap();
        assert_eq!(body["instructions"], "Be concise.");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "get_tree");
        assert_eq!(body["input"][0]["type"], "message");
        assert_eq!(body["input"][1]["type"], "function_call");
        assert_eq!(body["input"][1]["call_id"], "call_1");
        assert_eq!(body["input"][2]["type"], "function_call_output");

        let (models_url, _, _) =
            prepare_models_request(&cfg, &ProviderKey::Custom(custom_id)).unwrap();
        assert_eq!(models_url, "https://proxy.example.com/v1/models");

        let mut dec = SseDecoder::new(SseProtocol::OpenAiResponses, "gpt-5.4".into());
        let sse = concat!(
            "event: response.reasoning_summary_text.delta\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Checking tree\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Here you go\"}\n\n",
            "event: response.output_item.added\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_abc\",\"name\":\"run_luau\",\"arguments\":\"\"}}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":1,\"delta\":\"{\\\"code\\\":\\\"print(1)\\\"}\"}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_abc\",\"name\":\"run_luau\",\"arguments\":\"{\\\"code\\\":\\\"print(1)\\\"}\"}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":500,\"output_tokens\":42,\"input_tokens_details\":{\"cached_tokens\":100}}}}\n\n",
        );
        let evs = dec.push_bytes(sse.as_bytes());
        assert!(evs
            .iter()
            .any(|e| matches!(e, StreamEvent::ThinkingDelta { thinking, .. } if thinking == "Checking tree")));
        assert!(evs
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta { text, .. } if text == "Here you go")));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::ContentStart {
                tool_id: Some(id),
                tool_name: Some(name),
                ..
            } if id == "call_abc" && name == "run_luau"
        )));
        assert!(evs
            .iter()
            .any(|e| matches!(e, StreamEvent::JsonDelta { json_delta, .. } if json_delta.contains("print(1)"))));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::Usage {
                input_tokens: Some(500),
                output_tokens: Some(42),
                cache_read_tokens: Some(100),
            }
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::MessageDelta {
                stop_reason: Some(s)
            } if s == "tool_use"
        )));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageStop)));
    }

    #[test]
    fn reasoning_effort_maps_across_providers() {
        let msgs = vec![ApiMessage {
            role: "user".into(),
            content: vec![ContentBlock::Text { text: "hi".into() }],
        }];
        let ant_auto = build_anthropic_body("claude-sonnet-4-6", "sys", &msgs, &[], ReasoningEffort::Auto);
        assert!(ant_auto.get("thinking").is_none());

        let ant_high = build_anthropic_body("claude-sonnet-4-6", "sys", &msgs, &[], ReasoningEffort::High);
        assert_eq!(ant_high["thinking"]["type"], "adaptive");
        assert_eq!(ant_high["output_config"]["effort"], "high");

        let ant_legacy = build_anthropic_body("claude-3-7-sonnet", "sys", &msgs, &[], ReasoningEffort::Medium);
        assert_eq!(ant_legacy["thinking"]["type"], "enabled");
        assert_eq!(ant_legacy["thinking"]["budget_tokens"], 8192);

        let oai_max = build_openai_body("gpt-5.4", "sys", &msgs, &[], ReasoningEffort::Max);
        assert_eq!(oai_max["reasoning_effort"], "xhigh");
        let o3_max = build_openai_body("o3-mini", "sys", &msgs, &[], ReasoningEffort::Max);
        assert_eq!(o3_max["reasoning_effort"], "high");
        let o3_off = build_openai_body("o3-mini", "sys", &msgs, &[], ReasoningEffort::Off);
        assert!(o3_off.get("reasoning_effort").is_none());

        let gem_3 = build_gemini_body("gemini-3-flash-preview", "sys", &msgs, &[], ReasoningEffort::Low);
        assert_eq!(gem_3["generationConfig"]["thinkingConfig"]["thinkingLevel"], "LOW");
        let gem_25 = build_gemini_body("gemini-2.5-pro", "sys", &msgs, &[], ReasoningEffort::Medium);
        assert_eq!(gem_25["generationConfig"]["thinkingConfig"]["thinkingBudget"], 8192);
    }

    #[test]
    fn legacy_byok_config_deserializes_with_defaults() {
        let legacy = r#"{"provider":"openai","openai_api_key":"sk-test","openai_model":"gpt-4.1","openai_base_url":"https://api.openai.com/v1"}"#;
        let cfg: ByokConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.provider, AssistantProvider::OpenAI);
        assert_eq!(cfg.openai_api_mode, OpenAiApiMode::ChatCompletions);
        assert_eq!(cfg.reasoning_effort, ReasoningEffort::Auto);
        assert!(cfg.custom_providers.is_empty());
    }
}
