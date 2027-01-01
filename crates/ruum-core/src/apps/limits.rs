//! The workspace limits on running sandboxes and builds (card LIM-1; the person's decision of
//! 2026-12-05, item 2: no per-app cap on open previews, backlog T-129, but a limit per workspace).
//!
//! **Sandboxes.** A workspace runs at most [`WorkspaceLimits::sandboxes`] sandbox instances at
//! once, live apps and previews together. The [`super::sandboxes::SandboxDirectory`] asks the
//! store before it starts or wakes an instance ([`super::store::AppStore::admit_sandbox`]):
//! under the workspace's lock (a transaction-level advisory lock in Postgres), it counts the
//! other slots of the workspace that run, and admits the start only under the limit. What
//! counts: a slot whose `active_until` lies in the future (an admitted start or wake, moved on
//! while requests reach the instance, cleared when the directory sees the instance scaled to
//! zero, stopped or ended), or a start that holds a live lease. An idle preview or app that
//! scaled to zero does not count; its next request needs a free place again. Static apps never
//! count (they run no sandbox). At the limit the visitor gets the gateway's page "This space runs
//! the most apps it can at the same time" (`503` with `Retry-After`), and nothing starts.
//!
//! **Builds.** A workspace runs at most [`WorkspaceLimits::builds`] builds at once
//! ([`super::store::AppStore::claim_build_slot`], under the same kind of lock). A build slot
//! covers the stage `build` and the start check (stage `start`) of a node22 preview, and the
//! start before a publish. A preview whose workspace has no free build slot waits: its stage
//! `build` stays `pending` with the error `workspace_limit_reached` (hint `builds`), so the
//! person sees "Waiting for a free build slot", and it starts when a slot is free. After
//! [`WorkspaceLimits::build_wait`] it fails with the same code. A publish does not wait: it
//! answers `429 workspace_limit_reached` with `Retry-After`. A slot holds a lease that its holder
//! renews while the work runs; a replica that crashed leaves a slot that frees itself when its
//! lease runs out.
//!
//! **Always-on apps** (card LR-5b; only while the server setting `RUUM_APPS_ALWAYS_ON` is on,
//! [`super::store::AppStore::set_always_on`]). A workspace whose plan allows it keeps at most
//! [`ALWAYS_ON_APPS`] of its apps always on. [`AlwaysOnPlaces`] is the one rule: the oldest live app
//! that asks for it and may run is kept. A publish that would add one more is refused. A rollback, a
//! restore from the trash and a smaller plan are not, so the stores ask the rule again, under the
//! workspace's lock, at every admission. An app that a rollback made always on while others had every
//! place waits behind them, also when it is older ([`AlwaysOnPlaces::waits_behind`]).
//!
//! A kept app has one of the workspace's sandbox places for itself: it counts as one also while it is
//! down, so no preview and no other app takes the place. Its live version and one older version
//! together count as one, so that a release needs no free place. Each further old version that still
//! runs counts ([`old_versions_that_count`]).
//!
//! The limits are server settings (`RUUM_WORKSPACE_MAX_SANDBOXES`,
//! `RUUM_WORKSPACE_MAX_BUILDS`); a workspace may have its own (`tenants.max_sandboxes`,
//! `tenants.max_builds`, set by an operator).

use crate::error::{ApiError, Error, ErrorCode};
use crate::ids::{NodeId, TenantId};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use super::store::{Admission, AppStore, ReleaseKind};

/// The default number of sandboxes that one workspace runs at once (see the impl notes of
/// LIM-1: staging holds about 10 instances of 256 MiB next to the platform under the N-1 rule).
pub const DEFAULT_SANDBOXES: u32 = 4;
/// The default number of builds that one workspace runs at once (a build pod takes 832 MiB on
/// staging, and each server process builds one at a time).
pub const DEFAULT_BUILDS: u32 = 1;
/// The number of always-on apps that a workspace keeps (provisional: the owner decides the number and
/// the price).
pub const ALWAYS_ON_APPS: usize = 1;
/// The bounds of the settings.
pub const MAX_SANDBOXES: u32 = 10_000;
pub const MAX_BUILDS: u32 = 1_000;
/// How long a build slot is held without a renewal.
pub const BUILD_LEASE: Duration = Duration::from_secs(120);
/// How long a preview waits for a free build slot before its stage `build` fails.
pub const BUILD_WAIT: Duration = Duration::from_secs(15 * 60);
/// How often a waiting preview asks for a build slot again.
pub const BUILD_POLL: Duration = Duration::from_secs(3);
/// The `Retry-After` of a refused publish (seconds).
pub const BUILD_RETRY_AFTER: u64 = 30;

/// The limits of a workspace (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceLimits {
    /// Sandboxes that run at once.
    pub sandboxes: u32,
    /// Builds that run at once.
    pub builds: u32,
    /// How long a build slot is held without a renewal (renewed every third of it).
    pub build_lease: Duration,
    /// How long a preview waits for a free build slot.
    pub build_wait: Duration,
    /// How often a waiting preview asks again.
    pub build_poll: Duration,
}

impl Default for WorkspaceLimits {
    fn default() -> Self {
        Self {
            sandboxes: DEFAULT_SANDBOXES,
            builds: DEFAULT_BUILDS,
            build_lease: BUILD_LEASE,
            build_wait: BUILD_WAIT,
            build_poll: BUILD_POLL,
        }
    }
}

impl WorkspaceLimits {
    /// The limits of the server: `RUUM_WORKSPACE_MAX_SANDBOXES` (1 to 10000, default
    /// [`DEFAULT_SANDBOXES`]) and `RUUM_WORKSPACE_MAX_BUILDS` (1 to 1000, default
    /// [`DEFAULT_BUILDS`]). A value that does not parse or is out of bounds is an error.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut l = Self::default();
        let read = |name: &str, max: u32, default: u32| -> Result<u32, String> {
            match get(name) {
                None => Ok(default),
                Some(v) => match v.trim().parse::<u32>() {
                    Ok(n) if (1..=max).contains(&n) => Ok(n),
                    _ => Err(format!(
                        "{name} must be a number from 1 to {max}, not {v:?}"
                    )),
                },
            }
        };
        l.sandboxes = read(
            "RUUM_WORKSPACE_MAX_SANDBOXES",
            MAX_SANDBOXES,
            DEFAULT_SANDBOXES,
        )?;
        l.builds = read("RUUM_WORKSPACE_MAX_BUILDS", MAX_BUILDS, DEFAULT_BUILDS)?;
        Ok(l)
    }
}

/// The answer when a workspace limit refuses at once (a publish): `429 workspace_limit_reached`
/// with `Retry-After`, the limit's name as the hint and the limit in `details`.
pub fn limit_reached(kind: &'static str, limit: u32) -> Error {
    let message = match kind {
        "sandboxes" => "this space runs the most apps that it can run at the same time",
        _ => "this space runs the most builds that it can run at the same time",
    };
    Error::Api(
        ApiError::new(ErrorCode::WorkspaceLimitReached, message)
            .with_hint(kind)
            .with_details(serde_json::json!({ "limit": limit }))
            .with_retry_after(BUILD_RETRY_AFTER),
    )
}

/// The apps of a workspace that ask to be always on, and which of them are kept (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlwaysOnPlaces {
    /// The plan of the workspace allows it.
    pub allowed: bool,
    /// The live apps that ask for it, and whether each may run now (the trash and its state,
    /// [`super::run_gate`]). Oldest first; after them the ones that wait behind others
    /// ([`Self::waits_behind`]), the longest wait first.
    pub apps: Vec<(NodeId, bool)>,
}

impl AlwaysOnPlaces {
    /// The apps that are kept: each has a place of its own.
    pub fn kept(&self) -> Vec<NodeId> {
        self.apps
            .iter()
            .filter(|(_, may_run)| self.allowed && *may_run)
            .map(|(app, _)| *app)
            .take(ALWAYS_ON_APPS)
            .collect()
    }

    /// Whether `app` may get a live version that asks to be always on: `403 plan_limit_reached` when
    /// other apps have every place. An app whose live version asks for it already adds nothing. A
    /// rollback, of a person or automatic, always goes through: in an incident a working version matters
    /// more. An app that is not kept then sleeps like every other one.
    pub fn admit_release(&self, app: NodeId, kind: ReleaseKind) -> Result<(), Error> {
        if kind == ReleaseKind::Rollback {
            return Ok(());
        }
        if !self.allowed {
            return Err(always_on_refused(
                "the plan of this space has no always-on apps",
                0,
            ));
        }
        let asks = |a: &(NodeId, bool)| a.0 == app;
        let others = self.apps.iter().filter(|a| a.1 && !asks(a)).count();
        if others >= ALWAYS_ON_APPS && !self.apps.iter().any(asks) {
            return Err(always_on_refused(
                "another app of this space is always on already",
                ALWAYS_ON_APPS,
            ));
        }
        Ok(())
    }

    /// Whether a release that makes `app` always on now puts it behind the apps that have every place.
    /// Asked before the switch. The store keeps the time of the first such release until the app is kept.
    pub fn waits_behind(&self, app: NodeId) -> bool {
        let kept = self.kept();
        kept.len() >= ALWAYS_ON_APPS && !kept.contains(&app)
    }
}

/// How many of the `old` running versions of a kept app, those that are not live, count as sandboxes of
/// the workspace: all but one. So with its live version at most two instances of it run on one place,
/// however fast it is published.
pub(crate) fn old_versions_that_count(old: usize) -> usize {
    old.saturating_sub(1)
}

/// The answer to a release that waited too long for a lock while it is counted: nothing went live, and
/// the same call can be sent again. But the approval of an agent is used then, as after every failed
/// release ([`super::approvals`]), so the agent asks for a new one.
pub(crate) fn space_busy() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this space is busy with another change right now; nothing went live",
        )
        .with_hint("send the same call again in a few seconds; when it used an approval_id, leave that out and ask for a new approval")
        .with_details(serde_json::json!({ "reason": "space_busy" }))
        .with_retry_after(5),
    )
}

/// It does not name the other app: the caller may not see it.
fn always_on_refused(why: &str, limit: usize) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::PlanLimitReached, why)
            .with_hint("set resources.min_instances to 0: the app then sleeps when nobody uses it, and starts at the next visit")
            .with_details(serde_json::json!({ "limit": "always_on_apps", "max": limit })),
    )
}

/// What the store knows of a live always-on app ([`AppStore::always_on_standing`]), for its status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlwaysOnStanding {
    /// The plan of the workspace allows it.
    pub allowed: bool,
    /// It is one of [`AlwaysOnPlaces::kept`].
    pub kept: bool,
    /// Its instance runs or starts.
    pub up: bool,
    /// The other apps and previews of the workspace run in every place, so it cannot start.
    pub full: bool,
    /// The crashes in a row at the last restart, and the time since ([`super::store::RestartPolicy`]).
    pub last_restart: Option<(u32, Duration)>,
}

/// A held build slot (see the module docs). Its lease is renewed in a task while it lives;
/// dropping it frees the slot. When the lease is lost (the store said so, or no renewal
/// succeeded for a whole lease), [`Self::lost`] resolves: the holder stops its work, because
/// another build may have taken the place (Kimi review of LIM-1, finding 1). The start check
/// takes the slot into its cleanup, so the slot is freed only once its instance is stopped
/// ([`super::deployments::node22`]).
pub(crate) struct BuildSlot {
    store: Arc<dyn AppStore>,
    tenant: TenantId,
    deployment: Uuid,
    token: Uuid,
    renew: Option<tokio::task::JoinHandle<()>>,
    lost: tokio::sync::watch::Receiver<bool>,
    /// Set by the drop before it stops the renewal, so its end is not taken as a loss.
    released: Arc<std::sync::atomic::AtomicBool>,
}

impl BuildSlot {
    /// Claims a build slot of `deployment` once. `Ok(Err(limit))` when the workspace has none
    /// free.
    pub(crate) async fn claim(
        store: Arc<dyn AppStore>,
        limits: &WorkspaceLimits,
        tenant: TenantId,
        deployment: Uuid,
    ) -> crate::Result<Result<Self, u32>> {
        let token = Uuid::now_v7();
        match store
            .claim_build_slot(tenant, deployment, token, limits.build_lease, limits.builds)
            .await?
        {
            Admission::Full { limit } => Ok(Err(limit)),
            Admission::Admitted => {
                let every = (limits.build_lease / 3).max(Duration::from_millis(10));
                let lease = limits.build_lease;
                let renewing = store.clone();
                let (lost_tx, lost) = tokio::sync::watch::channel(false);
                let lost_tx = Arc::new(lost_tx);
                let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
                // Says "lost" when the task ends in any other way than the slot's drop (a
                // panic included).
                struct Watch {
                    tx: Arc<tokio::sync::watch::Sender<bool>>,
                    released: Arc<std::sync::atomic::AtomicBool>,
                }
                impl Drop for Watch {
                    fn drop(&mut self) {
                        if !self.released.load(std::sync::atomic::Ordering::SeqCst) {
                            let _ = self.tx.send(true);
                        }
                    }
                }
                let watch = Watch {
                    tx: lost_tx.clone(),
                    released: released.clone(),
                };
                // The work stops before the lease can run out: a third of it is left for the
                // dropped build or start check to clean up (Kimi re-check of LIM-1).
                let give_up = lease.saturating_sub(lease / 3);
                let renew = tokio::spawn(async move {
                    let _watch = watch;
                    let mut tick = tokio::time::interval(every);
                    tick.tick().await;
                    // The lease runs from the last successful renewal (or the claim).
                    let mut renewed = tokio::time::Instant::now();
                    loop {
                        tick.tick().await;
                        // Every renewal ends at the deadline: a stalled store call never keeps
                        // the work going past it.
                        let deadline = renewed + give_up;
                        match tokio::time::timeout_at(
                            deadline,
                            renewing.renew_build_slot(tenant, deployment, token, lease),
                        )
                        .await
                        {
                            Ok(Ok(true)) => renewed = tokio::time::Instant::now(),
                            Ok(Ok(false)) => {
                                tracing::warn!(target: "ruum::apps", %tenant, %deployment,
                                    "a build slot was lost (its lease ran out); its work stops");
                                return;
                            }
                            Ok(Err(e)) => {
                                tracing::warn!(target: "ruum::apps", %tenant, error = %e,
                                    "could not renew a build slot; the next tick tries again");
                            }
                            Err(_) => {}
                        }
                        if renewed.elapsed() >= give_up {
                            tracing::warn!(target: "ruum::apps", %tenant, %deployment,
                                "a build slot could not be renewed in time; its work stops");
                            return;
                        }
                    }
                });
                Ok(Ok(Self {
                    store,
                    tenant,
                    deployment,
                    token,
                    renew: Some(renew),
                    lost,
                    released,
                }))
            }
        }
    }
}

impl BuildSlot {
    /// Resolves when the lease of the slot is lost; never while it is held.
    pub(crate) fn lost(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.lost.clone();
        async move {
            if rx.wait_for(|l| *l).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

impl Drop for BuildSlot {
    fn drop(&mut self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(r) = self.renew.take() {
            r.abort();
        }
        // A lost slot is not released: what is left of its lease is the time the dropped work
        // has to clean up before another claim can count the place (Kimi re-check 3).
        if *self.lost.borrow() {
            return;
        }
        let (store, tenant, deployment, token) =
            (self.store.clone(), self.tenant, self.deployment, self.token);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Err(e) = store.release_build_slot(tenant, deployment, token).await {
                    tracing::warn!(target: "ruum::apps", %tenant, error = %e,
                        "could not free a build slot; its lease runs out");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The limit of always-on apps at a release (card LR-5b).
    #[test]
    fn a_release_adds_no_second_always_on_app() {
        use ReleaseKind::{Publish, Rollback};
        let (a, b) = (NodeId::new(), NodeId::new());
        let places = |allowed, apps: &[(NodeId, bool)]| AlwaysOnPlaces {
            allowed,
            apps: apps.to_vec(),
        };
        for (places, kind, ok) in [
            (places(true, &[]), Publish, true),
            (places(true, &[(a, true)]), Publish, false),
            // A working version matters more.
            (places(true, &[(a, true)]), Rollback, true),
            // The other app is in the trash.
            (places(true, &[(a, false)]), Publish, true),
            // It asked for it already.
            (places(true, &[(a, true), (b, true)]), Publish, true),
            (places(false, &[]), Publish, false),
            (places(false, &[(a, true)]), Rollback, true),
        ] {
            let got = places.admit_release(b, kind);
            assert_eq!(got.is_ok(), ok, "{places:?} {kind:?}");
        }
        assert_eq!(places(true, &[(a, false), (b, true)]).kept(), [b]);
        assert_eq!(places(true, &[(a, true), (b, true)]).kept(), [a]);
        assert_eq!(places(false, &[(a, true)]).kept(), []);
        for (places, behind) in [
            (places(true, &[(a, true)]), true),
            (places(true, &[(a, true), (b, true)]), true),
            (places(true, &[(b, true), (a, true)]), false),
            (places(true, &[(a, false)]), false),
            (places(true, &[]), false),
            (places(false, &[(a, true)]), false),
        ] {
            assert_eq!(places.waits_behind(b), behind, "{places:?}");
        }
        assert_eq!([0, 1, 2, 5].map(old_versions_that_count), [0, 0, 1, 4]);
    }

    #[test]
    fn the_settings_have_bounds() {
        let none = |_: &str| None;
        assert_eq!(
            WorkspaceLimits::from_lookup(none).unwrap(),
            WorkspaceLimits::default()
        );
        let set = |s: &'static str, b: &'static str| {
            move |k: &str| match k {
                "RUUM_WORKSPACE_MAX_SANDBOXES" => Some(s.to_string()),
                "RUUM_WORKSPACE_MAX_BUILDS" => Some(b.to_string()),
                _ => None,
            }
        };
        let l = WorkspaceLimits::from_lookup(set("12", " 3 ")).unwrap();
        assert_eq!((l.sandboxes, l.builds), (12, 3));
        for (s, b) in [
            ("0", "1"),
            ("1", "0"),
            ("10001", "1"),
            ("1", "1001"),
            ("x", "1"),
        ] {
            assert!(WorkspaceLimits::from_lookup(set(s, b)).is_err(), "{s} {b}");
        }
    }

    /// Finding 1 of the Kimi review: a slot whose renewal is refused (here: its deployment and
    /// so its slot are gone) says so, and its work can stop; a held slot never says so.
    #[tokio::test]
    async fn a_lost_lease_is_signalled() {
        use crate::apps::store::conformance::{app, ctx, deployment};
        use crate::apps::store::memory::MemoryAppStore;
        use crate::apps::store::{DeploymentState, Environment};
        let store: Arc<dyn AppStore> = Arc::new(MemoryAppStore::new(None));
        let (t, u, n) = (TenantId::new(), crate::UserId::new(), crate::NodeId::new());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, "lost-lease"))
            .await
            .unwrap()
            .unwrap();
        let d = store
            .insert_deployment(
                &c,
                deployment(n, Environment::Preview, DeploymentState::Running),
            )
            .await
            .unwrap()
            .id;
        let limits = WorkspaceLimits {
            build_lease: Duration::from_millis(150),
            ..WorkspaceLimits::default()
        };
        let slot = BuildSlot::claim(store.clone(), &limits, t, d)
            .await
            .unwrap()
            .unwrap();
        // Held and renewed: not lost after several leases.
        assert!(
            tokio::time::timeout(Duration::from_millis(600), slot.lost())
                .await
                .is_err()
        );
        store.remove_app(t, n).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), slot.lost())
            .await
            .expect("the lost lease is signalled");
    }

    #[test]
    fn a_refusal_names_its_limit() {
        let Error::Api(e) = limit_reached("builds", 2) else {
            panic!("an API error")
        };
        assert_eq!(e.code, ErrorCode::WorkspaceLimitReached);
        assert_eq!(e.code.http_status(), 429);
        assert_eq!(e.hint.as_deref(), Some("builds"));
        assert_eq!(e.details.as_deref().unwrap()["limit"], 2);
        assert_eq!(e.retry_after, Some(BUILD_RETRY_AFTER));
    }
}
