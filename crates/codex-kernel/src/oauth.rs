use crate::config::CODEX_OAUTH_CLIENT_ID;
use crate::registry::{
    KernelError, KernelRegistry, ManagedAccount, credential_generation_of, first_account,
    jwt_chatgpt_account_id, jwt_email, jwt_exp_ms, now_ms, read_credential_doc,
    write_credential_doc_atomic,
};
use dashmap::DashMap;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Strictly per-account `reqwest::Client` + cookie jar pool.
///
/// Isolating both the HTTP/2 TLS connection pool and Cloudflare/OpenAI stickiness cookies
/// (`__cf_bm`, `__oailb`, `__cflb`, `_cfuvid`) per `account_ref` guarantees that two accounts
/// sharing a local proxy forwarder NEVER multiplex over the same TLS/HTTP2 socket or leak
/// session cookies across accounts. Changing an account's `proxy_url` automatically drops its
/// old connection pool and cookies.
#[derive(Default)]
pub struct ProxyClientPool {
    clients: DashMap<String, (String, reqwest::Client)>,
    cookies: DashMap<String, BTreeMap<String, String>>,
}

impl ProxyClientPool {
    pub fn client_for(
        &self,
        account_ref: &str,
        proxy_url: &str,
        proxy_required: bool,
    ) -> Result<reqwest::Client, KernelError> {
        let acct_key = account_ref.trim();
        let trimmed = proxy_url.trim();
        if proxy_required && trimmed.is_empty() {
            return Err(KernelError::new(
                503,
                "proxy_required",
                "account requires proxy_url but none is configured",
            ));
        }
        if let Some(existing) = self.clients.get(acct_key) {
            if existing.0 == trimmed {
                return Ok(existing.1.clone());
            }
            drop(existing);
            // Proxy changed for this account: drop stale connection pool and old-IP cookies.
            self.evict_account(acct_key);
        }
        let mut builder = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(15))
            .tcp_nodelay(true)
            .no_proxy();
        if !trimmed.is_empty() {
            let proxy = reqwest::Proxy::all(trimmed).map_err(|e| {
                KernelError::new(
                    502,
                    "invalid_proxy_url",
                    format!("invalid proxy configuration: {e}"),
                )
            })?;
            builder = builder.proxy(proxy);
        }
        let client = builder.build().map_err(|e| {
            KernelError::new(
                500,
                "http_client_init_failed",
                format!("failed to initialize outbound HTTP client: {e}"),
            )
        })?;
        self.clients
            .insert(acct_key.to_owned(), (trimmed.to_owned(), client.clone()));
        Ok(client)
    }

    pub fn cookie_header_for(&self, account_ref: &str) -> Option<String> {
        let acct_key = account_ref.trim();
        let jar = self.cookies.get(acct_key)?;
        if jar.is_empty() {
            return None;
        }
        let joined = jar
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        (!joined.is_empty()).then_some(joined)
    }

    pub fn record_set_cookies(&self, account_ref: &str, headers: &reqwest::header::HeaderMap) {
        let acct_key = account_ref.trim();
        if acct_key.is_empty() {
            return;
        }
        let mut updates: Vec<(String, Option<String>)> = Vec::new();
        for raw in headers.get_all(reqwest::header::SET_COOKIE) {
            let Ok(s) = raw.to_str() else { continue };
            let mut parts = s.split(';');
            let Some(nv) = parts.next() else { continue };
            let Some((name, val)) = nv.split_once('=') else { continue };
            let name = name.trim();
            let val = val.trim();
            if name.is_empty() {
                continue;
            }
            let expired = parts.any(|attr| {
                let a = attr.trim().to_ascii_lowercase();
                a == "max-age=0" || a.starts_with("max-age=-")
            });
            if expired || val.is_empty() {
                updates.push((name.to_owned(), None));
            } else {
                updates.push((name.to_owned(), Some(val.to_owned())));
            }
        }
        if updates.is_empty() {
            return;
        }
        let mut jar = self.cookies.entry(acct_key.to_owned()).or_default();
        for (k, v) in updates {
            match v {
                Some(val) => {
                    jar.insert(k, val);
                }
                None => {
                    jar.remove(&k);
                }
            }
        }
    }

    pub fn evict_account(&self, account_ref: &str) {
        let acct_key = account_ref.trim();
        self.clients.remove(acct_key);
        self.cookies.remove(acct_key);
    }
}

#[derive(Clone, Debug)]
pub struct RefreshedCredential {
    pub access_token: String,
    pub chatgpt_account_id: Option<String>,
    pub expires_at: Option<u64>,
    pub credential_generation: u64,
}

/// Performs single-writer OAuth token refresh for `acct`, atomically updating `credential_path`
/// and incrementing `kin_credential_generation`.
pub async fn refresh_account_tokens(
    registry: &KernelRegistry,
    clients: &ProxyClientPool,
    acct: &ManagedAccount,
) -> Result<RefreshedCredential, KernelError> {
    let _guard = acct.cred_lock.lock().await;
    let path = Path::new(&acct.env.credential_path);
    let doc = read_credential_doc(path).ok_or_else(|| {
        KernelError::new(401, "reauth_required", "credential file missing")
    })?;
    let current_gen = credential_generation_of(&doc);
    let mut entry: Map<String, Value> = first_account(&doc)
        .cloned()
        .ok_or_else(|| KernelError::new(401, "reauth_required", "no account in credential file"))?;

    let refresh_token = entry
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| KernelError::new(401, "reauth_required", "no refresh token"))?;

    let client = clients.client_for(
        &acct.env.account_ref,
        &acct.env.proxy_url,
        acct.env.proxy_required,
    )?;
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.as_str()),
        ("client_id", CODEX_OAUTH_CLIENT_ID),
    ];

    let resp = client
        .post(&registry.oauth_token_url)
        .header("Accept", "application/json")
        .form(&form)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| {
            KernelError::new(
                502,
                "refresh_transport_error",
                format!("oauth token refresh transport failed: {e}"),
            )
        })?;

    let status = resp.status();
    let body_bytes = resp.bytes().await.unwrap_or_default();
    let parsed: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);

    if !status.is_success() {
        let code = parsed
            .get("error")
            .and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("code").and_then(Value::as_str))
            })
            .unwrap_or(if status.as_u16() == 401 || status.as_u16() == 400 {
                "invalid_grant"
            } else {
                "refresh_failed"
            });
        let http_status = if matches!(code, "invalid_grant" | "refresh_token_reused" | "invalid_token")
            || status.as_u16() == 401
        {
            401
        } else {
            502
        };
        return Err(KernelError::new(
            http_status,
            code,
            format!("upstream oauth refresh returned HTTP {}", status.as_u16()),
        ));
    }

    let new_access = parsed
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            KernelError::new(502, "refresh_invalid_response", "oauth refresh returned empty access_token")
        })?;

    let new_refresh = parsed
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let new_id_token = parsed
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let expires_at = jwt_exp_ms(&new_access)
        .or_else(|| new_id_token.as_deref().and_then(jwt_exp_ms))
        .or_else(|| {
            parsed
                .get("expires_in")
                .and_then(Value::as_u64)
                .map(|secs| now_ms().saturating_add(secs.saturating_mul(1000)))
        });

    entry.insert("access_token".into(), json!(new_access));
    if let Some(rt) = new_refresh {
        entry.insert("refresh_token".into(), json!(rt));
    }
    if let Some(ref idt) = new_id_token {
        entry.insert("id_token".into(), json!(idt));
    }
    if let Some(exp) = expires_at {
        entry.insert("expires_at".into(), json!(exp));
    }
    if let Some(acct_id) = new_id_token
        .as_deref()
        .and_then(jwt_chatgpt_account_id)
        .or_else(|| jwt_chatgpt_account_id(&new_access))
    {
        entry.insert("chatgpt_account_id".into(), json!(acct_id));
    }
    if let Some(email) = new_id_token
        .as_deref()
        .and_then(jwt_email)
        .or_else(|| jwt_email(&new_access))
    {
        entry.insert("email".into(), json!(email));
    }

    let chatgpt_account_id = entry
        .get("chatgpt_account_id")
        .or_else(|| entry.get("account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let next_gen = current_gen + 1;
    let next_doc = json!({
        "accounts": [Value::Object(entry)],
        "kin_credential_generation": next_gen,
    });
    write_credential_doc_atomic(path, &next_doc)
        .map_err(|e| KernelError::new(500, "credential_write_failed", e))?;

    Ok(RefreshedCredential {
        access_token: new_access,
        chatgpt_account_id,
        expires_at,
        credential_generation: next_gen,
    })
}

/// Reads the current credential from `credential_path` and proactively refreshes if expiring
/// within `skew_ms` (default 60s) and a `refresh_token` exists.
pub async fn resolve_active_credential(
    registry: &KernelRegistry,
    clients: &ProxyClientPool,
    acct: &ManagedAccount,
) -> Result<(String, Option<String>, bool), KernelError> {
    let path = Path::new(&acct.env.credential_path);
    let doc = read_credential_doc(path)
        .ok_or_else(|| KernelError::new(401, "reauth_required", "credential file missing"))?;
    let entry = first_account(&doc)
        .ok_or_else(|| KernelError::new(401, "reauth_required", "no account in credential file"))?;

    let access_token = entry
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let has_refresh = entry
        .get("refresh_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let expires_at = entry
        .get("expires_at")
        .and_then(Value::as_u64)
        .or_else(|| access_token.as_deref().and_then(jwt_exp_ms));
    let chatgpt_account_id = entry
        .get("chatgpt_account_id")
        .or_else(|| entry.get("account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            entry
                .get("id_token")
                .and_then(Value::as_str)
                .and_then(jwt_chatgpt_account_id)
        })
        .or_else(|| access_token.as_deref().and_then(jwt_chatgpt_account_id));

    let needs_refresh = match (access_token.as_ref(), expires_at) {
        (None, _) => true,
        (Some(_), Some(exp)) if exp <= now_ms().saturating_add(60_000) => true,
        _ => false,
    };

    if needs_refresh && has_refresh {
        let refreshed = refresh_account_tokens(registry, clients, acct).await?;
        return Ok((
            refreshed.access_token,
            refreshed.chatgpt_account_id.or(chatgpt_account_id),
            true,
        ));
    }

    let token = access_token
        .ok_or_else(|| KernelError::new(401, "reauth_required", "access_token missing"))?;
    Ok((token, chatgpt_account_id, has_refresh))
}
