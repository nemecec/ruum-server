//! Whether an app may run now: the one rule of the platform (card TRASHSTOP).
//!
//! Every way that starts an app, sends it a request, or gives it a token or a right asks the
//! [`RunGate`]. No way keeps a rule of its own. The gate looks at four things, in this order:
//!
//! 1. **The trash.** An app in the trash does not run, also when a folder above it went there, and
//!    also after a purge while its provider still ends it. The node says it, so it holds from the
//!    moment of the trash and not from the hook that follows.
//! 2. **The state of the node.** An app that is suspended, failed or deleted does not run. The state
//!    `suspended` with the reason `trashed` does not count: the node itself knows the trash, and after a
//!    restore that state stays until the hook has run. So a restored app starts at its next visit.
//! 3. **The usage caps** of the space (card I-8): the cap for previews stops the previews, the cap of
//!    the space stops everything. The level belongs to the space, not to an app. So it holds for an app
//!    that has only previews, and for one that is restored while the space is over its cap.
//! 4. **The deployment** ([`RunGate::serves`]): it is the live one of its app, or a ready preview that
//!    has not expired ([`serving`]).
//!
//! # When the database does not answer
//!
//! The gate gives an error, and each way decides:
//!
//! | Way | On an error | Why |
//! |---|---|---|
//! | a request to an instance that runs | as last known, for [`KNOWN_FOR`] | an app must not go down for a blink of the database |
//! | a start, a wake, the start of a preview, the start before a release | closed | nothing may start that the platform cannot stop: the start needs the store for its slot too |
//! | the sweep | decides nothing | a fault stops no instance; the next sweep asks again |
//! | a new workload token | an error, no refusal | the old token holds for 10 more minutes, and the driver asks again |
//! | the runtime API, calls between apps, binding tokens | closed | their answer needs the bindings of the same database; the app gets an error that it may try again |
//! | the gateway's questions about a deployment, an agent, a report, a session, a login, a partner key | closed | they decide who gets in, and the gateway keeps its answers for some seconds itself |
//!
//! # The cost
//!
//! One read by primary keys ([`AppStore::standing`]) and one look at the memory for the caps.

use super::sandboxes::serving;
use super::store::{AppRow, AppStanding, AppStore, DeploymentRow, Environment};
use crate::providers::ProviderState;
use crate::usage::service::OVER_LIMIT;
use crate::{NodeId, Result, TenantId};
use std::sync::Arc;
use std::time::Duration;

/// How long a server process goes on sending requests to a running instance after its last "yes"
/// while the database does not answer.
pub const KNOWN_FOR: Duration = Duration::from_secs(30);

/// Whether a usage cap stops the deployments of an environment of a space now (card I-8,
/// [`crate::usage::UsageService::stops`]). Memory only.
pub type CapCheck = Arc<dyn Fn(TenantId, Environment) -> bool + Send + Sync>;

/// Why an app may not run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It is in the trash, or gone.
    Trashed,
    /// Its space is over a usage cap.
    OverLimit,
    /// The platform stopped it, or this deployment does not serve.
    Stopped,
}

/// The answer of the gate. An error of the gate is neither.
pub type Verdict = std::result::Result<(), Refusal>;

/// The rule (see the module docs).
#[derive(Clone)]
pub struct RunGate {
    store: Arc<dyn AppStore>,
    caps: CapCheck,
}

impl RunGate {
    pub fn new(store: Arc<dyn AppStore>, caps: CapCheck) -> Self {
        Self { store, caps }
    }

    /// A gate without usage caps (tests).
    #[doc(hidden)]
    pub fn uncapped(store: Arc<dyn AppStore>) -> Self {
        Self::new(store, Arc::new(|_, _| false))
    }

    pub fn store(&self) -> &Arc<dyn AppStore> {
        &self.store
    }

    /// Whether a usage cap stops `env` of the space now. Memory only.
    pub fn capped(&self, tenant: TenantId, env: Environment) -> bool {
        (self.caps)(tenant, env)
    }

    /// Whether `app` is in the trash or gone.
    pub async fn in_trash(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        Ok(self.store.standing(tenant, app).await?.trashed)
    }

    /// Whether `app` takes sessions, logins and partner keys now: the whole rule but the usage caps. A
    /// visitor of an app that is over a cap still comes to the page that says so, and the app does not
    /// run behind it. The environment changes only the caps.
    pub async fn admits(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        let verdict = self.ask(tenant, app, Environment::Live).await?;
        Ok(matches!(verdict, Ok(()) | Err(Refusal::OverLimit)))
    }

    /// Whether `app` may run in `env` now, whatever its deployment.
    pub async fn ask(&self, tenant: TenantId, app: NodeId, env: Environment) -> Result<Verdict> {
        let standing = self.store.standing(tenant, app).await?;
        Ok(verdict(&standing, || self.capped(tenant, env)))
    }

    /// Whether the deployment `dep` of `app` serves now.
    pub async fn serves(&self, app: &AppRow, dep: &DeploymentRow) -> Result<Verdict> {
        if !serving(app, dep, crate::now()) {
            return Ok(Err(Refusal::Stopped));
        }
        self.ask(app.tenant_id, app.node_id, dep.environment).await
    }
}

/// Whether the trash and the state of an app let it run, whatever the usage caps say: for the stores,
/// which do not know the caps ([`super::limits::AlwaysOnPlaces`]). A cap stops the whole space, so it
/// gives the place of an app to no other one.
pub(crate) fn may_run(standing: &AppStanding) -> bool {
    verdict(standing, || false).is_ok()
}

fn verdict(standing: &AppStanding, capped: impl FnOnce() -> bool) -> Verdict {
    if standing.trashed {
        return Err(Refusal::Trashed);
    }
    match &standing.state {
        // The hook of the restore has not run yet (see the module docs).
        Some((ProviderState::Suspended, Some(reason))) if reason == "trashed" => {}
        Some((ProviderState::Suspended, Some(reason))) if reason == OVER_LIMIT => {
            return Err(Refusal::OverLimit);
        }
        Some((ProviderState::Suspended | ProviderState::Failed | ProviderState::Deleted, _)) => {
            return Err(Refusal::Stopped);
        }
        _ => {}
    }
    if capped() {
        return Err(Refusal::OverLimit);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule() {
        use ProviderState::*;
        let state = |s, r: Option<&str>| Some((s, r.map(str::to_string)));
        for (trashed, state, capped, want) in [
            (false, None, false, Ok(())),
            (false, state(Ready, None), false, Ok(())),
            (false, state(Provisioning, None), false, Ok(())),
            (false, state(Degraded, None), false, Ok(())),
            (false, state(Ready, None), true, Err(Refusal::OverLimit)),
            (true, state(Ready, None), false, Err(Refusal::Trashed)),
            // The trash comes first: an app in the trash is not "over its limit".
            (
                true,
                state(Suspended, Some(OVER_LIMIT)),
                true,
                Err(Refusal::Trashed),
            ),
            // Restored, and the hook has not run.
            (false, state(Suspended, Some("trashed")), false, Ok(())),
            (
                false,
                state(Suspended, Some("trashed")),
                true,
                Err(Refusal::OverLimit),
            ),
            (
                false,
                state(Suspended, Some(OVER_LIMIT)),
                false,
                Err(Refusal::OverLimit),
            ),
            (false, state(Suspended, None), false, Err(Refusal::Stopped)),
            (
                false,
                state(Suspended, Some("over_quota")),
                true,
                Err(Refusal::Stopped),
            ),
            (false, state(Failed, None), false, Err(Refusal::Stopped)),
            (false, state(Deleted, None), false, Err(Refusal::Stopped)),
        ] {
            let standing = AppStanding { trashed, state };
            assert_eq!(verdict(&standing, || capped), want, "{standing:?} {capped}");
        }
    }
}
