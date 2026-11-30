use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;

use commit_untangle_llm::{LlmError, ModelSpec, ProviderKind, ProviderModel};
use serde::{Deserialize, Serialize};

use crate::config::resolve_chat_defaults;

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigScope {
    Local,
    Global,
}

impl ConfigScope {
    fn git_flag(self) -> &'static str {
        match self {
            Self::Local => "--local",
            Self::Global => "--global",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitConfigEntryDto {
    pub key: String,
    pub value: String,
    pub scope: String,  // "local" | "global" | "system" | "worktree" | "command" | ...
    pub origin: String, // e.g. "file:/home/user/.gitconfig"
    pub is_secret: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigStatusDto {
    pub id: String,
    pub label: String,
    pub env_var: String,
    pub base_url_env_var: String,
    pub git_api_key: String,
    pub git_base_url_key: String,
    pub requires_api_key: bool,
    pub configured: bool,
    /// Effective source of the API key: "session-env" | "env" | "local" | "global" | "none"
    pub active_source: String,
    pub env_configured: bool,
    pub session_env_configured: bool,
    pub local_configured: bool,
    pub global_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masked_key: Option<String>,
    pub default_base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_base_url: Option<String>,
    /// "session-env" | "env" | "local" | "global" | "default"
    pub base_url_source: String,
    pub example_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSnapshotDto {
    pub repo_path: String,
    pub entries: Vec<GitConfigEntryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_model_source: Option<String>,
    pub providers: Vec<ProviderConfigStatusDto>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetConfigRequest {
    pub scope: ConfigScope,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsetConfigRequest {
    pub scope: ConfigScope,
    pub key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetProviderConfigRequest {
    pub provider: String,
    /// "global" | "local" | "session-env"
    pub storage: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    pub base_url: Option<String>,
    #[serde(default)]
    pub clear_base_url: bool,
}

// ---------------------------------------------------------------------------
// Provider Descriptors
// ---------------------------------------------------------------------------

struct ProviderSpecMeta {
    id: &'static str,
    kind: ProviderKind,
    label: &'static str,
    env_var: &'static str,
    alt_env_var: Option<&'static str>,
    base_url_env_var: &'static str,
    default_base_url: &'static str,
    requires_api_key: bool,
    example_models: &'static [&'static str],
}

const PROVIDERS: &[ProviderSpecMeta] = &[
    ProviderSpecMeta {
        id: "anthropic",
        kind: ProviderKind::Anthropic,
        label: "Anthropic",
        env_var: "ANTHROPIC_API_KEY",
        alt_env_var: None,
        base_url_env_var: "ANTHROPIC_BASE_URL",
        default_base_url: "https://api.anthropic.com",
        requires_api_key: true,
        example_models: &[
            "anthropic::claude-sonnet-4-5",
            "anthropic::claude-haiku-4-5",
        ],
    },
    ProviderSpecMeta {
        id: "openai",
        kind: ProviderKind::OpenAi,
        label: "OpenAI",
        env_var: "OPENAI_API_KEY",
        alt_env_var: None,
        base_url_env_var: "OPENAI_BASE_URL",
        default_base_url: "https://api.openai.com",
        requires_api_key: true,
        example_models: &["openai::gpt-4.1", "openai::gpt-4.1-mini"],
    },
    ProviderSpecMeta {
        id: "gemini",
        kind: ProviderKind::Gemini,
        label: "Google Gemini",
        env_var: "GEMINI_API_KEY",
        alt_env_var: Some("GOOGLE_API_KEY"),
        base_url_env_var: "GEMINI_BASE_URL",
        default_base_url: "https://generativelanguage.googleapis.com",
        requires_api_key: true,
        example_models: &["gemini::gemini-2.5-pro", "gemini::gemini-2.5-flash"],
    },
    ProviderSpecMeta {
        id: "openrouter",
        kind: ProviderKind::OpenRouter,
        label: "OpenRouter",
        env_var: "OPENROUTER_API_KEY",
        alt_env_var: None,
        base_url_env_var: "OPENROUTER_BASE_URL",
        default_base_url: "https://openrouter.ai/api",
        requires_api_key: true,
        example_models: &["openrouter::anthropic/claude-sonnet-4"],
    },
    ProviderSpecMeta {
        id: "ollama",
        kind: ProviderKind::Ollama,
        label: "Ollama (Local)",
        env_var: "OLLAMA_API_KEY",
        alt_env_var: None,
        base_url_env_var: "OLLAMA_HOST",
        default_base_url: "http://127.0.0.1:11434",
        requires_api_key: false,
        example_models: &["ollama::qwen2.5-coder", "ollama::llama3.1"],
    },
];

fn find_provider_by_id(id: &str) -> Option<&'static ProviderSpecMeta> {
    let lower = id.trim().to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.id == lower)
}

fn find_provider_by_kind(kind: ProviderKind) -> &'static ProviderSpecMeta {
    PROVIDERS
        .iter()
        .find(|p| p.kind == kind)
        .expect("all ProviderKind variants present in PROVIDERS")
}

// ---------------------------------------------------------------------------
// ScopeConfigManager
// ---------------------------------------------------------------------------

pub struct ScopeConfigManager {
    repo_dir: PathBuf,
    /// Ephemeral, session-only environment variable overrides (never persisted to disk).
    session_env: RwLock<HashMap<String, String>>,
}

impl ScopeConfigManager {
    pub fn new(repo_dir: PathBuf) -> Self {
        Self {
            repo_dir,
            session_env: RwLock::new(HashMap::new()),
        }
    }

    /// Reads the full git config list (with scope & origin), effective model, and provider key status.
    pub fn snapshot(&self) -> Result<ConfigSnapshotDto, String> {
        let raw_entries = list_git_config_entries(&self.repo_dir)?;
        let entries: Vec<GitConfigEntryDto> = raw_entries
            .iter()
            .map(|e| {
                let is_secret = is_secret_config_key(&e.key);
                GitConfigEntryDto {
                    key: e.key.clone(),
                    value: if is_secret {
                        mask_secret(&e.value)
                    } else {
                        e.value.clone()
                    },
                    scope: e.scope.clone(),
                    origin: e.origin.clone(),
                    is_secret,
                }
            })
            .collect();

        let (effective_model, effective_model_source) =
            resolve_effective_model(&self.repo_dir, &raw_entries);

        let providers = self.provider_statuses_from(&raw_entries);

        Ok(ConfigSnapshotDto {
            repo_path: self.repo_dir.display().to_string(),
            entries,
            effective_model,
            effective_model_source,
            providers,
        })
    }

    pub fn provider_statuses(&self) -> Vec<ProviderConfigStatusDto> {
        let raw_entries = list_git_config_entries(&self.repo_dir).unwrap_or_default();
        self.provider_statuses_from(&raw_entries)
    }

    fn provider_statuses_from(
        &self,
        raw_entries: &[RawConfigEntry],
    ) -> Vec<ProviderConfigStatusDto> {
        let session_env = self.session_env.read().unwrap();

        PROVIDERS
            .iter()
            .map(|p| {
                let git_api_key = format!("untangle-provider.{}.apikey", p.id);
                let git_base_url_key = format!("untangle-provider.{}.baseurl", p.id);

                let sess_key = session_env
                    .get(p.env_var)
                    .filter(|s| !s.trim().is_empty())
                    .cloned();
                let proc_key = read_process_env(p.env_var)
                    .or_else(|| p.alt_env_var.and_then(read_process_env));
                let local_key = find_entry_value(raw_entries, "local", &git_api_key);
                let global_key = find_entry_value(raw_entries, "global", &git_api_key);

                let (active_key, active_source) = if let Some(ref v) = sess_key {
                    (Some(v.clone()), "session-env")
                } else if let Some(ref v) = proc_key {
                    (Some(v.clone()), "env")
                } else if let Some(ref v) = local_key {
                    (Some(v.clone()), "local")
                } else if let Some(ref v) = global_key {
                    (Some(v.clone()), "global")
                } else {
                    (None, "none")
                };

                let sess_url = session_env
                    .get(p.base_url_env_var)
                    .filter(|s| !s.trim().is_empty())
                    .cloned();
                let proc_url = read_process_env(p.base_url_env_var);
                let local_url = find_entry_value(raw_entries, "local", &git_base_url_key);
                let global_url = find_entry_value(raw_entries, "global", &git_base_url_key);

                let (effective_base_url, base_url_source) = if let Some(v) = sess_url {
                    (Some(v), "session-env")
                } else if let Some(v) = proc_url {
                    (Some(v), "env")
                } else if let Some(v) = local_url {
                    (Some(v), "local")
                } else if let Some(v) = global_url {
                    (Some(v), "global")
                } else {
                    (None, "default")
                };

                let configured = !p.requires_api_key || active_key.is_some();

                ProviderConfigStatusDto {
                    id: p.id.to_owned(),
                    label: p.label.to_owned(),
                    env_var: p.env_var.to_owned(),
                    base_url_env_var: p.base_url_env_var.to_owned(),
                    git_api_key: format!("untangle-provider.{}.apiKey", p.id),
                    git_base_url_key: format!("untangle-provider.{}.baseUrl", p.id),
                    requires_api_key: p.requires_api_key,
                    configured,
                    active_source: active_source.to_owned(),
                    env_configured: proc_key.is_some(),
                    session_env_configured: sess_key.is_some(),
                    local_configured: local_key.is_some(),
                    global_configured: global_key.is_some(),
                    masked_key: active_key.as_deref().map(mask_secret),
                    default_base_url: p.default_base_url.to_owned(),
                    effective_base_url,
                    base_url_source: base_url_source.to_owned(),
                    example_models: p.example_models.iter().map(|s| (*s).to_owned()).collect(),
                }
            })
            .collect()
    }

    /// Builds a `ProviderModel` resolving API keys & base URLs from:
    /// 1. Session-only env overrides (from Config UI)
    /// 2. Process environment variables
    /// 3. Local git config (`untangle-provider.<provider>.apiKey` / `baseUrl`)
    /// 4. Global git config (`untangle-provider.<provider>.apiKey` / `baseUrl`)
    pub fn build_provider_model(&self, spec_str: &str) -> Result<ProviderModel, LlmError> {
        let spec = ModelSpec::parse(spec_str)?;
        let meta = find_provider_by_kind(spec.provider);
        let raw_entries = list_git_config_entries(&self.repo_dir).unwrap_or_default();
        let session_env = self.session_env.read().unwrap();

        let git_api_key = format!("untangle-provider.{}.apikey", meta.id);
        let git_base_url_key = format!("untangle-provider.{}.baseurl", meta.id);

        let api_key = session_env
            .get(meta.env_var)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| read_process_env(meta.env_var))
            .or_else(|| meta.alt_env_var.and_then(read_process_env))
            .or_else(|| find_entry_value(&raw_entries, "local", &git_api_key))
            .or_else(|| find_entry_value(&raw_entries, "global", &git_api_key));

        if meta.requires_api_key && api_key.is_none() {
            return Err(LlmError::MissingApiKey(format!(
                "{} (or git config untangle-provider.{}.apiKey)",
                meta.env_var, meta.id
            )));
        }

        let base_url = session_env
            .get(meta.base_url_env_var)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| read_process_env(meta.base_url_env_var))
            .or_else(|| find_entry_value(&raw_entries, "local", &git_base_url_key))
            .or_else(|| find_entry_value(&raw_entries, "global", &git_base_url_key))
            .unwrap_or_else(|| meta.default_base_url.to_owned());

        ProviderModel::new(spec, api_key, base_url)
    }

    pub fn set_config(&self, req: SetConfigRequest) -> Result<ConfigSnapshotDto, String> {
        let key = validate_git_config_key(&req.key)?;
        run_git_config(
            &self.repo_dir,
            &[req.scope.git_flag(), "--replace-all", key, &req.value],
        )?;
        self.snapshot()
    }

    pub fn unset_config(&self, req: UnsetConfigRequest) -> Result<ConfigSnapshotDto, String> {
        let key = validate_git_config_key(&req.key)?;
        run_git_config_allow_missing(
            &self.repo_dir,
            &[req.scope.git_flag(), "--unset-all", key],
        )?;
        self.snapshot()
    }

    pub fn set_provider_config(
        &self,
        req: SetProviderConfigRequest,
    ) -> Result<ConfigSnapshotDto, String> {
        let meta = find_provider_by_id(&req.provider)
            .ok_or_else(|| format!("Unknown provider `{}`.", req.provider))?;

        match req.storage.trim().to_ascii_lowercase().as_str() {
            "session-env" | "env" => {
                let mut env = self.session_env.write().unwrap();
                if req.clear_api_key {
                    env.remove(meta.env_var);
                } else if let Some(ref key) = req.api_key {
                    let trimmed = key.trim();
                    if trimmed.is_empty() {
                        env.remove(meta.env_var);
                    } else {
                        env.insert(meta.env_var.to_owned(), trimmed.to_owned());
                    }
                }
                if req.clear_base_url {
                    env.remove(meta.base_url_env_var);
                } else if let Some(ref url) = req.base_url {
                    let trimmed = url.trim();
                    if trimmed.is_empty() {
                        env.remove(meta.base_url_env_var);
                    } else {
                        env.insert(meta.base_url_env_var.to_owned(), trimmed.to_owned());
                    }
                }
            }
            "global" | "local" => {
                let scope = if req.storage.eq_ignore_ascii_case("global") {
                    ConfigScope::Global
                } else {
                    ConfigScope::Local
                };
                let api_key_name = format!("untangle-provider.{}.apiKey", meta.id);
                let base_url_name = format!("untangle-provider.{}.baseUrl", meta.id);

                if req.clear_api_key {
                    run_git_config_allow_missing(
                        &self.repo_dir,
                        &[scope.git_flag(), "--unset-all", &api_key_name],
                    )?;
                } else if let Some(ref key) = req.api_key {
                    let trimmed = key.trim();
                    if !trimmed.is_empty() {
                        run_git_config(
                            &self.repo_dir,
                            &[scope.git_flag(), "--replace-all", &api_key_name, trimmed],
                        )?;
                    }
                }

                if req.clear_base_url {
                    run_git_config_allow_missing(
                        &self.repo_dir,
                        &[scope.git_flag(), "--unset-all", &base_url_name],
                    )?;
                } else if let Some(ref url) = req.base_url {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() {
                        run_git_config(
                            &self.repo_dir,
                            &[scope.git_flag(), "--replace-all", &base_url_name, trimmed],
                        )?;
                    }
                }
            }
            other => {
                return Err(format!(
                    "Invalid storage `{other}` (expected `global`, `local`, or `session-env`)."
                ));
            }
        }

        self.snapshot()
    }
}

// ---------------------------------------------------------------------------
// Internal Git Config Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RawConfigEntry {
    scope: String,
    origin: String,
    key: String,
    value: String,
}

fn list_git_config_entries(repo_dir: &Path) -> Result<Vec<RawConfigEntry>, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(["config", "--list", "--show-scope", "--show-origin", "-z"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to execute `git config`: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git config --list failed: {}", stderr.trim()));
    }

    Ok(parse_git_config_z_entries(&out.stdout))
}

/// Parses NUL-delimited output of `git config --list --show-scope --show-origin -z`.
/// Each entry consists of 3 NUL-terminated fields: `<scope>\0<origin>\0<key>[\n<value>]\0`.
pub fn parse_git_config_z(raw: &[u8]) -> Vec<(String, String, String, String)> {
    // Public helper wrapper is below; internal version returns RawConfigEntry.
    parse_git_config_z_entries(raw)
        .into_iter()
        .map(|e| (e.scope, e.origin, e.key, e.value))
        .collect()
}

fn parse_git_config_z_entries(raw: &[u8]) -> Vec<RawConfigEntry> {
    let mut parts = raw.split(|&b| b == 0);
    let mut entries = Vec::new();
    while let Some(scope_bytes) = parts.next() {
        if scope_bytes.is_empty() {
            continue;
        }
        let Some(origin_bytes) = parts.next() else {
            break;
        };
        let Some(kv_bytes) = parts.next() else {
            break;
        };
        let scope = String::from_utf8_lossy(scope_bytes).trim().to_owned();
        let origin = String::from_utf8_lossy(origin_bytes).trim().to_owned();
        let kv = String::from_utf8_lossy(kv_bytes);
        let (key, value) = match kv.split_once('\n') {
            Some((k, v)) => (k.to_owned(), v.to_owned()),
            None => (kv.into_owned(), String::new()),
        };
        if key.is_empty() {
            continue;
        }
        entries.push(RawConfigEntry {
            scope,
            origin,
            key,
            value,
        });
    }
    entries
}

fn find_entry_value(
    entries: &[RawConfigEntry],
    scope: &str,
    key_lower: &str,
) -> Option<String> {
    // Git config is last-wins within a scope.
    entries
        .iter()
        .rev()
        .find(|e| e.scope.eq_ignore_ascii_case(scope) && e.key.eq_ignore_ascii_case(key_lower))
        .map(|e| e.value.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn resolve_effective_model(
    repo_dir: &Path,
    entries: &[RawConfigEntry],
) -> (Option<String>, Option<String>) {
    if let Some(v) = find_entry_value(entries, "local", "untangle.model") {
        return (Some(v), Some("local".to_owned()));
    }
    if let Some(v) = find_entry_value(entries, "global", "untangle.model") {
        return (Some(v), Some("global".to_owned()));
    }
    if let Ok(defaults) = resolve_chat_defaults(repo_dir) {
        if let Some(m) = defaults.model {
            return (Some(m), Some("config".to_owned()));
        }
    }
    (None, None)
}

fn run_git_config(repo_dir: &Path, args: &[&str]) -> Result<(), String> {
    let mut full = vec!["config"];
    full.extend_from_slice(args);
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(&full)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to execute `git config`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "git {} failed: {}",
            full.join(" "),
            stderr.trim()
        ));
    }
    Ok(())
}

fn run_git_config_allow_missing(repo_dir: &Path, args: &[&str]) -> Result<(), String> {
    let mut full = vec!["config"];
    full.extend_from_slice(args);
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(&full)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to execute `git config`: {e}"))?;
    // Exit code 5 means "key does not exist" in `git config --unset*`.
    if !out.status.success() && out.status.code() != Some(5) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "git {} failed: {}",
            full.join(" "),
            stderr.trim()
        ));
    }
    Ok(())
}

pub fn validate_git_config_key(raw: &str) -> Result<&str, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("Config key cannot be empty.".to_owned());
    }
    if key.starts_with('-') || key.contains('\0') || key.contains('\n') || key.contains('\r') {
        return Err(format!("Invalid git config key `{key}`."));
    }
    let Some((section, rest)) = key.split_once('.') else {
        return Err(format!(
            "Git config key `{key}` must include a section and variable name (e.g. `user.name` or `core.editor`)."
        ));
    };
    if section.is_empty()
        || !section
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!(
            "Invalid section name `{section}` in git config key `{key}`."
        ));
    }
    let var = rest.rsplit('.').next().unwrap_or("");
    if var.is_empty()
        || !var.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!(
            "Invalid variable name `{var}` in git config key `{key}` (must start with a letter and contain only letters, digits, or hyphens)."
        ));
    }
    Ok(key)
}

pub fn is_secret_config_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("apikey")
        || lower.contains("api-key")
        || lower.contains("api_key")
        || lower.ends_with(".token")
        || lower.ends_with(".secret")
        || lower.ends_with(".password")
}

pub fn mask_secret(val: &str) -> String {
    let trimmed = val.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_owned();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

fn read_process_env(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}
