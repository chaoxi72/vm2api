mod config;
mod oauth;
mod registry;
mod server;
mod upstream;

use crate::config::{CliCommand, KERNEL_NAME, KERNEL_VERSION, PerSlotConfig, SharedConfig, parse_cli_args};
use crate::oauth::ProxyClientPool;
use crate::registry::KernelRegistry;
use crate::server::{ServerState, handle_request};
use crate::upstream::InflightCancels;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

fn bind_unix_socket(path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating socket dir {}: {e}", parent.display()))?;
    }
    if path.exists() {
        fs::remove_file(path)
            .map_err(|e| format!("failed removing stale socket {}: {e}", path.display()))?;
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| format!("failed binding unix socket {}: {e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(listener)
}

fn main() {
    let cmd = match parse_cli_args(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(usage) => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };

    if matches!(cmd, CliCommand::Version) {
        println!("{KERNEL_NAME} {KERNEL_VERSION} (pure-rust)");
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let (socket_path, registry) = match cmd {
        CliCommand::Shared(cfg_path) => match SharedConfig::load(&cfg_path) {
            Ok(cfg) => {
                let sock = PathBuf::from(&cfg.socket_path);
                let reg = KernelRegistry::new_shared(&cfg);
                (sock, reg)
            }
            Err(err) => {
                eprintln!("config error: {err}");
                std::process::exit(1);
            }
        },
        CliCommand::PerSlot(cfg_path) => match PerSlotConfig::load(&cfg_path) {
            Ok(cfg) => {
                let sock = PathBuf::from(&cfg.socket_path);
                let reg = KernelRegistry::new_per_slot(&cfg);
                (sock, reg)
            }
            Err(err) => {
                eprintln!("config error: {err}");
                std::process::exit(1);
            }
        },
        CliCommand::Version => unreachable!(),
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("codex-kernel")
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("runtime init error: {e}");
            std::process::exit(1);
        }
    };

    let exit_code = rt.block_on(run_server(socket_path, registry));
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

async fn run_server(socket_path: PathBuf, registry: KernelRegistry) -> i32 {
    let listener = match bind_unix_socket(&socket_path) {
        Ok(l) => l,
        Err(err) => {
            error!(error = %err, "failed to bind codex-kernel UDS");
            return 1;
        }
    };

    info!(
        version = KERNEL_VERSION,
        mode = ?registry.mode,
        socket = %socket_path.display(),
        oauth_token_url = %registry.oauth_token_url,
        codex_base_url = %registry.codex_base_url,
        "kin-codex-kernel (pure-rust OSS) listening"
    );

    let state = Arc::new(ServerState {
        registry,
        clients: ProxyClientPool::default(),
        cancels: InflightCancels::default(),
    });

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let st = Arc::clone(&state);
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req| {
                                let s = Arc::clone(&st);
                                handle_request(s, req)
                            });
                            if let Err(err) = http1::Builder::new()
                                .keep_alive(true)
                                .serve_connection(io, svc)
                                .await
                            {
                                tracing::debug!(error = %err, "UDS HTTP/1.1 connection closed");
                            }
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "accept error on codex-kernel UDS");
                    }
                }
            }
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                info!("received SIGTERM; shutting down kin-codex-kernel");
                break;
            }
            _ = async {
                if let Some(ref mut s) = sigint {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                info!("received SIGINT; shutting down kin-codex-kernel");
                break;
            }
        }
    }

    let _ = fs::remove_file(&socket_path);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_args_enforce_strict_abi_contract() {
        assert!(matches!(
            parse_cli_args(["--version".to_owned()]),
            Ok(CliCommand::Version)
        ));
        assert!(matches!(
            parse_cli_args(["--shared".to_owned(), "/tmp/s.json".to_owned()]),
            Ok(CliCommand::Shared(_))
        ));
        assert!(matches!(
            parse_cli_args(["/tmp/slot.json".to_owned()]),
            Ok(CliCommand::PerSlot(_))
        ));
        assert!(parse_cli_args(["--config".to_owned(), "/tmp/a.json".to_owned()]).is_err());
        assert!(parse_cli_args(Vec::<String>::new()).is_err());
    }

    #[test]
    fn shared_registry_reconcile_upsert_tombstone_and_credential_cas() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "codex-kernel-unit-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let cred_path = tmp.join("vm-01").join("codex-credentials.json");

        let cfg = SharedConfig {
            socket_path: tmp.join("k.sock").to_string_lossy().into_owned(),
            internal_token: "tok-secret".to_owned(),
            max_accounts: 8,
            breaker_cooldown_ms: None,
            test_endpoints: true,
            oauth_token_url: None,
            codex_base_url: None,
        };
        let reg = KernelRegistry::new_shared(&cfg);

        // Before reconcile, PUT must return 503 registry_not_ready
        let pre = reg.upsert_account(
            "vm-01",
            &json!({
                "ref": "vm-01",
                "env_generation": 1,
                "credential_path": cred_path,
                "device_id": "11111111-1111-4111-8111-111111111111",
                "max_concurrency": 3
            }),
        );
        assert_eq!(pre.unwrap_err().status, 503);

        // Reconcile activates registry
        let rec = reg
            .reconcile(&json!({
                "accounts": [{
                    "ref": "vm-01",
                    "env_generation": 1,
                    "credential_path": cred_path,
                    "device_id": "11111111-1111-4111-8111-111111111111",
                    "max_concurrency": 3,
                    "proxy_url": "",
                    "proxy_required": false
                }]
            }))
            .unwrap();
        assert_eq!(rec["accounts"], json!(1));

        // CredentialPut CAS 0 -> 1 -> 2, rejects stale expected=0
        rt.block_on(async {
            let ack1 = reg
                .put_credential(
                    "vm-01",
                    &json!({
                        "env_generation": 1,
                        "expected_credential_generation": 0,
                        "credential": { "access_token": "at-1", "refresh_token": "rt-1" }
                    }),
                )
                .await
                .unwrap();
            assert_eq!(ack1["credential_generation"], json!(1));

            let conflict = reg
                .put_credential(
                    "vm-01",
                    &json!({
                        "env_generation": 1,
                        "expected_credential_generation": 0,
                        "credential": { "access_token": "at-stale" }
                    }),
                )
                .await;
            assert_eq!(conflict.unwrap_err().status, 409);
        });

        // Delete records tombstone; re-PUT with gen<=tombstone fails 409, gen>tombstone succeeds
        let del = reg
            .delete_account("vm-01", &json!({ "env_generation": 2 }))
            .unwrap();
        assert_eq!(del["tombstone_generation"], json!(2));
        let stale = reg.upsert_account(
            "vm-01",
            &json!({
                "ref": "vm-01",
                "env_generation": 2,
                "credential_path": cred_path,
                "device_id": "11111111-1111-4111-8111-111111111111",
                "max_concurrency": 3
            }),
        );
        assert_eq!(stale.unwrap_err().status, 409);
        let reborn = reg
            .upsert_account(
                "vm-01",
                &json!({
                    "ref": "vm-01",
                    "env_generation": 3,
                    "credential_path": cred_path,
                    "device_id": "11111111-1111-4111-8111-111111111111",
                    "max_concurrency": 3
                }),
            )
            .unwrap();
        assert_eq!(reborn.0, 201);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn codex_responses_streams_sse_and_auto_refreshes_on_401() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        // 1. Mock OAuth token server
        let oauth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let oauth_addr = oauth_listener.local_addr().unwrap();
        let oauth_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let oauth_calls_srv = Arc::clone(&oauth_calls);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = oauth_listener.accept().await {
                oauth_calls_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let body = json!({
                    "access_token": "at-fresh-after-401",
                    "refresh_token": "rt-rotated-401",
                    "expires_in": 3600
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        // 2. Mock ChatGPT Codex /responses upstream (first returns 401 for stale token, second streams SSE)
        let up_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = up_listener.accept().await {
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                if req_str.contains("Bearer at-fresh-after-401") {
                    // Deliberately omit Content-Type to mirror real chatgpt.com/backend-api/codex/responses.
                    let sse = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_oss_1\",\"status\":\"completed\"}}\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nx-codex-primary-used-percent: 12\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                        sse.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let body = r#"{"error":{"code":"token_expired"}}"#;
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
                let _ = sock.shutdown().await;
            }
        });

        let tmp = std::env::temp_dir().join(format!(
            "codex-kernel-sse-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let cred_path = tmp.join("vm-01").join("codex-credentials.json");

        let cfg = SharedConfig {
            socket_path: tmp.join("k.sock").to_string_lossy().into_owned(),
            internal_token: "tok-sse".to_owned(),
            max_accounts: 8,
            breaker_cooldown_ms: None,
            test_endpoints: true,
            oauth_token_url: Some(format!("http://{oauth_addr}/oauth/token")),
            codex_base_url: Some(format!("http://{up_addr}/backend-api/codex")),
        };
        let reg = KernelRegistry::new_shared(&cfg);
        reg.reconcile(&json!({
            "accounts": [{
                "ref": "vm-01",
                "env_generation": 1,
                "credential_path": cred_path,
                "device_id": "22222222-2222-4222-8222-222222222222",
                "max_concurrency": 2,
                "proxy_url": "",
                "proxy_required": false
            }]
        }))
        .unwrap();
        reg.put_credential(
            "vm-01",
            &json!({
                "env_generation": 1,
                "expected_credential_generation": 0,
                "credential": {
                    "access_token": "at-stale-initial",
                    "refresh_token": "rt-initial",
                    "chatgpt_account_id": "acct-test-1",
                    "expires_at": 1999999999000u64
                }
            }),
        )
        .await
        .unwrap();

        let clients = ProxyClientPool::default();
        let cancels = InflightCancels::default();
        let envelope = json!({
            "body": {
                "model": "gpt-5.3-codex",
                "input": [{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }],
                "stream": true,
                "store": false
            },
            "headers": {},
            "stream": true,
            "session": { "session_id": "sess-1" },
            "request_id": "req-1",
            "account": { "ref": "vm-01", "env_generation": 1 }
        });
        let raw_env = serde_json::to_vec(&envelope).unwrap();
        let reply = crate::upstream::dispatch_codex_responses(&reg, &clients, &cancels, &raw_env)
            .await
            .expect("responses dispatch must refresh on 401 and succeed");
        assert_eq!(reply.status, http::StatusCode::OK);
        assert_eq!(
            reply
                .headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream; charset=utf-8")
        );
        assert_eq!(
            reply
                .headers
                .get("x-kin-upstream-sent")
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        assert_eq!(
            reply
                .headers
                .get("x-codex-primary-used-percent")
                .and_then(|v| v.to_str().ok()),
            Some("12")
        );
        let collected = http_body_util::BodyExt::collect(reply.body)
            .await
            .unwrap()
            .to_bytes();
        let text = String::from_utf8_lossy(&collected);
        assert!(text.contains("resp_oss_1"), "unexpected SSE body: {text}");
        assert_eq!(oauth_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn proxy_client_pool_isolates_cookies_and_evicts_on_proxy_change() {
        let pool = ProxyClientPool::default();
        let mut h1 = reqwest::header::HeaderMap::new();
        h1.append(
            reqwest::header::SET_COOKIE,
            "__oailb=lb-vm1; Path=/; HttpOnly".parse().unwrap(),
        );
        h1.append(
            reqwest::header::SET_COOKIE,
            "__cf_bm=cf-vm1; Path=/".parse().unwrap(),
        );
        pool.client_for("vm-01", "", false).unwrap();
        pool.client_for("vm-02", "", false).unwrap();
        pool.record_set_cookies("vm-01", &h1);

        assert_eq!(
            pool.cookie_header_for("vm-01").as_deref(),
            Some("__cf_bm=cf-vm1; __oailb=lb-vm1")
        );
        assert_eq!(pool.cookie_header_for("vm-02"), None);

        // Changing proxy_url for vm-01 must evict old-IP cookies.
        pool.client_for("vm-01", "socks5h://127.0.0.1:17890", true)
            .unwrap();
        assert_eq!(pool.cookie_header_for("vm-01"), None);
    }
}
