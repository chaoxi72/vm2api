use super::lua::{acquire_slot_script, check_and_incr_rpm_script};
use super::{
    GatewayAuthStore,
    slot_lease::{self, SlotLease},
};
use crate::cache::GatewayCache;
use crate::error::StoreError;
use crate::models::{ConcurrencyPermit, RpmChargeBackend, RpmCheckResult, RpmReservation};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CONC_SLOT_PREFIX: &str = "conc:slot:";
const CONC_ACTIVE_INDEX_KEY: &str = "conc:active:scopes";
const RPM_KEY_PREFIX: &str = "rpm:";
const TPM_KEY_PREFIX: &str = "tpm:";
const WIN_SEC: u64 = 60;
const MAX_LOCAL_RPM_ENTRIES: usize = 16_384;
// Same bounds as the gateway's wait in `acquire_key_and_user_conc_or_429`.
const LOCAL_SLOT_WAIT: Duration = Duration::from_millis(3_000);
const LOCAL_SLOT_POLL: Duration = Duration::from_millis(25);

// Keep the first release independent of the retry budget, even during recovery.
static SLOT_RELEASE_RETRIES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(512);

pub(super) async fn release_redis_slot<F: Future<Output = redis::RedisResult<i32>>>(
    cache: &GatewayCache,
    release: impl Fn() -> F,
) {
    if cache.state_redis_op(release()).await == Some(1) {
        return;
    }
    let Ok(_permit) = SLOT_RELEASE_RETRIES.try_acquire() else {
        tracing::warn!("Redis slot release retry limit reached; falling back to slot TTL");
        return;
    };
    // Only replay token-scoped removals. Counting every retry as a new failure
    // would keep extending the shared Redis circuit breaker's cooldown.
    let retry = async {
        for delay_ms in [100, 300, 1_000, 2_000, 4_000, 6_000] {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if let Ok(Ok(1)) = tokio::time::timeout(cache.command_timeout(), release()).await {
                cache.record_state_l2_success();
                return true;
            }
        }
        false
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(15), retry).await,
        Ok(true)
    ) {
        tracing::warn!("Redis slot release unconfirmed; falling back to slot TTL");
    }
}

pub(super) struct ScopeSlotGuard(Option<Box<dyn FnOnce() + Send>>);

impl ScopeSlotGuard {
    fn new(cb: Box<dyn FnOnce() + Send>) -> Self {
        Self(Some(cb))
    }

    fn take(mut self) -> Option<Box<dyn FnOnce() + Send>> {
        self.0.take()
    }
}

impl Drop for ScopeSlotGuard {
    fn drop(&mut self) {
        if let Some(cb) = self.0.take() {
            cb();
        }
    }
}

impl GatewayAuthStore {
    pub fn active_local_concurrency(&self, key_id: &str) -> usize {
        self.count_local_scope_slots(&format!("key:{key_id}"))
            .max(self.count_local_scope_slots(key_id))
    }

    fn count_local_scope_slots(&self, scope: &str) -> usize {
        let now = Instant::now();
        if let Some(mut entry) = self.local_slots.get_mut(scope) {
            entry.retain(|_, exp| *exp > now);
            entry.len()
        } else {
            0
        }
    }

    async fn count_scope_slots(&self, scope: &str) -> usize {
        if let Some(mut conn) = self.cache.state_redis_connection() {
            let slot_key = self
                .cache
                .redis_key(&format!("{}{}", CONC_SLOT_PREFIX, scope));
            let res: Option<i64> = self
                .cache
                .state_redis_op(
                    redis::cmd("EVAL")
                        .arg(slot_lease::COUNT)
                        .arg(2)
                        .arg(&slot_key)
                        .arg(self.cache.redis_key(CONC_ACTIVE_INDEX_KEY))
                        .arg(self.slot_ttl_sec)
                        .arg(scope)
                        .query_async(&mut conn),
                )
                .await;
            if let Some(c) = res {
                return c.max(0) as usize;
            }
        }
        self.count_local_scope_slots(scope)
    }

    async fn acquire_scope_slot(
        &self,
        scope: &str,
        token: &str,
        max: u32,
    ) -> Result<Box<dyn FnOnce() + Send>, ()> {
        if let Some(mut conn) = self.cache.state_redis_connection() {
            let slot_key = self
                .cache
                .redis_key(&format!("{}{}", CONC_SLOT_PREFIX, scope));
            let active_key = self.cache.redis_key(CONC_ACTIVE_INDEX_KEY);
            let script = acquire_slot_script();
            let mut pending_guard = SlotLease::pending(
                &self.cache,
                conn.clone(),
                token,
                [scope.to_owned()],
                tokio::runtime::Handle::try_current().map_err(|_| ())?,
            );
            let res: Option<i32> = self
                .cache
                .state_redis_op(async {
                    script
                        .key(&slot_key)
                        .key(&active_key)
                        .arg(self.slot_ttl_sec.to_string())
                        .arg(max.to_string())
                        .arg(token)
                        .arg(scope)
                        .invoke_async(&mut conn)
                        .await
                })
                .await;
            match res {
                Some(1) => {
                    pending_guard.activate(self.slot_ttl_sec);
                    return Ok(Box::new(move || drop(pending_guard)));
                }
                Some(_) => {
                    pending_guard.disarm();
                    return Err(());
                }
                None => {
                    // `pending_guard` stays armed on drop in case Redis committed before timeout/circuit trip.
                    // Fail-open to local concurrency tracker if Redis timed out / tripped circuit.
                }
            }
        }

        self.acquire_local_scope_slot(scope, token, max)
    }

    /// Hold every scope locally under the caller's token, or none of them.
    /// Redis is never asked, so this cannot put another token there. A full
    /// scope gets the same bounded wait as ordinary admission, then its index.
    pub(super) async fn acquire_local_scopes(
        &self,
        scopes: &[String],
        limits: [u32; 2],
        token: &str,
    ) -> Result<Vec<ScopeSlotGuard>, usize> {
        let deadline = tokio::time::Instant::now() + LOCAL_SLOT_WAIT;
        loop {
            match self.try_local_scopes(scopes, limits, token) {
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(LOCAL_SLOT_POLL).await;
                }
                result => return result,
            }
        }
    }

    pub(super) fn try_local_scopes(
        &self,
        scopes: &[String],
        limits: [u32; 2],
        token: &str,
    ) -> Result<Vec<ScopeSlotGuard>, usize> {
        let mut held = Vec::with_capacity(scopes.len());
        for (i, (scope, max)) in scopes.iter().zip(limits).enumerate() {
            // An early return drops the scopes already held.
            let release = self
                .acquire_local_scope_slot(scope, token, max)
                .map_err(|()| i)?;
            held.push(ScopeSlotGuard::new(release));
        }
        Ok(held)
    }

    fn acquire_local_scope_slot(
        &self,
        scope: &str,
        token: &str,
        max: u32,
    ) -> Result<Box<dyn FnOnce() + Send>, ()> {
        let now = Instant::now();
        let expires = now + Duration::from_secs(self.slot_ttl_sec);
        let mut entry = self.local_slots.entry(scope.to_string()).or_default();
        entry.retain(|_, exp| *exp > now);
        if entry.len() >= max as usize {
            return Err(());
        }
        entry.insert(token.to_string(), expires);
        drop(entry);

        let slots = Arc::clone(&self.local_slots);
        let drop_scope = scope.to_string();
        let drop_token = token.to_string();
        let ttl = self.slot_ttl_sec;
        let heartbeat = tokio::runtime::Handle::try_current().ok().map(|rt| {
            let slots = slots.clone();
            let scope = drop_scope.clone();
            let token = drop_token.clone();
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(ttl / 3)).await;
                    let Some(mut map) = slots.get_mut(&scope) else {
                        return;
                    };
                    let Some(expiry) = map.get_mut(&token) else {
                        return;
                    };
                    let now = Instant::now();
                    if *expiry <= now {
                        return;
                    }
                    *expiry = now + Duration::from_secs(ttl);
                }
            })
        });
        let on_drop: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Some(task) = heartbeat {
                task.abort();
            }
            let mut remove_scope = false;
            if let Some(mut map) = slots.get_mut(&drop_scope) {
                map.remove(&drop_token);
                if map.is_empty() {
                    remove_scope = true;
                }
            }
            if remove_scope {
                slots.remove_if(&drop_scope, |_, m| m.is_empty());
            }
        });
        Ok(on_drop)
    }

    #[allow(clippy::type_complexity)]
    pub(super) async fn acquire_key_and_user_concurrency_inner(
        &self,
        key_id: &str,
        key_max: u32,
        user_id: Option<&str>,
        user_max: u32,
        #[cfg(test)] pause_before_user: Option<(&tokio::sync::Notify, &tokio::sync::Notify)>,
    ) -> Result<ConcurrencyPermit, StoreError> {
        // PIDs and per-process counters can coincide on separate gateways.
        let token = uuid::Uuid::new_v4().simple().to_string();

        let key_guard = if key_max > 0 {
            let scope = format!("key:{key_id}");
            match self.acquire_scope_slot(&scope, &token, key_max).await {
                Ok(cb) => Some(ScopeSlotGuard::new(cb)),
                Err(()) => {
                    return Err(StoreError::ConcurrencyLimitExceeded {
                        key_id: key_id.to_string(),
                        max: key_max,
                    });
                }
            }
        } else {
            None
        };

        #[cfg(test)]
        if let Some((entered, gate)) = pause_before_user {
            entered.notify_waiters();
            gate.notified().await;
        }

        let user_guard = if user_max > 0 {
            if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
                let scope = format!("user:{uid}");
                match self.acquire_scope_slot(&scope, &token, user_max).await {
                    Ok(cb) => Some(ScopeSlotGuard::new(cb)),
                    Err(()) => {
                        drop(key_guard);
                        return Err(StoreError::UserConcurrencyLimitExceeded {
                            user_id: uid.to_string(),
                            max: user_max,
                        });
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let on_drop: Option<Box<dyn FnOnce() + Send>> = match (
            key_guard.and_then(ScopeSlotGuard::take),
            user_guard.and_then(ScopeSlotGuard::take),
        ) {
            (None, None) => None,
            (Some(k), None) => Some(k),
            (None, Some(u)) => Some(u),
            (Some(k), Some(u)) => Some(Box::new(move || {
                k();
                u();
            })),
        };
        Ok(ConcurrencyPermit::new(key_id, token, on_drop))
    }

    fn prune_local_rpm(&self, now_ms: u64) {
        if self.local_rpm.len() < MAX_LOCAL_RPM_ENTRIES {
            return;
        }
        self.local_rpm.retain(|_, (_, exp)| *exp > now_ms);
    }

    async fn rollback_redis_rpm_bucket(&self, key_id: &str, bucket: u64) -> bool {
        let Some(mut conn) = self.cache.state_redis_connection() else {
            return false;
        };
        let rkey = self
            .cache
            .redis_key(&format!("{RPM_KEY_PREFIX}key:{key_id}:{bucket}"));
        let rolled: Option<i64> = self
            .cache
            .state_redis_op(async {
                redis::Script::new(
                    "local v = tonumber(redis.call('GET', KEYS[1]) or '0') or 0; \
                     if v > 0 then return redis.call('DECR', KEYS[1]) end; \
                     return 0",
                )
                .key(&rkey)
                .invoke_async(&mut conn)
                .await
            })
            .await;
        rolled.is_some()
    }

    pub(super) fn rollback_local_rpm_bucket(&self, key_id: &str, bucket: u64) {
        let local_key = format!("key:{key_id}:{bucket}");
        if let Some(mut entry) = self.local_rpm.get_mut(&local_key) {
            entry.0 = entry.0.saturating_sub(1);
        }
    }

    fn rpm_key(&self, key_id: &str, bucket: u64) -> String {
        self.cache
            .redis_key(&format!("{RPM_KEY_PREFIX}key:{key_id}:{bucket}"))
    }

    fn tpm_key(&self, key_id: &str, bucket: u64) -> String {
        self.cache
            .redis_key(&format!("{TPM_KEY_PREFIX}key:{key_id}:{bucket}"))
    }

    /// Atomically reserve an estimated token amount in a fixed one-minute
    /// bucket. The reservation happens before dispatch, so a busy queue cannot
    /// consume the upstream account's TPM budget while waiting.
    pub(super) async fn check_and_incr_tpm_impl(
        &self,
        key_id: &str,
        limit: u64,
        tokens: u64,
        now_ms: u64,
    ) -> Result<crate::models::TpmCheckResult, StoreError> {
        if limit == 0 || key_id.is_empty() || tokens == 0 {
            return Ok(crate::models::TpmCheckResult::allowed_unlimited(now_ms));
        }
        if let Some(mut conn) = self.cache.state_redis_connection() {
            let mut bucket = now_ms / 1_000 / WIN_SEC;
            const SCRIPT: &str = r#"
local now = tonumber(redis.call('TIME')[1])
local current_bucket = math.floor(now / 60)
local expected = tonumber(ARGV[1])
if current_bucket ~= expected and current_bucket ~= expected + 1 then
  return {-1, 0, current_bucket}
end
local key = KEYS[1]
if current_bucket ~= expected then key = KEYS[2] end
local current = tonumber(redis.call('GET', key) or '0') or 0
local next = current + tonumber(ARGV[2])
if next > tonumber(ARGV[3]) then return {0, next, current_bucket} end
redis.call('INCRBY', key, tonumber(ARGV[2]))
redis.call('EXPIRE', key, 120)
return {1, next, current_bucket}
"#;
            for attempt in 0..3 {
                let res: Option<(i32, i64, u64)> = self
                    .cache
                    .state_redis_op(async {
                        redis::cmd("EVAL")
                            .arg(SCRIPT)
                            .arg(2)
                            .arg(self.tpm_key(key_id, bucket))
                            .arg(self.tpm_key(key_id, bucket + 1))
                            .arg(bucket)
                            .arg(tokens)
                            .arg(limit)
                            .query_async(&mut conn)
                            .await
                    })
                    .await;
                let Some((status, raw_current, server_bucket)) = res else {
                    break;
                };
                if status == -1 && attempt < 2 {
                    bucket = server_bucket;
                    continue;
                }
                if !matches!(status, 0 | 1) || !(bucket..=bucket + 1).contains(&server_bucket) {
                    return Err(StoreError::Redis(
                        "TPM window could not be confirmed".into(),
                    ));
                }
                let reset_sec = (server_bucket + 1) * WIN_SEC;
                let current = raw_current.max(0) as u64;
                let allowed = status == 1;
                return Ok(crate::models::TpmCheckResult {
                    allowed,
                    current,
                    limit,
                    // The script intentionally returns the server minute bucket
                    // rather than a second-resolution timestamp. A one-minute
                    // retry is safe and avoids trusting a skewed local clock.
                    retry_after_sec: if allowed { 0 } else { WIN_SEC },
                    reset_at_ms: reset_sec * 1_000,
                });
            }
        }

        // Redis fallback is process-local and uses the same fixed window. The
        // map is shared by all cloned auth handles in this process.
        let now_sec = now_ms / 1_000;
        let bucket = now_sec / WIN_SEC;
        let reset_sec = (bucket + 1) * WIN_SEC;
        self.prune_local_rpm(now_ms);
        let local_key = format!("tpm:key:{key_id}:{bucket}");
        let expires_at_ms = (reset_sec + WIN_SEC) * 1_000;
        let mut entry = self
            .local_rpm
            .entry(local_key)
            .or_insert((0, expires_at_ms));
        if entry.1 <= now_ms {
            *entry = (0, expires_at_ms);
        }
        let current = entry.0 as u64;
        let next = current.saturating_add(tokens);
        if next > limit {
            return Ok(crate::models::TpmCheckResult {
                allowed: false,
                current: next,
                limit,
                retry_after_sec: reset_sec.saturating_sub(now_sec).max(1),
                reset_at_ms: reset_sec * 1_000,
            });
        }
        entry.0 = next.min(u32::MAX as u64) as u32;
        Ok(crate::models::TpmCheckResult {
            allowed: true,
            current: next,
            limit,
            retry_after_sec: 0,
            reset_at_ms: reset_sec * 1_000,
        })
    }

    /// Adjust a key's TPM bucket by a signed `delta` (`< 0` refunds unused estimate,
    /// `> 0` charges actual overage), clamped at zero.
    pub(super) async fn adjust_tpm_impl(&self, key_id: &str, reset_at_ms: u64, delta: i64) {
        if key_id.is_empty() || delta == 0 || reset_at_ms < WIN_SEC * 1_000 {
            return;
        }
        let bucket = (reset_at_ms / 1_000 / WIN_SEC).saturating_sub(1);
        if let Some(mut conn) = self.cache.state_redis_connection() {
            const SCRIPT: &str = r#"
local key = KEYS[1]
local delta = tonumber(ARGV[1])
local raw = redis.call('GET', key)
if not raw and delta <= 0 then return 0 end
local cur = tonumber(raw or '0') or 0
local next = cur + delta
if next < 0 then next = 0 end
if next == 0 then
  redis.call('DEL', key)
else
  redis.call('SET', key, tostring(next), 'EX', 120)
end
return next
"#;
            let adjusted: Option<i64> = self
                .cache
                .state_redis_op(async {
                    redis::cmd("EVAL")
                        .arg(SCRIPT)
                        .arg(1)
                        .arg(self.tpm_key(key_id, bucket))
                        .arg(delta)
                        .query_async(&mut conn)
                        .await
                })
                .await;
            if adjusted.is_some() {
                return;
            }
        }
        let local_key = format!("tpm:key:{key_id}:{bucket}");
        if delta < 0 {
            let refund = delta.unsigned_abs().min(u32::MAX as u64) as u32;
            if let Some(mut entry) = self.local_rpm.get_mut(&local_key) {
                entry.0 = entry.0.saturating_sub(refund);
            }
        } else {
            let extra = (delta as u64).min(u32::MAX as u64) as u32;
            let expires_at_ms = reset_at_ms.saturating_add(WIN_SEC * 1_000);
            let mut entry = self
                .local_rpm
                .entry(local_key)
                .or_insert((0, expires_at_ms));
            entry.0 = entry.0.saturating_add(extra);
        }
    }

    pub(super) fn register_tpm_reservation_impl(
        &self,
        request_id: &str,
        key_id: &str,
        reserved_tokens: u64,
        reset_at_ms: u64,
    ) {
        if request_id.is_empty() || key_id.is_empty() || reserved_tokens == 0 {
            return;
        }
        if self.tpm_reservations.len() >= MAX_LOCAL_RPM_ENTRIES {
            let cutoff = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            self.tpm_reservations
                .retain(|_, (_, _, reset)| *reset + WIN_SEC * 1_000 > cutoff);
        }
        self.tpm_reservations.insert(
            request_id.to_owned(),
            (key_id.to_owned(), reserved_tokens, reset_at_ms),
        );
    }

    pub(super) async fn reconcile_tpm_reservation_impl(
        &self,
        request_id: &str,
        actual_tokens: u64,
    ) {
        if request_id.is_empty() {
            return;
        }
        let Some((_, (key_id, reserved, reset_at_ms))) = self.tpm_reservations.remove(request_id)
        else {
            return;
        };
        let delta = (actual_tokens as i128)
            .saturating_sub(reserved as i128)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        if delta != 0 {
            self.adjust_tpm_impl(&key_id, reset_at_ms, delta).await;
        }
    }

    // Reads stay read-only. Pipeline the likely GET with TIME, and discard
    // the speculative value if the server is in a different window.
    async fn redis_rpm_count(&self, key_id: &str, now_ms: u64) -> Option<(u64, u32)> {
        let mut conn = self.cache.state_redis_connection()?;
        let guess = now_ms / 1_000 / WIN_SEC;
        let ((now, _), raw): ((u64, u64), Option<String>) = self
            .cache
            .state_redis_op(async {
                redis::pipe()
                    .cmd("TIME")
                    .cmd("GET")
                    .arg(self.rpm_key(key_id, guess))
                    .query_async(&mut conn)
                    .await
            })
            .await?;
        let raw = if now / WIN_SEC == guess {
            raw
        } else {
            self.cache
                .state_redis_op(async {
                    redis::cmd("GET")
                        .arg(self.rpm_key(key_id, now / WIN_SEC))
                        .query_async(&mut conn)
                        .await
                })
                .await?
        };
        let count = raw.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0) as u32;
        Some((now, count))
    }

    pub(super) async fn check_and_incr_rpm_impl(
        &self,
        key_id: &str,
        limit: u32,
        now_ms: u64,
    ) -> Result<RpmCheckResult, StoreError> {
        if limit == 0 || key_id.is_empty() {
            return Ok(RpmCheckResult::allowed_unlimited(now_ms));
        }
        if let Some(mut conn) = self.cache.state_redis_connection() {
            let mut bucket = now_ms / 1_000 / WIN_SEC;
            // One correction for clock skew and one for a rollover between
            // replies. Only an explicit no-write response permits another try.
            for attempt in 0..3 {
                let res: Option<(i32, i64, u64)> = self
                    .cache
                    .state_redis_op(async {
                        check_and_incr_rpm_script()
                            .key(self.rpm_key(key_id, bucket))
                            .arg(limit)
                            .arg(WIN_SEC * 2)
                            .arg(bucket)
                            .arg(WIN_SEC)
                            .invoke_async(&mut conn)
                            .await
                    })
                    .await;
                let Some((status, raw_count, now_sec)) = res else {
                    break;
                };
                if status == -1 && attempt < 2 {
                    bucket = now_sec / WIN_SEC;
                    continue;
                }
                if !matches!(status, 0 | 1) || bucket != now_sec / WIN_SEC {
                    return Err(StoreError::Redis(
                        "RPM window could not be confirmed".into(),
                    ));
                }
                let reset_sec = (bucket + 1) * WIN_SEC;
                let reset_at_ms = reset_sec * 1_000;
                let count = raw_count.max(0) as u32;
                let allowed = status == 1;
                return Ok(RpmCheckResult {
                    allowed,
                    current: if allowed { count } else { limit.max(count) },
                    limit,
                    retry_after_sec: if allowed {
                        0
                    } else {
                        reset_sec.saturating_sub(now_sec).max(1)
                    },
                    reset_at_ms,
                    reservation: allowed.then_some(RpmReservation {
                        backend: RpmChargeBackend::Redis,
                        bucket,
                        reset_at_ms,
                    }),
                });
            }
        }

        Ok(self.check_and_incr_local_rpm(key_id, limit, now_ms))
    }

    pub(super) fn check_and_incr_local_rpm(
        &self,
        key_id: &str,
        limit: u32,
        now_ms: u64,
    ) -> RpmCheckResult {
        // Local fixed-window bucket fallback matching `ConcurrencyCache.checkAndIncrRpm`.
        let now_sec = now_ms / 1_000;
        let bucket = now_sec / WIN_SEC;
        let reset_sec = (bucket + 1) * WIN_SEC;
        let retry_after_sec = reset_sec.saturating_sub(now_sec).max(1);
        let local_key = format!("key:{key_id}:{bucket}");
        self.prune_local_rpm(now_ms);
        let expires_at_ms = (reset_sec + WIN_SEC) * 1_000;
        let mut entry = self
            .local_rpm
            .entry(local_key)
            .or_insert((0, expires_at_ms));
        if entry.1 <= now_ms {
            *entry = (0, expires_at_ms);
        }
        if entry.0 >= limit {
            return RpmCheckResult {
                allowed: false,
                current: entry.0,
                limit,
                retry_after_sec,
                reset_at_ms: reset_sec * 1_000,
                reservation: None,
            };
        }
        entry.0 += 1;
        RpmCheckResult {
            allowed: true,
            current: entry.0,
            limit,
            retry_after_sec: 0,
            reset_at_ms: reset_sec * 1_000,
            reservation: Some(RpmReservation {
                backend: RpmChargeBackend::Local,
                bucket,
                reset_at_ms: reset_sec * 1_000,
            }),
        }
    }

    pub(super) async fn peek_rpm_count_impl(&self, key_id: &str, now_ms: u64) -> u32 {
        if key_id.is_empty() {
            return 0;
        }
        if let Some((_, count)) = self.redis_rpm_count(key_id, now_ms).await {
            return count;
        }
        let bucket = (now_ms / 1_000) / WIN_SEC;
        let local_key = format!("key:{key_id}:{bucket}");
        self.local_rpm
            .get(&local_key)
            .filter(|e| e.1 > now_ms)
            .map(|e| e.0)
            .unwrap_or(0)
    }

    pub(super) async fn check_rpm_peek_impl(
        &self,
        key_id: &str,
        limit: u32,
        now_ms: u64,
    ) -> Result<RpmCheckResult, StoreError> {
        if limit == 0 || key_id.is_empty() {
            return Ok(RpmCheckResult::allowed_unlimited(now_ms));
        }
        if let Some((now_sec, count)) = self.redis_rpm_count(key_id, now_ms).await {
            let reset_sec = (now_sec / WIN_SEC + 1) * WIN_SEC;
            return Ok(RpmCheckResult {
                allowed: count < limit,
                current: count,
                limit,
                retry_after_sec: if count < limit {
                    0
                } else {
                    reset_sec.saturating_sub(now_sec).max(1)
                },
                reset_at_ms: reset_sec * 1_000,
                reservation: None,
            });
        }

        let now_sec = now_ms / 1_000;
        let bucket = now_sec / WIN_SEC;
        let reset_sec = (bucket + 1) * WIN_SEC;
        let retry_after_sec = reset_sec.saturating_sub(now_sec).max(1);
        let local_key = format!("key:{key_id}:{bucket}");
        let count = self
            .local_rpm
            .get(&local_key)
            .filter(|e| e.1 > now_ms)
            .map(|e| e.0)
            .unwrap_or(0);
        if count >= limit {
            return Ok(RpmCheckResult {
                allowed: false,
                current: count,
                limit,
                retry_after_sec,
                reset_at_ms: reset_sec * 1_000,
                reservation: None,
            });
        }
        Ok(RpmCheckResult {
            allowed: true,
            current: count,
            limit,
            retry_after_sec: 0,
            reset_at_ms: reset_sec * 1_000,
            reservation: None,
        })
    }

    pub(super) async fn rollback_rpm_impl(&self, key_id: &str, reset_at_ms: u64) {
        if key_id.is_empty() || reset_at_ms < WIN_SEC * 1_000 {
            return;
        }
        let bucket = (reset_at_ms / 1_000 / WIN_SEC).saturating_sub(1);
        if self.rollback_redis_rpm_bucket(key_id, bucket).await {
            return;
        }
        self.rollback_local_rpm_bucket(key_id, bucket);
    }

    pub(super) async fn rollback_rpm_reservation_impl(
        &self,
        key_id: &str,
        reservation: RpmReservation,
    ) {
        if key_id.is_empty() {
            return;
        }
        match reservation.backend {
            RpmChargeBackend::Redis => {
                let _ = self
                    .rollback_redis_rpm_bucket(key_id, reservation.bucket)
                    .await;
            }
            RpmChargeBackend::Local => {
                self.rollback_local_rpm_bucket(key_id, reservation.bucket);
            }
            RpmChargeBackend::None => {}
        }
    }

    pub(super) async fn active_concurrency_counts_impl(
        &self,
        key_id: &str,
        user_id: Option<&str>,
    ) -> (usize, usize) {
        let key_cnt = self.count_scope_slots(&format!("key:{key_id}")).await;
        let user_cnt = match user_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(uid) => self.count_scope_slots(&format!("user:{uid}")).await,
            None => 0,
        };
        (key_cnt, user_cnt)
    }
}

#[cfg(test)]
mod tpm_reconciliation_tests {
    use super::*;
    use crate::auth::AuthStoreConfig;
    use crate::cache::{GatewayCache, GatewayCacheConfig};
    use crate::db::{StoreDatabase, build_pg_pool};
    use crate::traits::AuthStore;

    fn local_store() -> Arc<GatewayAuthStore> {
        let pool = build_pg_pool("postgres://127.0.0.1:5432/unused", 1).unwrap();
        let db = StoreDatabase::Postgres(pool);
        let cache = Arc::new(GatewayCache::new(GatewayCacheConfig::default()));
        GatewayAuthStore::new(db, cache, AuthStoreConfig::default())
    }

    #[tokio::test]
    async fn two_phase_tpm_reconciles_overestimate_and_refunds_precommit_failure() {
        let store = local_store();
        let now_ms = 1_700_000_000_000u64;
        let limit = 10_000u64;

        // Reserve 8_500 tokens at ingress.
        let r1 = store
            .check_and_incr_tpm("key-1", limit, 8_500, now_ms)
            .await
            .unwrap();
        assert!(r1.allowed);
        assert_eq!(r1.current, 8_500);
        store.register_tpm_reservation("req-1", "key-1", 8_500, r1.reset_at_ms);

        // Second request needing 3_000 tokens is blocked while 8_500 is reserved.
        let blocked = store
            .check_and_incr_tpm("key-1", limit, 3_000, now_ms)
            .await
            .unwrap();
        assert!(!blocked.allowed);

        // Actual upstream usage was only 500 tokens -> 8_000 refunded.
        store.reconcile_tpm_reservation("req-1", 500).await;
        // Calling reconcile a second time is strictly a no-op.
        store.reconcile_tpm_reservation("req-1", 0).await;

        let r2 = store
            .check_and_incr_tpm("key-1", limit, 3_000, now_ms)
            .await
            .unwrap();
        assert!(r2.allowed);
        assert_eq!(r2.current, 3_500);
        store.register_tpm_reservation("req-2", "key-1", 3_000, r2.reset_at_ms);

        // Pre-commit failure refunds full 3_000 reservation back to 500.
        store.reconcile_tpm_reservation("req-2", 0).await;
        let r3 = store
            .check_and_incr_tpm("key-1", limit, 9_500, now_ms)
            .await
            .unwrap();
        assert!(r3.allowed);
        assert_eq!(r3.current, 10_000);
    }
}
