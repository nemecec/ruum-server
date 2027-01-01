//! Always-on apps: the keeper (card LR-5a, `docs/STEP3.md` "Always-on apps"). Behind the server
//! setting `RUUM_APPS_ALWAYS_ON`, which is off by default. Then no keeper runs, and an app that asks to be
//! always on sleeps like every other one.
//!
//! An always-on instance keeps its idle timer. The keeper of every server process looks at the
//! always-on apps every [`KeeperSettings::every`] and touches their running instances. So the safe
//! state is "it ends": when nobody keeps an instance (a retired version, a keeper that is off), it
//! ends after its idle time.
//!
//! - **What may run is not decided here.** [`crate::apps::run_gate::RunGate`] says it (the trash, the
//!   state of the app, the usage caps), and the directory asks the gate again before and after each
//!   start. So the stop at the trash or a purge wins over a start of the keeper that is under way.
//! - **Which apps are kept.** The plan of the workspace must allow it, and only the first
//!   [`KeeperSettings::per_workspace`] of its always-on apps that may run are kept, oldest first. This is
//!   asked in every round and again right before a start. So a restore, a rollback or a smaller plan does
//!   not go around the limit. An app that may not run now takes no place. Previews are never kept. An app
//!   that a rollback made always on while another one had the place waits behind it.
//!   [`crate::apps::limits::AlwaysOnPlaces`] is the same rule for the counts of the store.
//! - **One instance.** There is no lock between the servers. A touch can come twice without harm, and a
//!   start goes through the flight and the shared slot of the directory, as a request does.
//! - **Waits.** An app that crashes waits as for requests
//!   ([`crate::apps::store::RestartPolicy`], in the shared slot). A start that fails, or an instance that
//!   is replaced because it stays unhealthy, waits the same times in this process.
//! - **At most [`KeeperSettings::starts`] starts at a time in a process.** The others wait in turn, and
//!   each asks again whether it is still wanted when its turn comes. A start that takes longer than
//!   [`KeeperSettings::turn`] goes on without its turn, so the slow apps of one workspace do not hold up
//!   the others.
//! - **The end of the server** ([`Rounds`]): no round and no start begins after the stop signal, also no
//!   start that waited for its turn. A start that runs may end within the grace time, also one that
//!   goes on without its turn. The keeper of another server, or of the next one, goes on.
//! - **At most [`KeeperSettings::together`] starts that go on in a process**, with and without a turn. Each
//!   holds its place to its end, which the limit of a flight gives (about a minute). While every place is
//!   taken, no start of an always-on app begins here. The apps wait in the order in which they came, and
//!   each is asked again when its place comes. Visitors start an app as before, and so do the other servers.
//! - **An error of the store or the runtime** decides nothing for that workspace in this round.
//!
//! A pod on a lost node counts as running until Kubernetes deletes it and its time has passed; then the
//! driver reports it as ended (card SANDBOX-2), and the keeper starts a new one.

use super::deployments::runs::{Rounds, Working};
use super::sandboxes::{SandboxDirectory, Seen, is_sandbox};
use super::store::{AlwaysOn, AppStore, Environment};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use crate::runtime::InstanceId;
use crate::{NodeId, Result, TenantId};
use futures::StreamExt;
use futures::future::BoxFuture;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use uuid::Uuid;

/// How many always-on apps one read gives.
const PAGE: u32 = 100;
/// How many workspaces a round looks at together (each takes at most one connection of the pool).
const TOGETHER: usize = 4;
/// How often a process logs how many apps it keeps and how often they started.
const REPORT_EVERY: Duration = Duration::from_secs(3600);

/// Whether the plan of a workspace allows always-on apps
/// ([`crate::apps::AppService::always_on_plans`]).
pub type PlanAllows = Arc<dyn Fn(TenantId) -> BoxFuture<'static, Result<bool>> + Send + Sync>;

/// Whether a manifest asks that an instance always runs: a server app with
/// `resources.min_instances` above 0.
pub fn asks_always_on(manifest: Option<&Value>) -> bool {
    is_sandbox(manifest) && manifest.is_some_and(min_instances_above_zero)
}

/// Whether `resources.min_instances` is above 0: the one reading of it, as the statement of
/// [`AppStore::always_on_apps`] reads it. The schema takes `1.0` for an integer, so it is not read with
/// `as_u64`.
pub(crate) fn min_instances_above_zero(manifest: &Value) -> bool {
    manifest
        .pointer("/resources/min_instances")
        .and_then(Value::as_f64)
        .is_some_and(|n| n > 0.0)
}

/// The numbers of the keeper (provisional, not measured).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeeperSettings {
    /// The time between two rounds.
    pub every: Duration,
    /// How often a healthy instance is touched: a touch can write its whole record to Kubernetes.
    pub touch_every: Duration,
    /// How long this process sees an instance unhealthy before it replaces it. Under 5 minutes (a short idle
    /// time), an instance on a node that does not answer can be replaced before Kubernetes gives it up.
    pub unhealthy_for: Duration,
    /// Starts at a time in this process.
    pub starts: usize,
    /// How long a start keeps its turn. A slower one goes on, and the next app has the turn.
    pub turn: Duration,
    /// Starts that go on in this process, the ones without a turn too.
    pub together: usize,
    /// Always-on apps of one workspace.
    pub per_workspace: usize,
}

impl KeeperSettings {
    /// For instances that scale to zero after `idle`: a touch at least every fifth of it, and an unhealthy
    /// instance, which is not touched, is replaced before it sleeps.
    pub fn for_idle(idle: Duration) -> Self {
        Self {
            every: Duration::from_secs(30),
            touch_every: Duration::from_secs(180).min(idle / 5),
            unhealthy_for: Duration::from_secs(300).min(idle / 2),
            starts: 5,
            turn: Duration::from_secs(10),
            together: 20,
            per_workspace: super::limits::ALWAYS_ON_APPS,
        }
    }
}

/// What this process remembers of a kept app.
#[derive(Default)]
struct Memory {
    touched: Option<Instant>,
    /// The instance that is unhealthy, and since when.
    unhealthy: Option<(InstanceId, Instant)>,
    /// Failed starts and replaced unhealthy instances in a row.
    failures: u32,
    not_before: Option<Instant>,
    /// The crashed instance that the log names already.
    crashed: Option<InstanceId>,
    /// A start of it waits for its turn, or runs.
    queued: bool,
    /// A start of it goes on, with or without its turn. No round starts it again before the answer of
    /// this start set its wait.
    starting: bool,
}

struct Inner {
    directory: SandboxDirectory,
    plan: PlanAllows,
    settings: KeeperSettings,
    starts: Semaphore,
    rounds: Rounds,
    together: Arc<Semaphore>,
    apps: Mutex<HashMap<AlwaysOn, Memory>>,
}

/// The keeper (see the module docs).
#[derive(Clone)]
pub struct Keeper {
    inner: Arc<Inner>,
}

impl Keeper {
    /// `rounds`: of the server that it runs in ([`crate::apps::AppService::rounds`]).
    pub fn new(
        directory: SandboxDirectory,
        plan: PlanAllows,
        settings: KeeperSettings,
        rounds: Rounds,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                directory,
                plan,
                starts: Semaphore::new(settings.starts),
                together: Arc::new(Semaphore::new(settings.together)),
                settings,
                rounds,
                apps: Mutex::default(),
            }),
        }
    }

    /// Runs [`Self::round`] until the server stops. The first one comes after a random part of the time
    /// between two rounds, so the servers do not all ask at the same moment.
    pub async fn run(self) {
        let every = self.inner.settings.every;
        let rounds = &self.inner.rounds;
        let mut wait = every.mul_f64(rand::random::<f64>());
        let mut reported = Instant::now();
        while rounds.pause(wait).await {
            let began = Instant::now();
            // A round only looks and touches; its starts are counted by themselves.
            let Some(kept) = rounds.cut(self.round()).await else {
                return;
            };
            wait = every.saturating_sub(began.elapsed());
            if reported.elapsed() >= REPORT_EVERY {
                reported = Instant::now();
                let runs = self.inner.directory.always_on_runs();
                tracing::info!(target: "ruum::apps", kept, starts = runs.starts, wakes = runs.wakes, "always-on apps, and their starts and wakes since this server started");
            }
        }
    }

    /// Looks at every always-on app once. It does not wait for the starts that it begins. The count of
    /// the apps that it keeps.
    pub async fn round(&self) -> usize {
        let store = self.inner.store();
        let mut after = None;
        // The apps of the last workspace of a page: the next page can have more of them.
        let mut open: Vec<AlwaysOn> = Vec::new();
        let mut kept = HashSet::new();
        // Whether every workspace answered: then what this process remembers of other apps can go.
        let mut complete = true;
        loop {
            let page = match store.always_on_apps(after, PAGE).await {
                Ok(page) => page,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", error = %e, "the always-on apps cannot be read; the next round tries again");
                    return kept.len();
                }
            };
            let last = page.len() < PAGE as usize;
            after = page.last().map(|a| (a.tenant_id, a.app_id));
            open.extend(page);
            let hold = match open.last() {
                Some(l) if !last => open
                    .iter()
                    .position(|a| a.tenant_id == l.tenant_id)
                    .unwrap_or(0),
                _ => open.len(),
            };
            let rest = open.split_off(hold);
            let workspaces: Vec<Vec<AlwaysOn>> = std::mem::replace(&mut open, rest)
                .chunk_by(|a, b| a.tenant_id == b.tenant_id)
                .map(<[AlwaysOn]>::to_vec)
                .collect();
            let mut answers = futures::stream::iter(workspaces)
                .map(|apps| self.inner.clone().workspace(apps))
                .buffer_unordered(TOGETHER);
            while let Some(answer) = answers.next().await {
                match answer {
                    Ok(chosen) => kept.extend(chosen),
                    Err(e) => {
                        complete = false;
                        tracing::warn!(target: "ruum::apps", error = %e, "the always-on apps of a workspace cannot be looked at; the next round tries again");
                    }
                }
            }
            if last {
                break;
            }
        }
        if complete {
            let mut apps = self.inner.apps.lock().expect("keeper lock");
            apps.retain(|a, m| m.queued || m.starting || kept.contains(a));
        }
        kept.len()
    }
}

impl Inner {
    fn store(&self) -> &Arc<dyn AppStore> {
        self.directory.gate().store()
    }

    /// Looks at the always-on `apps` of one workspace. The ones that are kept.
    async fn workspace(self: Arc<Self>, apps: Vec<AlwaysOn>) -> Result<Vec<AlwaysOn>> {
        let chosen = self.choose(&apps).await?;
        for app in &chosen {
            self.keep(*app).await?;
        }
        Ok(chosen)
    }

    /// Which of the always-on `apps` of one workspace, oldest first, are kept.
    async fn choose(&self, apps: &[AlwaysOn]) -> Result<Vec<AlwaysOn>> {
        let mut chosen = Vec::new();
        let Some(first) = apps.first() else {
            return Ok(chosen);
        };
        if !(self.plan)(first.tenant_id).await? {
            return Ok(chosen);
        }
        let mut apps = apps.to_vec();
        if let Some(places) = self.store().always_on_places(first.tenant_id).await? {
            // The order of the store, which counts by it.
            let turn = |a: &AlwaysOn| places.apps.iter().position(|p| p.0 == a.app_id);
            apps.sort_by_key(|a| turn(a).unwrap_or(usize::MAX));
        }
        for app in &apps {
            if chosen.len() >= self.settings.per_workspace {
                break;
            }
            // The app, not this deployment: a release since the list was read must not give the place
            // of the app to the next one.
            let gate = self.directory.gate();
            if gate
                .ask(app.tenant_id, app.app_id, Environment::Live)
                .await?
                .is_ok()
            {
                chosen.push(*app);
            }
        }
        Ok(chosen)
    }

    /// Whether `app` is still one that is kept.
    async fn still_chosen(&self, app: AlwaysOn) -> Result<bool> {
        // Every page: the app that the store keeps can be the last one by its ID.
        let mut after = (app.tenant_id, NodeId(Uuid::nil()));
        let mut apps = Vec::new();
        loop {
            let page = self.store().always_on_apps(Some(after), PAGE).await?;
            let read = page.len();
            apps.extend(page.into_iter().filter(|a| a.tenant_id == app.tenant_id));
            match apps.last() {
                Some(l) if read == PAGE as usize && l.app_id > after.1 => after.1 = l.app_id,
                _ => break,
            }
        }
        Ok(self.choose(&apps).await?.contains(&app))
    }

    async fn keep(self: &Arc<Self>, app: AlwaysOn) -> Result<()> {
        let seen = self.directory.look(&live(app)).await?;
        if !matches!(
            seen,
            Seen::Running {
                unhealthy: true,
                ..
            }
        ) {
            // The same instance can sleep and wake: its time begins again.
            self.with(app, |m| m.unhealthy = None);
        }
        match seen {
            Seen::MayNotRun | Seen::Starting => Ok(()),
            Seen::Running {
                id,
                unhealthy: true,
            } => {
                if self.unhealthy_too_long(app, id) {
                    self.queue(app);
                }
                Ok(())
            }
            Seen::Running { .. } => self.touch(app).await,
            Seen::Down => {
                self.queue(app);
                Ok(())
            }
        }
    }

    fn with<T>(&self, app: AlwaysOn, f: impl FnOnce(&mut Memory) -> T) -> T {
        f(self
            .apps
            .lock()
            .expect("keeper lock")
            .entry(app)
            .or_default())
    }

    /// Notes that `id` is unhealthy now. Whether it is so for [`KeeperSettings::unhealthy_for`].
    ///
    /// The time is not shorter than the 5 minutes that Kubernetes normally gives a node that does not
    /// answer. Then the pod is being deleted, which is not "unhealthy", and the rule of the driver for
    /// lost nodes decides. That is not sure: Kubernetes deletes later, or not at all, while many nodes do
    /// not answer. Then the keeper replaces the instance first, and an old process that is only cut off
    /// can still write to its database for a while.
    fn unhealthy_too_long(&self, app: AlwaysOn, id: InstanceId) -> bool {
        self.with(app, |m| {
            let now = Instant::now();
            let since = match m.unhealthy {
                Some((of, since)) if of == id => since,
                _ => now,
            };
            m.unhealthy = Some((id, since));
            now - since >= self.settings.unhealthy_for
        })
    }

    /// Moves the idle time of a healthy instance on, and its place under the workspace limit, as an
    /// open connection does. An instance without a place is not touched.
    async fn touch(&self, app: AlwaysOn) -> Result<()> {
        let due = self.with(app, |m| {
            (m.failures, m.not_before) = (0, None);
            m.touched
                .is_none_or(|t| t.elapsed() >= self.settings.touch_every)
        });
        if due && self.directory.active(&live(app)).await? {
            self.with(app, |m| m.touched = Some(Instant::now()));
        }
        Ok(())
    }

    /// Starts `app` in the background when its turn comes, unless it waits already or failed a short
    /// time ago.
    fn queue(self: &Arc<Self>, app: AlwaysOn) {
        let go = self.with(app, |m| {
            let go = !m.queued && !m.starting && m.not_before.is_none_or(|t| t <= Instant::now());
            m.queued |= go;
            go
        });
        if !go {
            return;
        }
        struct Turn(Arc<Inner>, AlwaysOn);
        impl Drop for Turn {
            fn drop(&mut self) {
                let mut apps = self.0.apps.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = apps.get_mut(&self.1) {
                    m.queued = false;
                }
            }
        }
        let turn = Turn(self.clone(), app);
        tokio::spawn(async move {
            let me = &turn.0;
            // The place first: who waits for one keeps no turn from the others.
            let place = me.together.clone().acquire_owned().await;
            let place = place.expect("never closed");
            let _permit = me.starts.acquire().await.expect("never closed");
            // Counted from here: the server waits for a start that runs, not for one in the queue.
            let Some(working) = me.rounds.begin() else {
                return;
            };
            if let Err(e) = me.start(app, place, working).await {
                tracing::warn!(target: "ruum::apps", tenant = %app.tenant_id, app = %app.app_id, error = %e, "an always-on app cannot be started now; the next round tries again");
            }
        });
    }

    /// Starts `app`, or replaces its unhealthy instance. It waited for its turn, so everything is asked
    /// again. `place`: of [`KeeperSettings::together`], held until the start ends. `working` counts the
    /// start to its end, also after its turn.
    async fn start(
        self: &Arc<Self>,
        app: AlwaysOn,
        place: OwnedSemaphorePermit,
        working: Working,
    ) -> Result<()> {
        if !self.still_chosen(app).await? {
            return Ok(());
        }
        let q = live(app);
        match self.directory.look(&q).await? {
            Seen::Down => {}
            Seen::Running {
                id,
                unhealthy: true,
            } if self.unhealthy_too_long(app, id) => {
                tracing::warn!(target: "ruum::apps", tenant = %app.tenant_id, app = %app.app_id, "an always-on app stays unhealthy; its instance is replaced");
                self.failed(app);
                if !self.directory.stop_unhealthy(&q, id).await {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        // In a task of its own: a slow start goes on when its turn ends. What must last as long as the
        // start belongs in here.
        struct Starting(
            Arc<Inner>,
            AlwaysOn,
            #[allow(dead_code)] OwnedSemaphorePermit,
        );
        impl Drop for Starting {
            fn drop(&mut self) {
                let mut apps = self.0.apps.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = apps.get_mut(&self.1) {
                    m.starting = false;
                }
            }
        }
        self.with(app, |m| m.starting = true);
        let starting = Starting(self.clone(), app, place);
        let start = tokio::spawn(async move {
            let _working = working;
            let me = &starting.0;
            if let Err(e) = me.start_to_the_end(app).await {
                tracing::warn!(target: "ruum::apps", tenant = %app.tenant_id, app = %app.app_id, error = %e, "the start of an always-on app failed; the next round tries again");
            }
        });
        // Late or not, the task says itself how the start ended.
        let _ = tokio::time::timeout(self.settings.turn, start).await;
        Ok(())
    }

    async fn start_to_the_end(&self, app: AlwaysOn) -> Result<()> {
        let q = live(app);
        match self.directory.start_now(&q).await? {
            // The start touched it.
            UpstreamAnswer::Ready { .. } => self.with(app, |m| m.touched = Some(Instant::now())),
            // The next round tries again: when a place is free, or the image is there.
            UpstreamAnswer::OverLimit => {}
            UpstreamAnswer::Starting if self.directory.image_heals(&q) => {}
            // The waits of a crash loop are in the shared slot.
            UpstreamAnswer::Crashed => {
                let id = self.directory.instance_of(&q);
                if self.with(app, |m| std::mem::replace(&mut m.crashed, id) == id) {
                    return Ok(());
                }
                tracing::warn!(target: "ruum::apps", tenant = %app.tenant_id, app = %app.app_id, "an always-on app crashed; it starts again after a wait that grows");
            }
            UpstreamAnswer::Starting | UpstreamAnswer::NotRunning => self.failed(app),
        }
        Ok(())
    }

    /// The next start of `app` waits: each time longer, up to the last wait of the policy.
    fn failed(&self, app: AlwaysOn) {
        let waits = self.directory.restarts().crash;
        let (failures, wait) = self.with(app, |m| {
            let wait = waits[(m.failures as usize).min(waits.len() - 1)];
            m.failures = m.failures.saturating_add(1);
            m.not_before = Some(Instant::now() + wait);
            (m.failures, wait)
        });
        tracing::warn!(target: "ruum::apps", tenant = %app.tenant_id, app = %app.app_id, failures, wait_s = wait.as_secs(), "an always-on app did not come up in time, or was unhealthy; its next start waits");
    }
}

fn live(app: AlwaysOn) -> UpstreamQuery {
    UpstreamQuery {
        tenant_id: app.tenant_id,
        app_id: app.app_id,
        deployment_id: app.deployment_id,
        environment: AppEnv::Live,
    }
}

impl crate::apps::AppService {
    /// [`PlanAllows`] by the plans of the workspaces.
    pub fn always_on_plans(self: &Arc<Self>) -> PlanAllows {
        // Weak: the store of the service can hold it.
        let me = Arc::downgrade(self);
        Arc::new(move |tenant| {
            let me = me.clone();
            Box::pin(async move {
                match me.upgrade() {
                    Some(me) => Ok(me.plan_limits(tenant).await?.always_on),
                    None => Ok(false),
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserId;
    use crate::apps::run_gate::RunGate;
    use crate::apps::store::conformance;
    use crate::apps::store::memory::MemoryAppStore;
    use crate::identity::VerifiedLogin;
    use crate::runtime::{MemoryDriver, MemoryRegistry, MemoryUsage};
    use serde_json::json;

    #[test]
    fn a_manifest_asks_for_it() {
        for (manifest, asks) in [
            (json!({ "runtime": "node22" }), false),
            (
                json!({ "runtime": "node22", "resources": { "min_instances": 0 } }),
                false,
            ),
            (
                json!({ "runtime": "node22", "resources": { "min_instances": 1 } }),
                true,
            ),
            (
                json!({ "runtime": "static", "resources": { "min_instances": 1 } }),
                false,
            ),
            (json!({ "resources": { "min_instances": 1 } }), false),
            (
                json!({ "runtime": "node22", "resources": { "min_instances": 1.0 } }),
                true,
            ),
            (
                json!({ "runtime": "node22", "resources": { "min_instances": 0.0 } }),
                false,
            ),
            (
                json!({ "runtime": "node22", "resources": { "min_instances": true } }),
                false,
            ),
        ] {
            assert_eq!(asks_always_on(Some(&manifest)), asks, "{manifest}");
        }
        assert!(!asks_always_on(None));
    }

    /// The numbers of the design (section 9). A round and a touch fit into the idle time several times.
    #[test]
    fn the_numbers_fit_the_idle_time() {
        let s = |n| Duration::from_secs(n);
        let numbers = KeeperSettings::for_idle(s(900));
        let want = KeeperSettings {
            every: s(30),
            touch_every: s(180),
            unhealthy_for: s(300),
            starts: 5,
            turn: s(10),
            together: 20,
            per_workspace: 1,
        };
        assert_eq!(numbers, want);
        let short = KeeperSettings::for_idle(s(300));
        assert_eq!((short.touch_every, short.unhealthy_for), (s(60), s(150)));
    }

    /// A release after the list was read does not give the place of the app to the next one.
    #[tokio::test]
    async fn a_release_does_not_give_the_place_away() {
        let store = Arc::new(MemoryAppStore::new(None));
        let (tenant, user) = (TenantId::new(), UserId::new());
        let mut apps = Vec::new();
        for slug in ["keeper-a", "keeper-b"] {
            let app_id = NodeId::new();
            store
                .insert_app(
                    &conformance::ctx(tenant, user),
                    conformance::app(app_id, slug),
                )
                .await
                .unwrap()
                .unwrap();
            apps.push(AlwaysOn {
                tenant_id: tenant,
                app_id,
                deployment_id: Uuid::now_v7(),
            });
        }
        let driver = MemoryDriver::new(MemoryRegistry::new(), Arc::new(MemoryUsage::new()));
        let directory = SandboxDirectory::new(
            RunGate::uncapped(store),
            Arc::new(driver),
            Arc::new(|_| None),
        );
        let keeper = Keeper::new(
            directory,
            Arc::new(|_| Box::pin(async { Ok(true) })),
            KeeperSettings::for_idle(Duration::from_secs(900)),
            Rounds::default(),
        );
        assert_eq!(keeper.inner.choose(&apps).await.unwrap(), apps[..1]);
    }

    /// The app that the store keeps is the last of more than one page by its ID.
    #[tokio::test]
    async fn the_kept_app_is_found_on_every_page() {
        use crate::apps::store::ReleaseKind::{Publish, Rollback};
        let store = Arc::new(MemoryAppStore::new(None));
        store.set_always_on(Some(conformance::always_on_plans()));
        let who = (TenantId::new(), UserId::new());
        let mut ids: Vec<NodeId> = (0..=PAGE).map(|_| NodeId::new()).collect();
        ids.sort();
        ids.reverse();
        let mut apps = Vec::new();
        for (i, app_id) in ids.into_iter().enumerate() {
            store
                .insert_app(
                    &conformance::ctx(who.0, who.1),
                    conformance::app(app_id, &format!("page-{i}")),
                )
                .await
                .unwrap()
                .unwrap();
            // The newest one publishes first. The others come back by a rollback, and wait.
            let kind = if i == 0 { Publish } else { Rollback };
            let deployment_id = conformance::live_release(&*store, who, app_id, None, kind, 1)
                .await
                .unwrap();
            apps.push(AlwaysOn {
                tenant_id: who.0,
                app_id,
                deployment_id,
            });
        }
        let driver = MemoryDriver::new(MemoryRegistry::new(), Arc::new(MemoryUsage::new()));
        let directory = SandboxDirectory::new(
            RunGate::uncapped(store),
            Arc::new(driver),
            Arc::new(|_| None),
        );
        let keeper = Keeper::new(
            directory,
            Arc::new(|_| Box::pin(async { Ok(true) })),
            KeeperSettings::for_idle(Duration::from_secs(900)),
            Rounds::default(),
        );
        assert!(keeper.inner.still_chosen(apps[0]).await.unwrap());
        assert!(!keeper.inner.still_chosen(apps[1]).await.unwrap());
    }

    /// Only the plan of a team allows it.
    #[tokio::test]
    async fn the_plan_of_the_workspace_decides() {
        let s = crate::Services::in_memory();
        let login = VerifiedLogin {
            issuer: "test".into(),
            subject: "keeper".into(),
            email: Some("keeper@example.test".into()),
            email_verified: true,
            name: Some("Kai".into()),
            id_token: None,
        };
        let user = s.identity.upsert_from_login(&login).await.unwrap();
        let actor = crate::actor::Actor::user(user.id);
        let team = s.tenants.create_team(&actor, "Team".into()).await.unwrap();
        let allows = s.apps.always_on_plans();
        assert!(!allows(user.home_tenant_id).await.unwrap());
        assert!(allows(team.id).await.unwrap());
        assert!(allows(TenantId::new()).await.is_err());
    }
}
