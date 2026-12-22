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
//! The live grants of a release that did not go live are given back only when the version that was
//! live when it began still is, and had all its grants then. Grants that had ended before (a
//! restore from the trash) wait for a person's publish, and a later release has a record of its
//! own.
//!
//! Not repaired here: migrations that a cut release committed on a live database. A restore
//! would also take away what the live app wrote since, so a person decides: an issue in the
//! app's monitoring folder names them ([`CutReleaseNotice`]).
//!
//! # A preview ends
//!
//! A preview starts with a lease ([`PREVIEW_LEASE`]), and the server that runs its stages renews
//! it ([`PreviewLease`]). The sweeper fails a preview whose lease ran out (reason `interrupted`),
//! and the grants, files, image and secrets of it end as those of every ended preview. A running
//! preview without a lease is from a server of the release before: the sweeper counts and logs
//! the ones older than [`PREVIEW_RUN_MAX`], and ends them only with
//! [`super::super::AppConfig::end_old_previews`].

use super::super::AppService;
use super::super::bindings::{app_ctx, refuse_not_ready};
use super::super::image_gc::BUILD_DRAIN;
use super::super::store::{AppStore, ExpiredPreview, PREVIEW_LEASE, ReleaseRun, RunMigration};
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
/// How long the repair of a cut release is tried again after a failure. Provisional (PUB2-D2).
const CUT_RELEASE_TRIES_FOR: time::Duration = time::Duration::hours(24);
/// The most rows of each kind in one round of the sweeper.
const PER_ROUND: u32 = 500;

/// The work of the apps area that goes on without its request.
pub(crate) struct Background(tokio::sync::watch::Sender<usize>);

impl Default for Background {
    fn default() -> Self {
        Self(tokio::sync::watch::channel(0).0)
    }
}

/// One counted piece of work; it ends when this drops (also in a panic).
pub(crate) struct Working(Arc<Background>);

impl Background {
    pub(crate) fn begin(self: &Arc<Self>) -> Working {
        self.0.send_modify(|n| *n += 1);
        Working(self.clone())
    }

    async fn idle(&self) {
        let mut count = self.0.subscribe();
        // The sender lives as long as `self`.
        let _ = count.wait_for(|n| *n == 0).await;
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        self.0.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// The renewal of a preview's lease; it stops when this drops.
pub(crate) struct PreviewLease(tokio::task::AbortHandle);

impl PreviewLease {
    /// Takes the lease now and renews it every [`PREVIEW_RENEW_EVERY`], for at most
    /// [`PREVIEW_RUN_MAX`]. A write that fails is logged: the lease before it still holds for
    /// some renewals.
    pub(crate) async fn start(store: Arc<dyn AppStore>, tenant: TenantId, id: Uuid) -> Self {
        renew(&*store, tenant, id).await;
        let task = tokio::spawn(async move {
            let until = tokio::time::Instant::now() + PREVIEW_RUN_MAX;
            let mut tick = tokio::time::interval(PREVIEW_RENEW_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                if tokio::time::Instant::now() >= until || !renew(&*store, tenant, id).await {
                    return;
                }
            }
        });
        Self(task.abort_handle())
    }
}

/// Renews the lease; false when the preview does not run any more.
async fn renew(store: &dyn AppStore, tenant: TenantId, id: Uuid) -> bool {
    match store.renew_preview_run(tenant, id, PREVIEW_LEASE).await {
        Ok(runs) => runs,
        Err(e) => {
            tracing::warn!(target: "ruum::apps", %tenant, deployment = %id, error = %e,
                "could not renew the lease of a running preview; the next try is in a minute");
            true
        }
    }
}

impl Drop for PreviewLease {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl AppService {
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

    /// Resolves once no publish and no stages of a preview run in this process. The server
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
    pub(super) async fn finish_cut_releases(&self) -> Result<usize> {
        let store = &self.deps.store;
        let mut done = 0;
        for run in store.release_runs(PER_ROUND).await? {
            let (tenant, app) = (run.tenant_id, run.app_node_id);
            // Held to the end of this turn. A release that runs has it, so its record waits.
            let Ok(_switch) = self
                .lock_live_switch_within(tenant, app, CUT_RELEASE_WAIT)
                .await
            else {
                continue;
            };
            // The release ended between the list and the switch.
            match store.release_run(tenant, run.deployment_id).await {
                Ok(Some(_)) => {}
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, %app, error = %e,
                        "could not read the record of a release");
                    continue;
                }
            }
            let old = run.started_at < crate::now() - CUT_RELEASE_TRIES_FOR;
            // Both are tried in each round; a second issue is never made (its fingerprint).
            let told = self.tell_cut_migrations(&run).await;
            match self.finish_cut_release(&run).await.and(told) {
                Ok(()) => {}
                Err(e) if old => {
                    tracing::error!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id, error = %e,
                        "gave up on the repair of a release that was cut off; a person publishes the live version again");
                }
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id, error = %e,
                        "could not repair a release that was cut off; the next round tries again");
                    continue;
                }
            }
            match store
                .end_release_run(tenant, app, Some(run.deployment_id))
                .await
            {
                Ok(()) => done += 1,
                Err(e) => tracing::warn!(target: "ruum::apps", %tenant, %app, error = %e,
                    "could not end the record of a repaired release; the next round tries again"),
            }
        }
        Ok(done)
    }

    /// The repair of one app; the caller holds its live switch.
    async fn finish_cut_release(&self, run: &ReleaseRun) -> Result<()> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let store = &self.deps.store;
        self.sync_active_roles(tenant, app).await?;
        let live = match store
            .get_app(tenant, app)
            .await?
            .and_then(|a| a.live_deployment_id)
        {
            Some(id) => store.get_deployment(tenant, app, id).await?,
            None => None,
        };
        // The deployment that recorded the targets: the release checked those of the deployment
        // it published, and a release that was cut before its grants has no rows of its own. The
        // paths of the manifest could name other nodes by now.
        let Some((live, recorded, manifest)) = live.and_then(|d| {
            let recorded = match d.published_from {
                Some(from) if d.id == run.deployment_id => from,
                _ => d.id,
            };
            d.manifest.map(|m| (d.id, recorded, m))
        }) else {
            return Ok(());
        };
        tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id,
            went_live = live == run.deployment_id,
            "a release was cut off (its server stopped); its app follows the live version again");
        self.follow_live_secrets(&app_ctx(tenant, app), app, &manifest, true)
            .await?;
        if self.live_bindings_complete(tenant, app, &manifest).await? {
            return Ok(());
        }
        // An app in the trash gets nothing back; its hook ends the record too.
        if self
            .deps
            .nodes
            .is_trashed(&app_ctx(tenant, app), app)
            .await?
        {
            return Ok(());
        }
        if live != run.deployment_id && run.regrant_live != Some(live) {
            tracing::warn!(target: "ruum::apps", %tenant, %app, deployment = %live,
                "the live version misses access that the release which was cut off did not end");
            return Ok(());
        }
        if !run.actor.is_user() {
            return self
                .tell_cut_release(run, CutRelease::AccessMissing(live))
                .await;
        }
        let ctx = Context {
            tenant,
            actor: run.actor,
            scope: None,
            idempotency_key: None,
        };
        let planned = self
            .check_publish_bindings(&ctx, app, recorded, &manifest)
            .await?;
        refuse_not_ready(&planned)?;
        self.sync_live_bindings(&ctx, app, live, &planned).await
    }

    /// Who tells the owner about migrations of a release that was cut off (the server's issues).
    pub fn set_cut_release_notice(&self, notice: Arc<dyn CutReleaseNotice>) {
        *self.cut_notice.write().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }

    /// Tells the owner about the migrations that ran on live databases for a release that never
    /// went live. Nothing is undone.
    async fn tell_cut_migrations(&self, run: &ReleaseRun) -> Result<()> {
        let (tenant, app) = (run.tenant_id, run.app_node_id);
        let Some(bindings) = self.db().filter(|_| !run.migrations.is_empty()) else {
            return Ok(());
        };
        if self
            .deps
            .store
            .get_app(tenant, app)
            .await?
            .is_none_or(|a| a.live_deployment_id == Some(run.deployment_id))
        {
            return Ok(());
        }
        let mut names: BTreeMap<NodeId, HashSet<&str>> = BTreeMap::new();
        for m in &run.migrations {
            names.entry(m.database_id).or_default().insert(&m.name);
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
            None => Ok(()),
        }
    }
}

/// What a release that was cut off left for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CutRelease {
    /// It never went live, and these migrations ran, or may have run, on live databases.
    Migrations(Vec<RunMigration>),
    /// This live version misses grants, and nobody may give them for the publisher (an agent or
    /// an automatic rollback).
    AccessMissing(Uuid),
}

/// Tells the owner of an app what a release that was cut off left for a person.
#[async_trait]
pub trait CutReleaseNotice: Send + Sync {
    async fn tell(&self, run: &ReleaseRun, what: &CutRelease) -> Result<()>;
}

/// The server's [`CutReleaseNotice`]: an issue in the app's monitoring folder with the app as
/// actor, once per release and kind (its fingerprint). It holds a copy of the services as
/// [`super::super::image_heal::IssueNotice`] does; set it once they are complete.
pub struct CutReleaseIssues {
    services: crate::Services,
}

impl CutReleaseIssues {
    pub fn new(services: crate::Services) -> Self {
        Self { services }
    }
}

/// The fingerprint of the issue of a cut release: prefix `c` (not one of `0`, `a`, `d`, `e`, `f`,
/// the other issues of the platform), 32 lower-case hex characters.
fn cut_fingerprint(deployment: Uuid, what: &CutRelease) -> String {
    let kind = match what {
        CutRelease::Migrations(_) => "migrations",
        CutRelease::AccessMissing(_) => "access",
    };
    let digest =
        blake3::hash(format!("ruum.cut_release.v1\0{kind}\0{deployment}").as_bytes()).to_hex();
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
        let Some(folder) = store.monitoring_folder(tenant, app).await? else {
            tracing::error!(target: "ruum::apps", %tenant, %app, deployment = %run.deployment_id,
                "no monitoring folder for the issue of a release that was cut off");
            return Ok(());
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
                         since. The version that was live before still serves.\n\n\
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
                    "The server stopped in the middle of a publish by an agent or of an automatic \
                     rollback (deployment `{}`). The live version (deployment `{live}`) does not \
                     have all the access that its app.yaml asks for, and only a person can give \
                     it.\n\n\
                     Publish the live version again: that gives the missing access.",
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
    }
}
