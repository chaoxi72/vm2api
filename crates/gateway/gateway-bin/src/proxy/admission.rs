//! Client-facing asynchronous admission ticket API.
//!
//! The request itself is kept out of the long-lived HTTP connection. A client submits a small
//! ticket, polls its status while the fair scheduler waits for a slot, then claims the admitted
//! ticket before sending the model request. The durable state machine lives in `vm2-store`.

use axum::body::Body;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::{Json, http::StatusCode};
use gateway_store::ApiKeyAuthRecord;
use gateway_upstream::{AdmissionTicketHandle, InferenceAdmission};
use http_body_util::BodyExt;
use scheduler_proto::SelectedNodeInfo;
use serde::Deserialize;
use serde_json::{Value, json};
use vm2_store::Store;
use vm2_store::repos::admission_tickets::{AdmissionTicket, CreateAdmissionTicket};

const PREFIX: &str = "/v1/admission/tickets";
const DEFAULT_TTL_MS: i64 = 10 * 60 * 1_000;
const MAX_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
const MAX_BODY_BYTES: usize = 256 * 1024;
const INFERENCE_TICKET_TTL_MS: i64 = 15 * 60 * 1_000;

#[derive(Debug, Deserialize)]
struct SubmitBody {
    task_id: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    pool_id: Option<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    estimated_tokens: i64,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    ttl_ms: Option<i64>,
    #[serde(default)]
    expires_at_ms: Option<i64>,
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "error": { "type": "invalid_request_error", "code": code, "message": message.into() }
        })),
    )
        .into_response()
}

fn ticket_json(ticket: AdmissionTicket) -> Value {
    serde_json::to_value(ticket).unwrap_or_else(|_| json!({"error":"ticket_serialization_failed"}))
}

fn identity(key: Option<&ApiKeyAuthRecord>) -> Result<(&str, &str), Response> {
    let Some(key) = key else {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "missing_api_key",
            "API key required",
        ));
    };
    let Some(user_id) = key
        .owner_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(error(
            StatusCode::FORBIDDEN,
            "user_id_required",
            "API key must be bound to a user_id",
        ));
    };
    if key.id.is_empty() || key.id == "__master__" || key.id.starts_with("__panel:") {
        return Err(error(
            StatusCode::FORBIDDEN,
            "managed_key_required",
            "A managed API key is required",
        ));
    }
    Ok((user_id, key.id.as_str()))
}

async fn read_json(body: Body) -> Result<Value, Response> {
    let bytes = body
        .collect()
        .await
        .map_err(|_| {
            error(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                "Unable to read request body",
            )
        })?
        .to_bytes();
    if bytes.len() > MAX_BODY_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "Admission ticket payload is too large",
        ));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            "Request body must be JSON",
        )
    })
}

fn ticket_id(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(PREFIX)?.strip_prefix('/')?;
    let id = rest.split('/').next().unwrap_or("");
    (!id.is_empty() && id != "events").then_some(id)
}

/// PostgreSQL-backed lifecycle used by normal Codex inference turns. The public ticket endpoints
/// and the automatic path share the same repository and state transitions, so a client can inspect
/// the ticket while the scheduler is waiting without creating a second queue item.
#[derive(Clone)]
pub(crate) struct PostgresInferenceAdmission {
    store: Store,
}

impl PostgresInferenceAdmission {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }
}

fn is_codex_inference(ctx: &gateway_upstream::UnifiedRequestContext) -> bool {
    matches!(
        ctx.endpoint_kind,
        gateway_upstream::InboundEndpointKind::OpenAiResponsesHttp
            | gateway_upstream::InboundEndpointKind::OpenAiResponsesWs
    )
}

fn string_field(body: &Value, name: &str) -> Option<String> {
    body.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[async_trait::async_trait]
impl InferenceAdmission for PostgresInferenceAdmission {
    async fn submit(
        &self,
        ctx: &gateway_upstream::UnifiedRequestContext,
        estimated_tokens: u64,
    ) -> Result<Option<AdmissionTicketHandle>, String> {
        if !is_codex_inference(ctx) {
            return Ok(None);
        }
        let Some(user_id) = ctx
            .api_key
            .owner_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Ok(None);
        };
        if ctx.api_key.id.is_empty()
            || ctx.api_key.id == "__master__"
            || ctx.api_key.id.starts_with("__panel:")
        {
            return Ok(None);
        }

        let body = serde_json::from_slice::<Value>(&ctx.raw_body).unwrap_or_else(|_| json!({}));
        let session_id = ctx
            .headers
            .get("x-session-id")
            .or_else(|| ctx.headers.get("session-id"))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| string_field(&body, "conversation_id"))
            .or_else(|| string_field(&body, "session_id"));
        let model = string_field(&body, "model");
        let payload = Some(json!({
            "model": model,
            "protocol": ctx.endpoint_kind.log_protocol(),
            "request_id": ctx.request_id,
        }));
        let now = self.store.now_ms();
        let ticket = self
            .store
            .admission_tickets()
            .create(&CreateAdmissionTicket {
                user_id: user_id.to_owned(),
                api_key_id: ctx.api_key.id.to_string(),
                task_id: ctx.request_id.to_string(),
                session_id,
                pool_id: None,
                priority: 0,
                estimated_tokens: estimated_tokens.min(i64::MAX as u64) as i64,
                payload,
                expires_at_ms: now.saturating_add(INFERENCE_TICKET_TTL_MS),
            })
            .await
            .map_err(|error| error.to_string())?;
        Ok(Some(AdmissionTicketHandle {
            id: ticket.id.into(),
            user_id: user_id.into(),
        }))
    }

    async fn admit_and_claim(
        &self,
        ticket: &AdmissionTicketHandle,
        selected: &SelectedNodeInfo,
        lease_id: &scheduler_proto::LeaseId,
        lease_ttl_ms: u64,
    ) -> Result<(), String> {
        let account_id = if selected.codex_grant.account_key.is_empty() {
            selected.node_id.to_string()
        } else {
            selected.codex_grant.account_key.to_string()
        };
        let lease_expires_at_ms = self
            .store
            .now_ms()
            .saturating_add(lease_ttl_ms.max(1_000).min(i64::MAX as u64) as i64);
        let repo = self.store.admission_tickets();
        let admitted = repo
            .admit(
                ticket.id.as_str(),
                &account_id,
                lease_id.as_str(),
                lease_expires_at_ms,
            )
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "admission ticket is no longer pending".to_owned())?;
        repo.claim(
            admitted.id.as_str(),
            ticket.user_id.as_str(),
            Some(lease_id.as_str()),
        )
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "admission ticket lease could not be claimed".to_owned())?;
        Ok(())
    }

    async fn cancel(&self, ticket: &AdmissionTicketHandle) {
        let _ = self
            .store
            .admission_tickets()
            .cancel(ticket.id.as_str(), ticket.user_id.as_str())
            .await;
    }
}

/// Handle `/v1/admission/tickets` after gateway authentication has populated the key extension.
pub async fn handle(store: Store, req: Request, key: Option<ApiKeyAuthRecord>) -> Response {
    let (user_id, api_key_id) = match identity(key.as_ref()) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let path = req.uri().path().to_owned();
    let method = req.method().clone();

    if path == PREFIX && method == http::Method::POST {
        let body = match read_json(req.into_body()).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let input: SubmitBody = match serde_json::from_value(body) {
            Ok(v) => v,
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "invalid_ticket",
                    "task_id is required",
                );
            }
        };
        let requested_model = input
            .model
            .as_deref()
            .or_else(|| {
                input
                    .payload
                    .as_ref()
                    .and_then(|v| v.get("model"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        if let Some(model) = requested_model.as_deref()
            && !key.as_ref().is_some_and(|k| k.allows_model(model))
        {
            return error(
                StatusCode::FORBIDDEN,
                "model_not_allowed",
                "The API key is not allowed to use this model",
            );
        }
        let now = store.now_ms();
        let ttl = input
            .ttl_ms
            .unwrap_or(DEFAULT_TTL_MS)
            .clamp(1_000, MAX_TTL_MS);
        let expires_at_ms = input
            .expires_at_ms
            .unwrap_or_else(|| now.saturating_add(ttl));
        let mut payload = input.payload;
        if let Some(model) = requested_model.as_deref() {
            match payload.as_mut() {
                Some(Value::Object(object)) => {
                    object
                        .entry("model")
                        .or_insert_with(|| Value::String(model.to_owned()));
                }
                None => payload = Some(json!({"model": model})),
                _ => {}
            }
        }
        let create = CreateAdmissionTicket {
            user_id: user_id.to_owned(),
            api_key_id: api_key_id.to_owned(),
            task_id: input.task_id,
            session_id: input.session_id,
            pool_id: input.pool_id,
            priority: input.priority,
            estimated_tokens: input.estimated_tokens,
            payload,
            expires_at_ms,
        };
        let pool = create.pool_id.clone();
        return match store.admission_tickets().create(&create).await {
            Ok(ticket) => (StatusCode::ACCEPTED, Json(json!({
                "ticket": ticket_json(ticket),
                "state": "pending",
                "queue_depth": store.admission_tickets().queue_depth(pool.as_deref()).await.unwrap_or(0),
            }))).into_response(),
            Err(err) => error(StatusCode::BAD_REQUEST, err.code().unwrap_or("admission_error"), err.to_string()),
        };
    }

    if (path == PREFIX || path == "/v1/admission/queue/depth") && method == http::Method::GET {
        let pool = req.uri().query().and_then(|query| {
            query.split('&').find_map(|pair| {
                let (name, value) = pair.split_once('=')?;
                (name == "pool_id" && !value.trim().is_empty()).then(|| value.to_owned())
            })
        });
        let depth = store
            .admission_tickets()
            .queue_depth(pool.as_deref())
            .await
            .unwrap_or(0);
        return (StatusCode::OK, Json(json!({ "queue_depth": depth }))).into_response();
    }

    let Some(id) = ticket_id(&path) else {
        return error(
            StatusCode::NOT_FOUND,
            "ticket_not_found",
            "Admission ticket not found",
        );
    };
    let repo = store.admission_tickets();
    if method == http::Method::GET {
        return match repo.get(id).await {
            Ok(Some(ticket)) if ticket.user_id == user_id && ticket.api_key_id == api_key_id => (
                StatusCode::OK,
                Json(json!({ "ticket": ticket_json(ticket) })),
            )
                .into_response(),
            Ok(Some(_)) | Ok(None) => error(
                StatusCode::NOT_FOUND,
                "ticket_not_found",
                "Admission ticket not found",
            ),
            Err(err) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "admission_store_error",
                err.to_string(),
            ),
        };
    }
    let suffix = path.strip_prefix(PREFIX).unwrap_or("");
    if (method == http::Method::POST && suffix.ends_with("/cancel"))
        || (method == http::Method::DELETE && suffix == format!("/{id}"))
    {
        return match repo.cancel(id, user_id).await {
            Ok(Some(ticket)) => (
                StatusCode::OK,
                Json(json!({ "ticket": ticket_json(ticket) })),
            )
                .into_response(),
            Ok(None) => error(
                StatusCode::CONFLICT,
                "ticket_not_cancellable",
                "Ticket is missing or no longer cancellable",
            ),
            Err(err) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "admission_store_error",
                err.to_string(),
            ),
        };
    }
    if method == http::Method::POST && suffix.ends_with("/claim") {
        return match repo.claim(id, user_id, None).await {
            Ok(Some(ticket)) => (
                StatusCode::OK,
                Json(json!({ "ticket": ticket_json(ticket) })),
            )
                .into_response(),
            Ok(None) => error(
                StatusCode::CONFLICT,
                "ticket_not_claimable",
                "Ticket is not admitted or has expired",
            ),
            Err(err) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "admission_store_error",
                err.to_string(),
            ),
        };
    }
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "Unsupported admission ticket operation",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use compact_str::CompactString;

    fn key(owner: Option<&str>) -> ApiKeyAuthRecord {
        ApiKeyAuthRecord {
            id: CompactString::const_new("key-1"),
            owner_id: owner.map(CompactString::from),
            ..Default::default()
        }
    }

    #[test]
    fn unbound_key_is_rejected() {
        assert!(identity(Some(&key(None))).is_err());
        assert!(identity(None).is_err());
    }

    #[test]
    fn bound_key_provides_stable_identity() {
        let k = key(Some("user-1"));
        assert_eq!(identity(Some(&k)).unwrap(), ("user-1", "key-1"));
    }
}
