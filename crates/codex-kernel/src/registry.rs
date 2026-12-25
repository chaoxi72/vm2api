use crate::config::{AccountEnv, DEFAULT_MAX_REQUEST_BYTES, PerSlotConfig, SharedConfig};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelRunMode {
    Shared,
    PerSlot,
}

#[derive(Clone, Debug)]
pub struct ManagedAccount {
    pub env: AccountEnv,
    pub binding_generation: u64,
    pub last_binding_key: Option<String>,
    pub cred_lock: Arc<tokio::sync::Mutex<()>>,
    pub inflight: Arc<AtomicUsize>,
}

impl ManagedAccount {
    pub fn new(env: AccountEnv) -> Self {
        let initial_binding = read_credential_doc(Path::new(&env.credential_path))
            .as_ref()
            .and_then(extract_binding_key);
        Self {
            env,
            binding_generation: 1,
            last_binding_key: initial_binding,
            cred_lock: Arc::new(tokio::sync::Mutex::new(())),
            inflight: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[derive(Debug)]
pub struct RegistryInner {
    pub registry_state: &'static str,
    pub registry_rev: u64,
    pub accounts: HashMap<String, ManagedAccount>,
    pub tombstones: HashMap<String, u64>,
}

pub struct KernelRegistry {
    pub mode: KernelRunMode,
    pub internal_token: String,
    pub max_accounts: usize,
    pub oauth_token_url: String,
    pub codex_base_url: String,
    pub per_slot_vm_id: Option<String>,
    pub per_slot_device_id: Option<String>,
    pub inner: Mutex<RegistryInner>,
}

#[derive(Clone, Debug)]
pub struct KernelError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub upstream_sent: bool,
}

impl KernelError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            upstream_sent: false,
        }
    }

    #[allow(dead_code)]
    pub fn with_sent(mut self, sent: bool) -> Self {
        self.upstream_sent = sent;
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "type": "kin_error",
            }
        })
    }
}

impl KernelRegistry {
    pub fn new_shared(cfg: &SharedConfig) -> Self {
        Self {
            mode: KernelRunMode::Shared,
            internal_token: cfg.internal_token.clone(),
            max_accounts: cfg.max_accounts,
            oauth_token_url: cfg.effective_oauth_token_url(),
            codex_base_url: cfg.effective_codex_base_url(),
            per_slot_vm_id: None,
            per_slot_device_id: None,
            inner: Mutex::new(RegistryInner {
                registry_state: "empty",
                registry_rev: 1,
                accounts: HashMap::new(),
                tombstones: HashMap::new(),
            }),
        }
    }

    pub fn new_per_slot(cfg: &PerSlotConfig) -> Self {
        let env = AccountEnv {
            account_ref: cfg.vm_id.clone(),
            env_generation: 1,
            expected_env_generation: 0,
            enabled: true,
            credential_path: cfg.credential_path.clone(),
            device_id: cfg.device_id.clone(),
            telemetry_runtime: None,
            proxy_url: cfg.proxy_url.clone(),
            proxy_required: cfg.proxy_required,
            proxy_max_ws_connections: None,
            max_request_bytes: Some(cfg.max_request_bytes),
            max_concurrency: cfg.max_concurrency,
        };
        let mut accounts = HashMap::new();
        accounts.insert(cfg.vm_id.clone(), ManagedAccount::new(env));
        Self {
            mode: KernelRunMode::PerSlot,
            internal_token: cfg.internal_token.clone(),
            max_accounts: 1,
            oauth_token_url: cfg.effective_oauth_token_url(),
            codex_base_url: cfg.effective_codex_base_url(),
            per_slot_vm_id: Some(cfg.vm_id.clone()),
            per_slot_device_id: Some(cfg.device_id.clone()),
            inner: Mutex::new(RegistryInner {
                registry_state: "ready",
                registry_rev: 1,
                accounts,
                tombstones: HashMap::new(),
            }),
        }
    }

    pub fn health_json(&self) -> Value {
        let g = self.inner.lock();
        match self.mode {
            KernelRunMode::Shared => {
                let total = g.accounts.len();
                let ready = g.accounts.values().filter(|a| a.env.enabled).count();
                let failing = total.saturating_sub(ready);
                json!({
                    "ok": true,
                    "abi": 2,
                    "mode": "shared",
                    "pid": std::process::id(),
                    "version": crate::config::KERNEL_VERSION,
                    "registry_state": g.registry_state,
                    "accounts": {
                        "total": total,
                        "ready": ready,
                        "failing": failing,
                    },
                })
            }
            KernelRunMode::PerSlot => json!({
                "ok": true,
                "abi": 1,
                "pid": std::process::id(),
                "vm_id": self.per_slot_vm_id,
                "device_id": self.per_slot_device_id,
                "version": crate::config::KERNEL_VERSION,
            }),
        }
    }

    pub fn describe_json(&self) -> Value {
        match self.mode {
            KernelRunMode::Shared => json!({
                "abi": 2,
                "kernel": crate::config::KERNEL_NAME,
                "kernel_version": crate::config::KERNEL_VERSION,
                "capabilities": ["multi_account", "uds_packed_v1", "account_ops"],
            }),
            KernelRunMode::PerSlot => json!({
                "abi": 1,
                "kernel": crate::config::KERNEL_NAME,
                "kernel_version": crate::config::KERNEL_VERSION,
                "capabilities": ["responses", "uds_packed_v1"],
            }),
        }
    }

    pub fn list_accounts_json(&self) -> Value {
        let g = self.inner.lock();
        let rows: Vec<Value> = g
            .accounts
            .values()
            .map(|acct| {
                let doc = read_credential_doc(Path::new(&acct.env.credential_path));
                let cred_gen = doc
                    .as_ref()
                    .and_then(|d| d.get("kin_credential_generation"))
                    .and_then(Value::as_u64);
                json!({
                    "ref": acct.env.account_ref,
                    "env_generation": acct.env.env_generation,
                    "binding_generation": acct.binding_generation,
                    "credential_generation": cred_gen,
                    "state": if acct.env.enabled { "ready" } else { "disabled" },
                    "max_request_bytes": acct.env.max_request_bytes.unwrap_or(DEFAULT_MAX_REQUEST_BYTES),
                })
            })
            .collect();
        json!({
            "registry_revision": format!("{:016x}", g.registry_rev),
            "registry_state": g.registry_state,
            "accounts": rows,
        })
    }

    pub fn account_health(&self, account_ref: &str) -> Result<Value, KernelError> {
        let g = self.inner.lock();
        let acct = require_managed(&g, account_ref)?;
        let doc = read_credential_doc(Path::new(&acct.env.credential_path));
        let cred_gen = doc.as_ref().map(credential_generation_of);
        Ok(json!({
            "ok": true,
            "ref": acct.env.account_ref,
            "env_generation": acct.env.env_generation,
            "binding_generation": acct.binding_generation,
            "credential_generation": cred_gen,
            "state": if acct.env.enabled { "ready" } else { "disabled" },
            "inflight": acct.inflight.load(Ordering::Relaxed),
        }))
    }

    pub fn reconcile(&self, body: &Value) -> Result<Value, KernelError> {
        let items = body
            .get("accounts")
            .and_then(Value::as_array)
            .ok_or_else(|| KernelError::new(400, "invalid_request", "accounts required"))?;

        if items.len() > self.max_accounts {
            return Err(KernelError::new(
                400,
                "max_accounts_exceeded",
                format!("account count exceeds max_accounts ({})", self.max_accounts),
            ));
        }

        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            let env = AccountEnv::parse_and_validate(item)
                .map_err(|msg| KernelError::new(400, "invalid_request", msg))?;
            parsed.push(env);
        }

        let expected_rev = body
            .get("expected_registry_revision")
            .and_then(Value::as_str);

        let mut g = self.inner.lock();
        let cur_rev = format!("{:016x}", g.registry_rev);
        if let Some(exp) = expected_rev {
            if exp != cur_rev {
                return Err(KernelError::new(
                    409,
                    "generation_conflict",
                    "expected_registry_revision mismatch",
                ));
            }
        }

        let RegistryInner {
            registry_state,
            registry_rev,
            accounts,
            tombstones,
        } = &mut *g;

        let mut next_accounts = HashMap::with_capacity(parsed.len());
        for env in parsed {
            let acct_ref = env.account_ref.clone();
            let managed = if let Some(mut existing) = accounts.remove(&acct_ref) {
                existing.env = env;
                existing
            } else {
                ManagedAccount::new(env)
            };
            tombstones.remove(&acct_ref);
            next_accounts.insert(acct_ref, managed);
        }

        for (removed_ref, old_acct) in accounts.drain() {
            let prev_tomb = tombstones.get(&removed_ref).copied().unwrap_or(0);
            tombstones.insert(removed_ref, prev_tomb.max(old_acct.env.env_generation));
        }

        *accounts = next_accounts;
        *registry_state = "ready";
        *registry_rev += 1;

        Ok(json!({
            "ok": true,
            "registry_state": "ready",
            "accounts": accounts.len(),
            "registry_revision": format!("{:016x}", *registry_rev),
        }))
    }

    pub fn upsert_account(&self, account_ref: &str, body: &Value) -> Result<(u16, Value), KernelError> {
        let mut env = AccountEnv::parse_and_validate(body)
            .map_err(|msg| KernelError::new(400, "invalid_request", msg))?;
        if env.account_ref != account_ref {
            env.account_ref = account_ref.to_owned();
        }

        let mut g = self.inner.lock();
        if g.registry_state != "ready" {
            return Err(KernelError::new(
                503,
                "registry_not_ready",
                "registry not reconciled yet",
            ));
        }

        let env_gen = env.env_generation;
        if let Some(existing) = g.accounts.get_mut(account_ref) {
            let cur = existing.env.env_generation;
            if env_gen < cur {
                return Err(KernelError::new(
                    409,
                    "stale_generation",
                    "env_generation older than current",
                ));
            }
            if env_gen == cur {
                if env.same_content(&existing.env) {
                    return Ok((
                        200,
                        json!({
                            "ok": true,
                            "ref": account_ref,
                            "env_generation": cur,
                            "binding_generation": existing.binding_generation,
                        }),
                    ));
                }
                return Err(KernelError::new(
                    409,
                    "generation_conflict",
                    "conflicting account config for same env_generation",
                ));
            }
            if env.expected_env_generation != cur {
                return Err(KernelError::new(
                    409,
                    "generation_conflict",
                    "expected_env_generation mismatch",
                ));
            }
            existing.env = env;
            let binding_gen = existing.binding_generation;
            g.registry_rev += 1;
            return Ok((
                200,
                json!({
                    "ok": true,
                    "ref": account_ref,
                    "env_generation": env_gen,
                    "binding_generation": binding_gen,
                }),
            ));
        }

        if let Some(&tomb) = g.tombstones.get(account_ref) {
            if env_gen <= tomb {
                return Err(KernelError::new(
                    409,
                    "stale_generation",
                    "env_generation must exceed tombstone_generation",
                ));
            }
        }
        if g.accounts.len() >= self.max_accounts {
            return Err(KernelError::new(
                409,
                "max_accounts_exceeded",
                "shared kernel max_accounts limit reached",
            ));
        }

        let managed = ManagedAccount::new(env);
        let binding_gen = managed.binding_generation;
        g.accounts.insert(account_ref.to_owned(), managed);
        g.tombstones.remove(account_ref);
        g.registry_rev += 1;
        Ok((
            201,
            json!({
                "ok": true,
                "ref": account_ref,
                "env_generation": env_gen,
                "binding_generation": binding_gen,
            }),
        ))
    }

    pub fn delete_account(&self, account_ref: &str, body: &Value) -> Result<Value, KernelError> {
        let env_gen = body
            .get("env_generation")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                KernelError::new(400, "invalid_request", "missing field `env_generation`")
            })?;

        let mut g = self.inner.lock();
        if g.registry_state != "ready" {
            return Err(KernelError::new(
                503,
                "registry_not_ready",
                "registry not reconciled yet",
            ));
        }

        let (tomb, inflight) = if let Some(live) = g.accounts.get(account_ref) {
            if env_gen < live.env.env_generation {
                return Err(KernelError::new(
                    409,
                    "stale_generation",
                    "env_generation older than live account",
                ));
            }
            let inflight = live.inflight.load(Ordering::Relaxed);
            (env_gen, inflight)
        } else if let Some(&prev_tomb) = g.tombstones.get(account_ref) {
            if env_gen < prev_tomb {
                return Err(KernelError::new(
                    409,
                    "stale_generation",
                    "env_generation older than tombstone",
                ));
            }
            (env_gen.max(prev_tomb), 0)
        } else {
            (env_gen, 0)
        };

        g.accounts.remove(account_ref);
        g.tombstones.insert(account_ref.to_owned(), tomb);
        g.registry_rev += 1;

        Ok(json!({
            "ok": true,
            "ref": account_ref,
            "tombstone_generation": tomb,
            "inflight": inflight,
        }))
    }

    pub async fn put_credential(&self, account_ref: &str, body: &Value) -> Result<Value, KernelError> {
        let env_generation = body
            .get("env_generation")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                KernelError::new(
                    400,
                    "invalid_request",
                    "CredentialPut requires env_generation and credential",
                )
            })?;
        let cred = body
            .get("credential")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                KernelError::new(
                    400,
                    "invalid_request",
                    "CredentialPut requires env_generation and credential",
                )
            })?;
        let expected = body
            .get("expected_credential_generation")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        let access_ok = cred
            .get("access_token")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !access_ok {
            return Err(KernelError::new(
                400,
                "invalid_request",
                "credential needs an access_token",
            ));
        }
        if let Some(exp) = cred.get("expires_at") {
            if !exp.is_null() && exp.as_u64().is_none() {
                return Err(KernelError::new(
                    400,
                    "invalid_request",
                    "expires_at must be integer milliseconds",
                ));
            }
        }

        let (cred_path, cred_lock) = {
            let g = self.inner.lock();
            let acct = require_managed(&g, account_ref)?;
            if env_generation != acct.env.env_generation {
                return Err(KernelError::new(
                    409,
                    "account_generation_mismatch",
                    "env_generation mismatch",
                ));
            }
            (acct.env.credential_path.clone(), Arc::clone(&acct.cred_lock))
        };

        let _lock = cred_lock.lock().await;
        let path = Path::new(&cred_path);
        let current = read_credential_doc(path)
            .as_ref()
            .map(credential_generation_of)
            .unwrap_or(0);
        if expected != current {
            return Err(KernelError::new(
                409,
                "generation_conflict",
                format!("expected credential_generation {expected}, got {current}"),
            ));
        }

        let next_gen = current + 1;
        let doc = json!({
            "accounts": [Value::Object(cred.clone())],
            "kin_credential_generation": next_gen,
        });
        write_credential_doc_atomic(path, &doc)
            .map_err(|e| KernelError::new(500, "credential_write_failed", e))?;

        let new_binding = extract_binding_key(&doc);
        let binding_generation = {
            let mut g = self.inner.lock();
            if let Some(acct) = g.accounts.get_mut(account_ref) {
                if acct.last_binding_key.is_some()
                    && new_binding.is_some()
                    && acct.last_binding_key != new_binding
                {
                    acct.binding_generation += 1;
                }
                if new_binding.is_some() {
                    acct.last_binding_key = new_binding;
                }
                acct.binding_generation
            } else {
                1
            }
        };

        Ok(json!({
            "ok": true,
            "ref": account_ref,
            "credential_generation": next_gen,
            "binding_generation": binding_generation,
        }))
    }

    pub fn lookup_account_for_dispatch(
        &self,
        account_ref: Option<&str>,
        expected_env_gen: Option<u64>,
        expected_binding_gen: Option<u64>,
    ) -> Result<ManagedAccount, KernelError> {
        let g = self.inner.lock();
        let target_ref = match self.mode {
            KernelRunMode::PerSlot => self.per_slot_vm_id.as_deref().unwrap_or(""),
            KernelRunMode::Shared => account_ref.unwrap_or("").trim(),
        };
        if target_ref.is_empty() {
            return Err(KernelError::new(
                400,
                "account_required",
                "account.account_ref is required",
            ));
        }
        let acct = require_managed(&g, target_ref)?;
        if !acct.env.enabled {
            return Err(KernelError::new(
                409,
                "account_disabled",
                format!("account {target_ref} is disabled"),
            ));
        }
        if self.mode == KernelRunMode::Shared {
            if let Some(exp_gen) = expected_env_gen {
                if exp_gen != acct.env.env_generation {
                    return Err(KernelError::new(
                        409,
                        "account_generation_mismatch",
                        format!(
                            "expected env_generation {}, got {exp_gen}",
                            acct.env.env_generation
                        ),
                    ));
                }
            }
            if let Some(exp_bind) = expected_binding_gen {
                if exp_bind != acct.binding_generation {
                    return Err(KernelError::new(
                        409,
                        "account_binding_changed",
                        format!(
                            "expected binding_generation {}, got {exp_bind}",
                            acct.binding_generation
                        ),
                    ));
                }
            }
        }
        Ok(acct.clone())
    }
}

pub fn require_managed<'a>(
    g: &'a RegistryInner,
    account_ref: &str,
) -> Result<&'a ManagedAccount, KernelError> {
    if g.registry_state != "ready" {
        return Err(KernelError::new(
            503,
            "registry_not_ready",
            "registry not ready",
        ));
    }
    g.accounts.get(account_ref).ok_or_else(|| {
        KernelError::new(404, "account_unknown", format!("unknown account {account_ref}"))
    })
}

pub fn read_credential_doc(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn credential_generation_of(doc: &Value) -> u64 {
    doc.get("kin_credential_generation")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

#[allow(dead_code)]
pub fn first_account_mut(doc: &mut Value) -> Option<&mut Map<String, Value>> {
    doc.get_mut("accounts")
        .and_then(Value::as_array_mut)
        .and_then(|arr| arr.first_mut())
        .and_then(Value::as_object_mut)
}

pub fn first_account(doc: &Value) -> Option<&Map<String, Value>> {
    doc.get("accounts")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
}

pub fn write_credential_doc_atomic(path: &Path, doc: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create credential dir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(doc)
        .map_err(|e| format!("serialize credential JSON: {e}"))?;
    fs::write(&tmp, &bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, path).map_err(|e| format!("rename to {}: {e}", path.display()))?;
    Ok(())
}

pub fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let seg = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(seg.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub fn jwt_exp_ms(jwt: &str) -> Option<u64> {
    let claims = decode_jwt_payload(jwt)?;
    let exp_secs = claims.get("exp").and_then(Value::as_u64)?;
    exp_secs.checked_mul(1000)
}

pub fn jwt_chatgpt_account_id(jwt: &str) -> Option<String> {
    let claims = decode_jwt_payload(jwt)?;
    claims
        .get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn jwt_email(jwt: &str) -> Option<String> {
    let claims = decode_jwt_payload(jwt)?;
    claims
        .get("https://api.openai.com/profile")
        .and_then(|p| p.get("email"))
        .or_else(|| claims.get("email"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn extract_binding_key(doc: &Value) -> Option<String> {
    let acct = first_account(doc)?;
    if let Some(id) = acct
        .get("chatgpt_account_id")
        .or_else(|| acct.get("account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_owned());
    }
    for tok_key in ["id_token", "access_token"] {
        if let Some(tok) = acct.get(tok_key).and_then(Value::as_str) {
            if let Some(id) = jwt_chatgpt_account_id(tok) {
                return Some(id);
            }
        }
    }
    acct.get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
