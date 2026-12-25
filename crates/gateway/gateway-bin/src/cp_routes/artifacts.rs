//! `billing_shop` Wave 4.1 remaining 5 routes (brings `billing_shop` to 67/67 = 100% ported):
//! - `GET  /api/panel/artifacts`
//! - `GET  /api/panel/artifacts/catalog`
//! - `POST /api/panel/artifacts/link`
//! - `POST /api/panel/artifacts/links`
//! - `POST /api/panel/artifacts/package`
//!
//! 1:1 port of `src/lib/admin/artifact-routes.mjs` backed by `vm2_crag::artifacts`.

use super::CpRoutesState;
use axum::Extension;
use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use axum::routing::{MethodRouter, get, post};
use http::{HeaderValue, StatusCode, header};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;
use uuid::Uuid;
use vm2_crag::artifacts::{
    ArtifactError, PRODUCTS, build_purchased_craggemini_package,
    create_purchased_artifact_bundle_links, create_purchased_artifact_link,
    get_purchased_artifact_broker, is_valid_asset, is_valid_product, is_valid_tag,
    list_purchased_artifact_releases, resolve_subscription_data_dir,
};
use vm2_panel::auth::AuthContext;
use vm2_panel::body::read_json_body;
use vm2_panel::handlers::RequestMeta;
use vm2_panel::handlers::keys::ensure_default_user_key;
use vm2_panel::response::json as panel_json;
use vm2_panel::routes::spec::Method;
use vm2_panel::state::PanelState;

pub fn handlers() -> Vec<(Method, &'static str, MethodRouter<PanelState>)> {
    vec![
        (Method::Get, "/api/panel/artifacts", get(artifacts_status)),
        (
            Method::Get,
            "/api/panel/artifacts/catalog",
            get(artifacts_catalog),
        ),
        (
            Method::Post,
            "/api/panel/artifacts/link",
            post(artifacts_link),
        ),
        (
            Method::Post,
            "/api/panel/artifacts/links",
            post(artifacts_links),
        ),
        (
            Method::Post,
            "/api/panel/artifacts/package",
            post(artifacts_package),
        ),
        (
            Method::Get,
            "/api/panel/codex-client",
            get(codex_client_status),
        ),
        (
            Method::Post,
            "/api/panel/codex-client/download",
            post(codex_client_download),
        ),
    ]
}

fn stamp_no_store_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

fn failure(status: StatusCode, code: &str) -> Response {
    stamp_no_store_headers(panel_json(
        status,
        &json!({ "ok": false, "error": { "code": code, "message": code } }),
    ))
}

fn map_error(err: ArtifactError) -> Response {
    let status = StatusCode::from_u16(err.mapped_status()).unwrap_or(StatusCode::BAD_GATEWAY);
    failure(status, &err.mapped_code())
}

fn same_origin_ok(auth: &AuthContext, meta: &RequestMeta, public_base_url: Option<&str>) -> bool {
    auth.is_master_kind() || meta.same_origin_post(public_base_url)
}

/// `GET /api/panel/artifacts`
async fn artifacts_status(Extension(cp): Extension<Arc<CpRoutesState>>) -> Response {
    let sub_data_dir = resolve_subscription_data_dir(&cp.project_root, Some(&cp.data_dir));
    let mut products = Map::new();
    let futs = PRODUCTS.iter().map(|product| {
        let project_root = cp.project_root.clone();
        let data_dir = sub_data_dir.clone();
        async move {
            let entry = match get_purchased_artifact_broker(&project_root, &data_dir, product, None)
                .await
            {
                Ok(_) => json!({ "download_available": true }),
                Err(err) => {
                    let purchase_code = if *product == "craggemini" {
                        "gemini_purchase_required"
                    } else {
                        "crag_purchase_required"
                    };
                    let code = if err.status == 403 || err.code.contains("purchase_required") {
                        purchase_code
                    } else {
                        "artifact_authority_unavailable"
                    };
                    json!({ "download_available": false, "code": code })
                }
            };
            (*product, entry)
        }
    });
    for (prod, entry) in futures_util::future::join_all(futs).await {
        products.insert(prod.to_owned(), entry);
    }
    stamp_no_store_headers(panel_json(
        StatusCode::OK,
        &json!({ "ok": true, "data": { "products": products, "crag_asset": vm2_crag::artifacts::crag_asset() } }),
    ))
}

/// `GET /api/panel/artifacts/catalog?product=craggemini|crag`
async fn artifacts_catalog(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    Extension(meta): Extension<RequestMeta>,
) -> Response {
    let product = url::form_urlencoded::parse(meta.search.trim_start_matches('?').as_bytes())
        .find(|(k, _)| k == "product")
        .map(|(_, v)| v.into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "craggemini".to_owned());
    if !is_valid_product(&product) {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    }
    let sub_data_dir = resolve_subscription_data_dir(&cp.project_root, Some(&cp.data_dir));
    match list_purchased_artifact_releases(&cp.project_root, &sub_data_dir, &product).await {
        Ok(data) => stamp_no_store_headers(panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "data": data }),
        )),
        Err(err) => map_error(err),
    }
}

async fn handle_link_or_links(
    cp: Arc<CpRoutesState>,
    auth: AuthContext,
    meta: RequestMeta,
    body: Body,
    is_bundle: bool,
) -> Response {
    if !same_origin_ok(&auth, &meta, cp.public_base_url.as_deref()) {
        return failure(StatusCode::FORBIDDEN, "artifact_origin_required");
    }
    let parsed = match read_json_body(body, 4096).await {
        Ok(v) => v,
        Err(_) => return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid"),
    };
    let Some(obj) = parsed.as_object() else {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    };
    let allowed: &[&str] = if is_bundle {
        &["product", "tag", "ttl_seconds"]
    } else {
        &["product", "tag", "asset", "ttl_seconds"]
    };
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    }
    let Some(product) = obj.get("product").and_then(Value::as_str) else {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    };
    let Some(tag) = obj.get("tag").and_then(Value::as_str) else {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    };
    if !is_valid_product(product) || !is_valid_tag(product, tag) {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    }
    let asset = if is_bundle {
        None
    } else if let Some(raw_asset) = obj.get("asset") {
        let Some(a) = raw_asset.as_str() else {
            return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
        };
        if !is_valid_asset(product, a) {
            return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
        }
        Some(a.to_owned())
    } else {
        Some(if product == "crag" {
            vm2_crag::artifacts::crag_asset().to_owned()
        } else {
            "craggemini".to_owned()
        })
    };
    let ttl_seconds = if let Some(raw_ttl) = obj.get("ttl_seconds") {
        let Some(t) = raw_ttl.as_i64() else {
            return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
        };
        if !(1..=900).contains(&t) {
            return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
        }
        t
    } else {
        300
    };

    let sub_data_dir = resolve_subscription_data_dir(&cp.project_root, Some(&cp.data_dir));
    let res = if is_bundle {
        create_purchased_artifact_bundle_links(
            &cp.project_root,
            &sub_data_dir,
            product,
            tag,
            ttl_seconds,
        )
        .await
    } else {
        create_purchased_artifact_link(
            &cp.project_root,
            &sub_data_dir,
            product,
            tag,
            asset.as_deref().unwrap_or("craggemini"),
            ttl_seconds,
        )
        .await
    };
    match res {
        Ok(data) => stamp_no_store_headers(panel_json(
            StatusCode::OK,
            &json!({ "ok": true, "data": data }),
        )),
        Err(err) => map_error(err),
    }
}

/// `POST /api/panel/artifacts/link`
async fn artifacts_link(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    Extension(auth): Extension<AuthContext>,
    Extension(meta): Extension<RequestMeta>,
    body: Body,
) -> Response {
    handle_link_or_links(cp, auth, meta, body, false).await
}

/// `POST /api/panel/artifacts/links`
async fn artifacts_links(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    Extension(auth): Extension<AuthContext>,
    Extension(meta): Extension<RequestMeta>,
    body: Body,
) -> Response {
    handle_link_or_links(cp, auth, meta, body, true).await
}

/// `POST /api/panel/artifacts/package`
async fn artifacts_package(
    Extension(cp): Extension<Arc<CpRoutesState>>,
    Extension(auth): Extension<AuthContext>,
    Extension(meta): Extension<RequestMeta>,
    body: Body,
) -> Response {
    if !same_origin_ok(&auth, &meta, cp.public_base_url.as_deref()) {
        return failure(StatusCode::FORBIDDEN, "artifact_origin_required");
    }
    let parsed = match read_json_body(body, 4096).await {
        Ok(v) => v,
        Err(_) => return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid"),
    };
    let Some(obj) = parsed.as_object() else {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    };
    if obj.keys().any(|k| k != "product" && k != "tag") {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    }
    let product = obj.get("product").and_then(Value::as_str).unwrap_or("");
    let tag = obj.get("tag").and_then(Value::as_str).unwrap_or("");
    if product != "craggemini" || !is_valid_tag("craggemini", tag) {
        return failure(StatusCode::BAD_REQUEST, "artifact_request_invalid");
    }
    let sub_data_dir = resolve_subscription_data_dir(&cp.project_root, Some(&cp.data_dir));
    match build_purchased_craggemini_package(&cp.project_root, &sub_data_dir, tag).await {
        Ok(pkg) => {
            let size = pkg.bytes.len();
            let mut resp = Response::new(Body::from(pkg.bytes));
            *resp.status_mut() = StatusCode::OK;
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/gzip"),
            );
            if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
                h.insert(header::CONTENT_LENGTH, v);
            }
            if let Ok(v) =
                HeaderValue::from_str(&format!("attachment; filename=\"{}\"", pkg.filename))
            {
                h.insert(header::CONTENT_DISPOSITION, v);
            }
            h.insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            if let Ok(v) = HeaderValue::from_str(&pkg.version) {
                h.insert("x-artifact-version", v);
            }
            if let Ok(v) = HeaderValue::from_str(&pkg.tag) {
                h.insert("x-artifact-tag", v);
            }
            if let Ok(v) = HeaderValue::from_str(&pkg.sha256) {
                h.insert("x-artifact-sha256", v);
            }
            resp
        }
        Err(err) => map_error(err),
    }
}

// --------------------------------------------------------------------------- managed Codex client

const CODEX_CLIENT_PLATFORMS: &[(&str, &str, &str)] =
    &[("windows-x86_64", "Windows x64", "codex.exe")];

fn codex_client_root(cp: &CpRoutesState) -> PathBuf {
    std::env::var_os("VM2API_CODEX_CLIENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| cp.project_root.join("share").join("codex"))
}

fn codex_client_binary(root: &Path, platform: &str) -> Option<PathBuf> {
    let (_, _, filename) = CODEX_CLIENT_PLATFORMS
        .iter()
        .find(|(id, _, _)| *id == platform)?;
    let platform_path = root.join(platform).join(filename);
    if platform_path.is_file() {
        return Some(platform_path);
    }
    None
}

fn codex_client_version(root: &Path) -> String {
    for file in ["VERSION", "version.txt", "codex.version"] {
        if let Ok(value) = std::fs::read_to_string(root.join(file)) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }
    "managed".to_owned()
}

fn request_base_url(cp: &CpRoutesState, meta: &RequestMeta) -> Option<String> {
    cp.public_base_url
        .clone()
        .or_else(|| std::env::var("VM2API_PUBLIC_BASE_URL").ok())
        .or_else(|| {
            let host = meta.headers.get("host")?.trim();
            if host.is_empty()
                || host
                    .chars()
                    .any(|c| c.is_control() || c == '/' || c == '\\')
            {
                return None;
            }
            Some(format!(
                "{}://{}",
                if meta.encrypted { "https" } else { "http" },
                host
            ))
        })
        .map(|value| value.trim_end_matches('/').to_owned())
}

async fn codex_client_status(Extension(cp): Extension<Arc<CpRoutesState>>) -> Response {
    let root = codex_client_root(&cp);
    let version = codex_client_version(&root);
    let platforms: Vec<Value> = CODEX_CLIENT_PLATFORMS
        .iter()
        .map(|(id, label, _)| {
            json!({
                "id": id,
                "label": label,
                "available": codex_client_binary(&root, id).is_some(),
            })
        })
        .collect();
    stamp_no_store_headers(panel_json(
        StatusCode::OK,
        &json!({ "ok": true, "data": { "product": "codex", "version": version, "platforms": platforms } }),
    ))
}

async fn codex_client_download(
    State(state): State<PanelState>,
    Extension(cp): Extension<Arc<CpRoutesState>>,
    Extension(auth): Extension<AuthContext>,
    Extension(meta): Extension<RequestMeta>,
    body: Body,
) -> Response {
    if !same_origin_ok(&auth, &meta, cp.public_base_url.as_deref()) {
        return failure(StatusCode::FORBIDDEN, "codex_client_origin_required");
    }
    let Some(user_id) = auth.user_id.as_deref().filter(|id| !id.trim().is_empty()) else {
        return failure(StatusCode::FORBIDDEN, "codex_client_user_required");
    };
    let parsed = match read_json_body(body, 4096).await {
        Ok(value) => value,
        Err(_) => return failure(StatusCode::BAD_REQUEST, "codex_client_request_invalid"),
    };
    let platform = parsed
        .get("platform")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !CODEX_CLIENT_PLATFORMS
        .iter()
        .any(|(id, _, _)| *id == platform)
    {
        return failure(StatusCode::BAD_REQUEST, "codex_client_platform_invalid");
    }
    let root = codex_client_root(&cp);
    let Some(binary) = codex_client_binary(&root, platform) else {
        return failure(StatusCode::NOT_FOUND, "codex_client_unavailable");
    };
    let Some(data) = state.data.as_ref() else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "codex_client_store_unavailable",
        );
    };
    let key = match ensure_default_user_key(&state, data, user_id).await {
        Ok(key) => key,
        Err(_) => {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "codex_client_key_unavailable",
            );
        }
    };
    let Some(base_url) = request_base_url(&cp, &meta) else {
        return failure(StatusCode::BAD_REQUEST, "codex_client_base_url_unavailable");
    };
    let version = codex_client_version(&root);
    let download_id = Uuid::new_v4().simple().to_string();
    let work_root = cp
        .project_root
        .join("data")
        .join("codex-downloads")
        .join(&download_id);
    let archive = cp
        .project_root
        .join("data")
        .join(format!("codex-{platform}-{version}-{download_id}.tar.gz"));
    if tokio::fs::create_dir_all(&work_root).await.is_err() {
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex_client_staging_failed",
        );
    }

    let binary_name = "codex.exe";
    let linked_binary = work_root.join(binary_name);
    let link_ok = std::fs::hard_link(&binary, &linked_binary)
        .or_else(|_| std::fs::copy(&binary, &linked_binary).map(|_| ()))
        .is_ok();
    if !link_ok {
        let _ = tokio::fs::remove_dir_all(&work_root).await;
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex_client_staging_failed",
        );
    }
    let config = format!(
        "# CLIProxyApi managed Codex configuration\nmodel_provider = \"openai\"\nopenai_base_url = \"{base_url}/v1\"\n"
    );
    let auth_json = format!(
        "{{\"OPENAI_API_KEY\":{}}}\n",
        serde_json::to_string(&key).unwrap_or_default()
    );
    if tokio::fs::write(work_root.join("config.toml"), config)
        .await
        .is_err()
        || tokio::fs::write(work_root.join("auth.json"), auth_json)
            .await
            .is_err()
    {
        let _ = tokio::fs::remove_dir_all(&work_root).await;
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex_client_staging_failed",
        );
    }
    let readme = format!(
        "CLIProxyApi managed Codex {version}\r\n\r\nRun install.cmd from Command Prompt or install.ps1 from PowerShell.\r\nThe installer keeps this client isolated under %LOCALAPPDATA%\\CLIProxyApi\\Codex.\r\nThe package contains a user-scoped API key and is intended for this account only.\r\n"
    );
    let _ = tokio::fs::write(work_root.join("README.txt"), readme).await;
    let cmd_script = "@echo off\r\nsetlocal\r\npowershell.exe -NoProfile -ExecutionPolicy Bypass -File \"%~dp0install.ps1\" %*\r\nexit /b %ERRORLEVEL%\r\n";
    let ps_script = r#"$ErrorActionPreference = 'Stop'
$PackageRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
$InstallRoot = Join-Path $env:LOCALAPPDATA 'CLIProxyApi\Codex'
New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null
Copy-Item (Join-Path $PackageRoot 'codex.exe') (Join-Path $InstallRoot 'codex.exe') -Force
Copy-Item (Join-Path $PackageRoot 'config.toml') (Join-Path $InstallRoot 'config.toml') -Force
Copy-Item (Join-Path $PackageRoot 'auth.json') (Join-Path $InstallRoot 'auth.json') -Force
$env:CODEX_HOME = $InstallRoot
Write-Host "CLIProxyApi Codex installed in $InstallRoot"
& (Join-Path $InstallRoot 'codex.exe') @args
exit $LASTEXITCODE
"#;
    if tokio::fs::write(work_root.join("install.cmd"), cmd_script)
        .await
        .is_err()
        || tokio::fs::write(work_root.join("install.ps1"), ps_script)
            .await
            .is_err()
    {
        let _ = tokio::fs::remove_dir_all(&work_root).await;
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex_client_staging_failed",
        );
    }

    let tar_status = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&work_root)
        .arg(".")
        .status()
        .await;
    if !tar_status.is_ok_and(|status| status.success()) {
        let _ = tokio::fs::remove_dir_all(&work_root).await;
        let _ = tokio::fs::remove_file(&archive).await;
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex_client_archive_failed",
        );
    }
    let bytes = match tokio::fs::read(&archive).await {
        Ok(bytes) => bytes,
        Err(_) => {
            let _ = tokio::fs::remove_dir_all(&work_root).await;
            let _ = tokio::fs::remove_file(&archive).await;
            return failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "codex_client_archive_failed",
            );
        }
    };
    let _ = tokio::fs::remove_dir_all(&work_root).await;
    let _ = tokio::fs::remove_file(&archive).await;
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename=\"codex-{platform}-{version}.tar.gz\""
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}
