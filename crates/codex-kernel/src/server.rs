use crate::oauth::{ProxyClientPool, refresh_account_tokens};
use crate::registry::{KernelError, KernelRegistry, KernelRunMode, require_managed};
use crate::upstream::{InflightCancels, KernelBody, dispatch_codex_responses, full_body};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use hyper::body::Incoming;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use subtle::ConstantTimeEq as _;

pub struct ServerState {
    pub registry: KernelRegistry,
    pub clients: ProxyClientPool,
    pub cancels: InflightCancels,
}

fn check_auth(headers: &HeaderMap, expected: &str) -> bool {
    let expected_bytes = expected.as_bytes();
    for hdr in ["x-kin-internal-token", "x-internal-token"] {
        if let Some(val) = headers.get(hdr).and_then(|v| v.to_str().ok()) {
            let trimmed = val.trim().as_bytes();
            if trimmed.len() == expected_bytes.len()
                && bool::from(trimmed.ct_eq(expected_bytes))
            {
                return true;
            }
        }
    }
    false
}

fn json_response(status: u16, payload: &Value, upstream_sent: Option<&str>) -> Response<KernelBody> {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header("content-type", "application/json");
    if let Some(sent) = upstream_sent {
        builder = builder.header("x-kin-upstream-sent", sent);
    }
    builder.body(full_body(bytes)).unwrap()
}

fn err_response(err: KernelError) -> Response<KernelBody> {
    let sent = if err.upstream_sent { "1" } else { "0" };
    json_response(err.status, &err.to_json(), Some(sent))
}

async fn read_body_bytes(req: Request<Incoming>) -> Result<Bytes, KernelError> {
    req.into_body()
        .collect()
        .await
        .map(|c| c.to_bytes())
        .map_err(|e| KernelError::new(400, "body_read_failed", format!("failed reading body: {e}")))
}

fn parse_json(bytes: &[u8]) -> Result<Value, KernelError> {
    serde_json::from_slice(bytes)
        .map_err(|e| KernelError::new(400, "invalid_request", format!("invalid JSON: {e}")))
}

fn split_account_route(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/internal/v1/accounts/")?;
    match rest.split_once('/') {
        Some((acct_ref, sub)) => Some((acct_ref, sub)),
        None => Some((rest, "")),
    }
}

pub async fn handle_request(
    state: Arc<ServerState>,
    req: Request<Incoming>,
) -> Result<Response<KernelBody>, Infallible> {
    if !check_auth(req.headers(), &state.registry.internal_token) {
        return Ok(err_response(KernelError::new(
            401,
            "unauthorized",
            "unauthorized",
        )));
    }

    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let is_shared = state.registry.mode == KernelRunMode::Shared;

    // GET routes
    if method == Method::GET {
        if path == "/internal/health" {
            return Ok(json_response(200, &state.registry.health_json(), None));
        }
        if path == "/internal/v1/describe" {
            return Ok(json_response(200, &state.registry.describe_json(), None));
        }
        if path == "/internal/v1/accounts" && is_shared {
            return Ok(json_response(
                200,
                &state.registry.list_accounts_json(),
                None,
            ));
        }
        if is_shared {
            if let Some((acct_ref, sub)) = split_account_route(&path) {
                if sub == "health" {
                    return Ok(match state.registry.account_health(acct_ref) {
                        Ok(val) => json_response(200, &val, None),
                        Err(e) => err_response(e),
                    });
                }
            }
        }
        return Ok(err_response(KernelError::new(404, "not_found", "not found")));
    }

    // Read body for mutating / inference endpoints
    let body_bytes = match read_body_bytes(req).await {
        Ok(b) => b,
        Err(e) => return Ok(err_response(e)),
    };

    // Inference endpoints (ABI 1 & ABI 2)
    if method == Method::POST
        && (path == "/internal/v1/codex/responses" || path == "/internal/v1/codex/responses/packed")
    {
        return Ok(
            match dispatch_codex_responses(
                &state.registry,
                &state.clients,
                &state.cancels,
                &body_bytes,
            )
            .await
            {
                Ok(reply) => {
                    let mut builder = Response::builder().status(reply.status);
                    for (k, v) in reply.headers {
                        if let Some(name) = k {
                            builder = builder.header(name, v);
                        }
                    }
                    builder.body(reply.body).unwrap()
                }
                Err(e) => err_response(e),
            },
        );
    }

    // Cancel & Interrupt
    if method == Method::POST && path == "/internal/v1/cancel" {
        if let Ok(val) = parse_json(&body_bytes) {
            if let Some(rid) = val.get("request_id").and_then(Value::as_str) {
                state.cancels.signal(rid.trim());
            }
        }
        return Ok(Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(full_body(Bytes::new()))
            .unwrap());
    }

    if method == Method::POST && path == "/internal/v1/interrupt" {
        let signalled = parse_json(&body_bytes)
            .ok()
            .and_then(|v| v.get("request_id").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|rid| state.cancels.signal(rid.trim()));
        let status = if signalled {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CONFLICT
        };
        return Ok(Response::builder()
            .status(status)
            .body(full_body(Bytes::new()))
            .unwrap());
    }

    // Shared-mode account registry & ops endpoints
    if is_shared {
        if method == Method::POST && path == "/internal/v1/accounts/reconcile" {
            let val = match parse_json(&body_bytes) {
                Ok(v) => v,
                Err(e) => return Ok(err_response(e)),
            };
            return Ok(match state.registry.reconcile(&val) {
                Ok(res) => json_response(200, &res, None),
                Err(e) => err_response(e),
            });
        }

        if let Some((acct_ref, sub)) = split_account_route(&path) {
            // PUT /internal/v1/accounts/{ref}
            if method == Method::PUT && sub.is_empty() {
                let val = match parse_json(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => return Ok(err_response(e)),
                };
                return Ok(match state.registry.upsert_account(acct_ref, &val) {
                    Ok((status, res)) => json_response(status, &res, None),
                    Err(e) => err_response(e),
                });
            }

            // PUT /internal/v1/accounts/{ref}/credential
            if method == Method::PUT && sub == "credential" {
                let val = match parse_json(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => return Ok(err_response(e)),
                };
                return Ok(match state.registry.put_credential(acct_ref, &val).await {
                    Ok(res) => json_response(200, &res, None),
                    Err(e) => err_response(e),
                });
            }

            // DELETE /internal/v1/accounts/{ref}
            if method == Method::DELETE && sub.is_empty() {
                let val = match parse_json(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => return Ok(err_response(e)),
                };
                return Ok(match state.registry.delete_account(acct_ref, &val) {
                    Ok(res) => {
                        state.clients.evict_account(acct_ref);
                        json_response(200, &res, None)
                    }
                    Err(e) => err_response(e),
                });
            }

            // POST /internal/v1/accounts/{ref}/ops/refresh
            if method == Method::POST && sub == "ops/refresh" {
                let val = match parse_json(&body_bytes) {
                    Ok(v) => v,
                    Err(e) => return Ok(err_response(e)),
                };
                let Some(env_gen) = val.get("env_generation").and_then(Value::as_u64) else {
                    return Ok(err_response(KernelError::new(
                        400,
                        "invalid_request",
                        "missing field `env_generation`",
                    )));
                };
                let acct = {
                    let g = state.registry.inner.lock();
                    match require_managed(&g, acct_ref) {
                        Ok(a) => {
                            if !a.env.enabled {
                                return Ok(err_response(KernelError::new(
                                    409,
                                    "account_disabled",
                                    "account is disabled",
                                )));
                            }
                            if a.env.env_generation != env_gen {
                                return Ok(err_response(KernelError::new(
                                    409,
                                    "account_generation_mismatch",
                                    "env_generation mismatch",
                                )));
                            }
                            a.clone()
                        }
                        Err(e) => return Ok(err_response(e)),
                    }
                };
                return Ok(
                    match refresh_account_tokens(&state.registry, &state.clients, &acct).await {
                        Ok(refreshed) => json_response(
                            200,
                            &json!({
                                "ok": true,
                                "ref": acct_ref,
                                "expires_at": refreshed.expires_at,
                                "credential_generation": refreshed.credential_generation,
                            }),
                            None,
                        ),
                        Err(e) => err_response(e),
                    },
                );
            }
        }
    }

    Ok(err_response(KernelError::new(404, "not_found", "not found")))
}
