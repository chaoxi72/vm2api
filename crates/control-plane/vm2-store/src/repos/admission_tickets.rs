//! Durable asynchronous admission tickets.
//!
//! The scheduler decides fairness and account selection.  This repository only owns the durable
//! state machine used by the front door, so a queued turn survives a process restart and clients
//! can poll or subscribe to one stable ticket id.  Every mutating transition is conditional on
//! the current state and owner, which makes retries idempotent and prevents a stale client from
//! claiming another user's turn.

use crate::Store;
use crate::error::{Result, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::Row;

pub const PENDING: &str = "pending";
pub const ADMITTED: &str = "admitted";
pub const CLAIMED: &str = "claimed";
pub const CANCELLED: &str = "cancelled";
pub const EXPIRED: &str = "expired";

/// A durable queue item returned to the gateway and the client-facing status endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdmissionTicket {
    pub id: String,
    pub user_id: String,
    pub api_key_id: String,
    pub task_id: String,
    pub session_id: Option<String>,
    pub pool_id: Option<String>,
    pub account_id: Option<String>,
    pub state: String,
    pub priority: i32,
    pub estimated_tokens: i64,
    pub payload: Option<Value>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub expires_at_ms: i64,
    pub admitted_at_ms: Option<i64>,
    pub claimed_at_ms: Option<i64>,
    pub cancelled_at_ms: Option<i64>,
    pub lease_owner: Option<String>,
    pub lease_expires_at_ms: Option<i64>,
    pub last_error: Option<String>,
    /// One-based position among pending tickets in the same pool, when requested by `status`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}

/// Input to [`AdmissionTicketsRepo::create`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CreateAdmissionTicket {
    pub user_id: String,
    pub api_key_id: String,
    pub task_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub pool_id: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub estimated_tokens: i64,
    #[serde(default)]
    pub payload: Option<Value>,
    /// Absolute expiry in milliseconds.  The caller chooses the policy, but it must be in the
    /// future and no further than the configured long-wait horizon.
    pub expires_at_ms: i64,
}

fn text(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.is_empty())
}

fn payload(v: Option<String>) -> Option<Value> {
    v.and_then(|s| serde_json::from_str(&s).ok())
}

fn from_row(row: &Row, position: Option<i64>) -> AdmissionTicket {
    AdmissionTicket {
        id: row.get("id"),
        user_id: row.get("user_id"),
        api_key_id: row.get("api_key_id"),
        task_id: row.get("task_id"),
        session_id: text(row.get("session_id")),
        pool_id: text(row.get("pool_id")),
        account_id: text(row.get("account_id")),
        state: row.get("state"),
        priority: row.get("priority"),
        estimated_tokens: row.get("estimated_tokens"),
        payload: payload(row.get("payload_json")),
        created_at_ms: row.get("created_at_ms"),
        updated_at_ms: row.get("updated_at_ms"),
        expires_at_ms: row.get("expires_at_ms"),
        admitted_at_ms: row.get("admitted_at_ms"),
        claimed_at_ms: row.get("claimed_at_ms"),
        cancelled_at_ms: row.get("cancelled_at_ms"),
        lease_owner: text(row.get("lease_owner")),
        lease_expires_at_ms: row.get("lease_expires_at_ms"),
        last_error: text(row.get("last_error")),
        position,
    }
}

fn require_text(field: &'static str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(StoreError::rejected(
            "admission_invalid",
            format!("{field} is required"),
        ));
    }
    Ok(())
}

/// PostgreSQL-backed durable ticket repository.
#[derive(Clone)]
pub struct AdmissionTicketsRepo {
    store: Store,
}

impl AdmissionTicketsRepo {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }

    /// Insert a pending ticket.  UUID generation is deliberately done in Rust so this works on
    /// installations that do not enable a PostgreSQL UUID extension.
    pub async fn create(&self, input: &CreateAdmissionTicket) -> Result<AdmissionTicket> {
        require_text("user_id", &input.user_id)?;
        require_text("api_key_id", &input.api_key_id)?;
        require_text("task_id", &input.task_id)?;
        if input.estimated_tokens < 0 {
            return Err(StoreError::rejected(
                "admission_invalid",
                "estimated_tokens must be non-negative",
            ));
        }
        let now = self.store.now_ms();
        if input.expires_at_ms <= now {
            return Err(StoreError::rejected(
                "admission_expired",
                "expires_at_ms must be in the future",
            ));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let payload_json = input.payload.as_ref().map(Value::to_string);
        let c = self.store.db().write().await?;
        let row = c
            .query_one(
                "INSERT INTO admission_tickets
                 (id, user_id, api_key_id, task_id, session_id, pool_id, state, priority,
                  estimated_tokens, payload_json, created_at_ms, updated_at_ms, expires_at_ms)
                 VALUES ($1,$2,$3,$4,$5,$6,'pending',$7,$8,$9,$10,$10,$11)
                 RETURNING *",
                &[
                    &id,
                    &input.user_id,
                    &input.api_key_id,
                    &input.task_id,
                    &input.session_id,
                    &input.pool_id,
                    &input.priority,
                    &input.estimated_tokens,
                    &payload_json,
                    &now,
                    &input.expires_at_ms,
                ],
            )
            .await?;
        Ok(from_row(&row, Some(self.position_for_row(&c, &row).await?)))
    }

    /// Return one ticket and its current queue position.  Position is `None` once a ticket has
    /// left `pending`, which keeps the response stable while it is being admitted or claimed.
    pub async fn get(&self, id: &str) -> Result<Option<AdmissionTicket>> {
        let c = self.store.db().hot().await?;
        let row = c
            .query_opt(
                "SELECT t.*, CASE WHEN t.state='pending' THEN
                   (SELECT COUNT(*) + 1 FROM admission_tickets q
                    WHERE q.state='pending' AND q.pool_id IS NOT DISTINCT FROM t.pool_id
                      AND (q.priority > t.priority OR
                           (q.priority = t.priority AND (q.created_at_ms,t.id) < (t.created_at_ms,t.id))))
                 END AS queue_position
                 FROM admission_tickets t WHERE t.id=$1",
                &[&id],
            )
            .await?;
        Ok(row.map(|r| {
            let pos = r.get::<_, Option<i64>>("queue_position");
            from_row(&r, pos)
        }))
    }

    /// Number of pending tickets.  `pool_id = None` counts all pools.
    pub async fn queue_depth(&self, pool_id: Option<&str>) -> Result<i64> {
        let c = self.store.db().hot().await?;
        let row = c
            .query_one(
                "SELECT COUNT(*)::bigint AS depth FROM admission_tickets
                 WHERE state='pending' AND ($1::text IS NULL OR pool_id=$1)",
                &[&pool_id],
            )
            .await?;
        Ok(row.get("depth"))
    }

    /// Load pending tickets after a scheduler restart.  The fairness layer can feed these rows
    /// into its per-user round-robin queues, preserving the durable creation order while still
    /// applying its own user-level policy before calling [`Self::admit`].
    pub async fn list_pending(
        &self,
        pool_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AdmissionTicket>> {
        let limit = limit.clamp(1, 10_000);
        let c = self.store.db().heavy().await?;
        let rows = c
            .query(
                "SELECT * FROM admission_tickets
                   WHERE state='pending' AND expires_at_ms>$2
                     AND ($1::text IS NULL OR pool_id=$1)
                   ORDER BY priority DESC, created_at_ms, id LIMIT $3",
                &[&pool_id, &self.store.now_ms(), &limit],
            )
            .await?;
        Ok(rows.iter().map(|r| from_row(r, None)).collect())
    }

    /// Transition a pending ticket to admitted and reserve an account lease.  The state check
    /// makes duplicate scheduler wakeups harmless.
    pub async fn admit(
        &self,
        id: &str,
        account_id: &str,
        lease_owner: &str,
        lease_expires_at_ms: i64,
    ) -> Result<Option<AdmissionTicket>> {
        require_text("account_id", account_id)?;
        require_text("lease_owner", lease_owner)?;
        let now = self.store.now_ms();
        let c = self.store.db().write().await?;
        let row = c
            .query_opt(
                "UPDATE admission_tickets
                    SET state='admitted', account_id=$2, lease_owner=$3,
                        lease_expires_at_ms=$4, admitted_at_ms=$5, updated_at_ms=$5
                  WHERE id=$1 AND state='pending' AND expires_at_ms>$5
                  RETURNING *",
                &[&id, &account_id, &lease_owner, &lease_expires_at_ms, &now],
            )
            .await?;
        Ok(row.map(|r| from_row(&r, None)))
    }

    /// Atomically claim an admitted ticket.  Only the owning user may claim it, and when a lease
    /// owner is provided it must match the scheduler lease that admitted it.
    pub async fn claim(
        &self,
        id: &str,
        user_id: &str,
        lease_owner: Option<&str>,
    ) -> Result<Option<AdmissionTicket>> {
        require_text("user_id", user_id)?;
        let now = self.store.now_ms();
        let c = self.store.db().write().await?;
        let row = c
            .query_opt(
                "UPDATE admission_tickets
                    SET state='claimed', claimed_at_ms=$4, updated_at_ms=$4
                  WHERE id=$1 AND user_id=$2 AND state='admitted'
                    AND expires_at_ms>$4
                    AND (lease_expires_at_ms IS NULL OR lease_expires_at_ms>$4)
                    AND ($3::text IS NULL OR lease_owner=$3)
                  RETURNING *",
                &[&id, &user_id, &lease_owner, &now],
            )
            .await?;
        Ok(row.map(|r| from_row(&r, None)))
    }

    /// Cancel a pending or admitted ticket.  This is owner-scoped so a leaked ticket id is not a
    /// cancellation capability for another user.
    pub async fn cancel(&self, id: &str, user_id: &str) -> Result<Option<AdmissionTicket>> {
        require_text("user_id", user_id)?;
        let now = self.store.now_ms();
        let c = self.store.db().write().await?;
        let row = c
            .query_opt(
                "UPDATE admission_tickets
                    SET state='cancelled', cancelled_at_ms=$3, updated_at_ms=$3
                  WHERE id=$1 AND user_id=$2 AND state IN ('pending','admitted')
                  RETURNING *",
                &[&id, &user_id, &now],
            )
            .await?;
        Ok(row.map(|r| from_row(&r, None)))
    }

    /// Expire old tickets and return the number changed.  This is safe to call from every gateway
    /// instance because the update is a single idempotent statement.
    pub async fn expire(&self, now_ms: i64) -> Result<u64> {
        let c = self.store.db().write().await?;
        Ok(c.execute(
            "UPDATE admission_tickets
                SET state='expired', updated_at_ms=$1, last_error=COALESCE(last_error,'ticket_ttl')
              WHERE state IN ('pending','admitted') AND expires_at_ms<=$1",
            &[&now_ms],
        ).await?)
    }

    /// Return admitted tickets whose scheduler lease was lost to `pending`, allowing a new
    /// scheduler leader to recover them without creating duplicate work.
    pub async fn recover_expired_leases(&self, now_ms: i64) -> Result<u64> {
        let c = self.store.db().write().await?;
        Ok(c.execute(
            "UPDATE admission_tickets
                SET state='pending', account_id=NULL, lease_owner=NULL,
                    lease_expires_at_ms=NULL, updated_at_ms=$1,
                    last_error=COALESCE(last_error,'scheduler_lease_expired')
              WHERE state='admitted' AND expires_at_ms>$1
                AND lease_expires_at_ms IS NOT NULL AND lease_expires_at_ms<=$1",
            &[&now_ms],
        ).await?)
    }

    async fn position_for_row(
        &self,
        c: &deadpool_postgres::Object,
        row: &Row,
    ) -> Result<i64> {
        let pool: Option<String> = row.get("pool_id");
        let priority: i32 = row.get("priority");
        let created: i64 = row.get("created_at_ms");
        let id: String = row.get("id");
        let r = c
            .query_one(
                "SELECT COUNT(*) + 1 AS position FROM admission_tickets q
                 WHERE q.state='pending' AND q.pool_id IS NOT DISTINCT FROM $1
                   AND (q.priority > $2 OR
                        (q.priority = $2 AND (q.created_at_ms,q.id) < ($3,$4)))",
                &[&pool, &priority, &created, &id],
            )
            .await?;
        Ok(r.get("position"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_input_requires_non_empty_identity() {
        assert!(require_text("user_id", "").is_err());
        assert!(require_text("api_key_id", "  ").is_err());
        assert!(require_text("task_id", "task-1").is_ok());
    }

    #[test]
    fn payload_round_trips() {
        let value = serde_json::json!({"model":"gpt-5", "stream":true});
        assert_eq!(payload(Some(value.to_string())), Some(value));
        assert_eq!(payload(Some("broken".into())), None);
    }
}
