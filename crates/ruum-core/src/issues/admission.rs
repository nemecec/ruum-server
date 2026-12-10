//! In-process admission of new error groups (card O-3a). A batch that files new groups of an
//! app waits here before it takes a connection of the small advisory lock pool:
//!
//! - one lock per app (an exact key, never a hash shard), so batches of one app queue behind
//!   each other and never behind another tenant's app;
//! - then a share of its tenant (at most `share` admissions of one tenant at once, an exact key
//!   too), so the apps of one tenant cannot take every lock connection.
//!
//! The app lock is taken first: a batch that waits for its tenant's share holds only the lock
//! of its own app, which no other tenant ever waits on (review of O-3a, finding 3).

use crate::ids::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

/// Map size at which dead entries are dropped first (it doubles with the live entries).
const SWEEP_AT: usize = 1024;

#[derive(Default)]
struct Keys {
    apps: HashMap<(TenantId, NodeId), Weak<Mutex<()>>>,
    tenants: HashMap<TenantId, Weak<Semaphore>>,
    sweep_at: usize,
}

/// See the module docs.
pub(crate) struct Admission {
    share: usize,
    keys: std::sync::Mutex<Keys>,
}

/// Held while a batch admits new groups of an app.
pub(crate) struct Entered {
    _share: OwnedSemaphorePermit,
    _app: OwnedMutexGuard<()>,
}

impl Admission {
    pub(crate) fn new(share: usize) -> Self {
        Self {
            share,
            keys: std::sync::Mutex::new(Keys::default()),
        }
    }

    fn handles(&self, tenant: TenantId, app: NodeId) -> (Arc<Mutex<()>>, Arc<Semaphore>) {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if keys.apps.len() + keys.tenants.len() >= keys.sweep_at.max(SWEEP_AT) {
            keys.apps.retain(|_, w| w.strong_count() > 0);
            keys.tenants.retain(|_, w| w.strong_count() > 0);
            keys.sweep_at = 2 * (keys.apps.len() + keys.tenants.len());
        }
        let app = match keys.apps.get(&(tenant, app)).and_then(Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(Mutex::new(()));
                keys.apps.insert((tenant, app), Arc::downgrade(&lock));
                lock
            }
        };
        let share = match keys.tenants.get(&tenant).and_then(Weak::upgrade) {
            Some(share) => share,
            None => {
                let share = Arc::new(Semaphore::new(self.share));
                keys.tenants.insert(tenant, Arc::downgrade(&share));
                share
            }
        };
        (app, share)
    }

    /// Waits for the app's lock, then for a share of its tenant. The caller bounds the wait.
    pub(crate) async fn enter(&self, tenant: TenantId, app: NodeId) -> Entered {
        let (lock, share) = self.handles(tenant, app);
        let app = lock.lock_owned().await;
        let share = share
            .acquire_owned()
            .await
            .expect("the semaphore is never closed");
        Entered {
            _share: share,
            _app: app,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Review of O-3a, finding 3: a tenant whose share is busy does not delay a batch of
    /// another tenant, also for an app that a hash shard of 64 would have put in the same
    /// shard; batches of one app queue behind each other.
    #[tokio::test]
    async fn a_busy_tenant_never_delays_another_tenant() {
        let admission = Arc::new(Admission::new(2));
        let busy = TenantId::new();
        let other = TenantId::new();
        let shard = |n: NodeId| n.0.as_u128() % 64;
        let blocked_app = NodeId::new();
        let other_app = loop {
            let n = NodeId::new();
            if shard(n) == shard(blocked_app) {
                break n;
            }
        };
        let _a = admission.enter(busy, NodeId::new()).await;
        let _b = admission.enter(busy, NodeId::new()).await;
        let waiting = {
            let admission = admission.clone();
            tokio::spawn(async move { admission.enter(busy, blocked_app).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        let entered = tokio::time::timeout(
            Duration::from_millis(500),
            admission.enter(other, other_app),
        )
        .await
        .expect("another tenant enters at once");
        // The same app of the other tenant waits for the first batch.
        let second =
            tokio::time::timeout(Duration::from_millis(50), admission.enter(other, other_app))
                .await;
        assert!(second.is_err());
        drop(entered);
        waiting.abort();
    }
}
