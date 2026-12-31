//! The instances of an app stop when it goes to the trash, and before a purge deletes its rows
//! (card TRASHSTOP).
//!
//! The ledger is the shared slot of each deployment in the store (`sandbox_slots`), not the memory of
//! a server process. So a server that started after the instance stops it too.
//!
//! - **The trash.** The hook stops the instances of the live deployment and of every open preview at
//!   once. A stop that fails is not lost: the slot stays, and the sweep of every server
//!   ([`super::sandboxes::SandboxDirectory::sweep`]) reads the slots of apps in the trash and tries
//!   again. The hook itself fails only for what neither a slot nor the record of a release start names,
//!   and the platform delivers it again. Until that next try, the later hooks of the app wait, the one
//!   of a restore too. The try then finds the app back and ends. The app itself does not wait: the gate
//!   asks the node, so a restored app runs at its next visit.
//! - **The purge** waits. It is the first hook of a purge, and the rows of the app stay until every
//!   instance has stopped, however long the runtime does not answer: the platform delivers a purge
//!   again until it succeeds. The rows are the note of what runs. Without them nothing would know the
//!   instance any more, and a copy of the note would only be a second ledger that needs the same care.
//!   Nobody sees the wait: the app is gone for everybody, and it does not run ([`super::run_gate`]).
//! - **A start that is under way** when the app goes to the trash asks the gate again after the start,
//!   and stops its own instance. A purge waits until such a start has ended or its lease has run out.
//! - **The start before a release** has no deployment yet. Its record names it
//!   ([`AppStore::open_release_start`]), so the trash, the purge and the sweep find it as they find a
//!   slot.

use super::provider::{LifecycleHook, PurgeHook};
use super::store::{AppSandbox, AppStore};
use crate::error::ErrorCode;
use crate::runtime::{
    Environment as RuntimeEnv, InstanceState, RuntimeDriver, RuntimeError, WorkloadIdentity,
};
use crate::{Error, NodeId, Result, TenantId};
use async_trait::async_trait;
use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;

/// How long one hook works on the stops: well under the time that the platform gives a hook call,
/// with the other hooks after it.
const STOP_WITHIN: Duration = Duration::from_secs(12);
/// How many deployments of the app it stops at a time.
const AT_ONCE: usize = 8;

/// The hooks of the trash and the purge that stop the instances of an app.
pub struct StopHook {
    store: Arc<dyn AppStore>,
    driver: Arc<dyn RuntimeDriver>,
    within: Duration,
}

/// What a round of stops left behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Left {
    /// May still run, and a slot or the record of a release start names it: the sweep tries again.
    in_slot: usize,
    /// May still run, and nothing names it.
    unnamed: usize,
    /// Another start is under way.
    starting: usize,
}

impl StopHook {
    pub fn new(store: Arc<dyn AppStore>, driver: Arc<dyn RuntimeDriver>) -> Self {
        Self {
            store,
            driver,
            within: STOP_WITHIN,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_time(mut self, within: Duration) -> Self {
        self.within = within;
        self
    }

    async fn stop_all(&self, tenant: TenantId, app: NodeId) -> Result<Left> {
        let list = self.store.app_sandboxes(tenant, app).await?;
        let until = tokio::time::Instant::now() + self.within;
        let left = futures::stream::iter(list)
            .map(|s| async move {
                let done = tokio::time::timeout_at(until, self.stop_one(tenant, app, &s)).await;
                let mut left = Left::default();
                if !matches!(done, Ok(Ok(()))) {
                    if let Ok(Err(e)) = &done {
                        tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %s.deployment_id, code = e.code(), "could not stop an app that is in the trash; it is tried again");
                    }
                    if s.release_start || s.instance.or(s.pending).is_some() {
                        left.in_slot = 1;
                    } else {
                        left.unnamed = 1;
                    }
                }
                left.starting =
                    usize::from(s.lease_live && (s.release_start || s.pending.is_some()));
                left
            })
            .buffer_unordered(AT_ONCE)
            .fold(Left::default(), |a, b| async move {
                Left {
                    in_slot: a.in_slot + b.in_slot,
                    unnamed: a.unnamed + b.unnamed,
                    starting: a.starting + b.starting,
                }
            })
            .await;
        Ok(left)
    }

    /// Stops every instance of one deployment, and frees its slot.
    async fn stop_one(
        &self,
        tenant: TenantId,
        app: NodeId,
        s: &AppSandbox,
    ) -> std::result::Result<(), RuntimeError> {
        use super::store::Environment;
        let identity = WorkloadIdentity {
            tenant,
            app,
            deployment: s.deployment_id,
            environment: match s.environment {
                Environment::Live => RuntimeEnv::Live,
                Environment::Preview => RuntimeEnv::Preview,
            },
        };
        let mut run = self.driver.instances_of(&identity).await?;
        for id in [s.instance, s.pending].into_iter().flatten() {
            let id = crate::runtime::InstanceId(id);
            if run.contains(&id) {
                continue;
            }
            match self.driver.status(tenant, id).await {
                // A slot can name an instance of another deployment: that one is not touched.
                Ok(st)
                    if st.identity == identity
                        && !matches!(
                            st.state,
                            InstanceState::Stopped | InstanceState::Exited(_)
                        ) =>
                {
                    run.push(id);
                }
                Ok(_) | Err(RuntimeError::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        let mut failed = None;
        for id in run {
            match self.driver.stop(tenant, id).await {
                Ok(()) | Err(RuntimeError::NotFound { .. }) => {}
                Err(e) => failed = Some(e),
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        if let Some(id) = s.instance
            && let Err(e) = self
                .store
                .clear_sandbox_instance(tenant, s.deployment_id, s.environment, id)
                .await
        {
            tracing::warn!(target: "ruum::apps", error = %e, "could not clear the slot of a stopped app; the sweep does it");
        }
        Ok(())
    }
}

fn not_all_stopped(what: &str) -> Error {
    Error::api(ErrorCode::Unavailable, what)
}

#[async_trait]
impl LifecycleHook for StopHook {
    async fn app_trashed(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        // A hook that comes late: the app is back.
        if !self.store.standing(tenant, app).await?.trashed {
            return Ok(());
        }
        let left = self.stop_all(tenant, app).await?;
        if left.unnamed > 0 {
            return Err(not_all_stopped(
                "the runtime did not stop every instance of the app; the trash hook runs again",
            ));
        }
        Ok(())
    }

    /// Nothing starts by itself: the next visit starts the app.
    async fn app_restored(&self, _tenant: TenantId, _app: NodeId) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl PurgeHook for StopHook {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        if self.stop_all(tenant, app).await? == Left::default() {
            return Ok(());
        }
        Err(not_all_stopped(
            "an instance of the app may still run; the purge waits until it has stopped",
        ))
    }
}
