//! Offline Windows Codex CLI mirror, auto-update checker, and streaming download server.
//!
//! Designed for air-gapped intranet deployments where developer Windows PCs can only reach this
//! gateway while the gateway server itself can access GitHub Releases (directly or via proxy).
//!
//! Public streaming routes (no auth required so `irm .../install.ps1 | iex` works offline):
//! - `GET/HEAD /downloads/codex/windows/latest.json` (metadata + optional `?auto_sync=1` trigger)
//! - `GET/HEAD /downloads/codex/windows/codex-windows-x64.zip` (aliases `latest.zip`, `codex.zip`)
//! - `GET/HEAD /downloads/codex/windows/install.ps1` (dynamic PowerShell installer/updater)
//!
//! Panel routes (authenticated via `vm2-panel`):
//! - `GET  /api/panel/codex-client/status` (`admin` + `user`)
//! - `POST /api/panel/codex-client/sync`   (`admin` only)

use crate::cp_routes::CpRoutesState;
use crate::cp_routes::other_routes::apply_cors_headers;
use axum::Extension;
use axum::body::Body;
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method as HttpMethod, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{MethodRouter, get, post};
use bytes::Bytes;
use futures_util::stream;
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tracing::{info, warn};
use vm2_panel::body::read_json_body_or_empty;
use vm2_panel::response::json as panel_json;
use vm2_panel::routes::spec::Method;
use vm2_panel::state::PanelState;

const DEFAULT_RELEASE_API_URL: &str = "https://api.github.com/repos/openai/codex/releases/latest";
const MANIFEST_FILENAME: &str = "manifest.json";
const ARCHIVE_FILENAME: &str = "codex-windows-x64.zip";
const REMOTE_CHECK_MIN_INTERVAL_MS: i64 = 5 * 60 * 1000;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CodexWindowsManifest {
    pub platform: String,
    pub version: String,
    pub tag_name: String,
    pub asset_name: String,
    pub filename: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub published_at: String,
    pub synced_at: String,
    pub source_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteRelease {
    pub version: String,
    pub tag_name: String,
    pub asset_name: String,
    pub size_bytes: u64,
    pub download_url: String,
    pub published_at: String,
}

#[derive(Clone, Debug, Default)]
struct SyncSnapshot {
    phase: String,
    target_version: Option<String>,
    last_error: Option<String>,
    last_checked_at_ms: i64,
    latest_remote: Option<RemoteRelease>,
}

pub struct CodexClientMirror {
    dir: PathBuf,
    syncing: AtomicBool,
    downloaded_bytes: AtomicU64,
    total_bytes: AtomicU64,
    state: Mutex<SyncSnapshot>,
}

impl CodexClientMirror {
    pub fn new(project_root: &Path) -> Self {
        let dir = project_root
            .join("share")
            .join("downloads")
            .join("codex-windows");
        Self {
            dir,
            syncing: AtomicBool::new(false),
            downloaded_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
            state: Mutex::new(SyncSnapshot {
                phase: "idle".to_owned(),
                ..Default::default()
            }),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.dir.join(MANIFEST_FILENAME)
    }

    pub fn archive_path(&self) -> PathBuf {
        self.dir.join(ARCHIVE_FILENAME)
    }

    pub fn auto_sync_enabled() -> bool {
        match std::env::var("VM2API_CODEX_CLIENT_AUTO_SYNC") {
            Ok(v) => {
                let s = v.trim().to_ascii_lowercase();
                !matches!(s.as_str(), "0" | "false" | "off" | "no")
            }
            Err(_) => true,
        }
    }

    fn release_api_url() -> String {
        std::env::var("VM2API_CODEX_RELEASE_API_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASE_API_URL.to_owned())
    }

    pub fn read_manifest(&self) -> Option<CodexWindowsManifest> {
        let raw = std::fs::read_to_string(self.manifest_path()).ok()?;
        let manifest: CodexWindowsManifest = serde_json::from_str(&raw).ok()?;
        if !self.archive_path().is_file() {
            return None;
        }
        Some(manifest)
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// Build status JSON for both `/api/panel/codex-client/status` and
    /// `/downloads/codex/windows/latest.json`.
    pub fn status_json(&self, origin: &str) -> Value {
        let manifest = self.read_manifest();
        let syncing = self.syncing.load(Ordering::Acquire);
        let downloaded = self.downloaded_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed);
        let snap = self.state.lock().clone();

        let percent = if total > 0 {
            ((downloaded as f64 / total as f64) * 100.0).min(100.0)
        } else {
            0.0
        };
        let remote_ver = snap.latest_remote.as_ref().map(|r| r.version.as_str());
        let local_ver = manifest.as_ref().map(|m| m.version.as_str());
        let update_available = match (local_ver, remote_ver) {
            (Some(l), Some(r)) => l != r,
            (None, Some(_)) => true,
            _ => false,
        };

        let base = origin.trim_end_matches('/');
        let download_url = format!("{base}/downloads/codex/windows/{ARCHIVE_FILENAME}");
        let install_ps1_url = format!("{base}/downloads/codex/windows/install.ps1");
        let latest_json_url = format!("{base}/downloads/codex/windows/latest.json");
        let install_ps_cmd = format!("irm '{install_ps1_url}' | iex");
        let install_cmd_bat = format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -Command \"irm '{install_ps1_url}' | iex\""
        );

        json!({
            "ok": true,
            "platform": "windows-x86_64",
            "ready": manifest.is_some(),
            "auto_sync_enabled": Self::auto_sync_enabled(),
            "version": manifest.as_ref().map(|m| m.version.clone()),
            "tag_name": manifest.as_ref().map(|m| m.tag_name.clone()),
            "filename": manifest.as_ref().map(|m| m.filename.clone()).unwrap_or_else(|| ARCHIVE_FILENAME.to_owned()),
            "asset_name": manifest.as_ref().map(|m| m.asset_name.clone()),
            "size_bytes": manifest.as_ref().map(|m| m.size_bytes).unwrap_or(0),
            "sha256": manifest.as_ref().map(|m| m.sha256.clone()),
            "published_at": manifest.as_ref().map(|m| m.published_at.clone()),
            "synced_at": manifest.as_ref().map(|m| m.synced_at.clone()),
            "download_url": download_url,
            "install_ps1_url": install_ps1_url,
            "latest_json_url": latest_json_url,
            "install_cmd": install_ps_cmd,
            "install_ps_cmd": install_ps_cmd,
            "install_cmd_bat": install_cmd_bat,
            "syncing": syncing,
            "phase": if syncing { snap.phase } else { "idle".to_owned() },
            "target_version": snap.target_version,
            "downloaded_bytes": downloaded,
            "total_bytes": total,
            "percent": (percent * 10.0).round() / 10.0,
            "last_error": snap.last_error,
            "last_checked_at_ms": snap.last_checked_at_ms,
            "latest_remote": snap.latest_remote,
            "latest_remote_version": snap.latest_remote.as_ref().map(|r| r.version.clone()),
            "update_available": update_available,
        })
    }

    async fn resolve_proxy_candidates(
        cp: &CpRoutesState,
        explicit_proxy: Option<&str>,
    ) -> Vec<Option<String>> {
        let mut list: Vec<Option<String>> = Vec::new();
        let mut push_unique = |cand: Option<String>| {
            if !list.contains(&cand) {
                list.push(cand);
            }
        };

        if let Some(p) = explicit_proxy.map(str::trim).filter(|s| !s.is_empty()) {
            push_unique(Some(normalize_proxy_url(p)));
        }
        for key in [
            "VM2API_CODEX_CLIENT_PROXY",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            if let Ok(v) = std::env::var(key) {
                let t = v.trim();
                if !t.is_empty() {
                    push_unique(Some(normalize_proxy_url(t)));
                }
            }
        }

        // Reuse the first healthy enabled proxy from vm2api's proxy pool when present.
        if let Ok(proxies) = cp.vm2_store.proxies().load_all().await {
            for p in proxies {
                let enabled = p.get("enabled").and_then(Value::as_i64).unwrap_or(1) != 0
                    && p.get("enabled").and_then(Value::as_bool) != Some(false);
                let ok = p
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("ok"));
                if !enabled || !ok {
                    continue;
                }
                if let Some(url) = proxy_row_to_url(&p) {
                    push_unique(Some(normalize_proxy_url(&url)));
                    break;
                }
            }
        }

        // Direct fallback last (or first if no proxies were configured).
        push_unique(None);
        list
    }

    fn build_download_client(proxy_url: Option<&str>, timeout: Duration) -> Result<Client, String> {
        let mut builder = Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(10))
            .user_agent("vm2api-codex-client-mirror/1.0");
        if let Some(p) = proxy_url {
            let proxy = reqwest::Proxy::all(p).map_err(|e| format!("invalid proxy: {e}"))?;
            builder = builder.proxy(proxy);
        }
        builder
            .build()
            .map_err(|e| format!("failed building http client: {e}"))
    }

    /// Query GitHub Releases for the latest official Windows x64 Codex release.
    pub async fn check_remote_latest(
        &self,
        cp: &CpRoutesState,
        explicit_proxy: Option<&str>,
        force: bool,
    ) -> Result<(RemoteRelease, Option<String>), String> {
        let now = Self::now_ms();
        if !force {
            let snap = self.state.lock().clone();
            if let Some(cached) = snap.latest_remote {
                if now - snap.last_checked_at_ms < REMOTE_CHECK_MIN_INTERVAL_MS {
                    return Ok((cached, None));
                }
            }
        }

        let api_url = Self::release_api_url();
        let candidates = Self::resolve_proxy_candidates(cp, explicit_proxy).await;
        let mut last_err = "no transport candidate succeeded".to_owned();

        for cand in candidates {
            let client = match Self::build_download_client(cand.as_deref(), Duration::from_secs(25))
            {
                Ok(c) => c,
                Err(e) => {
                    last_err = e;
                    continue;
                }
            };
            let mut req = client
                .get(&api_url)
                .header(header::ACCEPT, "application/vnd.github+json");
            if let Ok(tok) = std::env::var("GITHUB_TOKEN") {
                if !tok.trim().is_empty() {
                    req = req.bearer_auth(tok.trim());
                }
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                    Ok(body) => match parse_windows_release(&body) {
                        Ok(rel) => {
                            let mut g = self.state.lock();
                            g.last_checked_at_ms = now;
                            g.latest_remote = Some(rel.clone());
                            g.last_error = None;
                            return Ok((rel, cand));
                        }
                        Err(e) => {
                            last_err = e;
                        }
                    },
                    Err(e) => {
                        last_err = format!("failed decoding release json: {e}");
                    }
                },
                Ok(resp) => {
                    last_err = format!("GitHub release check returned HTTP {}", resp.status());
                }
                Err(e) => {
                    last_err = format!("GitHub release check failed: {e}");
                }
            }
        }

        self.state.lock().last_error = Some(last_err.clone());
        Err(last_err)
    }

    /// Check GitHub and kick off a background sync if a newer release is available (or forced).
    pub async fn trigger_sync(
        self: &Arc<Self>,
        cp: Arc<CpRoutesState>,
        explicit_proxy: Option<String>,
        force: bool,
    ) -> Result<Value, String> {
        if self.syncing.load(Ordering::Acquire) {
            return Ok(json!({
                "ok": true,
                "status": "already_syncing",
                "downloaded_bytes": self.downloaded_bytes.load(Ordering::Relaxed),
                "total_bytes": self.total_bytes.load(Ordering::Relaxed),
            }));
        }

        let (remote, winning_proxy) = self
            .check_remote_latest(&cp, explicit_proxy.as_deref(), true)
            .await?;

        if !force {
            if let Some(local) = self.read_manifest() {
                if local.tag_name == remote.tag_name || local.version == remote.version {
                    return Ok(json!({
                        "ok": true,
                        "status": "up_to_date",
                        "version": local.version,
                        "tag_name": local.tag_name,
                    }));
                }
            }
        }

        if self
            .syncing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(json!({
                "ok": true,
                "status": "already_syncing",
            }));
        }

        self.downloaded_bytes.store(0, Ordering::Relaxed);
        self.total_bytes.store(remote.size_bytes, Ordering::Relaxed);
        {
            let mut g = self.state.lock();
            g.phase = "downloading".to_owned();
            g.target_version = Some(remote.version.clone());
            g.last_error = None;
        }

        let mirror = Arc::clone(self);
        let target_version = remote.version.clone();
        let target_tag = remote.tag_name.clone();
        let target_size = remote.size_bytes;
        tokio::spawn(async move {
            let res = mirror
                .download_and_commit(&cp, &remote, explicit_proxy.as_deref(), winning_proxy.as_deref())
                .await;
            match res {
                Ok(manifest) => {
                    info!(
                        version = %manifest.version,
                        size_bytes = manifest.size_bytes,
                        sha256 = %manifest.sha256,
                        "[codex-client] synced Windows offline package"
                    );
                    let mut g = mirror.state.lock();
                    g.phase = "idle".to_owned();
                    g.target_version = None;
                    g.last_error = None;
                }
                Err(err) => {
                    warn!(error = %err, "[codex-client] failed syncing Windows offline package");
                    let mut g = mirror.state.lock();
                    g.phase = "error".to_owned();
                    g.last_error = Some(err);
                }
            }
            mirror.syncing.store(false, Ordering::Release);
        });

        Ok(json!({
            "ok": true,
            "status": "started",
            "version": target_version,
            "tag_name": target_tag,
            "size_bytes": target_size,
        }))
    }

    async fn download_and_commit(
        &self,
        cp: &CpRoutesState,
        remote: &RemoteRelease,
        explicit_proxy: Option<&str>,
        preferred_proxy: Option<&str>,
    ) -> Result<CodexWindowsManifest, String> {
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| format!("create download dir failed: {e}"))?;

        let mut candidates = Vec::new();
        if let Some(p) = preferred_proxy {
            candidates.push(Some(p.to_owned()));
        }
        for c in Self::resolve_proxy_candidates(cp, explicit_proxy).await {
            if !candidates.contains(&c) {
                candidates.push(c);
            }
        }

        let tmp_path = self.dir.join(format!("{ARCHIVE_FILENAME}.tmp"));
        let mut last_err = "download failed".to_owned();

        for cand in candidates {
            let client =
                match Self::build_download_client(cand.as_deref(), Duration::from_secs(900)) {
                    Ok(c) => c,
                    Err(e) => {
                        last_err = e;
                        continue;
                    }
                };
            let _ = tokio::fs::remove_file(&tmp_path).await;
            self.downloaded_bytes.store(0, Ordering::Relaxed);
            self.total_bytes.store(remote.size_bytes, Ordering::Relaxed);

            let resp = match client.get(&remote.download_url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    last_err = format!("download HTTP {}", r.status());
                    continue;
                }
                Err(e) => {
                    last_err = format!("download request error: {e}");
                    continue;
                }
            };
            if let Some(len) = resp.content_length() {
                if len > 0 {
                    self.total_bytes.store(len, Ordering::Relaxed);
                }
            }

            let mut file = tokio::fs::File::create(&tmp_path)
                .await
                .map_err(|e| format!("create temp archive failed: {e}"))?;
            let mut hasher = Sha256::new();
            let mut total_written: u64 = 0;
            let mut resp = resp;
            let mut stream_err: Option<String> = None;

            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if let Err(e) = file.write_all(&chunk).await {
                            stream_err = Some(format!("write chunk failed: {e}"));
                            break;
                        }
                        hasher.update(&chunk);
                        total_written += chunk.len() as u64;
                        self.downloaded_bytes.store(total_written, Ordering::Relaxed);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        stream_err = Some(format!("stream read failed: {e}"));
                        break;
                    }
                }
            }

            if let Some(e) = stream_err {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                last_err = e;
                continue;
            }
            if total_written == 0 {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                last_err = "downloaded archive is empty".to_owned();
                continue;
            }
            if remote.size_bytes > 0 && total_written != remote.size_bytes {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                last_err = format!(
                    "size mismatch: expected {} bytes, got {total_written}",
                    remote.size_bytes
                );
                continue;
            }

            file.flush()
                .await
                .map_err(|e| format!("flush temp archive failed: {e}"))?;
            drop(file);

            let sha256 = hex::encode(hasher.finalize());
            let final_path = self.archive_path();
            tokio::fs::rename(&tmp_path, &final_path)
                .await
                .map_err(|e| format!("atomic rename failed: {e}"))?;

            let manifest = CodexWindowsManifest {
                platform: "windows-x86_64".to_owned(),
                version: remote.version.clone(),
                tag_name: remote.tag_name.clone(),
                asset_name: remote.asset_name.clone(),
                filename: format!("codex-{}-windows-x64.zip", remote.version),
                size_bytes: total_written,
                sha256,
                published_at: remote.published_at.clone(),
                synced_at: CpRoutesState::now_iso(),
                source_url: remote.download_url.clone(),
            };
            let manifest_tmp = self.dir.join(format!("{MANIFEST_FILENAME}.tmp"));
            let manifest_bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| format!("serialize manifest failed: {e}"))?;
            tokio::fs::write(&manifest_tmp, &manifest_bytes)
                .await
                .map_err(|e| format!("write manifest failed: {e}"))?;
            tokio::fs::rename(&manifest_tmp, self.manifest_path())
                .await
                .map_err(|e| format!("rename manifest failed: {e}"))?;

            return Ok(manifest);
        }

        Err(last_err)
    }

    /// Background/on-demand non-blocking check: if auto-sync is enabled and a newer remote release
    /// is detected, automatically starts downloading it in the background.
    pub fn maybe_auto_sync_in_background(self: &Arc<Self>, cp: Arc<CpRoutesState>) {
        if !Self::auto_sync_enabled() || self.syncing.load(Ordering::Acquire) {
            return;
        }
        let now = Self::now_ms();
        {
            let g = self.state.lock();
            if now - g.last_checked_at_ms < REMOTE_CHECK_MIN_INTERVAL_MS {
                return;
            }
        }
        let mirror = Arc::clone(self);
        tokio::spawn(async move {
            match mirror.check_remote_latest(&cp, None, false).await {
                Ok((remote, _)) => {
                    let needs = match mirror.read_manifest() {
                        Some(local) => local.tag_name != remote.tag_name,
                        None => true,
                    };
                    if needs {
                        let _ = mirror.trigger_sync(cp, None, false).await;
                    }
                }
                Err(e) => {
                    warn!(error = %e, "[codex-client] background remote release check failed");
                }
            }
        });
    }
}

fn normalize_proxy_url(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix("socks5://") {
        format!("socks5h://{rest}")
    } else if let Some(rest) = s.strip_prefix("SOCKS5://") {
        format!("socks5h://{rest}")
    } else {
        s.to_owned()
    }
}

fn proxy_row_to_url(p: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(u) = p
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(u.to_owned());
    }
    let host = p
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let port = p.get("port").and_then(Value::as_u64)?;
    let proto = p
        .get("protocol")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http");
    let user = p
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let pass = p
        .get("password")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !user.is_empty() {
        Some(format!("{proto}://{user}:{pass}@{host}:{port}"))
    } else {
        Some(format!("{proto}://{host}:{port}"))
    }
}

pub fn parse_windows_release(body: &Value) -> Result<RemoteRelease, String> {
    let tag_name = body
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "release JSON missing tag_name".to_owned())?
        .to_owned();
    let version = tag_name
        .trim_start_matches("rust-v")
        .trim_start_matches('v')
        .to_owned();
    let published_at = body
        .get("published_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let assets = body
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "release JSON missing assets".to_owned())?;

    // Prefer the official Windows x86_64 MSVC zip archive (native Expand-Archive on Win10/11).
    let preferred = [
        "codex-x86_64-pc-windows-msvc.exe.zip",
        "codex-x86_64-pc-windows-msvc.zip",
    ];
    let picked = preferred
        .iter()
        .find_map(|want| {
            assets.iter().find(|a| {
                a.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(want))
            })
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let Some(name) = a.get("name").and_then(Value::as_str) else {
                    return false;
                };
                let lower = name.to_ascii_lowercase();
                lower.starts_with("codex-")
                    && lower.contains("x86_64-pc-windows-msvc")
                    && lower.ends_with(".zip")
                    && !lower.contains("app-server")
                    && !lower.contains("sandbox")
            })
        })
        .ok_or_else(|| format!("Windows x64 zip asset not found in release {tag_name}"))?;

    let asset_name = picked
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("codex-x86_64-pc-windows-msvc.exe.zip")
        .to_owned();
    let download_url = picked
        .get("browser_download_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "asset missing browser_download_url".to_owned())?
        .to_owned();
    let size_bytes = picked.get("size").and_then(Value::as_u64).unwrap_or(0);

    Ok(RemoteRelease {
        version,
        tag_name,
        asset_name,
        size_bytes,
        download_url,
        published_at,
    })
}

fn origin_from_headers(headers: &HeaderMap, fallback_public: Option<&str>) -> String {
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| *s == "http" || *s == "https")
            .unwrap_or("http");
        return format!("{proto}://{host}");
    }
    if let Some(base) = fallback_public.map(str::trim).filter(|s| !s.is_empty()) {
        return base.trim_end_matches('/').to_owned();
    }
    "http://127.0.0.1:8787".to_owned()
}

fn query_param<'a>(uri: &'a Uri, name: &str) -> Option<String> {
    let q = uri.query()?;
    for pair in q.split('&') {
        let (k, _v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == name {
            return Some(url::form_urlencoded::parse(pair.as_bytes()).next()?.1.into_owned());
        }
    }
    None
}

fn ps_single_quote(s: &str) -> String {
    s.replace('\'', "''")
}

/// Render the self-contained Windows PowerShell offline installer & auto-updater script.
pub fn render_windows_install_ps1(
    origin: &str,
    default_model: &str,
    preset_api_key: Option<&str>,
) -> String {
    let base = origin.trim_end_matches('/');
    let trimmed_model = default_model.trim();
    let q_base = ps_single_quote(base);
    let q_model = ps_single_quote(trimmed_model);
    let q_key = ps_single_quote(preset_api_key.unwrap_or(""));

    // Preserve `?model=<default_model>` in `codex-update.cmd` when non-empty so future updates
    // keep the admin-assigned model instead of resetting to the server default.
    // Double any `%` from URL-encoding so `cmd.exe` does not treat them as batch parameters.
    let update_install_url = if trimmed_model.is_empty() {
        format!("{base}/downloads/codex/windows/install.ps1")
    } else {
        let qs: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("model", trimmed_model)
            .finish();
        format!("{base}/downloads/codex/windows/install.ps1?{qs}")
    };
    let q_update_url_for_cmd = ps_single_quote(&update_install_url.replace('%', "%%"));

    // Do NOT prepend UTF-8 BOM: Windows PowerShell 5.1 `irm '...' | iex` decodes
    // `text/plain; charset=utf-8` without stripping BOM and chokes on `\u{FEFF}#Requires`.
    format!(
        "#Requires -Version 5.1
# Codex Windows 离线安装与自动更新脚本（内网专用，零外网依赖）
$ErrorActionPreference = 'Stop'

$ServerUrl    = '{q_base}'
$DefaultModel = '{q_model}'
$PresetApiKey = '{q_key}'

$InstallRoot  = Join-Path $env:LOCALAPPDATA 'codex'
$AppDir       = Join-Path $InstallRoot 'current'
$BinDir       = Join-Path $InstallRoot 'bin'
$VerFile      = Join-Path $InstallRoot 'version.txt'
$EntryFile    = Join-Path $InstallRoot 'entrypoint.txt'
$CodexCfgDir  = Join-Path $env:USERPROFILE '.codex'
$CodexCfgPath = Join-Path $CodexCfgDir 'config.toml'

function Resolve-CodexEntrypointRel([string]$PkgRoot) {{
    $ManifestFile = Join-Path $PkgRoot 'codex-package.json'
    if (Test-Path $ManifestFile) {{
        try {{
            $PkgJson = Get-Content -Path $ManifestFile -Raw | ConvertFrom-Json
            $Rel = ([string]$PkgJson.entrypoint).Trim() -replace '/', '\\'
            if ($Rel -and (Test-Path (Join-Path $PkgRoot $Rel))) {{
                return $Rel
            }}
        }} catch {{
        }}
    }}
    $RootPrefix = [System.IO.Path]::GetFullPath($PkgRoot).TrimEnd('\\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $Candidate = Get-ChildItem -Path $PkgRoot -Recurse -Filter 'codex*.exe' |
        Where-Object {{
            $_.Name -notlike 'codex-code-mode-host*' -and
            $_.Name -notlike 'codex-exec-server*' -and
            $_.Name -notlike 'codex-command-runner*' -and
            $_.Name -notlike 'codex-windows-sandbox*' -and
            $_.Name -notlike 'codex-voice-host*'
        }} |
        Sort-Object Length -Descending |
        Select-Object -First 1
    if ($Candidate) {{
        if ($Candidate.FullName.StartsWith($RootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {{
            return $Candidate.FullName.Substring($RootPrefix.Length)
        }}
        return $Candidate.Name
    }}
    return ''
}}

function Test-CodexPackageComplete([string]$PkgRoot) {{
    if (-not (Test-Path $PkgRoot)) {{ return $false }}
    $EntryRel = Resolve-CodexEntrypointRel $PkgRoot
    if (-not $EntryRel) {{ return $false }}
    if (-not (Test-Path (Join-Path $PkgRoot $EntryRel))) {{ return $false }}
    $ManifestFile = Join-Path $PkgRoot 'codex-package.json'
    if (-not (Test-Path $ManifestFile)) {{ return $false }}
    $HasCodeModeHost = (Test-Path (Join-Path $PkgRoot 'codex-code-mode-host.exe')) -or
        (Test-Path (Join-Path $PkgRoot 'bin\\codex-code-mode-host.exe'))
    if (-not $HasCodeModeHost) {{ return $false }}
    return $true
}}

Write-Host '==> 正在从内网服务器检查 Codex Windows 客户端最新版本...' -ForegroundColor Cyan
$Latest = Invoke-RestMethod -Uri \"$ServerUrl/downloads/codex/windows/latest.json?auto_sync=1\" -TimeoutSec 20

if (-not $Latest.ready) {{
    if ($Latest.syncing) {{
        Write-Host \"服务器正在同步最新版 ($($Latest.target_version))，当前进度 $($Latest.percent)%，请稍后重试。\" -ForegroundColor Yellow
    }} else {{
        Write-Host '服务器尚未缓存 Windows 离线包，请联系管理员在控制台「客户端下载」中点击同步。' -ForegroundColor Red
    }}
    exit 1
}}

$TargetVer = [string]$Latest.version
$LocalVer  = if (Test-Path $VerFile) {{ ([string](Get-Content $VerFile -Raw)).Trim() }} else {{ '' }}
$HasCompletePkg = Test-CodexPackageComplete $AppDir
$NeedDownload = ($LocalVer -ne $TargetVer) -or (-not $HasCompletePkg)

New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

if (-not $NeedDownload) {{
    Write-Host \"==> 当前已是完整最新版本 v$TargetVer，跳过重复下载。\" -ForegroundColor Green
}} else {{
    $TmpZip = Join-Path $env:TEMP \"codex-$TargetVer-windows-x64.zip\"
    $StageDir = Join-Path $InstallRoot \"staging-$TargetVer\"
    $BackupDir = Join-Path $InstallRoot 'current.old'
    if (Test-Path $TmpZip) {{ Remove-Item -Force $TmpZip }}
    if (Test-Path $StageDir) {{ Remove-Item -Recurse -Force $StageDir }}
    if (Test-Path $BackupDir) {{ Remove-Item -Recurse -Force $BackupDir -ErrorAction SilentlyContinue }}

    $SizeMB = [math]::Round(($Latest.size_bytes / 1MB), 1)
    Write-Host \"==> 正在下载 Codex v$TargetVer ($SizeMB MB) ...\" -ForegroundColor Cyan
    $ProgressPreference = 'Continue'
    Invoke-WebRequest -Uri \"$ServerUrl/downloads/codex/windows/{ARCHIVE_FILENAME}\" -OutFile $TmpZip -UseBasicParsing

    if ($Latest.sha256) {{
        Write-Host '==> 正在校验 SHA256...' -ForegroundColor Cyan
        $ActualHash = (Get-FileHash -Path $TmpZip -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($ActualHash -ne ([string]$Latest.sha256).ToLowerInvariant()) {{
            Remove-Item -Force $TmpZip -ErrorAction SilentlyContinue
            throw \"SHA256 校验失败: 期望 $($Latest.sha256)，实际 $ActualHash\"
        }}
    }}

    Write-Host '==> 正在解压完整安装（含 codex-code-mode-host.exe 及全部配套组件）...' -ForegroundColor Cyan
    $PrevProgress = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'
    try {{
        Expand-Archive -Path $TmpZip -DestinationPath $StageDir -Force
    }} finally {{
        $ProgressPreference = $PrevProgress
    }}

    # 若压缩包外层包含单层包装目录且内含 codex-package.json，则提取该目录作为包根
    $PkgSrc = $StageDir
    if (-not (Test-Path (Join-Path $PkgSrc 'codex-package.json'))) {{
        $TopDirs = @(Get-ChildItem -Path $StageDir -Directory)
        $TopFiles = @(Get-ChildItem -Path $StageDir -File)
        if ($TopDirs.Count -eq 1 -and $TopFiles.Count -eq 0) {{
            $PkgSrc = $TopDirs[0].FullName
        }}
    }}

    $ExtractedEntryRel = Resolve-CodexEntrypointRel $PkgSrc
    if (-not $ExtractedEntryRel) {{
        Remove-Item -Force $TmpZip -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force $StageDir -ErrorAction SilentlyContinue
        throw '离线压缩包内未找到 Codex 主程序入口'
    }}

    if (Test-Path $AppDir) {{
        try {{
            Move-Item -Path $AppDir -Destination $BackupDir -Force
        }} catch {{
            throw \"无法替换旧版本目录 $AppDir，请先关闭正在运行的 codex 终端窗口后重试: $($_.Exception.Message)\"
        }}
    }}

    try {{
        Move-Item -Path $PkgSrc -Destination $AppDir -Force
    }} catch {{
        if ((Test-Path $BackupDir) -and (-not (Test-Path $AppDir))) {{
            Move-Item -Path $BackupDir -Destination $AppDir -Force -ErrorAction SilentlyContinue
        }}
        throw
    }}

    if (Test-Path $StageDir) {{ Remove-Item -Recurse -Force $StageDir -ErrorAction SilentlyContinue }}
    if (Test-Path $BackupDir) {{ Remove-Item -Recurse -Force $BackupDir -ErrorAction SilentlyContinue }}
    Remove-Item -Force $TmpZip -ErrorAction SilentlyContinue

    [System.IO.File]::WriteAllText($VerFile, $TargetVer, (New-Object System.Text.UTF8Encoding($false)))
    [System.IO.File]::WriteAllText($EntryFile, $ExtractedEntryRel, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host \"==> Codex v$TargetVer 完整包已安装到 $AppDir\" -ForegroundColor Green
}}

# 清理旧版脚本遗留的单文件 bin\\codex.exe（避免在 PATH 中遮蔽 codex.cmd）与 codex.ps1
$LegacyExe = Join-Path $BinDir 'codex.exe'
if (Test-Path $LegacyExe) {{
    try {{
        Remove-Item -Force $LegacyExe
    }} catch {{
        throw \"无法清理旧版单文件 $LegacyExe，请先关闭正在运行的 codex 窗口后重试: $($_.Exception.Message)\"
    }}
}}
$LegacyPs1 = Join-Path $BinDir 'codex.ps1'
if (Test-Path $LegacyPs1) {{
    Remove-Item -Force $LegacyPs1 -ErrorAction SilentlyContinue
}}

# 写入 PATH 入口命令 codex.cmd，直接调用完整包内的官方入口（保留 codex-package.json、codex-code-mode-host.exe 等完整相对路径）
$ActiveEntryRel = Resolve-CodexEntrypointRel $AppDir
if (-not $ActiveEntryRel -and (Test-Path $EntryFile)) {{
    $ActiveEntryRel = ([string](Get-Content $EntryFile -Raw)).Trim()
}}
if (-not $ActiveEntryRel) {{
    $ActiveEntryRel = 'codex-x86_64-pc-windows-msvc.exe'
}}
$ActiveEntryRelWin = $ActiveEntryRel -replace '/', '\\'
$CodexCmdPath = Join-Path $BinDir 'codex.cmd'
$CodexCmdBody = \"@echo off`r`n`\"%~dp0..\\current\\$ActiveEntryRelWin`\" %*`r`n\"
Set-Content -Path $CodexCmdPath -Value $CodexCmdBody -Encoding ASCII

# 写入便捷更新命令 codex-update.cmd，内网用户随时运行即可检查并更新
$UpdateUrl = '{q_update_url_for_cmd}'
$UpdateCmdPath = Join-Path $BinDir 'codex-update.cmd'
$UpdateCmdBody = \"@echo off`r`npowershell -NoProfile -ExecutionPolicy Bypass -Command `\"irm '$UpdateUrl' | iex`\"`r`n\"
Set-Content -Path $UpdateCmdPath -Value $UpdateCmdBody -Encoding ASCII

# 将安装目录加入当前用户 PATH
$UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (-not $UserPath) {{ $UserPath = '' }}
$Parts = $UserPath -split ';' | Where-Object {{ $_ -and $_.Trim() -ne '' }}
if (-not ($Parts -contains $BinDir)) {{
    $NewPath = if ($UserPath) {{ \"$UserPath;$BinDir\" }} else {{ $BinDir }}
    [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
    Write-Host \"==> 已将 $BinDir 加入用户 PATH\" -ForegroundColor Green
}}
if (-not (($env:Path -split ';') -contains $BinDir)) {{
    $env:Path = \"$BinDir;$env:Path\"
}}

# 写入离线断网专用的 ~/.codex/config.toml（关闭联网更新检查，直连内网网关）
New-Item -ItemType Directory -Force -Path $CodexCfgDir | Out-Null
$ConfigToml = @\"
model = \"$DefaultModel\"
model_provider = \"intranet_codex\"
check_for_update_on_startup = false
model_reasoning_effort = \"medium\"

[model_providers.intranet_codex]
name = \"Intranet Codex Gateway\"
base_url = \"$ServerUrl/v1\"
wire_api = \"responses\"
env_key = \"OPENAI_API_KEY\"
\"@
[System.IO.File]::WriteAllText($CodexCfgPath, $ConfigToml, (New-Object System.Text.UTF8Encoding($false)))
Write-Host \"==> 已写入内网配置 $CodexCfgPath\" -ForegroundColor Green

# 配置 API Key（支持预设参数 / 环境变量 / 交互式粘贴）
$ApiKey = $PresetApiKey
if (-not $ApiKey -and $env:CODEX_API_KEY) {{ $ApiKey = $env:CODEX_API_KEY }}
if (-not $ApiKey -and $env:OPENAI_API_KEY) {{ $ApiKey = $env:OPENAI_API_KEY }}
if (-not $ApiKey) {{
    $ApiKey = Read-Host '请输入管理员分配的 API Key (sk-vm-...，直接回车跳过稍后手动设置)'
}}
if ($ApiKey -and $ApiKey.Trim() -ne '') {{
    $CleanKey = $ApiKey.Trim()
    [Environment]::SetEnvironmentVariable('OPENAI_API_KEY', $CleanKey, 'User')
    $env:OPENAI_API_KEY = $CleanKey
    Write-Host '==> 已保存 OPENAI_API_KEY 到用户环境变量。' -ForegroundColor Green
}}

Write-Host ''
Write-Host \"安装完成！当前版本: v$TargetVer\" -ForegroundColor Green
Write-Host \"  安装目录: $AppDir\" -ForegroundColor Gray
Write-Host '  1. 新开一个终端窗口后直接运行: codex' -ForegroundColor White
Write-Host '  2. 后续升级最新版随时运行:     codex-update' -ForegroundColor White
"
    )
}

/// Public unauthenticated handler for `GET/HEAD /downloads/codex/windows/*`.
pub async fn handle_public_download(
    cp: &Arc<CpRoutesState>,
    method: &HttpMethod,
    path: &str,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    if !path.starts_with("/downloads/codex/") {
        return None;
    }
    if *method != HttpMethod::GET && *method != HttpMethod::HEAD {
        let mut resp = panel_json(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({ "ok": false, "error": { "message": "method not allowed" } }),
        );
        apply_cors_headers(headers, resp.headers_mut(), cp.public_base_url.as_deref());
        return Some(resp);
    }

    let origin = origin_from_headers(headers, cp.public_base_url.as_deref());
    let mirror = &cp.codex_client;
    let is_head = *method == HttpMethod::HEAD;

    let mut resp = match path {
        "/downloads/codex/windows/latest.json" => {
            let want_auto = query_param(uri, "auto_sync").as_deref() == Some("1");
            let want_check = query_param(uri, "check").as_deref() == Some("1");
            if want_auto {
                mirror.maybe_auto_sync_in_background(Arc::clone(cp));
            } else if want_check {
                let _ = mirror.check_remote_latest(cp, None, false).await;
            }
            let payload = mirror.status_json(&origin);
            let body = if is_head {
                Body::empty()
            } else {
                Body::from(serde_json::to_vec(&payload).unwrap_or_default())
            };
            let mut r = Response::new(body);
            *r.status_mut() = StatusCode::OK;
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            );
            r
        }
        "/downloads/codex/windows/install.ps1" => {
            let model = query_param(uri, "model")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "gpt-6.2-sol".to_owned());
            let key = query_param(uri, "key").filter(|s| !s.trim().is_empty());
            let script = render_windows_install_ps1(&origin, &model, key.as_deref());
            let len = script.len();
            let body = if is_head {
                Body::empty()
            } else {
                Body::from(script)
            };
            let mut r = Response::new(body);
            *r.status_mut() = StatusCode::OK;
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
                r.headers_mut().insert(header::CONTENT_LENGTH, v);
            }
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            );
            r
        }
        "/downloads/codex/windows/codex-windows-x64.zip"
        | "/downloads/codex/windows/latest.zip"
        | "/downloads/codex/windows/codex.zip"
        | "/downloads/codex/windows/codex-windows.zip" => {
            serve_streaming_archive(mirror, is_head).await
        }
        _ => panel_json(
            StatusCode::NOT_FOUND,
            &json!({ "ok": false, "error": { "message": format!("not found: {path}") } }),
        ),
    };

    apply_cors_headers(headers, resp.headers_mut(), cp.public_base_url.as_deref());
    Some(resp)
}

async fn serve_streaming_archive(mirror: &CodexClientMirror, is_head: bool) -> Response {
    let Some(manifest) = mirror.read_manifest() else {
        return panel_json(
            StatusCode::NOT_FOUND,
            &json!({
                "ok": false,
                "error": {
                    "code": "codex_client_not_cached",
                    "message": "服务器尚未同步 Codex Windows 离线安装包，请先在控制台「客户端下载」点击同步。"
                }
            }),
        );
    };
    let archive_path = mirror.archive_path();
    let meta = match tokio::fs::metadata(&archive_path).await {
        Ok(m) => m,
        Err(_) => {
            return panel_json(
                StatusCode::NOT_FOUND,
                &json!({
                    "ok": false,
                    "error": { "code": "codex_client_not_cached", "message": "离线安装包文件不存在" }
                }),
            );
        }
    };
    let size = meta.len();

    let body = if is_head {
        Body::empty()
    } else {
        let file = match tokio::fs::File::open(&archive_path).await {
            Ok(f) => f,
            Err(e) => {
                return panel_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({
                        "ok": false,
                        "error": { "message": format!("读取离线包失败: {e}") }
                    }),
                );
            }
        };
        let s = stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        Body::from_stream(s)
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    let disp = format!("attachment; filename=\"{}\"", manifest.filename);
    if let Ok(v) = HeaderValue::from_str(&disp) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", manifest.sha256)) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&manifest.version) {
        h.insert(HeaderName::from_static("x-codex-version"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&manifest.sha256) {
        h.insert(HeaderName::from_static("x-codex-sha256"), v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

/// Panel-authenticated routes mounted inside `vm2-panel`.
pub fn panel_handlers() -> Vec<(Method, &'static str, MethodRouter<PanelState>)> {
    vec![
        (
            Method::Get,
            "/api/panel/codex-client/status",
            get(panel_status),
        ),
        (
            Method::Post,
            "/api/panel/codex-client/sync",
            post(panel_sync),
        ),
    ]
}

async fn panel_status(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let want_check = query_param(&uri, "check").as_deref() == Some("1");
    let force_check = query_param(&uri, "force").as_deref() == Some("1");
    if want_check {
        let _ = cp
            .codex_client
            .check_remote_latest(&cp, None, force_check)
            .await;
    }
    let origin = origin_from_headers(&headers, cp.public_base_url.as_deref());
    let payload = cp.codex_client.status_json(&origin);
    panel_json(StatusCode::OK, &payload)
}

async fn panel_sync(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    body: Body,
) -> Response {
    let parsed = read_json_body_or_empty(body, 16 * 1024).await;
    let force = parsed.get("force").and_then(Value::as_bool).unwrap_or(false);
    let proxy_url = parsed
        .get("proxy_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    match cp
        .codex_client
        .trigger_sync(Arc::clone(&cp), proxy_url, force)
        .await
    {
        Ok(res) => panel_json(StatusCode::OK, &res),
        Err(msg) => panel_json(
            StatusCode::BAD_GATEWAY,
            &json!({ "ok": false, "error": { "code": "codex_client_sync_failed", "message": msg } }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt as _;

    #[test]
    fn parses_official_openai_codex_windows_release_zip() {
        let sample = json!({
            "tag_name": "rust-v0.180.0",
            "published_at": "2026-12-23T01:47:07Z",
            "assets": [
                {
                    "name": "codex-app-server-x86_64-pc-windows-msvc.exe.zip",
                    "size": 100,
                    "browser_download_url": "https://example.invalid/app-server.zip"
                },
                {
                    "name": "codex-windows-sandbox-setup-x86_64-pc-windows-msvc.exe.zip",
                    "size": 200,
                    "browser_download_url": "https://example.invalid/sandbox.zip"
                },
                {
                    "name": "codex-x86_64-pc-windows-msvc.exe.zip",
                    "size": 207801519,
                    "browser_download_url": "https://github.com/openai/codex/releases/download/rust-v0.180.0/codex-x86_64-pc-windows-msvc.exe.zip"
                }
            ]
        });
        let rel = parse_windows_release(&sample).expect("parse windows release");
        assert_eq!(rel.version, "0.180.0");
        assert_eq!(rel.tag_name, "rust-v0.180.0");
        assert_eq!(rel.asset_name, "codex-x86_64-pc-windows-msvc.exe.zip");
        assert_eq!(rel.size_bytes, 207801519);
    }

    #[test]
    fn renders_offline_windows_install_ps1_without_bom_and_writes_bomless_utf8() {
        let ps1 = render_windows_install_ps1("http://10.0.0.5:8787", "gpt-6.2-sol", Some("sk-vm-abc"));
        assert!(!ps1.starts_with('\u{FEFF}'), "install.ps1 must not start with UTF-8 BOM");
        assert!(!ps1.contains('\u{FEFF}'), "install.ps1 must not contain UTF-8 BOM");
        assert!(ps1.starts_with("#Requires -Version 5.1"));
        assert!(ps1.contains("http://10.0.0.5:8787"));
        assert!(ps1.contains("check_for_update_on_startup = false"));
        assert!(ps1.contains("codex-update.cmd"));
        assert!(ps1.contains("Get-FileHash -Path $TmpZip -Algorithm SHA256"));
        assert!(ps1.contains("sk-vm-abc"));

        // Windows PowerShell 5.1 `Set-Content -Encoding UTF8` writes a BOM that breaks Rust's toml parser.
        assert!(!ps1.contains("-Encoding UTF8"));
        assert!(ps1.contains(
            "[System.IO.File]::WriteAllText($CodexCfgPath, $ConfigToml, (New-Object System.Text.UTF8Encoding($false)))"
        ));
        assert!(ps1.contains(
            "[System.IO.File]::WriteAllText($VerFile, $TargetVer, (New-Object System.Text.UTF8Encoding($false)))"
        ));

        // Full package layout preservation: must NOT copy only a single exe and discard companion files.
        assert!(ps1.contains("codex-code-mode-host.exe"));
        assert!(ps1.contains("codex-package.json"));
        assert!(ps1.contains("Test-CodexPackageComplete"));
        assert!(ps1.contains("Move-Item -Path $PkgSrc -Destination $AppDir -Force"));
        assert!(ps1.contains("codex.cmd"));
        assert!(ps1.contains("Remove-Item -Force $LegacyExe"));
    }

    #[test]
    fn codex_update_cmd_preserves_assigned_model_and_handles_empty_model() {
        let with_model =
            render_windows_install_ps1("http://10.0.0.5:8787/", "gpt-6-luna", None);
        assert!(with_model.contains(
            "$UpdateUrl = 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1?model=gpt-6-luna'"
        ));
        assert!(with_model.contains("irm '$UpdateUrl' | iex"));

        let with_special =
            render_windows_install_ps1("http://10.0.0.5:8787", "org/model 1", None);
        assert!(with_special.contains(
            "$UpdateUrl = 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1?model=org%%2Fmodel+1'"
        ));

        let without_model = render_windows_install_ps1("http://10.0.0.5:8787", "   ", None);
        assert!(without_model.contains(
            "$UpdateUrl = 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1'"
        ));
        assert!(!without_model.contains("install.ps1?model="));
    }

    #[test]
    fn status_json_includes_powershell_and_cmd_install_commands() {
        let root = std::env::temp_dir().join(format!(
            "codex-client-status-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let mirror = CodexClientMirror::new(&root);

        let payload = mirror.status_json("http://10.0.0.5:8787/");
        let expected_ps = "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex";
        let expected_cmd = "powershell -NoProfile -ExecutionPolicy Bypass -Command \"irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex\"";

        assert_eq!(payload["install_ps1_url"], "http://10.0.0.5:8787/downloads/codex/windows/install.ps1");
        assert_eq!(payload["install_cmd"], expected_ps);
        assert_eq!(payload["install_ps_cmd"], expected_ps);
        assert_eq!(payload["install_cmd_bat"], expected_cmd);
    }

    #[tokio::test]
    async fn streams_cached_windows_archive_for_get_and_head() {
        let root = std::env::temp_dir().join(format!("codex-client-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mirror = CodexClientMirror::new(&root);
        std::fs::create_dir_all(mirror.dir()).unwrap();
        let bytes = b"PK\x03\x04fake-zip-payload-for-streaming-test";
        std::fs::write(mirror.archive_path(), bytes).unwrap();
        let sha = hex::encode(Sha256::digest(bytes));
        let manifest = CodexWindowsManifest {
            platform: "windows-x86_64".to_owned(),
            version: "0.180.0".to_owned(),
            tag_name: "rust-v0.180.0".to_owned(),
            asset_name: "codex-x86_64-pc-windows-msvc.exe.zip".to_owned(),
            filename: "codex-0.180.0-windows-x64.zip".to_owned(),
            size_bytes: bytes.len() as u64,
            sha256: sha.clone(),
            published_at: "2026-12-23T01:47:07Z".to_owned(),
            synced_at: "2026-12-26T00:00:00Z".to_owned(),
            source_url: "https://example.invalid/codex.zip".to_owned(),
        };
        std::fs::write(
            mirror.manifest_path(),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let head_resp = serve_streaming_archive(&mirror, true).await;
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp.headers().get("x-codex-version").unwrap(),
            "0.180.0"
        );
        assert_eq!(head_resp.headers().get("x-codex-sha256").unwrap(), sha.as_str());
        assert!(head_resp.into_body().collect().await.unwrap().to_bytes().is_empty());

        let get_resp = serve_streaming_archive(&mirror, false).await;
        assert_eq!(get_resp.status(), StatusCode::OK);
        let body = get_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], bytes);

        let _ = std::fs::remove_dir_all(&root);
    }
}
