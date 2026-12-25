use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const KERNEL_NAME: &str = "kin-codex-kernel";
pub const KERNEL_VERSION: &str = "0.6.0-oss";
pub const DEFAULT_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const DEFAULT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const DEFAULT_MAX_ACCOUNTS: usize = 1024;
pub const DEFAULT_MAX_REQUEST_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub enum CliCommand {
    Version,
    Shared(PathBuf),
    PerSlot(PathBuf),
}

pub fn parse_cli_args<I>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = String>,
{
    let args: Vec<String> = args.into_iter().collect();
    match args.as_slice() {
        [flag] if flag == "--version" => Ok(CliCommand::Version),
        [flag, cfg] if flag == "--shared" && !cfg.starts_with('-') && !cfg.trim().is_empty() => {
            Ok(CliCommand::Shared(PathBuf::from(cfg)))
        }
        [cfg] if !cfg.starts_with('-') && !cfg.trim().is_empty() => {
            Ok(CliCommand::PerSlot(PathBuf::from(cfg)))
        }
        _ => Err(
            "usage: kin-codex-kernel <config.json> | --shared <shared.json> | --version".to_owned(),
        ),
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SharedConfig {
    pub socket_path: String,
    pub internal_token: String,
    #[serde(default = "default_max_accounts")]
    pub max_accounts: usize,
    #[serde(default)]
    #[allow(dead_code)]
    pub breaker_cooldown_ms: Option<u64>,
    #[serde(default)]
    pub test_endpoints: bool,
    #[serde(default)]
    pub oauth_token_url: Option<String>,
    #[serde(default)]
    pub codex_base_url: Option<String>,
}

fn default_max_accounts() -> usize {
    DEFAULT_MAX_ACCOUNTS
}

impl SharedConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed reading shared config {}: {e}", path.display()))?;
        let cfg: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid shared config JSON: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.socket_path.trim().is_empty() {
            return Err("missing socket_path".to_owned());
        }
        if self.internal_token.trim().is_empty() {
            return Err("missing internal_token".to_owned());
        }
        if self.max_accounts == 0 {
            return Err("invalid max_accounts".to_owned());
        }
        Ok(())
    }

    pub fn effective_oauth_token_url(&self) -> String {
        if self.test_endpoints {
            if let Some(u) = self
                .oauth_token_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return u.to_owned();
            }
        }
        DEFAULT_OAUTH_TOKEN_URL.to_owned()
    }

    pub fn effective_codex_base_url(&self) -> String {
        if self.test_endpoints {
            if let Some(u) = self
                .codex_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return u.trim_end_matches('/').to_owned();
            }
        }
        if let Ok(env_url) = std::env::var("KIN_CODEX_BASE_URL") {
            let t = env_url.trim().trim_end_matches('/');
            if !t.is_empty() {
                return t.to_owned();
            }
        }
        DEFAULT_CODEX_BASE_URL.to_owned()
    }
}

#[derive(Clone, Debug)]
pub struct PerSlotConfig {
    pub vm_id: String,
    pub device_id: String,
    pub socket_path: String,
    pub credential_path: String,
    pub internal_token: String,
    pub proxy_url: String,
    pub proxy_required: bool,
    pub max_request_bytes: u64,
    pub max_concurrency: usize,
    pub test_endpoints: bool,
    pub oauth_token_url: Option<String>,
    pub codex_base_url: Option<String>,
}

impl PerSlotConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed reading per-slot config {}: {e}", path.display()))?;
        let doc: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid per-slot config JSON: {e}"))?;
        let obj = doc
            .as_object()
            .ok_or_else(|| "config must be JSON object".to_owned())?;

        let req_str = |k: &str| -> Result<String, String> {
            match obj.get(k) {
                Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
                _ => Err(format!("missing or empty {k}")),
            }
        };

        let vm_id = req_str("vm_id")?;
        let device_id = req_str("device_id")?;
        let socket_path = req_str("socket_path")?;
        let credential_path = req_str("credential_path")?;
        let internal_token = req_str("internal_token")?;

        let proxy_url = match obj.get("proxy_url") {
            None => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(_) => return Err("proxy_url must be string, not null".to_owned()),
        };
        let proxy_required = match obj.get("proxy_required") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("proxy_required must be bool".to_owned()),
        };
        if proxy_required && proxy_url.is_empty() {
            return Err("proxy required".to_owned());
        }

        let max_request_bytes = obj
            .get("max_request_bytes")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_MAX_REQUEST_BYTES);
        let max_concurrency = obj
            .get("max_concurrency")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .map(|v| v as usize)
            .unwrap_or(4);

        let test_endpoints = obj
            .get("test_endpoints")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let oauth_token_url = obj
            .get("oauth_token_url")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let codex_base_url = obj
            .get("codex_base_url")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty());

        Ok(Self {
            vm_id,
            device_id,
            socket_path,
            credential_path,
            internal_token,
            proxy_url,
            proxy_required,
            max_request_bytes,
            max_concurrency,
            test_endpoints,
            oauth_token_url,
            codex_base_url,
        })
    }

    pub fn effective_oauth_token_url(&self) -> String {
        if self.test_endpoints {
            if let Some(u) = self.oauth_token_url.as_deref() {
                return u.to_owned();
            }
        }
        DEFAULT_OAUTH_TOKEN_URL.to_owned()
    }

    pub fn effective_codex_base_url(&self) -> String {
        if self.test_endpoints {
            if let Some(u) = self.codex_base_url.as_deref() {
                return u.to_owned();
            }
        }
        if let Ok(env_url) = std::env::var("KIN_CODEX_BASE_URL") {
            let t = env_url.trim().trim_end_matches('/');
            if !t.is_empty() {
                return t.to_owned();
            }
        }
        DEFAULT_CODEX_BASE_URL.to_owned()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AccountEnv {
    #[serde(rename = "ref")]
    pub account_ref: String,
    pub env_generation: u64,
    pub expected_env_generation: u64,
    pub enabled: bool,
    pub credential_path: String,
    pub device_id: String,
    pub telemetry_runtime: Option<Value>,
    pub proxy_url: String,
    pub proxy_required: bool,
    pub proxy_max_ws_connections: Option<u64>,
    pub max_request_bytes: Option<u64>,
    pub max_concurrency: usize,
}

impl AccountEnv {
    pub fn parse_and_validate(val: &Value) -> Result<Self, String> {
        let obj = val
            .as_object()
            .ok_or_else(|| "account entry must be object".to_owned())?;

        let req_str = |k: &str| -> Result<String, String> {
            match obj.get(k) {
                Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
                _ => Err(format!("missing field `{k}`")),
            }
        };

        let account_ref = req_str("ref")?;
        let credential_path = req_str("credential_path")?;
        let device_id = req_str("device_id")?;

        let env_generation = match obj.get("env_generation") {
            Some(v) => v
                .as_u64()
                .filter(|g| *g >= 1)
                .ok_or_else(|| "env_generation must be at least 1".to_owned())?,
            None => return Err("env_generation must be at least 1".to_owned()),
        };

        let expected_env_generation = match obj.get("expected_env_generation") {
            None | Some(Value::Null) => 0,
            Some(v) => v
                .as_u64()
                .ok_or_else(|| "invalid expected_env_generation".to_owned())?,
        };

        let max_concurrency = match obj.get("max_concurrency") {
            Some(v) => v
                .as_u64()
                .filter(|m| *m >= 1)
                .map(|m| m as usize)
                .ok_or_else(|| "missing or invalid max_concurrency".to_owned())?,
            None => return Err("missing or invalid max_concurrency".to_owned()),
        };

        let enabled = match obj.get("enabled") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("enabled must be bool".to_owned()),
        };

        let proxy_url = match obj.get("proxy_url") {
            None => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(_) => return Err("proxy_url must be string".to_owned()),
        };

        let proxy_required = match obj.get("proxy_required") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("proxy_required must be bool".to_owned()),
        };

        if proxy_required && proxy_url.is_empty() {
            return Err("proxy required".to_owned());
        }

        let proxy_max_ws_connections = obj
            .get("proxy_max_ws_connections")
            .and_then(Value::as_u64);
        let max_request_bytes = obj.get("max_request_bytes").and_then(Value::as_u64);
        let telemetry_runtime = obj
            .get("telemetry_runtime")
            .filter(|v| !v.is_null())
            .cloned();

        Ok(Self {
            account_ref,
            env_generation,
            expected_env_generation,
            enabled,
            credential_path,
            device_id,
            telemetry_runtime,
            proxy_url,
            proxy_required,
            proxy_max_ws_connections,
            max_request_bytes,
            max_concurrency,
        })
    }

    pub fn same_content(&self, other: &Self) -> bool {
        self.account_ref == other.account_ref
            && self.env_generation == other.env_generation
            && self.enabled == other.enabled
            && self.credential_path == other.credential_path
            && self.device_id == other.device_id
            && self.telemetry_runtime == other.telemetry_runtime
            && self.proxy_url == other.proxy_url
            && self.proxy_required == other.proxy_required
            && self.proxy_max_ws_connections == other.proxy_max_ws_connections
            && self.max_request_bytes == other.max_request_bytes
            && self.max_concurrency == other.max_concurrency
    }
}
