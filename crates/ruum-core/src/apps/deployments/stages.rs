//! The stages of a deployment (`AppDeployment.stages`, an open set) and the stages that run
//! after the `202` of `createAppDeployment`: `image`, `start` and `check` for a static app.

use super::super::AppService;
use super::super::static_site::SiteIndex;
use crate::actor::Context;
use crate::error::ErrorCode;
use crate::ids::{NodeId, TenantId};
use crate::runtime::{
    self, ImageRef, InstanceState, Limits, RuntimeDriver, SecretValue, ServiceSpec, StaticImage,
    WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use crate::usage::{Charged, Meter, UsageEvent};
use serde_json::{Value, json};
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

/// The stages in their order (`AppDeploymentStage.name`). `migrations` (card W-2d) is listed
/// only for a manifest with migrations, and `switch` only for a release.
pub const STAGE_NAMES: &[&str] = &[
    "unpack",
    "validate",
    "build",
    "test",
    "bindings",
    "migrations",
    "image",
    "start",
    "check",
];

fn time(t: OffsetDateTime) -> Value {
    Value::String(
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    )
}

fn stage(name: &str, state: &str, at: Option<OffsetDateTime>) -> Value {
    let done = matches!(state, "done" | "skipped" | "failed");
    json!({
        "name": name,
        "state": state,
        "message": null,
        "error": null,
        "started_at": at.filter(|_| state != "skipped").map(time),
        "finished_at": at.filter(|_| done && state != "skipped").map(time),
    })
}

/// The stages of a new preview: the cheap ones ran before the answer. The stage `bindings`
/// writes the grants after the answer (card B-1); without bindings it has nothing to do (P-62:
/// `skipped`).
///
/// A node22 app (`server`, card I6-13) runs the stage `build` too. A manifest with migrations
/// (card W-2d) gets the stage `migrations` after `bindings`; without them the list is as before.
pub fn initial(now: OffsetDateTime, bindings: bool, server: bool, migrations: bool) -> Value {
    let mut list = vec![
        stage("unpack", "done", Some(now)),
        stage("validate", "done", Some(now)),
        if server {
            stage("build", "pending", None)
        } else {
            stage("build", "skipped", None)
        },
        stage("test", "skipped", None),
        if bindings {
            stage("bindings", "pending", None)
        } else {
            stage("bindings", "skipped", None)
        },
    ];
    if migrations {
        list.push(stage("migrations", "pending", None));
    }
    list.extend([
        stage("image", "pending", None),
        stage("start", "pending", None),
        stage("check", "pending", None),
    ]);
    Value::Array(list)
}

/// The stages of a release (a publish or a rollback): every stage ran before the switch (the
/// bindings of the live principal are checked before it and granted with it, card B-1).
/// A node22 release (`server`) reuses the image its preview built: `build` is `done`.
pub fn release(now: OffsetDateTime, bindings: bool, server: bool, migrations: bool) -> Value {
    Value::Array(vec![
        stage("unpack", "done", Some(now)),
        stage("validate", "done", Some(now)),
        if server {
            stage("build", "done", Some(now))
        } else {
            stage("build", "skipped", None)
        },
        stage("test", "skipped", None),
        if bindings {
            stage("bindings", "done", Some(now))
        } else {
            stage("bindings", "skipped", None)
        },
        if migrations {
            stage("migrations", "done", Some(now))
        } else {
            stage("migrations", "skipped", None)
        },
        stage("image", "done", Some(now)),
        stage("start", "done", Some(now)),
        stage("check", "done", Some(now)),
        stage("switch", "done", Some(now)),
    ])
}

/// Sets the state of stage `name`; `failed` also sets its message and machine-readable error.
fn set(stages: &mut Value, name: &str, state: &str, err: Option<&StageError>) {
    let now = crate::now();
    let Some(list) = stages.as_array_mut() else {
        return;
    };
    for s in list.iter_mut() {
        if s["name"] != name {
            continue;
        }
        s["state"] = json!(state);
        if state == "running" {
            s["started_at"] = time(now);
        }
        if matches!(state, "done" | "failed") {
            if s["started_at"].is_null() {
                s["started_at"] = time(now);
            }
            s["finished_at"] = time(now);
        }
        if let Some(e) = err {
            s["message"] = json!(e.message);
            s["error"] = json!({
                "code": e.code.as_str(),
                "hint": e.hint,
                "details": e.details,
            });
        }
    }
}

/// What the author of an always-on app reads at its preview (card LR-5b).
pub(crate) const PREVIEW_SLEEPS: &str =
    "A preview sleeps when nobody uses it. The app is always on after you publish it.";

/// Writes `text` on the stage `name`, which goes on or ended well.
fn note(stages: &mut Value, name: &str, text: &str) {
    for s in stages.as_array_mut().into_iter().flatten() {
        if s["name"] == name {
            s["message"] = json!(text);
        }
    }
}

/// After a failed stage: every stage that has not finished (`pending`, `waiting`, `running`)
/// is `skipped`; a stage that is `done` stays `done` (review of W-2d, 2). The order of the
/// list is not the order of the run (a node22 app runs `bindings` and `migrations` before
/// `build`), so the stages after the failed one in the list are not the ones that did not run.
pub(crate) fn skip_unfinished(stages: &mut Value) {
    let Some(list) = stages.as_array_mut() else {
        return;
    };
    for s in list.iter_mut() {
        if !matches!(s["state"].as_str(), Some("done" | "skipped" | "failed")) {
            s["state"] = json!("skipped");
        }
    }
}

/// Marks the stage that ran when its server stopped as failed (hint `interrupted`), and the
/// ones after it as skipped (card PUBLISH-2). Returns the name of the failed stage.
pub(super) fn interrupt(stages: &mut Value) -> &'static str {
    let in_state = |state: &str| {
        let list = stages.as_array()?;
        let s = list.iter().find(|s| s["state"] == state)?;
        STAGE_NAMES.iter().find(|n| s["name"] == **n).copied()
    };
    let name = in_state("running")
        .or_else(|| in_state("pending"))
        .unwrap_or("check");
    let mut e = StageError::new(
        name,
        super::store::INTERRUPTED,
        "the server stopped while this step ran; deploy again",
    );
    e.hint = Some(super::store::INTERRUPTED.into());
    set(stages, name, "failed", Some(&e));
    skip_unfinished(stages);
    name
}

/// The error of a stage `build` that waits for a build slot of the workspace (`waiting`), or
/// that waited too long (card LIM-1).
fn build_slots_busy(limit: u32, waiting: bool) -> StageError {
    let mut e = StageError::new(
        "build",
        "build_slots_busy",
        format!("this space runs {limit} build(s) at a time; this one waits for a free build slot"),
    );
    e.code = ErrorCode::WorkspaceLimitReached;
    e.hint = Some("builds".into());
    e.details = json!({ "limit": limit, "waiting": waiting });
    e
}

/// The stage error of a refused image room (card REG-CAP): the code, hint and details of the
/// direct answer.
fn image_room_error(err: crate::error::Error) -> StageError {
    match err {
        crate::error::Error::Api(a) => {
            let reason = match (a.code, a.details.as_deref().and_then(|d| d.get("reason"))) {
                (ErrorCode::QuotaExceeded, _) => "quota_exceeded",
                (_, Some(r)) if r == "registry_full" => "registry_full",
                _ => "registry_unavailable",
            };
            let mut e = StageError::new("build", reason, a.message.clone());
            e.code = a.code;
            e.hint = a.hint.clone();
            e.details = a.details.as_deref().cloned().unwrap_or(Value::Null);
            e
        }
        other => {
            tracing::warn!(error = %other, "the room for an app image could not be checked");
            StageError::new(
                "build",
                "registry_unavailable",
                "the room for the app image could not be checked",
            )
        }
    }
}

/// The error of a stage whose build slot was lost (its lease ran out: the store was out of
/// reach, card LIM-1).
fn build_slot_lost(stage: &'static str) -> StageError {
    StageError::new(
        stage,
        "build_slot_lost",
        "the build slot of this space was lost; try again",
    )
}

/// Takes the wait marks of `set` off stage `name` again (its message and error).
fn clear_wait(stages: &mut Value, name: &str) {
    if let Some(list) = stages.as_array_mut() {
        for s in list.iter_mut().filter(|s| s["name"] == name) {
            s["message"] = Value::Null;
            s["error"] = Value::Null;
        }
    }
}

/// A failed stage: the stage, a snake_case reason (`app.deployment_failed.reason`), the error
/// of the stage (`AppStageError`) and a message for callers with `edit`.
#[derive(Clone, Debug)]
pub struct StageError {
    pub stage: &'static str,
    pub reason: &'static str,
    pub code: ErrorCode,
    pub hint: Option<String>,
    pub message: String,
    pub details: Value,
}

impl StageError {
    pub(crate) fn new(
        stage: &'static str,
        reason: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            stage,
            reason,
            code: ErrorCode::Internal,
            hint: None,
            message: message.into(),
            details: json!({}),
        }
    }
}

/// The work of one preview after the `202`.
pub(crate) struct Run {
    pub id: Uuid,
    pub app: NodeId,
    pub manifest: Value,
    pub files: Vec<(String, bytes::Bytes)>,
    pub stages: Value,
    /// The deployment slot ([`super::DeploySlots`]), held while the files are in memory and
    /// freed once the image stage has stored them (or the run ends).
    pub slot: Option<super::DeploySlot>,
    /// The manifest has bindings: the stage `bindings` runs (card B-1).
    pub bindings: bool,
    /// The last trash of the app when the preview was asked for (card PUBLISH-2).
    pub trash_seq: i64,
    /// The migrations of the archive (card W-2d): the stage `migrations` runs when there are
    /// any.
    pub migrations: Vec<super::preview_migrations::PlannedMigration>,
    /// A node22 app (card I6-13): the archive as uploaded, for the stage `build`; `None` for a
    /// static app. Held (with the slot) until the build has read it.
    pub archive: Option<bytes::Bytes>,
}

impl StageError {
    /// The failed stage `bindings` with the machine-readable error of its refusal (card B-1):
    /// `permission_denied` (`binding_not_allowed`), `conflict` (`bindings_not_ready`) or
    /// `validation_failed` with a pointer.
    fn of_bindings(err: &crate::error::Error) -> Self {
        match err {
            crate::error::Error::Api(a) => {
                let reason = match a.code {
                    ErrorCode::PermissionDenied => "binding_not_allowed",
                    ErrorCode::Conflict => "bindings_not_ready",
                    ErrorCode::ValidationFailed => "binding_invalid",
                    _ => "bindings_failed",
                };
                let mut e = StageError::new("bindings", reason, a.message.clone());
                e.code = a.code;
                e.hint = a.hint.clone();
                e.details = a.details.as_deref().cloned().unwrap_or(Value::Null);
                e
            }
            other => {
                tracing::warn!(error = %other, "the bindings stage failed");
                StageError::new(
                    "bindings",
                    "bindings_failed",
                    "the bindings could not be granted",
                )
            }
        }
    }
}

/// The spec of a static image: a service that runs no code (R-1's rules).
fn static_spec(identity: WorkloadIdentity, image: StaticImage) -> WorkloadSpec {
    WorkloadSpec {
        identity,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: None,
            idle_timeout: None,
        }),
        image: ImageRef::Static(image),
        command: Vec::new(),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        // A static instance runs no code, so the token reaches nothing; it is random anyway.
        workload_token: SecretValue::new(hex::encode(rand::random::<[u8; 32]>())),
        limits: Limits {
            cpu_millis: 100,
            memory_bytes: 16 * 1024 * 1024,
            disk_bytes: 16 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

/// Applies a static image through the runtime driver (the stage `start`): the driver checks the
/// image and reports a running instance; the instance is then stopped, because the gateway
/// serves the files from the site index and no code runs.
pub async fn start_static(
    driver: &dyn RuntimeDriver,
    tenant: TenantId,
    app: NodeId,
    deployment: Uuid,
    environment: runtime::Environment,
    image: StaticImage,
) -> Result<(), StageError> {
    let identity = WorkloadIdentity {
        tenant,
        app,
        deployment,
        environment,
    };
    let fail = |e: runtime::RuntimeError| {
        let mut s = StageError::new(
            "start",
            "runtime_refused",
            format!("the runtime refused the static image: {e}"),
        );
        s.details = json!({ "runtime_error": e.code() });
        s
    };
    let status = driver
        .start(static_spec(identity, image))
        .await
        .map_err(fail)?;
    let mut state = status.state;
    for _ in 0..50 {
        if state != InstanceState::Starting {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        state = driver.status(tenant, status.id).await.map_err(fail)?.state;
    }
    let running = state == InstanceState::Running;
    if let Err(e) = driver.stop(tenant, status.id).await {
        tracing::warn!(%tenant, error = %e, "could not stop a static instance");
    }
    if running {
        Ok(())
    } else {
        Err(StageError::new(
            "start",
            "not_running",
            format!("the static instance did not start (state {})", state.name()),
        ))
    }
}

/// The result of the static check: `/` and every route of `check.routes` resolve in the
/// site index (the browser check is card O-4).
#[derive(Clone, Debug)]
pub struct CheckOutcome {
    pub passed: bool,
    /// `AppCheckResult`.
    pub result: Value,
}

/// The static check of a site (see [`CheckOutcome`]).
pub fn check_site(index: &SiteIndex, manifest: &Value) -> CheckOutcome {
    let mut routes: Vec<String> = vec!["/".into()];
    if let Some(list) = manifest.pointer("/check/routes").and_then(Value::as_array) {
        for r in list.iter().filter_map(Value::as_str) {
            if !routes.iter().any(|x| x == r) {
                routes.push(r.to_string());
            }
        }
    }
    let mut details = Vec::new();
    for r in &routes {
        let path = r.split(['?', '#']).next().unwrap_or_default();
        // Decoded as the gateway decodes the path of a request (card GATEWAY-3).
        let path = super::super::static_site::decode_path(path);
        let found = path
            .as_deref()
            .and_then(super::super::static_site::request_path)
            .and_then(|p| index.resolve(p, true))
            .is_some();
        if !found && details.len() < 50 {
            details.push(json!({
                "route": r,
                "kind": "failed_request",
                "message": "the site has no file for this route (index.html, spa_fallback or the file itself)",
            }));
        }
    }
    let failed = details.len();
    CheckOutcome {
        passed: failed == 0,
        result: json!({
            "passed": failed == 0,
            "routes": routes.len(),
            "console_errors": 0,
            "failed_requests": failed,
            "server_errors": 0,
            "new_issue_ids": [],
            "details": details,
        }),
    }
}

/// The SPA fallback file of a manifest (`/static/spa_fallback`, relative to the site root).
pub(crate) fn spa_fallback(manifest: &Value) -> Option<String> {
    manifest
        .pointer("/static/spa_fallback")
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches("./").to_string())
}

impl AppService {
    /// The stages after the `202` of a preview. Every failure ends in a `failed` deployment
    /// with `app.deployment_failed`; nothing here answers a request.
    ///
    /// The stages stop where they are when this server loses the preview's lease (card
    /// PUBLISH-2), and before the next stage when the preview ended meanwhile (the sweeper of
    /// another server, a purge). What they left then ends here as in the sweeper.
    pub(crate) async fn run_stages(
        self: Arc<Self>,
        ctx: Context,
        mut run: Run,
        mut lease: super::runs::PreviewLease,
    ) {
        let outcome = tokio::select! {
            biased;
            r = self.stages(&ctx, &mut run) => Some(r),
            () = lease.lost() => None,
        };
        let stored = match outcome {
            Some(Ok(check)) => self
                .deps
                .store
                .finish_preview(&ctx, run.id, &run.stages, Some(&check))
                .await
                .map(|_| ()),
            Some(Err(failed)) if failed.0.reason != super::store::INTERRUPTED => {
                let (e, check) = *failed;
                set(&mut run.stages, e.stage, "failed", Some(&e));
                skip_unfinished(&mut run.stages);
                self.deps
                    .store
                    .fail_deployment(&ctx, run.id, &run.stages, check.as_ref(), e.stage, e.reason)
                    .await
            }
            None | Some(Err(_)) => {
                self.stop_interrupted(&ctx, &mut run).await;
                Ok(())
            }
        };
        if let Err(e) = stored {
            tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, error = %e,
                "could not store the end of a deployment");
        }
        // The rows of a preview that failed, or that this one superseded, end now (card B-1).
        if let Err(e) = self.end_preview_bindings(ctx.tenant, Some(run.app)).await {
            tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, error = %e,
                "could not end the bindings of ended previews; the repair pass will");
        }
        self.notify_changed();
    }

    /// The end of a preview whose stages stopped half way: it fails, if nobody ended it yet, and
    /// what the stages wrote goes.
    async fn stop_interrupted(&self, ctx: &Context, run: &mut Run) {
        let stage = interrupt(&mut run.stages);
        let app = super::super::bindings::app_ctx(ctx.tenant, run.app);
        match self
            .deps
            .store
            .fail_deployment(
                &app,
                run.id,
                &run.stages,
                None,
                stage,
                super::store::INTERRUPTED,
            )
            .await
        {
            Err(e) if !crate::nodes::rules::is_not_found(&e) => {
                tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, error = %e,
                    "could not end a preview whose stages stopped; the sweeper will");
            }
            _ => tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, stage,
                "the stages of a preview stopped: its lease was lost, or it ended meanwhile"),
        }
        self.after_previews_ended(&[super::store::ExpiredPreview {
            tenant_id: ctx.tenant,
            app_node_id: run.app,
            id: run.id,
        }])
        .await;
    }

    /// The stage `bindings` in a task of its own: a run that stops half way never leaves a
    /// branch without its row. When nobody waits for the answer any more, the rows of the ended
    /// preview end after it.
    async fn granted_bindings(
        self: &Arc<Self>,
        ctx: &Context,
        run: &Run,
    ) -> crate::error::Result<Vec<super::super::store::BindingRow>> {
        let (me, ctx, working) = (self.clone(), ctx.clone(), self.background.begin());
        let (app, id, manifest) = (run.app, run.id, run.manifest.clone());
        let trash_seq = run.trash_seq;
        let (answer, granted) = tokio::sync::oneshot::channel();
        tokio::spawn(crate::authz::in_current_request(async move {
            let _working = working;
            #[cfg(test)]
            super::super::bindings::database::Pause::hold(&me.pause_bindings_stage).await;
            let mut r = me.bindings_stage(&ctx, app, id, &manifest).await;
            // After the grants: a trash that commits later has a hook that sees them. One from
            // before ended the access of the app, and a restore does not give it back.
            if let Ok(rows) = &r
                && let Err(e) = me.refuse_trashed(ctx.tenant, app, trash_seq).await
            {
                let as_app = super::super::bindings::app_ctx(ctx.tenant, app);
                let reason = super::super::store::RevokeReason::AppTrashed;
                if let Err(c) = me.ends().revoke(&as_app, rows, reason).await {
                    tracing::warn!(tenant = %ctx.tenant, deployment = %id, error = %c,
                        "could not end the bindings of a preview whose app was in the trash; the end of the run will");
                }
                r = Err(e);
            }
            if answer.send(r).is_err()
                && let Err(e) = me.end_preview_bindings(ctx.tenant, Some(app)).await
            {
                tracing::warn!(tenant = %ctx.tenant, deployment = %id, error = %e,
                    "could not end the bindings of a preview that stopped; the repair pass will");
            }
        }));
        granted.await.map_err(|_| {
            crate::error::Error::Internal("the stage `bindings` stopped".to_string())
        })?
    }

    /// Stores the stages before the next one runs. An error when the preview ended meanwhile:
    /// then nothing more may run for it. A store that fails does not stop the run (the lease
    /// does, when that lasts).
    async fn progress(&self, ctx: &Context, run: &Run) -> Result<(), StageError> {
        let stored = self
            .deps
            .store
            .update_stages(ctx.tenant, run.id, &run.stages)
            .await;
        self.notify_changed();
        match stored {
            Ok(true) => Ok(()),
            Ok(false) => Err(StageError::new(
                "check",
                super::store::INTERRUPTED,
                "the preview ended while its steps ran",
            )),
            Err(e) => {
                tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, error = %e,
                    "could not store the stages of a deployment");
                Ok(())
            }
        }
    }

    /// `image`, `start`, `check`. The check result on success; the failed stage (and the check
    /// result, when the check ran) otherwise.
    async fn stages(
        self: &Arc<Self>,
        ctx: &Context,
        run: &mut Run,
    ) -> Result<Value, Box<(StageError, Option<Value>)>> {
        let tenant = ctx.tenant;
        // bindings (card B-1): the check again, then the rows and tuples of the preview.
        let mut granted = Vec::new();
        if run.bindings {
            set(&mut run.stages, "bindings", "running", None);
            self.progress(ctx, run)
                .await
                .map_err(|e| Box::new((e, None)))?;
            granted = self
                .granted_bindings(ctx, run)
                .await
                .map_err(|e| Box::new((StageError::of_bindings(&e), None)))?;
            set(&mut run.stages, "bindings", "done", None);
        }
        // migrations (card W-2d): on the preview's branches only, before anything is built
        // or started.
        if !run.migrations.is_empty() {
            set(&mut run.stages, "migrations", "running", None);
            self.progress(ctx, run)
                .await
                .map_err(|e| Box::new((e, None)))?;
            let planned = std::mem::take(&mut run.migrations);
            self.migrations_stage(ctx, run.app, run.id, &planned, &granted)
                .await
                .map_err(|e| Box::new((e, None)))?;
            set(&mut run.stages, "migrations", "done", None);
        }
        if let Some(archive) = run.archive.take() {
            return self.server_stages(ctx, run, archive).await;
        }
        // image
        set(&mut run.stages, "image", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        if run.files.is_empty() {
            let mut e = StageError::new(
                "image",
                "static_root_empty",
                "the static root of the archive holds no files",
            );
            e.code = ErrorCode::ValidationFailed;
            e.hint = Some("/static/root".into());
            e.details = json!({ "pointer": "/static/root" });
            return Err(Box::new((e, None)));
        }
        // No request can name such a file: an address with `%25` is refused, so that an encoding
        // inside an encoding never passes (card GATEWAY-3).
        if let Some((name, _)) = run.files.iter().find(|(name, _)| name.contains('%')) {
            let mut e = StageError::new(
                "image",
                "static_name_percent",
                "a file name of a static site cannot have a %",
            );
            e.code = ErrorCode::ValidationFailed;
            e.hint = Some("static_name_percent".into());
            e.details = json!({ "file": name });
            return Err(Box::new((e, None)));
        }
        let spa = spa_fallback(&run.manifest);
        // Under the tenant's site lock (shared), with the free storage as the budget: the
        // garbage collection never deletes an object that this write found and did not store
        // again, and the quota holds (backlog W2S-1).
        let written = async {
            let _sites = self
                .lock_sites(tenant, false, crate::apps::static_gc::SITE_LOCK_WAIT)
                .await?;
            let free = self.static_free_bytes(tenant).await?;
            self.deps
                .sites
                .write_site_within(tenant, run.id, &run.files, spa, Some(free))
                .await
        }
        .await
        .map_err(|err| {
            if let crate::error::Error::Api(a) = &err
                && a.code == ErrorCode::QuotaExceeded
            {
                let mut e = StageError::new("image", "quota_exceeded", a.message.clone());
                e.code = ErrorCode::QuotaExceeded;
                e.hint = a.hint.clone();
                e.details = a.details.as_deref().cloned().unwrap_or(Value::Null);
                return Box::new((e, None));
            }
            tracing::warn!(%tenant, deployment = %run.id, error = %err, "the image stage failed");
            Box::new((
                StageError::new(
                    "image",
                    "image_failed",
                    "the static files could not be stored",
                ),
                None,
            ))
        })?;
        // The files are stored: free their memory and the slot that bounds it.
        run.files = Vec::new();
        run.slot = None;
        if written.new_bytes > 0 {
            let event = UsageEvent {
                tenant,
                app: run.app,
                deployment: Some(run.id),
                charged: Charged::App,
                meter: Meter::StorageBytes,
                quantity: i64::try_from(written.new_bytes).unwrap_or(i64::MAX),
                at: crate::now(),
            };
            if let Err(e) = self.deps.usage.record(event).await {
                tracing::warn!(%tenant, error = %e, "could not record the storage meter");
            }
        }
        set(&mut run.stages, "image", "done", None);
        // start
        set(&mut run.stages, "start", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        // In a task of its own: it stops the instance it started also when this run stops.
        let (driver, app, id) = (self.deps.runtime.clone(), run.app, run.id);
        let image = written.image.clone();
        tokio::spawn(async move {
            let preview = runtime::Environment::Preview;
            start_static(&*driver, tenant, app, id, preview, image).await
        })
        .await
        .unwrap_or_else(|e| {
            Err(StageError::new(
                "start",
                "runtime_refused",
                format!("the static start stopped: {e}"),
            ))
        })
        .map_err(|e| Box::new((e, None)))?;
        set(&mut run.stages, "start", "done", None);
        // check
        set(&mut run.stages, "check", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        let index = match self.deps.sites.read_index(tenant, run.id).await {
            Ok(Some(i)) if i == written.index => i,
            _ => {
                return Err(Box::new((
                    StageError::new(
                        "check",
                        "index_unreadable",
                        "the site index does not read back",
                    ),
                    None,
                )));
            }
        };
        let check = check_site(&index, &run.manifest);
        if !check.passed {
            let mut e = StageError::new(
                "check",
                "check_failed",
                format!(
                    "{} route(s) of the check have no file in the site (see check.details)",
                    check.result["failed_requests"]
                ),
            );
            e.code = ErrorCode::ValidationFailed;
            e.hint = Some("/check/routes".into());
            e.details = json!({ "pointer": "/check/routes" });
            return Err(Box::new((e, Some(check.result))));
        }
        set(&mut run.stages, "check", "done", None);
        Ok(check.result)
    }

    /// Waits for a build slot of the workspace (card LIM-1, [`crate::apps::limits`]). While
    /// none is free, the stage `build` is `pending` with the error `workspace_limit_reached`
    /// (hint `builds`, `details.limit`, `details.waiting: true`); the error goes when a slot is
    /// taken. After the limits' `build_wait` the stage fails with the same code.
    async fn wait_build_slot(
        &self,
        ctx: &Context,
        run: &mut Run,
    ) -> Result<crate::apps::limits::BuildSlot, StageError> {
        let limits = &self.deps.config.limits;
        let deadline = tokio::time::Instant::now() + limits.build_wait;
        let mut shown = false;
        loop {
            let claimed = crate::apps::limits::BuildSlot::claim(
                self.deps.store.clone(),
                limits,
                ctx.tenant,
                run.id,
            )
            .await;
            match claimed {
                Ok(Ok(slot)) => {
                    if shown {
                        clear_wait(&mut run.stages, "build");
                    }
                    return Ok(slot);
                }
                Ok(Err(limit)) => {
                    if tokio::time::Instant::now() >= deadline {
                        let mut e = build_slots_busy(limit, false);
                        e.message =
                            "every build slot of this space stayed busy; try again when a build has ended"
                                .into();
                        return Err(e);
                    }
                    if !shown {
                        shown = true;
                        set(
                            &mut run.stages,
                            "build",
                            "pending",
                            Some(&build_slots_busy(limit, true)),
                        );
                        self.progress(ctx, run).await?;
                    }
                }
                Err(err) => {
                    tracing::warn!(tenant = %ctx.tenant, deployment = %run.id, error = %err,
                        "a build slot could not be claimed");
                    if crate::nodes::rules::is_not_found(&err)
                        || tokio::time::Instant::now() >= deadline
                    {
                        return Err(StageError::new(
                            "build",
                            "build_unavailable",
                            "no build slot could be claimed",
                        ));
                    }
                }
            }
            tokio::time::sleep(limits.build_poll).await;
        }
    }

    /// `build`, `image`, `start` and `check` of a node22 preview (card I6-13,
    /// [`super::node22`]).
    async fn server_stages(
        &self,
        ctx: &Context,
        run: &mut Run,
        archive: bytes::Bytes,
    ) -> Result<Value, Box<(StageError, Option<Value>)>> {
        let tenant = ctx.tenant;
        let identity = WorkloadIdentity {
            tenant,
            app: run.app,
            deployment: run.id,
            environment: runtime::Environment::Preview,
        };
        // A build slot of the workspace (card LIM-1), held through the build and the start
        // check: the stage `build` waits for one, `pending`, and says so.
        let build_slot = self
            .wait_build_slot(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        // The room for its image (card REG-CAP), checked again now that the build holds a
        // slot: the check before the `202` may be minutes old. The total of all tenants is
        // measured now, not taken from this process's last measure (Kimi re-review, finding 3),
        // and in one of this server's push places, held until the build ends: a build that
        // passed the check does not wait behind other builds before it pushes.
        let place = self
            .image_push_place(crate::apps::image_gc::IMAGE_GATE_WAIT)
            .await
            .map_err(|()| {
                Box::new((
                    super::node22::build_error(&crate::runtime::RuntimeError::Unavailable {
                        reason: "every build slot of this server is busy; try again in a few \
                                 minutes"
                            .into(),
                    }),
                    None,
                ))
            })?;
        self.check_image_room(tenant, true)
            .await
            .map_err(|err| Box::new((image_room_error(err), None)))?;
        // build: the archive as uploaded, no secret and no binding (the builder's input has
        // no field for them).
        set(&mut run.stages, "build", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        // A lost build slot stops the build (another build may have its place now).
        let lost = build_slot.lost();
        let built = tokio::select! {
            b = self.node22_build(identity, archive) => b,
            () = lost => Err(build_slot_lost("build")),
        };
        // The build has pushed (or failed): the next build of this server may check its room.
        drop(place);
        // The build has read the archive: free the slot that bounds the memory.
        run.slot = None;
        let digest = built.map_err(|e| Box::new((e, None)))?;
        set(&mut run.stages, "build", "done", None);
        // image: the digest, once, on the deployment.
        set(&mut run.stages, "image", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        match self
            .deps
            .store
            .set_image_digest(tenant, run.id, digest.as_str())
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return Err(Box::new((
                    StageError::new(
                        "image",
                        "image_failed",
                        "the deployment ended before its image was recorded",
                    ),
                    None,
                )));
            }
            Err(e) => {
                tracing::warn!(%tenant, deployment = %run.id, error = %e, "the image digest could not be stored");
                return Err(Box::new((
                    StageError::new("image", "image_failed", "the image could not be recorded"),
                    None,
                )));
            }
        }
        set(&mut run.stages, "image", "done", None);
        // start: running and healthy in time, then stopped (scale to zero).
        set(&mut run.stages, "start", "running", None);
        self.progress(ctx, run)
            .await
            .map_err(|e| Box::new((e, None)))?;
        let spec = self
            .node22_check_spec(tenant, identity, &run.manifest, digest.as_str(), true)
            .await
            .map_err(|e| Box::new((e, None)))?;
        // The start check holds the build slot until its instance is stopped; a lost slot
        // stops it.
        let lost = build_slot.lost();
        let check = tokio::select! {
            c = self.node22_start_check(spec, &run.manifest, false, Some(build_slot)) => c,
            () = lost => Err(build_slot_lost("start")),
        }
        .map_err(|e| Box::new((e, None)))?;
        set(&mut run.stages, "start", "done", None);
        if crate::apps::keeper::asks_always_on(Some(&run.manifest)) {
            note(&mut run.stages, "start", PREVIEW_SLEEPS);
        }
        // check: the result of the start (the browser check is card O-4).
        set(&mut run.stages, "check", "running", None);
        set(&mut run.stages, "check", "done", None);
        Ok(check)
    }
}
