//! Optional durable front-door admission for inference requests.
//!
//! The scheduler still owns the in-memory lease and account selection.  This hook mirrors the
//! lifecycle into the PostgreSQL-backed ticket store so a normal Codex turn has an observable
//! `submit -> admit -> claim` boundary without coupling the upstream crate to the control-plane
//! storage implementation.

use async_trait::async_trait;
use compact_str::CompactString;
use scheduler_proto::{LeaseId, SelectedNodeInfo};

use crate::unified::UnifiedRequestContext;

/// Opaque handle returned by the durable admission implementation after submit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmissionTicketHandle {
    pub id: CompactString,
    pub user_id: CompactString,
}

/// Store-backed admission lifecycle used by inference transports.
#[async_trait]
pub trait InferenceAdmission: Send + Sync {
    /// Submit a ticket before scheduler admission. `None` means this request is outside the
    /// durable admission scope, for example an unbound master key or a non-Codex protocol.
    async fn submit(
        &self,
        ctx: &UnifiedRequestContext,
        estimated_tokens: u64,
    ) -> Result<Option<AdmissionTicketHandle>, String>;

    /// Bind the durable ticket to the scheduler's selected node and claim it before the model
    /// request is sent upstream.
    async fn admit_and_claim(
        &self,
        ticket: &AdmissionTicketHandle,
        selected: &SelectedNodeInfo,
        lease_id: &LeaseId,
        lease_ttl_ms: u64,
    ) -> Result<(), String>;

    /// Cancel a ticket that never reached a claimed model request. Implementations may safely
    /// call this after a claimed request because the state transition is conditional.
    async fn cancel(&self, ticket: &AdmissionTicketHandle);
}

/// Conservative token estimate shared by HTTP and WebSocket Codex admission.
pub fn estimate_tokens(body: &[u8]) -> u64 {
    let input = (body.len() as u64).saturating_add(3) / 4;
    let output = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("max_output_tokens")
                .or_else(|| value.get("max_tokens"))
                .and_then(serde_json::Value::as_u64)
        })
        .unwrap_or(0);
    input.saturating_add(output).max(1)
}
