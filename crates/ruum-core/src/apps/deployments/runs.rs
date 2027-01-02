//! Publishes and previews that outlive their request and their server (card PUBLISH-2;
//! RELIABILITY-1 and RELIABILITY-3).
//!
//! # A publish ends whole
//!
//! `publishAppDeployment` and the app branch of `restoreVersion` run in a task of their own
//! ([`AppService::to_its_end`]): a closed tab or the request limit of the server ends the wait
//! for the answer, never the publish. [`Background`] counts these tasks, every release (also an
//! automatic rollback) and the stages of previews; a server that shuts down waits for them within
//! its grace time.
//!
//! A server can still stop in the middle (a crash, a grace time that was too short). So a release
//! records itself under the live switch before it changes anything
//! ([`super::store::AppStore::begin_release_run`]) and takes the record away once the live side
//! follows the live manifest. [`AppService::finish_cut_releases`] (the preview sweeper) looks at
//! each record under the live switch of its app. No release of that app runs then, so a record
//! that is still there belongs to a release that was cut off, and its live side is put right:
//! the role flags and the secret options of the live manifest, and the live grants with the
//! rights the publisher has now (decision 0006-3). An agent's rights came with its request and
//! with a person's approval, and an automatic rollback has none, so their missing grants are not
//! given here: an issue asks a person to publish the live version again ([`CutReleaseNotice`]).
//!
//! A release that fails gives back the live grants that it ended in the same way, before it
//! answers. When that fails too, its record stays for the sweeper. A release ends only its own
//! record: an earlier one that was cut off may still have migrations to tell about. A repair
//! that fails is tried again in each round; after [`CUT_RELEASE_TELL_AFTER`] an issue asks a
//! person. The repair grants on the nodes that the record names, never on what a path names now.
//!
//! The live switch is a lock on a connection of its own, and a release does not notice when that
//! connection breaks. So the sweeper first takes the record over, and a trash of the app or a newer
//! release ends the right of the record as well. The writes of a release (its grants, its
//! revocations and the switch itself) check in their own transaction that they may still write
//! ([`RunFence`]). Role flags, secret options and migrations are not in a transaction with the
//! record. So a release checks the record before each migration, and holds it while it restores a
//! database ([`RunGuard`]). One that lost its record restores no database and repairs nothing: it
//! leaves a new record, and the sweeper puts the app right after the last write.
//!
//! The live grants of a release that did not go live are given back only when the version that was
//! live when it began still is, and had all its grants then. Grants that had ended before (a
//! restore from the trash) wait for a person's publish, and a later release has a record of its
//! own.
//!
//! Not repaired here: migrations that a cut release committed on a live database. A restore
//! would also take away what the live app wrote since, so a person decides: an issue in the
//! app's monitoring folder names them ([`CutReleaseNotice`]), without the ones that the version
//! which is live by then has too.
//!
//! # A preview ends
//!
//! A preview starts with a lease ([`PREVIEW_LEASE`]), and the server that runs its stages renews
//! it ([`PreviewLease`]). A server that cannot renew it stops the stages before the lease runs
//! out, and no stage begins for a preview that ended. The sweeper fails a preview whose lease ran
//! out (reason `interrupted`), and the grants, files, image and secrets of it end as those of
//! every ended preview. A running preview without a lease is from a server of the release before:
//! the sweeper counts and logs
//! the ones older than [`PREVIEW_RUN_MAX`], and ends them only with
//! [`super::super::AppConfig::end_old_previews`].

use super::super::AppService;
use super::super::bindings::{app_ctx, refuse_not_ready};
use super::super::image_gc::BUILD_DRAIN;
use super::super::store::{
    AppStore, ExpiredPreview, LiveSwitchLock, NewReleaseRun, PREVIEW_LEASE, ReleaseRun, RunFence,
    RunMigration,
};
use super::stages;
use crate::actor::Context;
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How often the lease is renewed.
pub const PREVIEW_RENEW_EVERY: Duration = Duration::from_secs(60);
/// The longest a preview's stages may run: the renewal stops then, so stages that never end do
/// not hold their preview for ever. Also the age after which a running preview without a lease
/// (a server of the release before leases made it) counts as cut off. A build is never in
/// flight longer ([`BUILD_DRAIN`]).
pub const PREVIEW_RUN_MAX: Duration = BUILD_DRAIN;
/// How long the sweeper waits for the live switch of an app with a recorded release: a switch
/// that is taken means that the release still runs.
const CUT_RELEASE_WAIT: Duration = Duration::from_millis(200);
/// After this time an issue asks a person when the repair of a cut release still fails. The repair
/// is tried until it passes or the app goes to the trash. Provisional (PUB2-D2).
const CUT_RELEASE_TELL_AFTER: time::Duration = time::Duration::hours(24);
/// The first wait before a repair is asked for again ([`AppService::leave_to_the_sweeper`]); it
/// doubles up to [`REPAIR_REQUEST_RETRY_MAX`].
const REPAIR_REQUEST_RETRY: Duration = Duration::from_millis(500);
const REPAIR_REQUEST_RETRY_MAX: Duration = Duration::from_secs(60);
/// The most rows of each kind in one round of the sweeper.
const PER_ROUND: u32 = 500;

/// The work of the apps area that goes on without its request.
pub(crate) struct Background {
    count: tokio::sync::watch::Sender<usize>,
    /// The server stops: no new round of a loop of the apps area begins ([`Rounds`]).
    closed: std::sync::atomic::AtomicBool,
    /// Tells the loops that `closed` is set.
    ended: tokio::sync::watch::Sender<bool>,
}

/// The rounds of the loops of the apps area: the sweepers, the automatic rollback and the keeper of
/// always-on apps. After [`AppService::stop_rounds`] none begins any more.
#[derive(Clone, Default)]
pub struct Rounds(Arc<Background>);

impl Rounds {
    /// A round, counted until the result drops; `None` once the server stops.
    pub(crate) fn begin(&self) -> Option<Working> {
        self.0.begin_round()
    }

    /// Runs `round` to its end; `None` without running it once the server stops.
    pub(crate) async fn whole<T>(&self, round: impl Future<Output = T>) -> Option<T> {
        let _working = self.begin()?;
        Some(round.await)
    }

    /// Runs `round`, and drops it when the server stops: for a long collection that goes on where
    /// it was in a later round, on any server. `None` when it did not end.
    pub(crate) async fn cut<T>(&self, round: impl Future<Output = T>) -> Option<T> {
        let _working = self.begin()?;
        tokio::select! {
            biased;
            () = self.0.closed() => None,
            r = round => Some(r),
        }
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) {
        self.0.close();
    }

    /// As [`AppService::background_idle`].
    #[cfg(test)]
    pub(crate) async fn idle(&self) {
        self.0.idle().await;
    }

    /// Resolves once the server stops.
    pub(crate) async fn stopped(&self) {
        self.0.closed().await;
    }

    /// Waits for `time`; `false` when the server stops first.
    pub(crate) async fn pause(&self, time: Duration) -> bool {
        tokio::select! {
            biased;
            () = self.0.closed() => false,
            () = tokio::time::sleep(time) => true,
        }
    }
}

impl Default for Background {
    fn default() -> Self {
        Self {
            count: tokio::sync::watch::channel(0).0,
            closed: Default::default(),
            ended: tokio::sync::watch::channel(false).0,
        }
    }
}

/// One counted piece of work; it ends when this drops (also in a panic).
pub(crate) struct Working(Arc<Background>);

impl Background {
    pub(crate) fn begin(self: &Arc<Self>) -> Working {
        self.count.send_modify(|n| *n += 1);
        Working(self.clone())
    }

    /// [`Self::begin`] for a round of a loop; `None` once the server stops. Counted before it
    /// looks, so [`Self::idle`] after [`AppService::stop_rounds`] misses no round.
    pub(crate) fn begin_round(self: &Arc<Self>) -> Option<Working> {
        let working = self.begin();
        let closed = self.closed.load(std::sync::atomic::Ordering::SeqCst);
        (!closed).then_some(working)
    }

    fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.ended.send_replace(true);
    }

    /// Resolves once the server stops.
    async fn closed(&self) {
        // The sender lives as long as `self`.
        let _ = self.ended.subscribe().wait_for(|c| *c).await;
    }

    async fn idle(&self) {
        let mut count = self.count.subscribe();
        // The sender lives as long as `self`.
        let _ = count.wait_for(|n| *n == 0).await;
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        self.0.count.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// The times of a preview's lease.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeaseTimes {
    /// How long a renewal holds.
    pub(crate) lease: Duration,
    pub(crate) renew_every: Duration,
    /// The longest a preview's stages may run.
    pub(crate) run_max: Duration,
}

impl Default for LeaseTimes {
    fn default() -> Self {
        Self {
            lease: PREVIEW_LEASE,
            renew_every: PREVIEW_RENEW_EVERY,
            run_max: PREVIEW_RUN_MAX,
        }
    }
}

/// The lease of a preview whose stages run here; the renewal stops when this drops.
pub(crate) struct PreviewLease(tokio::task::JoinHandle<()>);

impl PreviewLease {
    /// Renews the lease that the row began with, now and then every
    /// [`LeaseTimes::renew_every`].
    pub(crate) fn start(
        store: Arc<dyn AppStore>,
        tenant: TenantId,
        id: Uuid,
        times: LeaseTimes,
    ) -> Self {
        Self(tokio::spawn(async move {
            keep_lease(&*store, tenant, id, times).await;
        }))
    }

    /// Resolves once this server may not run the stages any more ([`keep_lease`]). The caller
    /// waits for it once.
    pub(crate) async fn lost(&mut self) {
        let _ = (&mut self.0).await;
    }
}

/// Renews the lease until the preview does not run any more, its stages ran for
/// [`LeaseTimes::run_max`], or the renewals failed for so long that the sweeper of another server
/// may soon end the preview. That last time is by this server's own clock, counted from before
/// the last renewal that passed, and one renewal period early: so the stages stop before
/// the lease runs out in the database, also when the store does not answer at all.
async fn keep_lease(store: &dyn AppStore, tenant: TenantId, id: Uuid, times: LeaseTimes) {
    use tokio::time::{Instant, sleep_until, timeout_at};
    let hold = times.lease.saturating_sub(times.renew_every);
    let end = Instant::now() + times.run_max;
    let mut held = Instant::now() + hold;
    loop {
        let at = Instant::now();
        match timeout_at(
            held.min(end),
            store.renew_preview_run(tenant, id, times.lease),
        )
        .await
        {
            Ok(Ok(true)) => held = at + hold,
            Ok(Ok(false)) => return,
            Ok(Err(e)) => {
                tracing::warn!(target: "ruum::apps", %tenant, deployment = %id, error = %e,
                    "could not renew the lease of a running preview; the next try is in a minute");
            }
            Err(_) => {}
        }
        let (next, last) = (at + times.renew_every, held.min(end));
        sleep_until(next.min(last)).await;
        if next >= last {
            tracing::warn!(target: "ruum::apps", %tenant, deployment = %id,
                "the lease of a running preview is over; its stages stop");
            return;
        }
    }
}

impl Drop for PreviewLease {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Tells a release whether its record is still its own, for the steps that cannot check it in their
/// own transaction. Once it is not, or nobody can tell, the answer stays no: the release then
/// changes nothing more and leaves the record to the sweeper.
pub(crate) struct RunGuard {
    store: Arc<dyn AppStore>,
    tenant: TenantId,
    pub(super) run: RunFence,
    lost: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for RunGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunGuard").field("run", &self.run).finish()
    }
}

impl RunGuard {
    pub(crate) fn new(store: Arc<dyn AppStore>, tenant: TenantId, run: RunFence) -> Self {
        Self {
            store,
            tenant,
            run,
            lost: Default::default(),
        }
    }

    /// The whole fence: the record is still the release's own, and the app was not in the trash.
    pub(crate) async fn holds(&self) -> bool {
        self.hold().await.is_some()
    }

    /// [`Self::holds`], and no other server takes the record until the answer drops. For the restore
    /// of a live database: once another server repairs, the live app's writes must stay.
    pub(crate) async fn hold(&self) -> Option<LiveSwitchLock> {
        use std::sync::atomic::Ordering::SeqCst;
        const TRIES: u32 = 3;
        if self.lost.load(SeqCst) {
            return None;
        }
        for attempt in 1..=TRIES {
            match self.store.hold_release_run(self.tenant, self.run).await {
                Ok(Some(answer)) => return Some(answer),
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", tenant = %self.tenant, deployment = %self.run.deployment, error = %e, attempt,
                        "a release could not read its record");
                    if attempt < TRIES {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        }
        self.lost.store(true, SeqCst);
        None
    }
}

#[async_trait]
impl crate::databases::migrations::PublishGuard for RunGuard {
    async fn holds(&self) -> bool {
        RunGuard::holds(self).await
    }

    async fn hold(&self) -> Option<crate::databases::migrations::PublishHold> {
        match RunGuard::hold(self).await {
            Some(held) => Some(Box::new(held)),
            None => None,
        }
    }
}

impl AppService {
    /// The times of the leases of previews (the tests set shorter ones).
    pub(super) fn lease_times(&self) -> LeaseTimes {
        #[cfg(test)]
        if let Some(times) = *self
            .lease_times_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return times;
        }
        LeaseTimes::default()
    }

    /// Runs `work` in a task of its own, with the freshness floor and the log span of the
    /// request, and waits for it. A caller that goes away stops waiting; the work goes on.
    pub(super) async fn to_its_end<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        use tracing::Instrument;
        let working = self.background.begin();
        let task = crate::authz::in_current_request(async move {
            let _working = working;
            work.await
        });
        tokio::spawn(task.instrument(tracing::Span::current()))
            .await
            .map_err(|e| Error::Internal(format!("a publish stopped: {e}")))?
    }

    /// The server stops: no further round of a loop of this area begins in this process ([`Rounds`]).
    /// Call it at the stop signal, before the listeners drain, and before [`Self::background_idle`].
    pub fn stop_rounds(&self) {
        self.background.close();
    }

    /// The rounds of this area, for a loop that is not in this service (the keeper).
    pub fn rounds(&self) -> Rounds {
        Rounds(self.background.clone())
    }

    /// Resolves once no publish, no stages of a preview and no round run in this process. The server
    /// waits for it at shutdown, within its grace time.
    pub async fn background_idle(&self) {
        self.background.idle().await;
    }

    /// Fails the previews whose stages have no runner any more
    /// ([`super::store::AppStore::stale_previews`]). Returns the ones that ended.
    pub(super) async fn end_interrupted_previews(&self) -> Result<Vec<ExpiredPreview>> {
        let mut ended = Vec::new();
        let unleased = self.deps.config.end_old_previews.then_some(PREVIEW_RUN_MAX);
        if unleased.is_none() {
            let old = self
                .deps
                .store
                .count_unleased_previews(PREVIEW_RUN_MAX)
                .await?;
            if old > 0 {
                tracing::info!(target: "ruum::apps", old,
                    "previews of an earlier release are stuck in running; they stay (RUUM_APPS_END_OLD_PREVIEWS ends them)");
            }
        }
        for p in self.deps.store.stale_previews(unleased, PER_ROUND).await? {
            let mut list = p.stages;
            let stage = stages::interrupt(&mut list);
            let ctx = app_ctx(p.tenant_id, p.app_node_id);
            match self
                .deps
                .store
                .interrupt_preview(&ctx, p.id, &list, stage, unleased)
                .await
            {
                Ok(true) => {
                    tracing::warn!(target: "ruum::apps", tenant = %p.tenant_id, deployment = %p.id, stage,
                        "a preview was interrupted (its server stopped); it is failed now");
                    ended.push(ExpiredPreview {
                        tenant_id: p.tenant_id,
                        app_node_id: p.app_node_id,
                        id: p.id,
                    });
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", tenant = %p.tenant_id, deployment = %p.id, error = %e,
                        "could not end an interrupted preview; the next round tries again");
                }
            }
        }
        Ok(ended)
    }

    /// Puts the live side of every app right whose release was cut off (see the module docs).
    /// Returns how many records ended.
    pub(crate) async fn finish_cut_releases(&self) -> Result<usize> {
        let store = &self.deps.store;
        let mut done = 0;
        for run in store.release_runs(PER_ROUND).await? {
            // The server stops: another one goes on.
            if self.background.begin_round().is_none() {
                break;
            }
            let (tenant, app) = (run.tenant_id, run.app_node_id);
            // Held to the end of this turn. A release that runs has it, so its record waits.
            let Ok(_switch) = self
                .lock_live_switch_within(tenant, app, CUT_RELEASE_WAIT)
                .await
            else {
                continue;
            };
            // From here on the release that made the record writes nothing more, also when it still
            // runs and only lost its switch. No record: it ended between the list and the switch.
            let run = match store.take_release_run(tenant, run.deployment_id).await {
                Ok(Some(run)) => run,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, %app, error = %e,
                        "could not take over the record of a release");
                    continue;
                }
            };
            // Both are tried in each round; a second issue is never made (its fingerprint).
            let told = self.tell_cut_migrations(&run).await;
            let repaired = self.finish_cut_release(&run).await;
            if repaired.is_err()
                && run.started_at < crate::now() - CUT_RELEASE_TELL_AFTER
                && let Err(e) = self.tell_not_repaired(&run).await
            {
                tracing::error!(target: "ruum::apps", %tenant, %app, error = %e,
                    "could not tell that the repair of a release which was cut off fails");
            }
            if let Err(e) = repaired.and(told) {
                tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id, error = %e,
                    "could not repair a release that was cut off; the next round tries again");
                self.repair_again_when_taken(&run).await;
                continue;
            }
            match store.end_release_run(tenant, app, Some(run.fence())).await {
                Ok(true) => done += 1,
                // Another sweep took the record meanwhile (this one lost its switch), so the last
                // write of role flags may be this one's, for a version that is not live any more.
                Ok(false) => self.repair_again_when_taken(&run).await,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, %app, error = %e,
                        "could not end the record of a repaired release; the next round tries again");
                    self.repair_again_when_taken(&run).await;
                }
            }
        }
        Ok(done)
    }

    /// The repair of one app; the caller holds its live switch.
    async fn finish_cut_release(&self, run: &ReleaseRun) -> Result<()> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        self.sync_active_roles(tenant, app).await?;
        let Some(live) = self.live_version(run).await? else {
            return Ok(());
        };
        tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id,
            went_live = live.id == run.deployment_id,
            "a release was cut off (its server stopped); its app follows the live version again");
        self.follow_live_secrets(&app_ctx(tenant, app), app, &live.manifest, true)
            .await?;
        self.give_back_live_grants(run).await?;
        // Also when no grant is missing: the release may have changed only `events.subscribes`.
        self.sync_event_subscriptions(tenant, app).await?;
        Ok(())
    }

    /// After a repair, whether it passed or not: when another server took the record of `run`
    /// meanwhile, this repair may have written last, so it asks for one more.
    async fn repair_again_when_taken(&self, run: &ReleaseRun) {
        // Only the owner: a record that is still ours stays when the repair failed, also when the
        // app is in the trash, and the next round takes it.
        let now = self
            .deps
            .store
            .release_run(run.tenant_id, run.deployment_id)
            .await;
        let next = match now {
            Ok(Some(r)) if r.owner == run.owner => None,
            Ok(_) => Some(Uuid::now_v7()),
            // Nobody can tell. The same record again, if it is still there: so a store that fails for
            // long does not make a new one in each round.
            Err(_) => Some(run.deployment_id),
        };
        if let Some(deployment) = next {
            let ctx = app_ctx(run.tenant_id, run.app_node_id);
            self.leave_to_the_sweeper(&ctx, run.app_node_id, deployment, Vec::new())
                .await;
        }
    }

    /// The end of a release that lost its record while it ran: another server took it over, or the
    /// trash or a newer release came. It repairs nothing itself, because the app may have a
    /// newer version by now. What it wrote without a check of the record (role flags and secret
    /// options) may be the last write, so a new record asks the sweeper to put the app right.
    /// `migrations`: what the release was about to run, unless it went live.
    pub(super) async fn leave_to_the_sweeper(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        migrations: Vec<RunMigration>,
    ) {
        tracing::warn!(target: "ruum::apps", tenant = %ctx.tenant, %app, %deployment,
            "a release lost its record while it ran; the sweeper puts its app right");
        let run = NewReleaseRun {
            app_node_id: app,
            deployment_id: deployment,
            regrant_live: None,
            migrations,
            targets: Default::default(),
            // It gives no access.
            trash_seq: 0,
        };
        let Err(e) = self
            .deps
            .store
            .request_release_repair(ctx, run.clone())
            .await
        else {
            return;
        };
        // Nothing else would look at the app again, so this goes on until the record is written.
        tracing::error!(target: "ruum::apps", tenant = %ctx.tenant, %app, %deployment, error = %e,
            "could not ask for the repair of an app after a release lost its record; it is tried again");
        let (store, ctx, working) = (
            self.deps.store.clone(),
            ctx.clone(),
            self.background.begin(),
        );
        tokio::spawn(async move {
            let _working = working;
            let mut wait = REPAIR_REQUEST_RETRY;
            loop {
                tokio::time::sleep(wait).await;
                match store.request_release_repair(&ctx, run.clone()).await {
                    Ok(()) => return,
                    // The app was purged.
                    Err(e) if crate::nodes::rules::is_not_found(&e) => return,
                    Err(e) => {
                        tracing::warn!(target: "ruum::apps", tenant = %ctx.tenant, %app, %deployment, error = %e,
                            "could not ask for the repair of an app yet");
                    }
                }
                wait = (wait * 2).min(REPAIR_REQUEST_RETRY_MAX);
            }
        });
    }

    /// Gives back the live grants that a release ended before it failed: the version that was live
    /// still is, and needs them. The caller holds the live switch.
    pub(super) async fn give_back_after_failure(
        &self,
        tenant: TenantId,
        fence: RunFence,
    ) -> Result<()> {
        match self
            .deps
            .store
            .release_run(tenant, fence.deployment)
            .await?
        {
            Some(run) if run.fence() == fence => self.give_back_live_grants(&run).await,
            // Nothing to give back, or a sweep took the record over and does it.
            _ => Ok(()),
        }
    }

    /// The live version of the app of `run` now, if it has one with a manifest.
    async fn live_version(&self, run: &ReleaseRun) -> Result<Option<LiveVersion>> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let store = &self.deps.store;
        let Some(id) = store
            .get_app(tenant, app)
            .await?
            .and_then(|a| a.live_deployment_id)
        else {
            return Ok(None);
        };
        Ok(store.get_deployment(tenant, app, id).await?.and_then(|d| {
            d.manifest
                .map(|manifest| LiveVersion { id: d.id, manifest })
        }))
    }

    /// The live version when it misses grants that `run` ended or did not give yet.
    async fn missing_access(&self, run: &ReleaseRun) -> Result<Option<LiveVersion>> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let Some(version) = self.live_version(run).await? else {
            return Ok(None);
        };
        if self
            .live_bindings_complete(tenant, app, &version.manifest)
            .await?
        {
            return Ok(None);
        }
        // An app in the trash gets nothing back. Also after a
        // restore: then a person publishes again. A server of the release before this record
        // existed may have run that hook, so the record can still be here.
        if self
            .deps
            .nodes
            .is_trashed(&app_ctx(tenant, app), app)
            .await?
            || self.deps.typed.last_trash(tenant, app).await? > run.trash_seq
        {
            return Ok(None);
        }
        let live = version.id;
        if live != run.deployment_id && run.regrant_live != Some(live) {
            tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %live,
                "the live version misses access that the release which stopped did not end");
            return Ok(None);
        }
        Ok(Some(version))
    }

    /// Gives the live version the grants of [`Self::missing_access`], with the rights the
    /// publisher has now, or tells the owner that a person must.
    async fn give_back_live_grants(&self, run: &ReleaseRun) -> Result<()> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let Some(live) = self.missing_access(run).await? else {
            return Ok(());
        };
        if !run.actor.is_user() {
            return self
                .tell_cut_release(run, CutRelease::AccessMissing(live.id))
                .await;
        }
        let ctx = Context {
            tenant,
            actor: run.actor,
            scope: None,
            idempotency_key: None,
        };
        // The nodes that the release found, and no path again.
        let targets = if live.id == run.deployment_id {
            &run.targets.release
        } else {
            &run.targets.live
        };
        let Some(planned) = self
            .check_recorded_bindings(&ctx, app, &live.manifest, targets)
            .await?
        else {
            return self
                .tell_cut_release(run, CutRelease::AccessMissing(live.id))
                .await;
        };
        refuse_not_ready(&planned)?;
        self.sync_live_bindings(&ctx, app, live.id, &planned, Some(run.fence()))
            .await
    }

    /// Tells the owner that the repair fails for a long time: which version misses access, for
    /// example because the publisher may not give it any more, or that something else is wrong.
    pub(crate) async fn tell_not_repaired(&self, run: &ReleaseRun) -> Result<()> {
        let what = match self.missing_access(run).await? {
            Some(live) => CutRelease::AccessMissing(live.id),
            None => CutRelease::NotRepaired,
        };
        self.tell_cut_release(run, what).await
    }

    /// Who tells the owner about migrations of a release that was cut off (the server's issues).
    pub fn set_cut_release_notice(&self, notice: Arc<dyn CutReleaseNotice>) {
        *self.cut_notice.write().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }

    /// Tells the owner about the migrations that ran on live databases for a release that never
    /// went live, without the ones that the version which is live now has too. Nothing is undone.
    async fn tell_cut_migrations(&self, run: &ReleaseRun) -> Result<()> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let store = &self.deps.store;
        if run.migrations.is_empty() {
            return Ok(());
        }
        // Without the databases nobody knows what ran: the record waits for a server that has them.
        let bindings = self.db().ok_or_else(|| {
            Error::Internal("the databases of a release that was cut off are not available".into())
        })?;
        let Some(row) = store.get_app(tenant, app).await? else {
            return Ok(());
        };
        // It has a row once it went live, also when a later release replaced it since.
        if store
            .get_deployment(tenant, app, run.deployment_id)
            .await?
            .is_some()
        {
            return Ok(());
        }
        let live = match row.live_deployment_id {
            Some(id) => store.get_deployment(tenant, app, id).await?,
            None => None,
        }
        .map(|d| d.migrations);
        let mut names: BTreeMap<NodeId, HashSet<&str>> = BTreeMap::new();
        for m in &run.migrations {
            if !live.as_ref().is_some_and(|l| ran_for(l, m)) {
                names.entry(m.database_id).or_default().insert(&m.name);
            }
        }
        let mut left = Vec::new();
        for (database_id, names) in names {
            left.extend(
                bindings
                    .databases
                    .left_by_a_cut_release(tenant, database_id, &names)
                    .await?
                    .into_iter()
                    .map(|name| RunMigration { database_id, name }),
            );
        }
        if left.is_empty() {
            return Ok(());
        }
        self.tell_cut_release(run, CutRelease::Migrations(left))
            .await
    }

    async fn tell_cut_release(&self, run: &ReleaseRun, what: CutRelease) -> Result<()> {
        tracing::error!(target: "ruum::apps", tenant = %run.tenant_id, app = %run.app_node_id, deployment = %run.deployment_id, ?what,
            "a release was cut off and needs a person");
        let notice = self
            .cut_notice
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match notice {
            Some(n) => n.tell(run, &what).await,
            // The server is still starting. The record stays until somebody was told.
            None => Err(Error::Internal(
                "nobody can be told about a release that was cut off yet".into(),
            )),
        }
    }
}

/// The live version of an app, for the repair of a release that stopped.
struct LiveVersion {
    id: Uuid,
    manifest: serde_json::Value,
}

/// What a release that was cut off left for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CutRelease {
    /// It never went live, and these migrations ran, or may have run, on live databases.
    Migrations(Vec<RunMigration>),
    /// This live version misses grants that a release which stopped or failed ended, and Ruum may
    /// not give them back: an agent or an automatic rollback released, or the publisher may not
    /// give them any more.
    AccessMissing(Uuid),
    /// The role flags or the secret options of the app could not be put right for a long time.
    NotRepaired,
}

/// Tells the owner of an app what a release that was cut off left for a person.
#[async_trait]
pub trait CutReleaseNotice: Send + Sync {
    async fn tell(&self, run: &ReleaseRun, what: &CutRelease) -> Result<()>;
}

/// The server's [`CutReleaseNotice`]: an issue in the app's monitoring folder with the app as
/// actor, once per release and content (its fingerprint). It holds a copy of the services as
/// [`super::super::image_heal::IssueNotice`] does; set it once they are complete.
pub struct CutReleaseIssues {
    services: crate::Services,
}

impl CutReleaseIssues {
    pub fn new(services: crate::Services) -> Self {
        Self { services }
    }
}

/// Whether `migrations` of a live deployment (`app_deployments.migrations`: each migration of its
/// archive, also one that was applied before) names `m`.
fn ran_for(migrations: &serde_json::Value, m: &RunMigration) -> bool {
    migrations.as_array().is_some_and(|list| {
        list.iter().any(|x| {
            x["name"] == m.name.as_str() && x["database_id"] == m.database_id.to_string().as_str()
        })
    })
}

/// The fingerprint of the issue of a cut release: prefix `c` (not one of `0`, `a`, `d`, `e`, `f`,
/// the other issues of the platform), 32 lower-case hex characters. Another list of migrations is
/// another issue: a release that lost its record can finish one more after the first issue.
fn cut_fingerprint(deployment: Uuid, what: &CutRelease) -> String {
    let kind = match what {
        CutRelease::Migrations(left) => left.iter().fold("migrations".to_string(), |k, m| {
            format!("{k}\0{}\0{}", m.database_id, m.name)
        }),
        CutRelease::AccessMissing(_) => "access".into(),
        CutRelease::NotRepaired => "not_repaired".into(),
    };
    let digest =
        blake3::hash(format!("ruum.cut_release.v1\0{deployment}\0{kind}").as_bytes()).to_hex();
    format!("c{}", &digest.as_str()[..31])
}

#[async_trait]
impl CutReleaseNotice for CutReleaseIssues {
    async fn tell(&self, run: &ReleaseRun, what: &CutRelease) -> Result<()> {
        use crate::issues::{IssueSource, PlatformIssue};
        use serde_json::{Map, Value};
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let fp = cut_fingerprint(run.deployment_id, what);
        let store = self.services.issues.store();
        if store.error_group(tenant, app, &fp).await?.is_some() {
            return Ok(());
        }
        // An app in the trash has none either. The record waits for the restore, or goes with the
        // purge.
        let Some(folder) = store.monitoring_folder(tenant, app).await? else {
            return Err(Error::Internal(
                "no monitoring folder for the issue of a release that was cut off".into(),
            ));
        };
        let (title, body) = match what {
            CutRelease::Migrations(left) => {
                let list: String = left
                    .iter()
                    .map(|m| format!("- `{}` on database `{}`\n", m.name, m.database_id))
                    .collect();
                (
                    "A publish stopped after it changed a database",
                    format!(
                        "The server stopped in the middle of a publish (deployment `{}`). The \
                         version did not go live, but these migrations ran, or may have run, on \
                         live databases:\n\n{list}\n\
                         Ruum did not undo them: a restore would also remove what the app wrote \
                         since. The app serves another version, which does not have these \
                         migrations.\n\n\
                         Check that the app works. Then publish the version again (migrations \
                         that ran do not run twice), or restore the database from its restore \
                         point of before the migration.",
                        run.deployment_id
                    ),
                )
            }
            CutRelease::AccessMissing(live) => (
                "The live version misses access after a publish stopped",
                format!(
                    "A publish or a rollback (deployment `{}`) stopped or failed half way. The \
                     live version (deployment `{live}`) does not have all the access that its \
                     app.yaml asks for. Ruum could not give it back: an agent or an automatic \
                     rollback made the change, or the person who published may not give this \
                     access now.\n\n\
                     A person who may give it publishes the live version again: that gives the \
                     missing access.",
                    run.deployment_id
                ),
            ),
            CutRelease::NotRepaired => (
                "An app is not right after a publish stopped",
                format!(
                    "A publish or a rollback (deployment `{}`) stopped half way, and Ruum could not \
                     put the app right since. Roles of a version that is not live may be active, or \
                     the settings of generated secrets may be those of that version. Ruum tries \
                     again every few minutes.\n\n\
                     Check who has a role in the app. Publishing a version again also sets the \
                     roles and the secret settings.",
                    run.deployment_id
                ),
            ),
        };
        let title = title.to_string();
        let mut fields = Map::new();
        fields.insert("error_type".into(), Value::from("PublishInterrupted"));
        fields.insert("message_template".into(), Value::from(title.clone()));
        fields.insert("environment".into(), Value::from("live"));
        fields.insert(
            "app_version".into(),
            Value::from(run.deployment_id.to_string()),
        );
        fields.insert("severity".into(), Value::from("critical"));
        self.services
            .issues
            .file_platform_issue(
                &self.services,
                tenant,
                app,
                PlatformIssue {
                    parent_id: folder,
                    source: IssueSource::Monitoring,
                    template_id: "gallery:issue-error".into(),
                    title,
                    fields,
                    body,
                    fingerprint: Some(fp),
                    parent_issue_id: None,
                    // The release never got a row.
                    deployment_id: None,
                    error_reference: None,
                },
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The stage that ran fails, the ones after it are skipped, and the done ones stay.
    #[test]
    fn an_interrupted_preview_names_the_stage_that_ran() {
        let list = |states: &[(&str, &str)]| {
            Value::Array(
                states
                    .iter()
                    .map(|(n, s)| json!({ "name": n, "state": s }))
                    .collect(),
            )
        };
        let states = |v: &Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|s| s["state"].as_str().unwrap().to_string())
                .collect()
        };
        let mut a = list(&[
            ("build", "pending"),
            ("bindings", "running"),
            ("unpack", "done"),
        ]);
        assert_eq!(stages::interrupt(&mut a), "bindings");
        assert_eq!(states(&a), ["skipped", "failed", "done"]);
        assert_eq!(a[1]["error"]["hint"], "interrupted");
        // Nothing ran yet: the first stage that waits.
        let mut b = list(&[
            ("unpack", "done"),
            ("image", "pending"),
            ("start", "pending"),
        ]);
        assert_eq!(stages::interrupt(&mut b), "image");
        assert_eq!(states(&b), ["done", "failed", "skipped"]);
    }

    #[tokio::test]
    async fn the_background_is_idle_once_every_piece_ended() {
        let b = Arc::new(Background::default());
        b.idle().await;
        let (one, two) = (b.begin(), b.begin());
        drop(one);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), b.idle())
                .await
                .is_err()
        );
        drop(two);
        b.idle().await;
        // A server that stops waits for the round that runs, and no other one begins.
        let round = b.begin_round().unwrap();
        b.close();
        assert!(b.begin_round().is_none());
        assert_eq!(*b.count.borrow(), 1);
        drop(round);
        b.idle().await;
    }

    /// The stop ends a pause and a long collection at once, lets a round that must be whole go to
    /// its end, and nothing begins after it.
    #[tokio::test]
    async fn the_stop_ends_the_rounds() {
        let rounds = Rounds::default();
        assert!(rounds.pause(Duration::ZERO).await);
        assert_eq!(rounds.cut(async { 1 }).await, Some(1));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let whole = tokio::spawn({
            let r = rounds.clone();
            async move { r.whole(wait).await }
        });
        let ends = tokio::spawn({
            let r = rounds.clone();
            async move {
                let long = r.cut(std::future::pending::<()>());
                tokio::join!(long, r.pause(Duration::from_secs(3600)))
            }
        });
        while *rounds.0.count.borrow() < 2 {
            tokio::task::yield_now().await;
        }
        rounds.stop();
        assert_eq!(ends.await.unwrap(), (None, false));
        assert_eq!(*rounds.0.count.borrow(), 1, "the whole round still runs");
        go.send(()).unwrap();
        assert_eq!(whole.await.unwrap(), Some(Ok(())));
        rounds.0.idle().await;
        assert!(rounds.begin().is_none());
        assert_eq!(rounds.whole(async { 1 }).await, None);
        assert_eq!(rounds.cut(async { 1 }).await, None);
        assert!(!rounds.pause(Duration::ZERO).await);
    }
}
