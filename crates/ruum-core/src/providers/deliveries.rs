//! The delivery worker: sends the lifecycle hooks of `provider_deliveries` to the providers
//! (section 7.1, `deliverHook`).
//!
//! A change writes its delivery in the transaction of its journal entry
//! ([`super::postgres::enqueue`]; P-3 wires the nodes area to it). The worker
//! ([`DeliveryWorker`]) takes due deliveries through [`TypedNodeStore::deliver_next`], so each
//! node gets its hooks in `seq` order and the tenant hooks of a tenant in their write order, and
//! two workers never deliver one row at the same time. It calls the provider of the delivery
//! through the registry ([`RegistryDeliver`]) with the delivery's ID, so a retry is the same
//! delivery for the provider.
//!
//! The rules of the contract: the platform retries with backoff until it gets a `2xx` or a
//! `4xx` other than `408` and `429` (that `4xx` ends the delivery, refused). The hooks that
//! delete data, `purged` and `tenant_deleted`, must succeed eventually: the platform retries
//! them until it gets a `2xx`, also after a `4xx` (a provider answers `200` for a node it does
//! not know, so any `4xx` is a provider error). There is no last attempt. `last_error` holds
//! the status and the code of the error only, never its message (a provider may quote values
//! in it). The rules go by the hook kind of the row ([`PendingDelivery::kind`], the `hook`
//! column), so a delete hook whose payload does not read is retried too, not ended.
//!
//! A provider that panics gives `500 internal`, a retry with the backoff. A panic elsewhere in a
//! round leaves the delivery due and unchanged (the transaction rolls back; the memory store
//! releases it), and [`DeliveryWorker::run`] goes on with the next round (re-review-P-2 F-2).
//!
//! # Tenants do not wait for each other (card PROVSAFE)
//!
//! A round gives every tenant with due deliveries a turn, the one that had none for longest first, and
//! [`TENANTS_AT_ONCE`] tenants at the same time, one delivery of a tenant at a time. A turn starts
//! nothing more after [`TURN_TIME`] or [`TURN_LIMIT`] deliveries; the rest stays due for the next turn. So
//! a tenant whose hooks take long (a runtime that does not answer) holds up its own hooks only.
//!
//! # What waits is seen
//!
//! [`DeliveryWorker::watch`] writes the counts of [`TypedNodeStore::waiting`] to the log every
//! minute, and an error while a delete hook is late or a hook was tried often. The staging check
//! `deploy/staging/ops/error-log-check.sh` fails on each of these two errors.
//!
//! How the server starts the worker is the server's wiring ([`DeliveryWorker::run`] in a task).

use super::store::{Deliver, DeliveryOutcome, PendingDelivery, TypedNodeStore, error_text};
use super::*;
use futures::{FutureExt, StreamExt};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// The delay before the next attempt: `first`, doubled after each failed attempt, at most `max`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub first: Duration,
    pub max: Duration,
}

impl Default for Backoff {
    /// 10 seconds, doubled up to one hour.
    fn default() -> Self {
        Self {
            first: Duration::from_secs(10),
            max: Duration::from_secs(3600),
        }
    }
}

impl Backoff {
    /// The delay after `failed` failed attempts (1 for the first failure).
    pub fn after(&self, failed: i32) -> Duration {
        let doublings = failed.saturating_sub(1).clamp(0, 20) as u32;
        self.first
            .checked_mul(1u32 << doublings)
            .unwrap_or(self.max)
            .min(self.max)
    }
}

/// True for the hooks that delete data (`purged`, `tenant_deleted`). They must succeed
/// eventually, so no error ends them.
pub fn must_succeed(kind: HookKind) -> bool {
    matches!(kind, HookKind::Purged | HookKind::TenantDeleted)
}

/// The outcome of a provider error for a hook of `kind`: refused for good for a `4xx` other
/// than `408` and `429`, else a retry after the backoff of `failed` failed attempts. A hook
/// that [`must_succeed`] is never refused: every error is a retry.
pub fn outcome_of(e: &Error, kind: HookKind, failed: i32, backoff: &Backoff) -> DeliveryOutcome {
    let status = e.http_status();
    let error = error_text(e);
    let final_4xx = (400..500).contains(&status) && status != 408 && status != 429;
    if final_4xx && !must_succeed(kind) {
        DeliveryOutcome::Refused { error }
    } else {
        DeliveryOutcome::Retry {
            error,
            after: backoff.after(failed),
        }
    }
}

/// Delivers to the provider that the registry names for the delivery. A call that takes longer
/// than the timeout is a retry (`503 unavailable`): the worker holds the delivery's row lock while it
/// calls, so long hook work must answer `202` and report later (review-P-2 note 3).
pub struct RegistryDeliver {
    registry: Arc<ProviderRegistry>,
    backoff: Backoff,
    timeout: Duration,
}

impl RegistryDeliver {
    /// The default timeout of one provider call.
    pub const TIMEOUT: Duration = Duration::from_secs(30);

    pub fn new(registry: Arc<ProviderRegistry>, backoff: Backoff) -> Self {
        Self {
            registry,
            backoff,
            timeout: Self::TIMEOUT,
        }
    }

    /// Sets the timeout of one provider call.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl Deliver for RegistryDeliver {
    async fn deliver(&self, d: &PendingDelivery) -> DeliveryOutcome {
        let Some(provider) = self.registry.provider(&d.provider) else {
            // The provider may come back (a restart with another configuration): retry.
            return DeliveryOutcome::Retry {
                error: "provider_not_registered".into(),
                after: self.backoff.after(d.attempts + 1),
            };
        };
        let call = tokio::time::timeout(
            self.timeout,
            AssertUnwindSafe(provider.deliver_hook(d.delivery_id, d.hook.clone())).catch_unwind(),
        )
        .await
        .unwrap_or_else(|_| {
            Ok(Err(Error::api(
                ErrorCode::Unavailable,
                "the provider did not answer in time",
            )))
        })
        .unwrap_or_else(|_| {
            // A panic is a provider error: retry with the backoff, and never end a delete.
            tracing::error!(
                tenant = %d.tenant_id,
                delivery = %d.delivery_id,
                provider = %d.provider,
                hook = ?d.kind,
                "a provider panicked on a hook delivery"
            );
            Err(Error::Internal("the provider panicked".into()))
        });
        match call {
            Ok(_) => DeliveryOutcome::Delivered,
            Err(e) => {
                let kind = d.kind;
                let status = e.http_status();
                if must_succeed(kind) && (400..500).contains(&status) {
                    // The provider breaks the contract: a delete must succeed. Retry anyway,
                    // so the data does not stay with the provider.
                    tracing::warn!(
                        tenant = %d.tenant_id,
                        delivery = %d.delivery_id,
                        provider = %d.provider,
                        hook = ?kind,
                        error = %error_text(&e),
                        "a provider refused a delete hook; it is retried until it succeeds"
                    );
                } else {
                    tracing::info!(
                        tenant = %d.tenant_id,
                        delivery = %d.delivery_id,
                        provider = %d.provider,
                        hook = ?kind,
                        error = %error_text(&e),
                        "a hook delivery failed"
                    );
                }
                outcome_of(&e, kind, d.attempts + 1, &self.backoff)
            }
        }
    }

    fn retry_after(&self, failed: i32) -> Duration {
        self.backoff.after(failed)
    }
}

/// What one round of the worker did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub delivered: usize,
    pub retried: usize,
    pub refused: usize,
}

impl Round {
    fn total(&self) -> usize {
        self.delivered + self.retried + self.refused
    }

    fn add(&mut self, other: Round) {
        self.delivered += other.delivered;
        self.retried += other.retried;
        self.refused += other.refused;
    }
}

/// How many tenants have a turn at the same time. Each holds a database connection while a provider
/// works, and the provider needs others: this is a third of the core pool (10 by default). Provisional:
/// not measured.
pub const TENANTS_AT_ONCE: usize = 3;
/// After this time a turn of a tenant starts no more deliveries. Provisional: not measured.
pub const TURN_TIME: Duration = Duration::from_secs(5);
/// The most deliveries of a tenant in one turn. Provisional: not measured.
pub const TURN_LIMIT: usize = 10;
/// How often [`DeliveryWorker::watch`] looks at what waits.
const WATCH_EVERY: Duration = Duration::from_secs(60);

/// The delivery worker.
pub struct DeliveryWorker {
    store: Arc<dyn TypedNodeStore>,
    deliver: Arc<dyn Deliver>,
    wake: Notify,
    turns: std::sync::Mutex<Turns>,
}

/// Which tenants had a turn, and when: the one that had none for longest comes first, also in the next
/// round.
#[derive(Default)]
struct Turns {
    count: u64,
    last: std::collections::HashMap<TenantId, u64>,
}

impl Turns {
    /// `due` in the order of their turns. A tenant with nothing due is forgotten.
    fn order(&mut self, mut due: Vec<TenantId>) -> Vec<TenantId> {
        let of: std::collections::HashSet<TenantId> = due.iter().copied().collect();
        self.last.retain(|t, _| of.contains(t));
        due.sort_by_key(|t| self.last.get(t).copied().unwrap_or(0));
        due
    }

    fn begin(&mut self, tenant: TenantId) {
        self.count += 1;
        self.last.insert(tenant, self.count);
    }
}

/// How many due tenants a round looks at.
const DUE_TENANTS: usize = 1000;

impl DeliveryWorker {
    /// The most deliveries of one round.
    pub const ROUND_LIMIT: usize = 100;

    /// A worker that delivers through the registry.
    pub fn new(
        store: Arc<dyn TypedNodeStore>,
        registry: Arc<ProviderRegistry>,
        backoff: Backoff,
    ) -> Self {
        Self::with_deliver(store, Arc::new(RegistryDeliver::new(registry, backoff)))
    }

    /// A worker with another [`Deliver`] (tests).
    pub fn with_deliver(store: Arc<dyn TypedNodeStore>, deliver: Arc<dyn Deliver>) -> Self {
        Self {
            store,
            deliver,
            wake: Notify::new(),
            turns: std::sync::Mutex::default(),
        }
    }

    /// Tells the worker that a delivery was written (call after the commit).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Delivers due deliveries until none is due, at most `limit`, tenant by tenant (module docs).
    /// An error in the turn of one tenant does not stop the turns of the others.
    pub async fn run_once(&self, limit: usize) -> Result<Round> {
        let mut round = Round::default();
        let left = AtomicUsize::new(limit);
        while left.load(Ordering::SeqCst) > 0 {
            let due = self.store.due_tenants(DUE_TENANTS).await?;
            let tenants = self.turns.lock().expect("turns lock").order(due);
            let turns: Vec<(Round, Result<()>)> = futures::stream::iter(tenants)
                .map(|t| self.turn(t, &left))
                .buffer_unordered(TENANTS_AT_ONCE)
                .collect()
                .await;
            let before = round.total();
            let mut failed = Ok(());
            for (turn, end) in turns {
                round.add(turn);
                failed = failed.and(end);
            }
            failed?;
            if round.total() == before {
                break;
            }
        }
        Ok(round)
    }

    /// One turn of a tenant. `left` counts down what the round may still deliver.
    async fn turn(&self, tenant: TenantId, left: &AtomicUsize) -> (Round, Result<()>) {
        let mut round = Round::default();
        let begun = tokio::time::Instant::now();
        while round.total() < TURN_LIMIT && begun.elapsed() < TURN_TIME {
            let take = |n: usize| n.checked_sub(1);
            if left
                .try_update(Ordering::SeqCst, Ordering::SeqCst, take)
                .is_err()
            {
                break;
            }
            if round.total() == 0 {
                self.turns.lock().expect("turns lock").begin(tenant);
            }
            let next = self
                .store
                .deliver_next_of(Some(tenant), self.deliver.as_ref())
                .await;
            match next {
                Ok(Some((_, DeliveryOutcome::Delivered))) => round.delivered += 1,
                Ok(Some((_, DeliveryOutcome::Retry { .. }))) => round.retried += 1,
                Ok(Some((_, DeliveryOutcome::Refused { .. }))) => round.refused += 1,
                Ok(None) => {
                    left.fetch_add(1, Ordering::SeqCst);
                    break;
                }
                Err(e) => return (round, Err(e)),
            }
        }
        (round, Ok(()))
    }

    /// Writes what waits to the log every minute, for ever (module docs). A task of its own, so a
    /// slow round does not hide it.
    pub async fn watch(&self) {
        let mut waited = false;
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            match self.store.waiting().await {
                // The counts go on until one of them says that nothing waits any more.
                Ok(w) => {
                    if waited || w.waiting > 0 {
                        report_waiting(&w);
                    }
                    waited = w.waiting > 0;
                }
                Err(e) => tracing::warn!(error = %e, "the waiting hooks could not be counted"),
            }
        }
    }

    /// Runs rounds for ever: after each wake, and at least every `interval`. A round that
    /// panics is logged, and the next round runs after `interval`.
    pub async fn run(&self, interval: Duration) {
        loop {
            let round = AssertUnwindSafe(self.run_once(Self::ROUND_LIMIT))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(Error::Internal("a delivery round panicked".into())));
            match round {
                Ok(round) if round.total() > 0 => {
                    tracing::debug!(?round, "hook deliveries");
                    if round.total() == Self::ROUND_LIMIT {
                        continue;
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "the delivery worker failed a round"),
            }
            let _ = tokio::time::timeout(interval, self.wake.notified()).await;
        }
    }
}

/// The counts, and an error for each of the two alarms. The messages are the rule of
/// `deploy/staging/ops/error-log-check.sh`: a change of one changes the other.
fn report_waiting(w: &super::store::WaitingHooks) {
    tracing::info!(
        target: "ruum::providers",
        waiting = w.waiting,
        late_deletes = w.late_deletes,
        oldest_delete_seconds = w.oldest_delete_seconds,
        tried_often = w.tried_often,
        max_attempts = w.max_attempts,
        "hooks wait for their provider"
    );
    if w.late_deletes > 0 {
        tracing::error!(
            target: "ruum::providers",
            late_deletes = w.late_deletes,
            oldest_delete_seconds = w.oldest_delete_seconds,
            "a purge waits too long"
        );
    }
    if w.tried_often > 0 {
        tracing::error!(
            target: "ruum::providers",
            tried_often = w.tried_often,
            max_attempts = w.max_attempts,
            "a hook was tried many times"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_max() {
        let b = Backoff::default();
        assert_eq!(b.after(1), Duration::from_secs(10));
        assert_eq!(b.after(2), Duration::from_secs(20));
        assert_eq!(b.after(3), Duration::from_secs(40));
        assert_eq!(b.after(30), Duration::from_secs(3600));
        assert_eq!(b.after(i32::MAX), Duration::from_secs(3600));
        assert_eq!(b.after(0), Duration::from_secs(10));
    }

    #[test]
    fn errors_map_to_the_rules_of_the_contract() {
        let b = Backoff::default();
        for (e, refused) in [
            (Error::not_found("x"), true),
            (bad_request("x"), true),
            (conflict("x"), true),
            (invalid("x", "y"), true),
            (Error::api(ErrorCode::RateLimited, "x"), false),
            (Error::Internal("x".into()), false),
            (Error::api(ErrorCode::Unavailable, "x"), false),
        ] {
            let o = outcome_of(&e, HookKind::Moved, 1, &b);
            assert_eq!(matches!(o, DeliveryOutcome::Refused { .. }), refused, "{e}");
            // The hooks that delete data are never refused: every error is a retry.
            for kind in [HookKind::Purged, HookKind::TenantDeleted] {
                let o = outcome_of(&e, kind, 2, &b);
                assert_eq!(
                    o,
                    DeliveryOutcome::Retry {
                        error: error_text(&e),
                        after: Duration::from_secs(20)
                    },
                    "{kind:?} {e}"
                );
            }
        }
        for kind in HookKind::ALL {
            assert_eq!(
                must_succeed(*kind),
                matches!(kind, HookKind::Purged | HookKind::TenantDeleted),
                "{kind:?}"
            );
        }
        // The text holds the status and the code, not the message.
        let o = outcome_of(
            &Error::Internal("secret value 42".into()),
            HookKind::Moved,
            1,
            &b,
        );
        assert_eq!(
            o,
            DeliveryOutcome::Retry {
                error: "500 internal".into(),
                after: Duration::from_secs(10)
            }
        );
    }
}
