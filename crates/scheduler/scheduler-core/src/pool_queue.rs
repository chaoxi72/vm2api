//! Per-pool atomic pre-admission queue (`PoolAdmissionQueue`) with O(1) direct handoff,
//! `Continuing > Normal` priority FIFO, atomic `queue_max` fast-reject, and RAII cancel/relay.
//!
//! Replaces the global `slot_notify.notify_waiters()` broadcast (O(W*N) thundering herd) with:
//! - Cache-line padded `AtomicU32 depth` & `AtomicU32 waiters_count` (~1ns skip when empty).
//! - Lock-free `queue_max` CAS guard (fast 429 `PoolQueueFull` with zero lock or allocation).
//! - Direct `oneshot::Sender<ReservedSlot>` handoff: each freed slot wakes AT MOST ONE
//!   compatible waiting ticket (after live gate re-check!).
//! - Lock hierarchy: `PoolAdmissionQueue::inner` and `NodeRuntimeState::inner` are NEVER nested.

use compact_str::CompactString;
use dashmap::DashMap;
use parking_lot::Mutex;
use scheduler_proto::{
    AcquireRequest, BackendNodeConfig, LeaseId, MemberRole, NodeKey, NodeType, PoolConfig, PoolId,
    PoolMemberConfig, Provider, ScopedSessionKey,
};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tokio::sync::{Notify, oneshot};

/// Normal tickets waiting >= 5,000ms outrank newer Continuing tickets to prevent starvation.
pub const NORMAL_TICKET_AGING_PROMOTION_MS: u64 = 5_000;
const MAX_COOLDOWN_WAKEUP_HEAP_LEN: usize = 8_192;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum TicketPriority {
    /// Continuing session (own/parent stick, `continuing_node_keys`, or single-node sticky wait).
    Continuing = 0,
    /// Fresh / normal request.
    Normal = 1,
}

/// Pre-lease node slot already atomically reserved on `node_key` by a direct handoff.
/// Owned inside the `oneshot` channel until the waiter claims it into `ActiveLease`
/// (or rolled back & relayed by `AdmissionTicketGuard::drop` if the waiter cancelled).
#[derive(Clone, Debug)]
pub struct ReservedSlot {
    pub lease_id: LeaseId,
    pub node_key: NodeKey,
    pub node_type: NodeType,
    pub node_id: CompactString,
    pub provider: Provider,
    pub effective_weight_tier: u16,
    pub sub_weight: u32,
    pub member_role: MemberRole,
    pub is_ephemeral_probe: bool,
    pub is_probe_one: bool,
    pub stood_in: bool,
    pub preserve_machine_home: bool,
    pub session_key: ScopedSessionKey,
    pub parent_session_key: Option<ScopedSessionKey>,
    pub(crate) ancestors: Option<Arc<crate::lease::SessionAncestor>>,
    pub daily_account_key: Option<CompactString>,
    pub daily_image_account_key: Option<CompactString>,
    /// Shared upstream account key reserved in `AccountConcurrency` for this slot.
    pub account_key: Option<CompactString>,
    pub reserved_at_ms: u64,
}

pub struct AdmissionTicket {
    pub ticket_id: u64,
    pub priority: TicketPriority,
    pub enqueued_at_ms: u64,
    /// Shared atomic claim guard when one request waits jointly across primary + fallback pools.
    pub claimed: Option<Arc<AtomicBool>>,
    pub req: Arc<AcquireRequest>,
    /// Attribution at enqueue. Handoff revalidates the declared parent in `req`.
    pub queued_root: Option<ScopedSessionKey>,
    pub session_key: ScopedSessionKey,
    pub continuing_node: Option<NodeKey>,
    pub own_continuing_node: Option<NodeKey>,
    /// When set (`wait_single_node`), only accepts a handoff from this exact node.
    pub only_node: Option<NodeKey>,
    pub machine_home_key: Option<NodeKey>,
    pub preserve_machine_home: bool,
    pub tx: oneshot::Sender<ReservedSlot>,
}

impl AdmissionTicket {
    #[inline]
    pub fn is_claimed(&self) -> bool {
        self.claimed
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire))
    }

    /// Whether `node` may take this ticket once it has room.
    pub fn accepts(
        &self,
        pool: &PoolConfig,
        member: &PoolMemberConfig,
        node: &BackendNodeConfig,
    ) -> bool {
        self.only_node
            .as_ref()
            .is_none_or(|only| *only == node.node_key)
            && crate::admission::request_matches_static_node(pool, member, node, &self.req)
    }

    #[inline]
    pub fn try_claim(&self) -> bool {
        match self.claimed.as_ref() {
            Some(c) => c
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            None => true,
        }
    }
}

/// Stable user-level fairness identity for Start-Time Fair Queuing (SFQ).
/// Falls back to `api_key_id` when `owner_id` is absent, and returns `None` for anonymous
/// internal/test tickets (which preserve strict FIFO ordering).
#[inline]
fn fair_user_key(ticket: &AdmissionTicket) -> Option<&str> {
    let scope = &ticket.req.api_key_scope;
    scope
        .owner_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let key = scope.api_key_id.as_str().trim();
            (!key.is_empty()).then_some(key)
        })
}

#[derive(Default)]
pub struct QueueInner {
    pub continuing: VecDeque<AdmissionTicket>,
    pub normal: VecDeque<AdmissionTicket>,
    /// Per-user SFQ dispatch round counter: prevents a high-concurrency user from starving
    /// other queued users while staying 100% work-conserving when only one user is waiting.
    user_rounds: HashMap<CompactString, u64>,
    /// Virtual floor round for newly arriving or previously idle users.
    current_round: u64,
}

impl QueueInner {
    pub fn total_len(&self) -> usize {
        self.continuing.len() + self.normal.len()
    }

    pub fn push_back(&mut self, ticket: AdmissionTicket) {
        match ticket.priority {
            TicketPriority::Continuing => self.continuing.push_back(ticket),
            TicketPriority::Normal => self.normal.push_back(ticket),
        }
    }

    pub fn push_front(&mut self, ticket: AdmissionTicket) {
        match ticket.priority {
            TicketPriority::Continuing => self.continuing.push_front(ticket),
            TicketPriority::Normal => self.normal.push_front(ticket),
        }
    }

    /// Requeue a ticket that was popped for inspection but could not acquire a live node slot,
    /// rolling back its fair-queue dispatch credit so the caller is not penalized.
    pub fn requeue_skipped(&mut self, ticket: AdmissionTicket) {
        if let Some(user) = fair_user_key(&ticket) {
            if let Some(round) = self.user_rounds.get_mut(user) {
                *round = round.saturating_sub(1);
            }
        }
        self.push_front(ticket);
    }

    pub fn remove_by_id(&mut self, ticket_id: u64) -> bool {
        let removed = if let Some(pos) = self
            .continuing
            .iter()
            .position(|t| t.ticket_id == ticket_id)
        {
            self.continuing.remove(pos);
            true
        } else if let Some(pos) = self.normal.iter().position(|t| t.ticket_id == ticket_id) {
            self.normal.remove(pos);
            true
        } else {
            false
        };
        if self.total_len() == 0 {
            self.user_rounds.clear();
            self.current_round = 0;
        }
        removed
    }

    /// Pop the fairest highest-priority non-closed, unclaimed ticket matching `predicate`:
    /// - Within each priority lane (`Continuing` and `Normal`), selects the compatible ticket
    ///   belonging to the user with the lowest SFQ dispatch round (breaking ties by oldest FIFO).
    /// - `Continuing` outranks `Normal`, except `Normal` tickets aged >= 5s beat newer `Continuing`.
    /// - Anonymous tickets (no `owner_id` / `api_key_id`) fall back cleanly to strict FIFO.
    pub fn pop_next_matching<F>(&mut self, now_ms: u64, mut predicate: F) -> Option<AdmissionTicket>
    where
        F: FnMut(&AdmissionTicket) -> bool,
    {
        fn find_fairest<F: FnMut(&AdmissionTicket) -> bool>(
            deque: &mut VecDeque<AdmissionTicket>,
            user_rounds: &HashMap<CompactString, u64>,
            current_round: u64,
            pred: &mut F,
        ) -> Option<(usize, u64)> {
            let mut idx = 0;
            let mut best: Option<(usize, u64)> = None;
            while idx < deque.len() {
                if deque[idx].tx.is_closed() || deque[idx].is_claimed() {
                    deque.remove(idx);
                    continue;
                }
                if pred(&deque[idx]) {
                    let round = fair_user_key(&deque[idx])
                        .and_then(|u| user_rounds.get(u).copied())
                        .map(|r| r.max(current_round))
                        .unwrap_or(current_round);
                    match best {
                        None => best = Some((idx, round)),
                        Some((_, best_round)) if round < best_round => best = Some((idx, round)),
                        _ => {}
                    }
                    // Cannot beat `current_round`, so first FIFO ticket at floor wins immediately.
                    if round == current_round {
                        break;
                    }
                }
                idx += 1;
            }
            best
        }

        let cont = find_fairest(
            &mut self.continuing,
            &self.user_rounds,
            self.current_round,
            &mut predicate,
        );
        let norm = find_fairest(
            &mut self.normal,
            &self.user_rounds,
            self.current_round,
            &mut predicate,
        );

        let chosen = match (cont, norm) {
            (Some((ci, cr)), Some((ni, nr))) => {
                let norm_enq = self.normal[ni].enqueued_at_ms;
                let cont_enq = self.continuing[ci].enqueued_at_ms;
                let norm_aged = now_ms.saturating_sub(norm_enq) >= NORMAL_TICKET_AGING_PROMOTION_MS;
                if norm_aged && norm_enq < cont_enq {
                    self.normal.remove(ni).map(|t| (t, nr))
                } else {
                    self.continuing.remove(ci).map(|t| (t, cr))
                }
            }
            (Some((ci, cr)), None) => self.continuing.remove(ci).map(|t| (t, cr)),
            (None, Some((ni, nr))) => self.normal.remove(ni).map(|t| (t, nr)),
            (None, None) => None,
        };

        if let Some((ticket, served_round)) = chosen {
            if let Some(user) = fair_user_key(&ticket) {
                self.current_round = self.current_round.max(served_round);
                self.user_rounds
                    .insert(CompactString::from(user), served_round.saturating_add(1));
            }
            if self.total_len() == 0 {
                self.user_rounds.clear();
                self.current_round = 0;
            }
            Some(ticket)
        } else {
            if self.total_len() == 0 {
                self.user_rounds.clear();
                self.current_round = 0;
            }
            None
        }
    }
}

/// Cache-line padded per-pool atomic admission queue.
#[repr(align(64))]
pub struct PoolAdmissionQueue {
    /// Current queued requests counted against `pool.queue_max` (excludes `only_node` sticky waits
    /// unless configured as full-pool queue).
    pub depth: AtomicU32,
    /// Slot-switch tickets waiting in the StickyWait-style switch lane, counted against
    /// `pool.sticky_max_waiting` (R5). Overflowing tickets count in `depth` instead.
    pub switch_depth: AtomicU32,
    /// Total active waiters (including `only_node` waiters) for ~1ns empty fast-path check.
    pub waiters_count: AtomicU32,
    pub inner: Mutex<QueueInner>,
}

impl Default for PoolAdmissionQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl PoolAdmissionQueue {
    pub fn new() -> Self {
        Self {
            depth: AtomicU32::new(0),
            switch_depth: AtomicU32::new(0),
            waiters_count: AtomicU32::new(0),
            inner: Mutex::new(QueueInner::default()),
        }
    }

    #[inline]
    pub fn has_waiters(&self) -> bool {
        self.waiters_count.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub fn queue_depth(&self) -> u32 {
        self.depth.load(Ordering::Acquire)
    }

    /// Lock-free CAS increment against `queue_max`.
    pub fn try_acquire_depth_slot(&self, queue_max: u32) -> bool {
        try_acquire_counter(&self.depth, queue_max)
    }

    pub fn release_depth_slot(&self) {
        self.depth.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    pub fn switch_queue_depth(&self) -> u32 {
        self.switch_depth.load(Ordering::Acquire)
    }

    /// Lock-free CAS increment of the slot-switch lane against `sticky_max_waiting`.
    pub fn try_acquire_switch_depth_slot(&self, sticky_max_waiting: u32) -> bool {
        try_acquire_counter(&self.switch_depth, sticky_max_waiting)
    }

    pub fn release_switch_depth_slot(&self) {
        self.switch_depth.fetch_sub(1, Ordering::AcqRel);
    }

    fn release_counter(&self, counter: DepthCounter) {
        match counter {
            DepthCounter::None => {}
            DepthCounter::Queue => self.release_depth_slot(),
            DepthCounter::SwitchLane => self.release_switch_depth_slot(),
        }
    }
}

fn try_acquire_counter(counter: &AtomicU32, max: u32) -> bool {
    if max == 0 {
        return false;
    }
    loop {
        let cur = counter.load(Ordering::Acquire);
        if cur >= max {
            return false;
        }
        if counter
            .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
    }
}

/// Which depth counter an `AdmissionTicketGuard` holds (released on drop).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DepthCounter {
    /// Not counted (`only_node` sticky single-node waits).
    None,
    /// Counted against `pool.queue_max`.
    Queue,
    /// Counted against `pool.sticky_max_waiting` (slot-switch lane, R5).
    SwitchLane,
}

/// Registry of per-pool `PoolAdmissionQueue` instances.
#[derive(Default)]
pub struct PoolQueueTable {
    queues: DashMap<PoolId, Arc<PoolAdmissionQueue>>,
    next_ticket_id: AtomicU64,
}

impl PoolQueueTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn alloc_ticket_id(&self) -> u64 {
        self.next_ticket_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn get(&self, pool_id: &str) -> Option<Arc<PoolAdmissionQueue>> {
        self.queues.get(pool_id).map(|e| Arc::clone(&e))
    }

    pub fn get_or_create(&self, pool_id: &PoolId) -> Arc<PoolAdmissionQueue> {
        if let Some(existing) = self.queues.get(pool_id) {
            return Arc::clone(&existing);
        }
        self.queues
            .entry(pool_id.clone())
            .or_insert_with(|| Arc::new(PoolAdmissionQueue::new()))
            .clone()
    }

    pub fn pool_switch_depth(&self, pool_id: &str) -> u32 {
        self.queues
            .get(pool_id)
            .map(|q| q.switch_queue_depth())
            .unwrap_or(0)
    }

    pub fn pool_depth(&self, pool_id: &str) -> u32 {
        self.queues
            .get(pool_id)
            .map(|q| q.queue_depth())
            .unwrap_or(0)
    }

    pub fn global_depth(&self) -> u32 {
        self.queues.iter().map(|e| e.value().queue_depth()).sum()
    }

    pub fn waiting_pool_ids(&self) -> Vec<PoolId> {
        self.queues
            .iter()
            .filter(|e| e.value().has_waiters())
            .map(|e| e.key().clone())
            .collect()
    }
}

/// RAII cancellation guard for a queued admission ticket.
///
/// Guarantees zero ghost leases and zero lost wakeups on timeout or HTTP client abort:
/// 1. Closes `rx` BEFORE locking `queue.inner` so any concurrent handoff observes send failure.
/// 2. Removes ticket from `queue.inner` if still queued.
/// 3. If a `ReservedSlot` was already sent before `rx.close()`, invokes `on_unclaimed(slot)`
///    to atomically release the slot AND immediately relay it to the next compatible FIFO waiter!
pub struct AdmissionTicketGuard<F: FnOnce(ReservedSlot)> {
    queue: Arc<PoolAdmissionQueue>,
    ticket_id: u64,
    counted_in: DepthCounter,
    pub rx: oneshot::Receiver<ReservedSlot>,
    completed: bool,
    on_unclaimed: Option<F>,
}

impl<F: FnOnce(ReservedSlot)> AdmissionTicketGuard<F> {
    pub fn new(
        queue: Arc<PoolAdmissionQueue>,
        ticket_id: u64,
        counted_in: DepthCounter,
        rx: oneshot::Receiver<ReservedSlot>,
        on_unclaimed: F,
    ) -> Self {
        Self {
            queue,
            ticket_id,
            counted_in,
            rx,
            completed: false,
            on_unclaimed: Some(on_unclaimed),
        }
    }

    #[inline]
    pub fn mark_completed(&mut self) {
        self.completed = true;
    }
}

impl<F: FnOnce(ReservedSlot)> Drop for AdmissionTicketGuard<F> {
    fn drop(&mut self) {
        self.queue.release_counter(self.counted_in);
        self.queue.waiters_count.fetch_sub(1, Ordering::AcqRel);

        if self.completed {
            return;
        }

        // 1. Close `rx` FIRST so any concurrent releaser sees send failure instead of racing.
        self.rx.close();

        // 2. Remove from queue if still waiting.
        let removed = {
            let mut inner = self.queue.inner.lock();
            inner.remove_by_id(self.ticket_id)
        };

        // 3. Race fallback: if a releaser already popped us and sent a ReservedSlot before `close()`,
        //    release & relay it immediately outside the queue lock!
        if !removed {
            if let Ok(slot) = self.rx.try_recv() {
                if let Some(cb) = self.on_unclaimed.take() {
                    cb(slot);
                }
            }
        }
    }
}

/// Min-heap of upcoming `(until_ms, NodeKey)` cooldown / quota-reset expiry timestamps
/// for `<10ms` event-driven `PoolAdmissionQueue` recovery wakeups (zero 1s polling lag).
#[derive(Default)]
pub struct CooldownWakeupHeap {
    heap: Mutex<BinaryHeap<Reverse<(u64, NodeKey)>>>,
    pub notify: Notify,
}

impl CooldownWakeupHeap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn schedule(&self, until_ms: u64, node_key: NodeKey) {
        if until_ms == 0 || node_key.is_empty() {
            return;
        }
        let notify_earner = {
            let mut heap = self.heap.lock();
            if heap.len() >= MAX_COOLDOWN_WAKEUP_HEAP_LEN {
                return;
            }
            let prev_min = heap.peek().map(|Reverse((ts, _))| *ts);
            heap.push(Reverse((until_ms, node_key)));
            prev_min.is_none_or(|prev| until_ms < prev)
        };
        if notify_earner {
            self.notify.notify_waiters();
        }
    }

    pub fn next_due_ms(&self) -> Option<u64> {
        self.heap.lock().peek().map(|Reverse((ts, _))| *ts)
    }

    pub fn pop_due(&self, now_ms: u64) -> Vec<NodeKey> {
        let mut due = Vec::new();
        let mut heap = self.heap.lock();
        while let Some(Reverse((ts, _))) = heap.peek() {
            if *ts > now_ms {
                break;
            }
            if let Some(Reverse((_, nk))) = heap.pop() {
                if !due.contains(&nk) {
                    due.push(nk);
                }
            }
        }
        due
    }
}

#[cfg(test)]
mod fair_queue_tests {
    use super::*;
    use scheduler_proto::{ApiKeyScope, ModelFamily};

    fn make_ticket(
        ticket_id: u64,
        owner: Option<&str>,
        key_id: &str,
        priority: TicketPriority,
        enqueued_at_ms: u64,
    ) -> (AdmissionTicket, oneshot::Receiver<ReservedSlot>) {
        let (tx, rx) = oneshot::channel();
        let req = AcquireRequest {
            request_id: CompactString::from(format!("req-{ticket_id}")),
            origin_pool_id: CompactString::const_new("pool-1"),
            model: CompactString::const_new("gpt-6-codex"),
            model_family: ModelFamily::Openai,
            session_id: CompactString::from(format!("sess-{ticket_id}")),
            api_key_scope: ApiKeyScope {
                owner_id: owner.map(CompactString::from),
                api_key_id: CompactString::from(key_id),
                ..Default::default()
            },
            ..Default::default()
        };
        let ticket = AdmissionTicket {
            ticket_id,
            priority,
            enqueued_at_ms,
            claimed: None,
            req: Arc::new(req),
            queued_root: None,
            session_key: ScopedSessionKey::new("pool-1", ModelFamily::Openai, format!("sess-{ticket_id}")),
            continuing_node: None,
            own_continuing_node: None,
            only_node: None,
            machine_home_key: None,
            preserve_machine_home: false,
            tx,
        };
        (ticket, rx)
    }

    #[test]
    fn heavy_user_cannot_starve_other_queued_users() {
        let mut q = QueueInner::default();
        let mut rxs = Vec::new();
        // Heavy user A queues 4 requests before light users B and C arrive.
        for id in 1..=4 {
            let (t, rx) = make_ticket(id, Some("user-a"), "k-a", TicketPriority::Normal, 1_000 + id);
            q.push_back(t);
            rxs.push(rx);
        }
        let (tb, rxb) = make_ticket(5, Some("user-b"), "k-b", TicketPriority::Normal, 1_010);
        q.push_back(tb);
        rxs.push(rxb);
        let (tc, rxc) = make_ticket(6, Some("user-c"), "k-c", TicketPriority::Normal, 1_020);
        q.push_back(tc);
        rxs.push(rxc);

        let mut order = Vec::new();
        while let Some(t) = q.pop_next_matching(2_000, |_| true) {
            order.push(t.ticket_id);
        }
        // Round 0 serves A(1), B(5), C(6); only then does A get its remaining tickets 2, 3, 4.
        assert_eq!(order, vec![1, 5, 6, 2, 3, 4]);
    }

    #[test]
    fn lone_user_borrows_all_free_slots_and_new_user_joins_fairly() {
        let mut q = QueueInner::default();
        let mut rxs = Vec::new();
        for id in 1..=4 {
            let (t, rx) = make_ticket(id, Some("user-a"), "k-a", TicketPriority::Normal, 1_000 + id);
            q.push_back(t);
            rxs.push(rx);
        }
        // User A gets 2 slots while alone.
        assert_eq!(q.pop_next_matching(1_100, |_| true).unwrap().ticket_id, 1);
        assert_eq!(q.pop_next_matching(1_200, |_| true).unwrap().ticket_id, 2);

        // Now user B arrives while A still has tickets 3 and 4 waiting.
        let (tb, rxb) = make_ticket(5, Some("user-b"), "k-b", TicketPriority::Normal, 1_250);
        q.push_back(tb);
        rxs.push(rxb);

        // User B immediately gets the next slot instead of waiting behind A's backlog.
        assert_eq!(q.pop_next_matching(1_300, |_| true).unwrap().ticket_id, 5);
        assert_eq!(q.pop_next_matching(1_400, |_| true).unwrap().ticket_id, 3);
        assert_eq!(q.pop_next_matching(1_500, |_| true).unwrap().ticket_id, 4);
    }

    #[test]
    fn requeue_skipped_does_not_penalize_user_round() {
        let mut q = QueueInner::default();
        let (ta, _rxa) = make_ticket(1, Some("user-a"), "k-a", TicketPriority::Normal, 1_000);
        let (tb, _rxb) = make_ticket(2, Some("user-b"), "k-b", TicketPriority::Normal, 1_005);
        q.push_back(ta);
        q.push_back(tb);

        let popped = q.pop_next_matching(1_100, |_| true).unwrap();
        assert_eq!(popped.ticket_id, 1);
        q.requeue_skipped(popped);

        // After rollback, user-a is back at round 0 and still served first on retry.
        assert_eq!(q.pop_next_matching(1_110, |_| true).unwrap().ticket_id, 1);
        assert_eq!(q.pop_next_matching(1_120, |_| true).unwrap().ticket_id, 2);
    }

    #[test]
    fn anonymous_tickets_keep_strict_fifo() {
        let mut q = QueueInner::default();
        let mut rxs = Vec::new();
        for id in 1..=3 {
            let (t, rx) = make_ticket(id, None, "", TicketPriority::Normal, 1_000 + id);
            q.push_back(t);
            rxs.push(rx);
        }
        let ids: Vec<u64> = std::iter::from_fn(|| q.pop_next_matching(2_000, |_| true).map(|t| t.ticket_id)).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }
}
