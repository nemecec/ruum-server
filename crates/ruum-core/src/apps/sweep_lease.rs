//! The lease of a periodic sweep (card IMAGE-LIFE, backlog T-303): of all servers one at a time
//! runs it, and the next run waits for a pause after it.
//!
//! The store's clock decides alone (`app_sweep_leases`; Postgres: the database's), so servers whose
//! clocks differ agree. The holder renews the lease while the sweep runs, however long it takes. A
//! holder that cannot renew stops its sweep before the lease ends, and one that comes back late
//! (its lease ran out, another server may sweep) stops at once. A sweep may stop at any point: it
//! writes down that a version is given up before it deletes anything, and it deletes images only
//! under the app's live switch.
//!
//! A server of the release before knows no lease: during a rolling release it sweeps too, as it
//! always did. That is safe, only wasteful.

use super::AppService;
use super::store::SweepKind;
use crate::error::Result;
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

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
        let every = lease / 3;
        tokio::pin!(work);
        let done = loop {
            tokio::select! {
                done = &mut work => break done,
                () = tokio::time::sleep(every) => {}
            }
            let asked = Instant::now();
            match tokio::time::timeout(every / 2, store.renew_sweep_lease(kind, holder, lease))
                .await
            {
                Ok(Ok(true)) => ends = asked + lease,
                Ok(Ok(false)) => {
                    tracing::warn!(
                        sweep = kind.as_str(),
                        "the lease of a sweep was lost: it stops"
                    );
                    return Ok(None);
                }
                failed => {
                    tracing::warn!(sweep = kind.as_str(), error = ?failed.map(|r| r.err()),
                        "could not renew the lease of a sweep");
                    // Not enough time for one more try.
                    if Instant::now() + every + every / 2 >= ends {
                        tracing::warn!(
                            sweep = kind.as_str(),
                            "the sweep stops before its lease ends"
                        );
                        return Ok(None);
                    }
                }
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
