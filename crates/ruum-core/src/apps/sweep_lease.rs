//! The lease of a periodic sweep (card IMAGE-LIFE, backlog T-303): of all servers one at a time
//! runs it, and the next run waits for a pause after it.
//!
//! The store's clock decides alone (`app_sweep_leases`; Postgres: the database's), so servers whose
//! clocks differ agree. The holder renews the lease while the sweep runs, however long it takes. A
//! holder that cannot renew stops its sweep before the lease ends, and one that comes back late
//! (its lease ran out, another server may sweep) stops too.
//!
//! To stop means: the sweep begins no other delete ([`must_stop`]), but the delete that runs now
//! ends first, with the app's live switch or the tenant's site lock still held. A request that is
//! only dropped may still reach the registry, and then a publish that got the lock meanwhile would
//! lose what it just took over. The other server's sweep is safe beside it: each app and each
//! tenant's sites have their own lock, and a version is marked as given up before its delete.
//!
//! A server of the release before knows no lease: during a rolling release it sweeps too, as it
//! always did. That is safe, only wasteful.

use super::AppService;
use super::store::SweepKind;
use crate::error::Result;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

tokio::task_local! {
    /// Set when the sweep that runs in this task has no lease any more.
    static STOP: Arc<AtomicBool>;
}

/// True when the sweep that asks lost its lease and may begin nothing new. Always false outside a
/// sweep under a lease (the operator's command, a purge).
pub(super) fn must_stop() -> bool {
    STOP.try_with(|s| s.load(Ordering::SeqCst)).unwrap_or(false)
}

/// Runs `work` as a sweep that must stop when `stop` is set.
#[cfg(test)]
pub(super) async fn with_stop<T>(stop: Arc<AtomicBool>, work: impl Future<Output = T>) -> T {
    STOP.scope(stop, work).await
}

impl AppService {
    /// Runs `work` under the lease of `kind`. `Ok(None)`: another server has the lease or ran the
    /// sweep less than `pause` ago, or this server lost the lease and stopped.
    pub(super) async fn under_sweep_lease<T>(
        &self,
        kind: SweepKind,
        lease: Duration,
        pause: Duration,
        work: impl Future<Output = Result<T>>,
    ) -> Result<Option<T>> {
        let store = &self.deps.store;
        let holder = Uuid::now_v7();
        // Counted from before the question, so this is never later than the store's end.
        let mut ends = Instant::now() + lease;
        if !store.claim_sweep_lease(kind, holder, lease).await? {
            return Ok(None);
        }
        if Instant::now() >= ends {
            // The answer came too late: another server may have the lease by now.
            return Ok(None);
        }
        let every = lease / 3;
        let stop = Arc::new(AtomicBool::new(false));
        let work = STOP.scope(stop.clone(), work);
        tokio::pin!(work);
        let done = loop {
            let left = ends.saturating_duration_since(Instant::now());
            tokio::select! {
                // First, so that a server that slept asks before it goes on.
                biased;
                () = tokio::time::sleep(every.min(left)) => {}
                done = &mut work => break done,
            }
            let asked = Instant::now();
            let renewed =
                tokio::time::timeout(every / 2, store.renew_sweep_lease(kind, holder, lease)).await;
            match renewed {
                Ok(Ok(true)) => ends = asked + lease,
                Ok(Ok(false)) => ends = asked,
                failed => {
                    tracing::warn!(sweep = kind.as_str(), error = ?failed.map(|r| r.err()),
                        "could not renew the lease of a sweep");
                    // Not enough time for one more try.
                    if Instant::now() + every + every / 2 >= ends {
                        ends = asked;
                    }
                }
            }
            if Instant::now() >= ends {
                tracing::warn!(
                    sweep = kind.as_str(),
                    "a sweep has no lease any more: it stops"
                );
                stop.store(true, Ordering::SeqCst);
                work.await?;
                return Ok(None);
            }
        };
        // A failed sweep may run again at once, here or on another server.
        let pause = if done.is_ok() { pause } else { Duration::ZERO };
        if let Err(e) = store.finish_sweep_lease(kind, holder, pause).await {
            tracing::warn!(sweep = kind.as_str(), error = %e, "could not end the lease of a sweep");
        }
        done.map(Some)
    }
}
