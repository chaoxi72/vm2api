//! User-level fair admission scheduling.
//!
//! `PoolAdmissionQueue` provides FIFO admission within one scheduler pool.  This
//! module adds the product-level policy above it: one user gets one turn per
//! round when other users are waiting, while an otherwise idle pool may lend
//! all free slots to the only waiting user.  Task bindings are retained so
//! later turns of the same task can keep using the same upstream account.
//!
//! The queue is deliberately independent from the transport and persistence
//! layers.  Callers can persist the returned item id and rebuild the queue on
//! restart, then use [`FairAdmissionQueue::bind_user_task`] to restore affinity.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

/// An item waiting for user-level admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FairQueueItem<T> {
    /// Monotonic queue id assigned by [`FairAdmissionQueue::enqueue`].
    pub id: u64,
    /// Required stable identity from the API key. Empty identities are rejected.
    pub user_id: String,
    /// Optional logical task id. Items with the same task id share an account
    /// binding after the first item is admitted.
    pub task_id: Option<String>,
    /// Optional session id used by callers that use session as their task key.
    pub session_id: Option<String>,
    pub payload: T,
    pub enqueued_at_ms: u64,
}

/// A selected item and the account slot it should use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FairSelection<T> {
    pub item: FairQueueItem<T>,
    pub account_id: String,
    /// True when this user received an additional slot while no other user was
    /// waiting. This is useful for metrics and queue-status presentation.
    pub borrowed_idle_slot: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FairQueueError {
    EmptyUserId,
    EmptyTaskId,
}

impl fmt::Display for FairQueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyUserId => f.write_str("user_id is required for admission"),
            Self::EmptyTaskId => f.write_str("task_id must not be empty"),
        }
    }
}

impl std::error::Error for FairQueueError {}

#[derive(Debug)]
struct UserLane<T> {
    items: VecDeque<FairQueueItem<T>>,
}

/// A per-user round-robin admission queue.
///
/// The queue owns no account slots.  `available_accounts` passed to
/// [`pop_batch`](Self::pop_batch) is the scheduler's current list of free
/// account slots, with an account repeated once for every free slot.  A task's
/// existing binding is preferred, preserving cache locality.  New tasks bind
/// to the first compatible free slot returned by the scheduler.
pub struct FairAdmissionQueue<T> {
    users: HashMap<String, UserLane<T>>,
    order: VecDeque<String>,
    /// Legacy task-only bindings restored from older snapshots.
    task_accounts: HashMap<String, String>,
    /// Product-level affinity is scoped by user so two tenants using the same task id cannot
    /// borrow one another's account.
    user_task_accounts: HashMap<(String, String), String>,
    next_id: u64,
}

impl<T> Default for FairAdmissionQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FairAdmissionQueue<T> {
    pub fn new() -> Self {
        Self {
            users: HashMap::new(),
            order: VecDeque::new(),
            task_accounts: HashMap::new(),
            user_task_accounts: HashMap::new(),
            next_id: 1,
        }
    }

    /// Add one item to the tail of the user's FIFO lane.
    pub fn enqueue(
        &mut self,
        user_id: impl Into<String>,
        task_id: Option<impl Into<String>>,
        session_id: Option<impl Into<String>>,
        payload: T,
        enqueued_at_ms: u64,
    ) -> Result<u64, FairQueueError> {
        let user_id = user_id.into();
        if user_id.trim().is_empty() {
            return Err(FairQueueError::EmptyUserId);
        }
        let task_id = task_id.map(Into::into).map(|s: String| s.trim().to_owned());
        if let Some(task) = task_id.as_ref() {
            if task.is_empty() {
                return Err(FairQueueError::EmptyTaskId);
            }
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let item = FairQueueItem {
            id,
            user_id: user_id.clone(),
            task_id,
            session_id: session_id.map(Into::into),
            payload,
            enqueued_at_ms,
        };
        let lane = self.users.entry(user_id.clone()).or_insert_with(|| {
            self.order.push_back(user_id);
            UserLane {
                items: VecDeque::new(),
            }
        });
        lane.items.push_back(item);
        Ok(id)
    }

    /// Restore a task-to-account affinity, usually after loading persisted
    /// session state. Empty values are ignored so an invalid binding cannot
    /// make a queue permanently unserviceable.
    pub fn bind_task(&mut self, task_id: impl Into<String>, account_id: impl Into<String>) {
        let task_id = task_id.into();
        let account_id = account_id.into();
        if !task_id.trim().is_empty() && !account_id.trim().is_empty() {
            self.task_accounts.insert(task_id, account_id);
        }
    }

    /// Restore a task affinity with the user scope used by new tickets.
    pub fn bind_user_task(
        &mut self,
        user_id: impl Into<String>,
        task_id: impl Into<String>,
        account_id: impl Into<String>,
    ) {
        let user_id = user_id.into();
        let task_id = task_id.into();
        let account_id = account_id.into();
        if !user_id.trim().is_empty()
            && !task_id.trim().is_empty()
            && !account_id.trim().is_empty()
        {
            self.user_task_accounts.insert((user_id, task_id), account_id);
        }
    }

    pub fn task_account(&self, task_id: &str) -> Option<&str> {
        self.task_accounts.get(task_id).map(String::as_str)
    }

    /// Explicitly forget a task affinity after the task/session expires.
    pub fn unbind_task(&mut self, task_id: &str) -> Option<String> {
        self.task_accounts.remove(task_id)
    }

    pub fn unbind_user_task(&mut self, user_id: &str, task_id: &str) -> Option<String> {
        self.user_task_accounts
            .remove(&(user_id.to_owned(), task_id.to_owned()))
    }

    pub fn len(&self) -> usize {
        self.users.values().map(|lane| lane.items.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    pub fn user_depth(&self, user_id: &str) -> usize {
        self.users.get(user_id).map_or(0, |lane| lane.items.len())
    }

    /// Number of waiting items ahead of `item_id` across all user lanes under
    /// the current round-robin policy. This is intended for queue status APIs.
    pub fn position(&self, item_id: u64) -> Option<usize> {
        let mut pos = 0;
        let mut lanes: Vec<VecDeque<&FairQueueItem<T>>> = self
            .order
            .iter()
            .filter_map(|user| self.users.get(user))
            .map(|lane| lane.items.iter().collect())
            .collect();
        while lanes.iter().any(|lane| !lane.is_empty()) {
            for lane in &mut lanes {
                if let Some(item) = lane.pop_front() {
                    if item.id == item_id {
                        return Some(pos);
                    }
                    pos += 1;
                }
            }
        }
        None
    }

    /// Admit up to `max_slots` items. When more than one user is waiting, each
    /// user gets at most one item per round. When only one user is waiting,
    /// `allow_idle_borrow` lets that user consume every available slot.
    ///
    /// `available_accounts` contains free account slots, with duplicates for
    /// accounts that have more than one free concurrency slot. A task with a
    /// binding is only selected when that account has a free slot.
    pub fn pop_batch(
        &mut self,
        max_slots: usize,
        available_accounts: &[String],
        allow_idle_borrow: bool,
    ) -> Vec<FairSelection<T>> {
        if max_slots == 0 || available_accounts.is_empty() || self.is_empty() {
            return Vec::new();
        }
        let initial_users = self.user_count();
        let mut slots = available_accounts.to_vec();
        let mut result = Vec::new();
        let mut served_in_round = HashSet::new();

        while result.len() < max_slots && !slots.is_empty() && !self.is_empty() {
            // Keep the multi-user round in force even when an earlier selection drained one
            // lane. Otherwise the last user in a batch would be treated as a lone user and
            // `allow_idle_borrow = false` would incorrectly stop the batch after one item.
            if initial_users > 1 && served_in_round.len() >= self.user_count().max(1) {
                served_in_round.clear();
            }
            let mut selected = None;
            let order_len = self.order.len();
            for _ in 0..order_len {
                let Some(user_id) = self.order.pop_front() else {
                    break;
                };
                let has_items = self
                    .users
                    .get(&user_id)
                    .is_some_and(|lane| !lane.items.is_empty());
                if !has_items {
                    self.users.remove(&user_id);
                    continue;
                }
                let can_take_turn = if initial_users <= 1 {
                    allow_idle_borrow || served_in_round.is_empty()
                } else {
                    !served_in_round.contains(&user_id)
                };
                self.order.push_back(user_id.clone());
                if !can_take_turn {
                    continue;
                }
                let Some(lane) = self.users.get(&user_id) else {
                    continue;
                };
                let Some(front) = lane.items.front() else {
                    continue;
                };
                let preferred = front
                    .task_id
                    .as_ref()
                    .and_then(|task| {
                        self.user_task_accounts
                            .get(&(user_id.clone(), task.clone()))
                            .or_else(|| self.task_accounts.get(task))
                    });
                let slot_idx = preferred
                    .and_then(|account| slots.iter().position(|candidate| candidate == account))
                    .or_else(|| if preferred.is_some() { None } else { Some(0) });
                let Some(slot_idx) = slot_idx else {
                    continue;
                };
                selected = Some((user_id, slot_idx));
                break;
            }
            let Some((user_id, slot_idx)) = selected else {
                break;
            };
            let account_id = slots.swap_remove(slot_idx);
            let lane = self.users.get_mut(&user_id).expect("selected lane exists");
            let item = lane.items.pop_front().expect("selected item exists");
            if let Some(task) = item.task_id.as_ref() {
                self.user_task_accounts
                    .entry((user_id.clone(), task.clone()))
                    .or_insert_with(|| account_id.clone());
            }
            served_in_round.insert(user_id.clone());
            let borrowed_idle_slot = initial_users == 1 && result.len() > 0;
            result.push(FairSelection {
                item,
                account_id,
                borrowed_idle_slot,
            });
            if lane.items.is_empty() {
                self.users.remove(&user_id);
                self.order.retain(|u| u != &user_id);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn rotates_users_before_second_window() {
        let mut queue = FairAdmissionQueue::new();
        queue
            .enqueue("alice", None::<String>, None::<String>, "a1", 1)
            .unwrap();
        queue
            .enqueue("alice", None::<String>, None::<String>, "a2", 2)
            .unwrap();
        queue
            .enqueue("bob", None::<String>, None::<String>, "b1", 3)
            .unwrap();
        let selected = queue.pop_batch(3, &accounts(&["acc-1", "acc-2", "acc-3"]), true);
        assert_eq!(
            selected.iter().map(|s| s.item.payload).collect::<Vec<_>>(),
            vec!["a1", "b1", "a2"]
        );
    }

    #[test]
    fn lone_user_can_borrow_idle_slots() {
        let mut queue = FairAdmissionQueue::new();
        queue
            .enqueue("alice", None::<String>, None::<String>, 1, 1)
            .unwrap();
        queue
            .enqueue("alice", None::<String>, None::<String>, 2, 2)
            .unwrap();
        let selected = queue.pop_batch(2, &accounts(&["acc-1", "acc-2"]), true);
        assert_eq!(selected.len(), 2);
        assert!(selected[1].borrowed_idle_slot);
    }

    #[test]
    fn lone_user_without_borrow_only_gets_one_slot() {
        let mut queue = FairAdmissionQueue::new();
        queue
            .enqueue("alice", None::<String>, None::<String>, 1, 1)
            .unwrap();
        queue
            .enqueue("alice", None::<String>, None::<String>, 2, 2)
            .unwrap();
        let selected = queue.pop_batch(2, &accounts(&["acc-1", "acc-2"]), false);
        assert_eq!(selected.len(), 1);
        assert_eq!(queue.user_depth("alice"), 1);
    }

    #[test]
    fn task_binding_keeps_account_and_waits_when_it_is_busy() {
        let mut queue = FairAdmissionQueue::new();
        queue.bind_task("task", "acc-2");
        queue
            .enqueue("alice", Some("task"), None::<String>, 1, 1)
            .unwrap();
        queue
            .enqueue("bob", None::<String>, None::<String>, 2, 2)
            .unwrap();
        let selected = queue.pop_batch(2, &accounts(&["acc-1", "acc-3"]), true);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].item.payload, 2);
        assert_eq!(queue.user_depth("alice"), 1);
        let selected = queue.pop_batch(1, &accounts(&["acc-2"]), true);
        assert_eq!(selected[0].account_id, "acc-2");
    }

    #[test]
    fn rejects_missing_identity_and_allows_same_task_turns() {
        let mut queue = FairAdmissionQueue::<()>::new();
        assert_eq!(
            queue.enqueue("", None::<String>, None::<String>, (), 0),
            Err(FairQueueError::EmptyUserId)
        );
        queue
            .enqueue("alice", Some("task"), None::<String>, (), 0)
            .unwrap();
        assert!(
            queue
                .enqueue("alice", Some("task"), None::<String>, (), 0)
                .is_ok()
        );
    }

    #[test]
    fn task_affinity_is_scoped_by_user() {
        let mut queue = FairAdmissionQueue::new();
        queue.bind_user_task("alice", "shared-task", "acc-a");
        queue.bind_user_task("bob", "shared-task", "acc-b");
        queue
            .enqueue("alice", Some("shared-task"), None::<String>, "a", 1)
            .unwrap();
        queue
            .enqueue("bob", Some("shared-task"), None::<String>, "b", 2)
            .unwrap();
        let selected = queue.pop_batch(2, &accounts(&["acc-a", "acc-b"]), false);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].account_id, "acc-a");
        assert_eq!(selected[1].account_id, "acc-b");
    }
}
