//! Deployments of web apps: `createAppDeployment` (previews), `publishAppDeployment` (publish
//! and rollback), the app branch of `restoreVersion` and `listVersions`, and the preview
//! sweeper (cards W-2 and the static part of W-3a, built together as card W-2s).
//!
//! # `createAppDeployment`
//!
//! Needs `edit` on the app and `view` on the source (an agent: its user's right intersected
//! with its scope). A source the caller cannot view fails exactly like a missing node, and a
//! `version_id` that is not a version of the source file fails exactly like a missing version.
//! The source is a file node (an archive) at a given or its head version, or a folder: the
//! platform packs the head versions of its files (also in subfolders; links, typed nodes and
//! files without content are left out) into a ustar archive and records them in
//! `source.files`. A source in the trash is `409 conflict`.
//!
//! The cheap stages run before the answer and leave no deployment row when they refuse:
//! `unpack` ([`super::archive`], with the limits of the tenant's plan, P-58), `validate` (the
//! YAML reader of [`yaml`], then [`super::manifest::validate`] with the tenant's plan; a bad
//! manifest is `422` with `error.details.pointer`), the fail-closed checks of the cards that
//! are not built yet: a runtime other than `static`
//! (`runtime_not_ready`; `node22` is built by card I6-13 and runs only when the server set a
//! builder, [`node22`], which also lists the parts of a node22 manifest that still refuse) and
//! `secrets` without a secret store (`secrets_not_ready`; card W-4, [`super::secrets`]: a key
//! pair generator still refuses; a stored secret of another kind is `409`), and the
//! bindings ([`super::bindings`], card B-1: the resolution and the deployer check, `403`
//! `binding_not_allowed`, `422` for a role rule, `409 bindings_not_ready` for database and API
//! bindings). With no binding the stage `bindings` is `skipped`; with node bindings it writes
//! the preview's grants after the `202`. `migrations` (card W-2d, [`preview_migrations`]) are
//! checked before the answer (each key a database binding with role `edit`, the files of each
//! folder; else `422` with the pointer) and run after the stage `bindings` in a stage
//! `migrations` of their own, on the preview's branch only; the stage is listed only for a
//! manifest with migrations. A publish runs the new migrations on the live databases (card
//! W-3a-m, [`preview_migrations`]). `test` is always `skipped` in step 3; `build` runs for
//! a node22 app ([`node22`]) and is `skipped` for a static one.
//!
//! A deployment holds a slot from before the source is read until its image stage has stored
//! the files (or its run ends): at most
//! [`TENANT_DEPLOYS`] per tenant and [`GLOBAL_DEPLOYS`] per process. A request waits up to
//! [`DEPLOY_SLOT_WAIT`] for a slot, holding no archive, then gets `409 conflict` with
//! `Retry-After`, before anything is read or stored. Unpacking runs on the blocking pool.
//! A node22 preview holds its slot until its build has read the archive; at most
//! [`SERVER_DEPLOYS`] of them hold a slot at the same time in a process, and one more gets
//! `409 conflict` at once, so their builds never take every slot (review I6-13, 1).
//!
//! After the `202` the stages `image` (the files under `static.root` as content-addressed
//! objects and the site index, [`super::static_site`]; R-1's `StaticImage`), `start` (the image
//! through the [`crate::runtime::RuntimeDriver`]; a static instance runs no code, so it is
//! stopped once the driver accepted it: the gateway serves the files from the index) and
//! `check` (the index reads back; `/` and every `check.routes` entry resolve in the index, the
//! browser check is card O-4) run in a task. A failed stage writes `app.deployment_failed`; a
//! ready preview writes `app.deployed`. Stage messages can quote archive names and are shown
//! only to callers with `edit`.
//!
//! A preview gets a random `short_id` (8 characters of lower-case base32, unique per tenant,
//! another one on a clash) and expires after the plan's `preview_days` without a request (the
//! gateway moves `expires_at`; the sweeper ends it, state `expired`, and deletes its site index;
//! the file objects stay, they may be shared). A preview with a `draft` label supersedes the
//! older ready preview with that label.
//!
//! The objects of static sites count against the tenant's storage quota, and the garbage
//! collection deletes those that no deployment can serve or deploy again (backlog W2S-1:
//! [`super::static_gc`]). A site whose new objects do not fit is a direct `403
//! quota_exceeded`.
//!
//! # `publishAppDeployment` and the app branch of `restoreVersion`
//!
//! Needs `edit`. A person's publish of a ready preview, or of an older live deployment (a
//! rollback), writes a **new live deployment** with the same archive and manifest (its site
//! index is a copy of the old one's: the same file objects), a new version of the app node
//! (encoding `app_release_v1`, decision 0006-2), makes it live, supersedes the old live one and
//! writes `version.created` (or `version.restored`), `app.deployed` and for a rollback
//! `app.rolled_back` (reason `manual`), in one store transaction (P-62: a rollback answers with
//! the new deployment, whose manifest is the old one's). Before the switch the bindings are
//! checked again with the publisher for the live principal, the live grants it drops end
//! just before the switch commits, and after it the live principal's other rows follow the new
//! manifest (card B-1, [`AppService::revoke_unplanned_live`] and
//! [`AppService::sync_live_bindings`]). Before the
//! switch every [`LiveReleaseHook`] is called; a hook error fails the publish and the old live deployment
//! keeps serving. Publishing the deployment that is live already changes nothing (`200`), except
//! that a person's publish grants the live bindings again after a restore of the app (card
//! B-1). The
//! hooks, the switch and the repair after a failed switch run in a task of their own ([`runs`]:
//! a caller that goes away does not stop them, and the sweeper repairs what a stopped server
//! left) under the app's live switch (a
//! lock of the process and of the store), so two publishes of one app take turns; a publish
//! that waited and finds another live deployment answers `409 conflict`.
//!
//! The first publish of an app takes the `access` of its app.yaml when the person who
//! publishes could make the app public through `updateAppSettings`, and a person (not an
//! agent) made the deployment and wrote its app.yaml (card APP-1,
//! [`AppService::apply_manifest_access`]); otherwise the app stays `platform`.
//!
//! An agent's publish answers `202` with a pending approval (`AppApprovalRequired`, decision
//! 0006-4): the `app_approvals` row is bound to the archive hash, the hash of the parsed
//! manifest, the preview's resolved bindings (card B-1) and the changes against the live
//! deployment; nothing goes live. The same call of the agent with an approved `approval_id`
//! goes live once, within 15 minutes of the decision, only for that deployment, archive,
//! manifest and binding targets; else `409 conflict`, hint `approval_stale` (card W-3b,
//! [`super::approvals`]). A person's publish ignores `approval_id`. An agent's
//! `restoreVersion` of an app version answers `403 permission_denied`, hint
//! `publishAppDeployment`, with the deployment in `error.details.deployment_id`.
//!
//! # Meters
//!
//! The image stage records the bytes of new static file objects (`storage_bytes`, charged to
//! the app; STEP3 "Costs and metering"). No meter ever names a visitor.

#[cfg(test)]
mod migrations_tests;
pub mod node22;
pub mod preview_migrations;
pub mod runs;
mod source;
#[cfg(test)]
mod source_times_tests;
mod stages;
#[cfg(test)]
mod tests;
pub mod yaml;

use super::archive::{self, Limits};
use super::changes::ReviewedSummary;
use super::plan::AppPlanLimits;
use super::store::{
    self, Archive, DeploymentRow, DeploymentSource, DeploymentState, Environment, NewApproval,
    NewDeployment, Release, ReleaseKind,
};
use super::{AppDeployment, AppService, deployment_view, refuse_share_link};
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::journal::Written;
use crate::paging::{Page, PageRequest};
use crate::versions::{Version, VersionFilter};
use async_trait::async_trait;
use preview_migrations::ArchiveUse;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub use stages::{STAGE_NAMES, StageError};

/// Told after a release replaced the live deployment `old` by `live`, when its live bindings and
/// secret schedules follow it (card LR-4). [`super::sandboxes::SandboxDirectory`] starts the new
/// instance and stops the old one. Not after an automatic rollback, which stops the broken
/// instance itself.
pub trait SandboxReleaseNotice: Send + Sync {
    fn released(&self, old: Uuid, live: DeploymentRow);
}

/// Called when the live deployment of an app changes (a publish or a rollback; the seam 2 of
/// `panel/step3-wave2.md`). Card B-2 implements it (the active flags of app roles) and
/// registers it with [`super::AppService::add_live_hook`].
///
/// The service calls every hook after the new release is checked and before the store switches
/// the live deployment: a hook error fails the publish, the old live deployment keeps serving
/// and nothing of the publish is recorded. A hook must therefore tolerate being called for a
/// switch that then fails in the store (rare: a store error); the service then repairs from the
/// live deployment ([`AppService::repair_after_failed_switch`]), and the next successful switch
/// calls it again with the true `before`. The hooks, the release and the repair of one app run
/// under its live switch ([`AppService::lock_live_switch`]), so two publishes of one app never
/// interleave them.
///
/// `before` is the parsed manifest (`app.yaml` as JSON) of the live deployment before the
/// change (`None` for the first publish); `after` is the manifest of the new live deployment.
/// `actor` is the person who published or rolled back, or the agent whose publish a person
/// approved (with its user as `on_behalf_of`; backlog W3B-3).
#[async_trait]
pub trait LiveReleaseHook: Send + Sync {
    async fn live_changed(
        &self,
        tenant: TenantId,
        app: NodeId,
        before: Option<&Value>,
        after: &Value,
        actor: &Actor,
    ) -> Result<()>;
}

/// How long an agent's pending publish request waits for a person.
pub const APPROVAL_HOURS: i64 = 24;

/// How many deployments of one tenant read, unpack and run their stages at the same time in
/// one process (Kimi W-2s run 10b, 2). A deployment holds its packed and unpacked archive in
/// memory until the image stage has stored the files, so the bound keeps one tenant from taking
/// the server's memory.
pub const TENANT_DEPLOYS: usize = 2;

/// How many deployments of all tenants run at the same time in one process (the same reason).
pub const GLOBAL_DEPLOYS: usize = 4;

/// How many deployments read the tree of their source folder at the same time in one process
/// (provisional). These places are apart from [`GLOBAL_DEPLOYS`]: reading a tree holds no archive
/// in memory. The bounds of one read ([`source::FolderWalkLimits`]) keep the wait for a place short.
pub const GLOBAL_FOLDER_SCANS: usize = GLOBAL_DEPLOYS;

/// How many deployments of a server runtime (`node22`) hold a deployment slot at the same
/// time in one process: one fewer than [`GLOBAL_DEPLOYS`] (review I6-13, 1). A node22 preview
/// holds its slot until its build has read the archive, which can take minutes (the build and
/// the wait for a build slot); the slot left over keeps the static deployments of every tenant
/// going meanwhile.
pub const SERVER_DEPLOYS: usize = GLOBAL_DEPLOYS - 1;

/// How long a deployment request waits for a slot, then `409 conflict` with `Retry-After`.
pub const DEPLOY_SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The deployment slots of one process: at most `per_tenant` per tenant and `global` in all
/// ([`TENANT_DEPLOYS`], [`GLOBAL_DEPLOYS`]). A request waits for a slot before it reads its
/// source, so a waiting request holds no archive in memory; after `wait` it is refused.
pub(crate) struct DeploySlots {
    per_tenant: usize,
    wait: std::time::Duration,
    global: Arc<tokio::sync::Semaphore>,
    /// The share of `global` that server runtimes may hold ([`SERVER_DEPLOYS`]).
    server: Arc<tokio::sync::Semaphore>,
    /// The places for reading source folders ([`GLOBAL_FOLDER_SCANS`]).
    folder_scans: Arc<tokio::sync::Semaphore>,
    tenants: std::sync::Mutex<std::collections::HashMap<TenantId, Arc<tokio::sync::Semaphore>>>,
}

/// The taken slot of a tenant, before the deployment has a slot of the process.
pub(crate) struct TenantDeploySlot {
    permit: tokio::sync::OwnedSemaphorePermit,
    /// How long the request may still wait for its other places.
    left: std::time::Duration,
}

/// One taken slot; dropping it frees the slot.
pub(crate) struct DeploySlot {
    _tenant: tokio::sync::OwnedSemaphorePermit,
    _global: tokio::sync::OwnedSemaphorePermit,
    /// Set for a server runtime ([`DeploySlots::take_server`]).
    server: Option<tokio::sync::OwnedSemaphorePermit>,
}

/// How long a publish waits for the live switch of its app (another publish of the same app
/// runs its hooks and its release), then `409 conflict`.
pub const LIVE_SWITCH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long all databases of an app together may take to answer one read before an automatic
/// rollback (card W-3e). The live switch is held meanwhile.
const DATABASE_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The live-switch locks of one process, one per app (only apps with a switch running or
/// waiting have an entry).
#[derive(Default)]
pub(crate) struct LiveLocks(std::sync::Mutex<LockMap>);

type LockMap =
    std::collections::HashMap<(TenantId, NodeId), std::sync::Weak<tokio::sync::Mutex<()>>>;

impl LiveLocks {
    pub(super) fn of(&self, tenant: TenantId, app: NodeId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, l| l.strong_count() > 0);
        if let Some(l) = locks.get(&(tenant, app)).and_then(std::sync::Weak::upgrade) {
            return l;
        }
        let l = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert((tenant, app), Arc::downgrade(&l));
        l
    }
}

/// The live switch of one app is held while both parts live: the lock of this process and the
/// store's lock across processes.
pub(crate) struct LiveSwitch {
    _store: store::LiveSwitchLock,
    _local: tokio::sync::OwnedMutexGuard<()>,
}

fn app_in_trash() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "the app is in the trash")
            .with_hint("restore the app first (restoreNode)"),
    )
}

fn app_was_in_trash() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the app was in the trash while this publish waited",
        )
        .with_hint("publish again"),
    )
}

pub(crate) fn live_switch_busy() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "another publish or rollback of this app is running",
        )
        .with_hint("wait until it ends, then read the app again and repeat the publish")
        .with_retry_after(5),
    )
}

fn deploys_busy(message: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, message.to_string())
            .with_hint("wait until a running deployment ends, then try again")
            .with_retry_after(10),
    )
}

/// Runs `work` on the blocking pool with `slot` moved into it; the slot comes back with the
/// result. When the caller is cancelled, the slot stays taken until `work` ends (a running
/// blocking task cannot be stopped).
pub(crate) async fn blocking_with_slot<T: Send + 'static>(
    slot: DeploySlot,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<(T, DeploySlot)> {
    tokio::task::spawn_blocking(move || work().map(|v| (v, slot)))
        .await
        .map_err(|e| Error::Internal(format!("the unpack task failed: {e}")))?
}

/// Takes a permit of `of`, waiting at most `left`, which gets smaller by the time waited; then
/// `409 conflict` with `Retry-After`.
async fn wait_for(
    of: &Arc<tokio::sync::Semaphore>,
    left: &mut std::time::Duration,
    busy: &str,
) -> Result<tokio::sync::OwnedSemaphorePermit> {
    let started = tokio::time::Instant::now();
    let permit = tokio::time::timeout(*left, of.clone().acquire_owned())
        .await
        .map_err(|_| deploys_busy(busy))?
        .map_err(|_| Error::Internal("the deployment slots are closed".into()))?;
    *left = left.saturating_sub(started.elapsed());
    Ok(permit)
}

impl DeploySlots {
    pub(crate) fn new(per_tenant: usize, global: usize, wait: std::time::Duration) -> Self {
        Self {
            per_tenant,
            wait,
            global: Arc::new(tokio::sync::Semaphore::new(global)),
            server: Arc::new(tokio::sync::Semaphore::new(global.saturating_sub(1).max(1))),
            folder_scans: Arc::new(tokio::sync::Semaphore::new(GLOBAL_FOLDER_SCANS)),
            tenants: std::sync::Mutex::default(),
        }
    }

    /// Marks `slot` as the slot of a server runtime, without a wait: `409 conflict` with
    /// `Retry-After` when server runtimes already hold their share ([`SERVER_DEPLOYS`]). The
    /// request then ends and frees its slot at once, so a waiting static deployment gets it.
    pub(crate) fn take_server(&self, slot: &mut DeploySlot) -> Result<()> {
        if slot.server.is_some() {
            return Ok(());
        }
        let permit = self.server.clone().try_acquire_owned().map_err(|_| {
            deploys_busy("the server has the most node22 deployments running at the same time")
        })?;
        slot.server = Some(permit);
        Ok(())
    }

    /// The semaphore of `tenant` (only tenants with a slot taken or awaited keep an entry).
    fn of(&self, tenant: TenantId) -> Arc<tokio::sync::Semaphore> {
        let mut tenants = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        tenants.retain(|_, s| Arc::strong_count(s) > 1);
        tenants
            .entry(tenant)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(self.per_tenant)))
            .clone()
    }

    /// Takes the slot of `tenant` only. The slots' `wait` is for the whole request: what this
    /// wait leaves is there for the later ones ([`Self::take_folder_scan`], [`Self::take_global`]).
    pub(crate) async fn take_tenant(&self, tenant: TenantId) -> Result<TenantDeploySlot> {
        let mut left = self.wait;
        let permit = wait_for(
            &self.of(tenant),
            &mut left,
            "this space has the most deployments running at the same time",
        )
        .await?;
        Ok(TenantDeploySlot { permit, left })
    }

    /// Takes a place for reading the tree of a source folder ([`GLOBAL_FOLDER_SCANS`]).
    pub(crate) async fn take_folder_scan(
        &self,
        tenant: &mut TenantDeploySlot,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        wait_for(
            &self.folder_scans,
            &mut tenant.left,
            "the server reads the most source folders at the same time",
        )
        .await
    }

    /// Adds a slot of the process to the slot of a tenant.
    pub(crate) async fn take_global(&self, mut tenant: TenantDeploySlot) -> Result<DeploySlot> {
        let global = wait_for(
            &self.global,
            &mut tenant.left,
            "the server has the most deployments running at the same time",
        )
        .await?;
        Ok(DeploySlot {
            _tenant: tenant.permit,
            _global: global,
            server: None,
        })
    }

    /// Takes a slot of `tenant` and of the process, waiting at most the slots' `wait` in all.
    #[cfg(test)]
    pub(crate) async fn take(&self, tenant: TenantId) -> Result<DeploySlot> {
        self.take_global(self.take_tenant(tenant).await?).await
    }

    /// The tenants with a slot taken or awaited (for the tests).
    #[cfg(test)]
    pub(crate) fn busy_tenants(&self) -> usize {
        let mut tenants = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        tenants.retain(|_, s| Arc::strong_count(s) > 1);
        tenants.len()
    }
}

/// How many short IDs a new preview tries before it gives up (a clash is rare: 32^8 IDs).
const SHORT_ID_TRIES: usize = 8;

/// The largest `app.yaml`.
const MAX_MANIFEST_BYTES: usize = yaml::MAX_BYTES;

// ---------------------------------------------------------------------------- requests

/// `AppDeploymentSource` of a request.
#[derive(Clone, Debug, Deserialize)]
pub struct SourceRequest {
    pub kind: String,
    pub node_id: NodeId,
    #[serde(default)]
    pub version_id: Option<VersionId>,
}

/// `CreateAppDeploymentRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateDeployment {
    pub source: SourceRequest,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub draft: Option<String>,
}

/// `PublishAppDeploymentRequest`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct PublishDeployment {
    #[serde(default)]
    pub approval_id: Option<Uuid>,
    #[serde(default)]
    pub force: bool,
    /// The classes a person confirms for the columns that the publish's migrations add, rename
    /// or retype (card PUBLISH-2, DATABASES-1). Given, they must cover every such column;
    /// missing, nothing is confirmed.
    #[serde(default)]
    pub classes: Option<Vec<super::approvals::ClassItem>>,
    /// The `summary_hash` from `getAppDeploymentChanges` (backlog S-107). When given by a person,
    /// the server checks again before switching live that what the publish changes still matches
    /// that hash, else `409 conflict` (hint `summary_stale`) and nothing goes live.
    #[serde(default)]
    pub summary_hash: Option<String>,
}

/// The answer of `publishAppDeployment`.
#[derive(Clone, Debug)]
pub enum Published {
    /// `200`: the deployment that is live now.
    Live(Box<AppDeployment>),
    /// `202`: an agent's publish waits for a person (`AppApprovalRequired`).
    ApprovalRequired(Value),
}

fn validation(message: impl Into<String>, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(pointer.to_string())
            .with_details(json!({ "pointer": pointer })),
    )
}

/// `409 conflict` of a manifest part whose card is not built yet (fail closed).
pub(crate) fn not_ready(what: &str, hint: &str, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!("{what} are not available yet; deploy without them for now"),
        )
        .with_hint(hint)
        .with_details(json!({ "pointer": pointer })),
    )
}

/// `422` with the pointer of a manifest problem.
fn manifest_error(problems: &[crate::providers::Problem]) -> Error {
    match problems.first() {
        Some(p) => Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                format!("app.yaml is not valid: {}", p.message),
            )
            .with_hint(p.pointer.clone())
            .with_details(json!({ "stage": "validate", "pointer": p.pointer, "code": p.code })),
        ),
        None => validation("app.yaml is not valid", ""),
    }
}

/// The draft label rule of the contract.
fn valid_draft(d: &str) -> bool {
    let b = d.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The canonical JSON bytes of a value (keys sorted: `serde_json` maps are ordered).
pub fn canonical(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

/// The deployment features turned on in this server, passed to [`fail_closed`] and
/// [`checked_manifest`] as named fields (backlog T-618).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DeployFeatures {
    /// The server has a builder for node22 ([`AppService::set_node22`]).
    pub(crate) node22: bool,
    /// The server has a secret store ([`AppService::set_secrets`], card W-4).
    pub(crate) secrets: bool,
    /// The server runs scheduled jobs ([`AppService::jobs_enabled`], card R-5).
    pub(crate) jobs: bool,
    /// The server takes `events` APIs with topics ([`AppService::events_enabled`], card R-6).
    pub(crate) events: bool,
    /// The runtime driver keeps an app to its `egress.allow` list
    /// ([`crate::runtime::RuntimeDriver::narrows_egress`], card EGRESS-1).
    pub(crate) narrows_egress: bool,
    /// The server keeps always-on apps running ([`AppService::always_on_enabled`], card LR-5b).
    pub(crate) always_on: bool,
}

/// The checked manifest of an archive, with the fail-closed rules applied.
pub(crate) fn checked_manifest(
    unpacked: &archive::Unpacked,
    plan: &AppPlanLimits,
    features: DeployFeatures,
) -> Result<Value> {
    let Some(entry) = unpacked.get("app.yaml") else {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                "the archive has no app.yaml at its root",
            )
            .with_hint("put app.yaml at the root of the archive or folder")
            .with_details(json!({ "stage": "validate", "pointer": "" })),
        ));
    };
    if entry.data.len() > MAX_MANIFEST_BYTES {
        return Err(validation("app.yaml is too large", ""));
    }
    let text = std::str::from_utf8(&entry.data)
        .map_err(|_| validation("app.yaml is not UTF-8 text", ""))?;
    let manifest = yaml::parse(text).map_err(|e| {
        Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                format!("app.yaml is not valid YAML: {e}"),
            )
            .with_hint("")
            .with_details(json!({ "stage": "validate", "pointer": "", "line": e.line })),
        )
    })?;
    let result = super::manifest::validate(&manifest, plan);
    if !result.valid {
        return Err(manifest_error(&result.problems));
    }
    fail_closed(&manifest, features)?;
    Ok(manifest)
}

/// The parts of a manifest whose cards are not built yet refuse the deployment (fail closed).
pub(crate) fn fail_closed(m: &Value, features: DeployFeatures) -> Result<()> {
    let runtime = m.get("runtime").and_then(Value::as_str);
    let server = features.node22 && runtime == Some(node22::RUNTIME);
    if runtime != Some("static") && !server {
        return Err(not_ready(
            "server runtimes (node22)",
            "runtime_not_ready",
            "/runtime",
        ));
    }
    if server {
        node22::refuse_unbuilt(m, features)?;
    }
    let non_empty = |k: &str| match m.get(k) {
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    };
    if non_empty("jobs") && !features.jobs {
        return Err(not_ready("scheduled jobs", "runtime_not_ready", "/jobs"));
    }
    // Card EVT-A: the contract has `topics` and `transports` before anything uses them.
    // - `topics` wait for the switch. A server of the release before publishes a stored preview
    //   without a look at its manifest, and its approval does not show topics: so this release makes
    //   no preview that has them, and the switch comes a release later at the earliest. A version
    //   from before has an `events` API without topics; it can still be released.
    // - `transports`: card G-3f builds them. An app that asks for a stream must not go live with an
    //   API that answers whole.
    for (name, api) in m
        .get("apis")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if api.get("topics").is_some() && !features.events {
            return Err(not_ready(
                "events between apps",
                "runtime_not_ready",
                &format!("/apis/{name}/topics"),
            ));
        }
        let more = api
            .get("transports")
            .and_then(Value::as_array)
            .is_some_and(|t| t.iter().any(|t| t.as_str() != Some("http")));
        if more {
            return Err(not_ready(
                "streams and WebSockets between apps",
                "runtime_not_ready",
                &format!("/apis/{name}/transports"),
            ));
        }
    }
    // `migrations` run on a preview's branch (card W-2d) and on live at publish (card W-3a-m).
    if non_empty("secrets") {
        if !features.secrets {
            return Err(not_ready("app secrets", "secrets_not_ready", "/secrets"));
        }
        // Card W-4: the key pair generators are not built.
        super::secrets::refuse_unbuilt(m)?;
    }
    Ok(())
}

/// The privacy file of the telemetry at the archive root when the manifest names none.
const DEFAULT_PRIVACY_FILE: &str = "telemetry-privacy.yaml";

/// The suggestions of the archive's telemetry privacy file (card O-2): `telemetry.privacy_file`
/// when the manifest names one (missing: `422` at `/telemetry/privacy_file`), else
/// `telemetry-privacy.yaml` at the archive root when it is there. A file that does not follow
/// its schema (a metric label that is not `normal`) is `422` with the pointer into the file
/// and the file's path.
pub(crate) fn privacy_file(
    unpacked: &archive::Unpacked,
    manifest: &Value,
) -> Result<Option<Vec<crate::telemetry::classes::Suggestion>>> {
    let named = manifest
        .pointer("/telemetry/privacy_file")
        .and_then(Value::as_str)
        .map(normal_archive_path);
    let path = named
        .clone()
        .unwrap_or_else(|| DEFAULT_PRIVACY_FILE.to_string());
    let Some(entry) = unpacked.get(&path) else {
        return match named {
            Some(_) => Err(validation(
                "the telemetry privacy file named in app.yaml is not in the archive",
                "/telemetry/privacy_file",
            )),
            None => Ok(None),
        };
    };
    crate::telemetry::classes::privacy_suggestions(&entry.data)
        .map(Some)
        .map_err(|e| {
            Error::Api(
                ApiError::new(ErrorCode::ValidationFailed, e.message)
                    .with_hint("fix the telemetry privacy file; a metric label must be normal")
                    .with_details(
                        json!({ "stage": "validate", "pointer": e.pointer, "file": path }),
                    ),
            )
        })
}

/// Remove private source maps before a node22 build can copy the archive into its image.
pub fn exclude_source_maps(unpacked: &mut archive::Unpacked, pattern: &str) {
    let maps = SourceMaps::new(pattern);
    unpacked
        .entries
        .retain(|entry| !maps.0.matches(&entry.name));
}

/// The `telemetry.source_maps` glob of a manifest, for the node22 builder's output (card O-3a).
pub struct SourceMaps(Glob);

impl SourceMaps {
    pub fn new(pattern: &str) -> Self {
        Self(Glob::new(pattern))
    }

    /// Whether an output path (relative, `/`-separated bytes) is a source map. A name that is
    /// not UTF-8 is matched on its lossy form, so it cannot slip past by an invalid byte.
    pub fn matches_bytes(&self, path: &[u8]) -> bool {
        self.0.matches(&String::from_utf8_lossy(path))
    }
}

/// The site files of a static manifest: the files under `static.root` (paths relative to it),
/// without `app.yaml` of the archive root, the telemetry privacy file and the files of
/// `telemetry.source_maps`, which the contract keeps private and never serves (review W-2s,
/// Kimi 3).
pub(crate) fn site_files(
    unpacked: &archive::Unpacked,
    manifest: &Value,
) -> Vec<(String, bytes::Bytes)> {
    let privacy = manifest
        .pointer("/telemetry/privacy_file")
        .and_then(Value::as_str)
        .map(normal_archive_path)
        .unwrap_or_else(|| DEFAULT_PRIVACY_FILE.to_string());
    let maps = manifest
        .pointer("/telemetry/source_maps")
        .and_then(Value::as_str)
        .map(Glob::new);
    let root = manifest
        .pointer("/static/root")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_matches('/');
    let root = if root == "." { "" } else { root };
    unpacked
        .entries
        .iter()
        .filter(|e| e.name != "app.yaml" && e.name != privacy)
        .filter(|e| !maps.as_ref().is_some_and(|g| g.matches(&e.name)))
        .filter_map(|e| {
            if root.is_empty() {
                Some((e.name.clone(), e.data.clone()))
            } else {
                e.name
                    .strip_prefix(root)
                    .and_then(|r| r.strip_prefix('/'))
                    .filter(|r| !r.is_empty())
                    .map(|r| (r.to_string(), e.data.clone()))
            }
        })
        .collect()
}

/// An `archive_path` without `.` and empty segments (`./a//b/` is `a/b`).
fn normal_archive_path(p: &str) -> String {
    p.split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// An `archive_glob` of the manifest, matched against the names of the archive entries.
///
/// `*` matches any run of characters, also `/`, so `*.map` leaves out the maps of every folder:
/// the glob names files that must never be served, so it errs on the side of matching more.
/// `**/` is zero or more folders, so `**/*.map` also matches `app.js.map` at the root (Kimi
/// W-2s run 10b, 6): it becomes `*`, which can also match a part of a name (`a/**/b` matches
/// `a/xb`; more, never less). A glob that ends with `/` (or names `.`) matches everything under
/// that folder. The match is linear in the name: the parts between the stars are found left to
/// right, and the leftmost place of each part is always a right choice.
pub(crate) struct Glob {
    parts: Vec<String>,
}

impl Glob {
    pub(crate) fn new(pattern: &str) -> Self {
        let mut p = normal_archive_path(pattern);
        while p.contains("**/") {
            p = p.replace("**/", "*");
        }
        if pattern.ends_with('/') || p.is_empty() {
            p = if p.is_empty() {
                "*".into()
            } else {
                format!("{p}/*")
            };
        }
        Self {
            parts: p.split('*').map(str::to_string).collect(),
        }
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        let (first, rest) = match self.parts.split_first() {
            Some(x) => x,
            None => return name.is_empty(),
        };
        let Some(mut tail) = name.strip_prefix(first.as_str()) else {
            return false;
        };
        let Some((last, middle)) = rest.split_last() else {
            // No star: the whole name.
            return tail.is_empty();
        };
        for part in middle {
            match tail.find(part.as_str()) {
                Some(at) => tail = &tail[at + part.len()..],
                None => return false,
            }
        }
        tail.ends_with(last.as_str())
    }
}

impl AppService {
    fn deploy_features(&self) -> DeployFeatures {
        DeployFeatures {
            node22: self.node22().is_some(),
            secrets: self.secrets().is_some(),
            jobs: self.jobs_enabled(),
            events: self.events_enabled(),
            narrows_egress: self.deps.runtime.narrows_egress(),
            always_on: self.always_on_enabled(),
        }
    }

    /// `403 plan_limit_reached` when a release with `manifest` would be one always-on app too many
    /// ([`super::limits::AlwaysOnPlaces::admit_release`], card LR-5b). Asked before the release changes
    /// anything; the store asks again under the lock of the workspace.
    async fn check_always_on(
        &self,
        tenant: TenantId,
        app: NodeId,
        manifest: Option<&Value>,
        kind: ReleaseKind,
    ) -> Result<()> {
        if !super::keeper::asks_always_on(manifest) {
            return Ok(());
        }
        match self.deps.store.always_on_places(tenant).await? {
            Some(places) => places.admit_release(app, kind),
            None => Ok(()),
        }
    }

    /// The plan limits of the tenant (P-58: the tenant's own plan, never the free fallback).
    pub(crate) async fn plan_limits(&self, tenant: TenantId) -> Result<AppPlanLimits> {
        Ok(AppPlanLimits::of(
            self.deps.tenants.find(tenant).await?.plan,
        ))
    }

    /// Refuses a caller who may not deploy this app. For a route that has another reason to refuse the
    /// call (a usage cap): only who may deploy learns that reason.
    pub async fn require_deployer(&self, ctx: &Context, app: NodeId) -> Result<()> {
        self.editable_app(ctx, app).await.map(|_| ())
    }

    /// The app node with `edit` (agents: within their scope), and its row.
    async fn editable_app(
        &self,
        ctx: &Context,
        app: NodeId,
    ) -> Result<(crate::nodes::Node, store::AppRow)> {
        refuse_share_link(ctx)?;
        let node = self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Edit).await?;
        if node.trashed_at.is_some() {
            return Err(app_in_trash());
        }
        let row = self
            .deps
            .store
            .get_app(ctx.tenant, app)
            .await?
            .ok_or_else(|| {
                Error::Api(
                    ApiError::new(ErrorCode::Conflict, "the app is still being set up")
                        .with_hint("try again in a few seconds"),
                )
            })?;
        Ok((node, row))
    }

    /// Refuses an app that went to the trash while the caller waited for its live switch. The trash
    /// hook ends the grants under the same switch, so either it sees what the caller wrote or
    /// the caller sees the trash here (card PUBLISH-2, Kimi). Also an app that is back since
    /// `seen`, the last trash when the publish was asked for: a restore gives no access back, and
    /// neither does a publish from before the trash.
    pub(super) async fn refuse_trashed(
        &self,
        tenant: TenantId,
        app: NodeId,
        seen: i64,
    ) -> Result<()> {
        let ctx = super::bindings::app_ctx(tenant, app);
        let now = self.deps.nodes.is_trashed(&ctx, app).await?;
        let trashed = now || self.deps.typed.last_trash(tenant, app).await? > seen;
        if trashed {
            return Err(if now {
                app_in_trash()
            } else {
                app_was_in_trash()
            });
        }
        Ok(())
    }

    /// `createAppDeployment`: a preview (see the module docs).
    pub async fn create_deployment(
        self: &Arc<Self>,
        ctx: &Context,
        app: NodeId,
        req: CreateDeployment,
    ) -> Result<AppDeployment> {
        // Before the first read of the app: a trash after this ends the preview's right to grants.
        let trash_seq = self.deps.typed.last_trash(ctx.tenant, app).await?;
        let (node, _) = self.editable_app(ctx, app).await?;
        #[cfg(test)]
        super::bindings::database::Pause::hold(&self.pause_after_entry).await;
        // The shape of the request, before anything is read.
        if req.source.kind != "file" && req.source.kind != "folder" {
            return Err(validation(
                "source.kind must be file or folder (build comes in step 4)",
                "/source/kind",
            ));
        }
        if req.source.kind == "folder" && req.source.version_id.is_some() {
            return Err(validation(
                "a folder source takes no version_id (the platform packs the head versions)",
                "/source/version_id",
            ));
        }
        if req.label.as_ref().is_some_and(|l| l.chars().count() > 200) {
            return Err(validation("label has at most 200 characters", "/label"));
        }
        if req.draft.as_deref().is_some_and(|d| !valid_draft(d)) {
            return Err(validation(
                "draft is 1 to 63 lower-case letters, digits and -, starting with a letter or digit",
                "/draft",
            ));
        }
        let plan = self.plan_limits(ctx.tenant).await?;
        let limits = Limits::of(&plan);
        // The tenant's slot first. A source folder is read under it and under a place of its own,
        // before the deployment takes a slot of the process. Bytes are read only with both slots,
        // which are held until the image stage has stored the files: the archive stays in memory
        // that long (Kimi W-2s run 10b, 2).
        let mut tenant_slot = self.deploy_slots.take_tenant(ctx.tenant).await?;
        let prepared = self
            .prepare_source(ctx, &req.source, &limits, &mut tenant_slot)
            .await?;
        let slot = self.deploy_slots.take_global(tenant_slot).await?;
        // unpack and validate: direct answers, nothing stored yet.
        let packed = self.read_prepared_source(ctx, prepared, &limits).await?;
        // Unpacking inflates and checks up to the plan's archive limit: CPU work, so it runs on
        // the blocking pool and never stalls the async workers.
        // The slot goes into the blocking task and comes back with its result: a cancelled
        // request cannot free the slot while the unpacking still runs (Kimi W-2s run 11, 4).
        let features = self.deploy_features();
        let ((packed, manifest, files, need, privacy, migrations), slot) =
            blocking_with_slot(slot, move || {
                let unpacked =
                    archive::unpack(&packed.bytes, &limits).map_err(|r| r.into_error())?;
                let manifest = checked_manifest(&unpacked, &plan, features)?;
                // Card W-2d: the migrations of the archive (a direct `422` when one is bad).
                let migrations = preview_migrations::planned(&unpacked, &manifest)?;
                // Card O-2: the privacy file's suggestions (a direct `422` when it is bad).
                let privacy = privacy_file(&unpacked, &manifest)?;
                // A node22 app has no site: the builder makes its image from the archive.
                let (files, need) = if node22::is_server(&manifest) {
                    (Vec::new(), None)
                } else {
                    let files = site_files(&unpacked, &manifest);
                    let need =
                        super::static_site::SiteNeed::of(&files, stages::spa_fallback(&manifest))?;
                    (files, Some(need))
                };
                Ok::<_, Error>((packed, manifest, files, need, privacy, migrations))
            })
            .await?;
        let server = node22::is_server(&manifest);
        // A node22 preview holds its slot through its build: at most SERVER_DEPLOYS of them
        // per process, so one slot stays free for the other deployments (review I6-13, 1).
        let mut slot = slot;
        if server {
            self.deploy_slots.take_server(&mut slot)?;
        }
        // The bindings (card B-1): resolution and the deployer check before the answer; a
        // refusal leaves nothing behind. The stage `bindings` runs the check again after it.
        let resolved = self
            .check_bindings(
                ctx,
                app,
                &manifest,
                Environment::Preview,
                &std::collections::BTreeMap::new(),
            )
            .await?;
        super::bindings::refuse_not_ready(&resolved)?;
        self.check_subscriptions(ctx.tenant, app, &manifest, &resolved)
            .await?;
        // Card W-2d: every binding with migrations is a database binding with role edit.
        preview_migrations::check_targets(&manifest, &resolved)?;
        let has_bindings = !resolved.is_empty();
        // Card W-4: the kinds of the manifest's secrets match the stored ones, and the
        // generated secrets have preview values before the preview starts.
        self.prepare_secrets(ctx, app, &manifest, Environment::Preview)
            .await?;
        // The storage quota (backlog W2S-1): a site whose new objects (files and index) do
        // not fit is a direct `403 quota_exceeded`; the image stage checks again under the
        // site lock.
        if let Some(need) = &need {
            self.check_static_quota(ctx.tenant, need).await?;
        }
        // The registry of app images (card REG-CAP): a node22 build needs room in the
        // tenant's image quota and in the registry (`403 quota_exceeded`, `409 conflict`); the
        // stage `build` checks again once it holds a build slot.
        if server {
            self.check_image_room(ctx.tenant, false).await?;
        }
        // Card O-2: the privacy file's suggestions go to the app's fields (per app, also from a
        // preview) before the deployment exists, so its code never runs with classes less
        // strict than its file asks (review O-2, Kimi 2). A write that fails, or a file with
        // more new fields than the app can hold, fails the request and nothing is deployed.
        // Suggestions only make classes stricter, so the rows of a request that fails later
        // relax nothing.
        if let (Some(list), Some(sink)) = (privacy, self.privacy_suggestions()) {
            sink.suggest(ctx.tenant, app, &list)
                .await
                .map_err(|e| match e {
                    Error::Api(e) if e.code == ErrorCode::ValidationFailed => validation(
                        "the telemetry privacy file names more new fields than the app can hold",
                        "/telemetry/privacy_file",
                    ),
                    e => e,
                })?;
        }
        // The tenant slug is fixed by now (W-1 makes it with the first app).
        self.ensure_tenant(ctx.tenant).await?;
        let archive_bytes = bytes::Bytes::from(packed.bytes);
        let archive_manifest =
            crate::blobs::logic::cut_data(&archive_bytes, Some("application/octet-stream"));
        // An archive often has the chunks of an earlier one: they are marked before the look at
        // what is stored, so a garbage collection at the same time takes none of them (card
        // FILES-SAFE, FILES-4; backlog S-47).
        self.deps
            .store
            .mark_chunks(
                ctx.tenant,
                &crate::blobs::logic::distinct(&archive_manifest.chunks),
            )
            .await?;
        crate::blobs::logic::store_missing(
            &*self.deps.blobs,
            ctx.tenant,
            &archive_bytes,
            &archive_manifest,
        )
        .await?;
        // Every chunk of the archive gets a `chunks` row (an existing row is marked again), so
        // the garbage collection can free the archive once nothing names it (review W-2s, 3).
        // All chunks, not only the ones stored now: an object can exist without a row.
        let mut seen = std::collections::HashSet::new();
        let new_chunks: Vec<crate::blobs::ChunkRef> = archive_manifest
            .chunks
            .iter()
            .filter(|c| seen.insert(c.hash))
            .copied()
            .collect();
        let archive = Archive {
            content_hash: archive_manifest.content_hash.0,
            size: archive_bytes.len() as i64,
            chunks: archive_manifest.encode(),
        };
        let now = crate::now();
        let stages = stages::initial(now, has_bindings, server, !migrations.is_empty());
        let mut row = None;
        for _ in 0..SHORT_ID_TRIES {
            let d = NewDeployment {
                image_digest: None,
                id: Uuid::now_v7(),
                app_node_id: app,
                environment: Environment::Preview,
                state: DeploymentState::Running,
                short_id: super::slugs::short_id(),
                label: req.label.clone(),
                draft: req.draft.clone(),
                source: packed.source.clone(),
                archive: archive.clone(),
                manifest: Some(manifest.clone()),
                stages: stages.clone(),
                migrations: json!([]),
                published_from: None,
                expires_at: Some(now + time::Duration::days(i64::from(plan.preview_days))),
                new_chunks: new_chunks.clone(),
            };
            match self.deps.store.insert_deployment_of_source(ctx, d).await {
                Ok(Some(r)) => {
                    row = Some(r);
                    break;
                }
                // Content maintenance removed a version that was read above (backlog T-286).
                Ok(None) => {
                    return Err(Error::Api(
                        ApiError::new(
                            ErrorCode::Conflict,
                            "a version of a source file was removed while it was deployed",
                        )
                        .with_hint("deploy again"),
                    ));
                }
                Err(Error::Api(e)) if e.code == ErrorCode::Conflict => continue,
                Err(e) => return Err(e),
            }
        }
        let row = row.ok_or_else(|| {
            Error::Api(
                ApiError::new(ErrorCode::Conflict, "no free preview address was found")
                    .with_hint("try again"),
            )
        })?;
        self.notify_changed();
        let urls = self.urls(ctx.tenant, &node).await?;
        let view = deployment_view(&row, &urls, true);
        let me = self.clone();
        let ctx = ctx.clone();
        // While they run, this server renews the lease that the row began with (card PUBLISH-2).
        let lease = runs::PreviewLease::start(
            self.deps.store.clone(),
            ctx.tenant,
            row.id,
            self.lease_times(),
        );
        let working = self.background.begin();
        let run = stages::Run {
            id: row.id,
            app,
            manifest,
            files,
            stages,
            slot: Some(slot),
            bindings: has_bindings,
            trash_seq,
            migrations,
            // The builder reads the archive as uploaded (card I6-13).
            archive: server.then(|| archive_bytes.clone()),
        };
        // The stages read what the request wrote (the freshness floor of the request).
        tokio::spawn(crate::authz::in_current_request(async move {
            let _working = working;
            me.run_stages(ctx, run, lease).await
        }));
        Ok(view)
    }

    /// `publishAppDeployment` (see the module docs), in a task of its own: a caller that goes
    /// away does not stop it half way ([`runs`]).
    pub async fn publish_deployment(
        self: &Arc<Self>,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        req: PublishDeployment,
        public_url: &str,
    ) -> Result<Published> {
        let (me, ctx, url) = (self.clone(), ctx.clone(), public_url.to_string());
        self.to_its_end(async move { me.publish_here(&ctx, app, deployment, req, &url).await })
            .await
    }

    async fn publish_here(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        req: PublishDeployment,
        public_url: &str,
    ) -> Result<Published> {
        // Before the first read of the app, for every way below: a trash after this ends the publish,
        // also when the app is back by then.
        let seen = self.deps.typed.last_trash(ctx.tenant, app).await?;
        let (node, row) = self.editable_app(ctx, app).await?;
        #[cfg(test)]
        super::bindings::database::Pause::hold(&self.pause_after_entry).await;
        // Classes are a person's word (design 8.5); an agent's are decided with its approval.
        if req.classes.is_some() && !ctx.actor.is_user() {
            return Err(validation(
                "only a person confirms column classes; leave classes out",
                "/classes",
            ));
        }
        let dep = self
            .deps
            .store
            .get_deployment(ctx.tenant, app, deployment)
            .await?
            .ok_or_else(|| Error::not_found("deployment"))?;
        // An agent's publish with an approval (card W-3b, [`super::approvals`]); a person's
        // publish ignores `approval_id` and runs with the person's own checks.
        if ctx.actor.is_agent()
            && let Some(id) = req.approval_id
        {
            let released = self
                .publish_approved(ctx, &row, &dep, id, req.force, seen)
                .await?;
            let urls = self.urls(ctx.tenant, &node).await?;
            return Ok(Published::Live(Box::new(deployment_view(
                &released.deployment,
                &urls,
                true,
            ))));
        }
        let urls = self.urls(ctx.tenant, &node).await?;
        if row.live_deployment_id == Some(dep.id) {
            if ctx.actor.is_user()
                && let Some(expected) = req.summary_hash.as_deref()
            {
                // The live deployment runs no migration.
                self.verify_publish_summary_hash(ctx, &row, &dep, seen, &[], expected)
                    .await?;
            }
            // After a restore of the app its live bindings stay revoked until a person
            // publishes again: the check runs with this publisher, and the node bindings that
            // pass get their rows again (card B-1; database and API bindings get none, and the
            // publish of the live deployment still changes nothing else).
            if ctx.actor.is_user()
                && let Some(m) = dep.manifest.as_ref()
                && !(self.live_bindings_complete(ctx.tenant, app, m).await?
                    && self.subscriptions_complete(ctx.tenant, app).await?)
            {
                let _switch = self.lock_live_switch(ctx.tenant, app).await?;
                // A release that ran while this one waited (Kimi re-check of the run 13 B-1
                // fixes): this deployment is no longer live, and syncing its manifest would
                // grant again what the newer release dropped.
                let current = self
                    .deps
                    .store
                    .get_app(ctx.tenant, app)
                    .await?
                    .ok_or_else(|| Error::not_found("app"))?;
                if current.live_deployment_id != Some(dep.id) {
                    return Err(store::live_changed());
                }
                self.refuse_trashed(ctx.tenant, app, seen).await?;
                if let Some(expected) = req.summary_hash.as_deref() {
                    let fresh_trash = self.deps.typed.last_trash(ctx.tenant, app).await?;
                    self.verify_publish_summary_hash(
                        ctx,
                        &current,
                        &dep,
                        fresh_trash,
                        &[],
                        expected,
                    )
                    .await?;
                }
                if !self.live_bindings_complete(ctx.tenant, app, m).await? {
                    let planned = self.check_publish_bindings(ctx, app, dep.id, m).await?;
                    self.sync_live_bindings(ctx, app, dep.id, &planned, None)
                        .await?;
                } else {
                    // They give no right that the bindings do not give, so nothing is checked.
                    self.sync_event_subscriptions(ctx.tenant, app).await?;
                }
            }
            return Ok(Published::Live(Box::new(deployment_view(
                &dep, &urls, true,
            ))));
        }
        let kind = match (dep.environment, dep.state) {
            (Environment::Preview, DeploymentState::Ready) => ReleaseKind::Publish,
            (Environment::Live, DeploymentState::Superseded | DeploymentState::RolledBack) => {
                ReleaseKind::Rollback
            }
            _ => {
                return Err(Error::Api(
                    ApiError::new(
                        ErrorCode::Conflict,
                        format!(
                            "a {} deployment in state {} cannot go live",
                            dep.environment.as_str(),
                            dep.state.as_str()
                        ),
                    )
                    .with_hint("publish a ready preview, or an earlier live deployment"),
                ));
            }
        };
        // A person goes live at once, an agent asks a person (decision 0006-4); every other
        // principal (an app, a group) is refused, so a new kind never goes live by default
        // (review W-2s, 4).
        if ctx.actor.is_agent() {
            if dep.environment != Environment::Preview && !req.force {
                self.check_rollback_force(ctx.tenant, app, &dep).await?;
            }
            // Card W-4: the secrets that must be set come before the approval (the order of
            // checks of an agent's publish, docs/STEP3.md).
            if let Some(m) = dep.manifest.as_ref() {
                self.check_live_secrets(ctx.tenant, app, m).await?;
            }
            // Nobody is asked to approve what the limit refuses.
            self.check_always_on(ctx.tenant, app, dep.manifest.as_ref(), kind)
                .await?;
            let approval = self
                .request_approval(ctx, &row, &dep, req.force, public_url)
                .await?;
            return Ok(Published::ApprovalRequired(json!({ "approval": approval })));
        }
        if !ctx.actor.is_user() {
            return Err(Error::user_required());
        }
        // Fast fail when the caller reviewed an older publish summary (backlog S-107); checked
        // again under the live switch lock in `release_as` so nothing races between here and
        // the switch. The release uses the migrations read here: one publish reads its archive
        // once.
        let reviewed = match req.summary_hash.as_deref() {
            Some(hash) => {
                let migrations = match (kind, dep.manifest.as_ref()) {
                    (ReleaseKind::Publish, Some(m)) => {
                        self.deployment_migrations(ctx.tenant, &dep, m, ArchiveUse::Publish)
                            .await?
                    }
                    _ => Vec::new(),
                };
                self.verify_publish_summary_hash(ctx, &row, &dep, seen, &migrations, hash)
                    .await?;
                Some(ReviewedSummary { hash, migrations })
            }
            None => None,
        };
        // A rollback is the same as `restoreVersion` of the old deployment's version: the new
        // version records where it came from, and the journal has `version.restored` (review
        // W-2s, 5).
        let restored_from = match kind {
            ReleaseKind::Rollback => dep.version_id,
            ReleaseKind::Publish => None,
        };
        let released = self
            .go_live(
                ctx,
                &row,
                &dep,
                kind,
                restored_from,
                None,
                req.force,
                req.classes.as_deref(),
                reviewed,
                seen,
            )
            .await?;
        Ok(Published::Live(Box::new(deployment_view(
            &released.deployment,
            &urls,
            true,
        ))))
    }

    /// The app branch of `restoreVersion` (see the module docs), in a task of its own as
    /// [`Self::publish_deployment`].
    pub async fn restore_version(
        self: &Arc<Self>,
        ctx: &Context,
        app: NodeId,
        version: VersionId,
    ) -> Result<Written<Version>> {
        let (me, ctx) = (self.clone(), ctx.clone());
        self.to_its_end(async move { me.restore_here(&ctx, app, version).await })
            .await
    }

    async fn restore_here(
        &self,
        ctx: &Context,
        app: NodeId,
        version: VersionId,
    ) -> Result<Written<Version>> {
        // As in `publish_here`.
        let seen = self.deps.typed.last_trash(ctx.tenant, app).await?;
        let (_, row) = self.editable_app(ctx, app).await?;
        #[cfg(test)]
        super::bindings::database::Pause::hold(&self.pause_after_entry).await;
        let (release, deployment) = self
            .deps
            .store
            .release_of(ctx.tenant, app, version)
            .await?
            .ok_or_else(|| Error::not_found("version"))?;
        if ctx.actor.is_agent() {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "an agent rolls an app back through publishAppDeployment, where a person \
                     approves it",
                )
                .with_hint("publishAppDeployment")
                .with_details(json!({ "deployment_id": deployment })),
            ));
        }
        if !ctx.actor.is_user() {
            return Err(Error::user_required());
        }
        // The release that is live now: nothing to do, as `publishAppDeployment` of the live
        // deployment (no copy, no `app.rolled_back` from a deployment to itself; review W-2s, 6).
        if row.live_deployment_id == Some(deployment) {
            return Ok(Written {
                value: release,
                change: crate::journal::ChangeInfo {
                    seq: None,
                    actor: ctx.actor,
                    at: crate::now(),
                },
            });
        }
        let dep = self
            .deps
            .store
            .get_deployment(ctx.tenant, app, deployment)
            .await?
            .ok_or_else(|| Error::not_found("version"))?;
        let released = self
            .go_live(
                ctx,
                &row,
                &dep,
                ReleaseKind::Rollback,
                Some(version),
                None,
                false,
                None,
                None,
                seen,
            )
            .await?;
        Ok(Written {
            value: released.version,
            change: released.change,
        })
    }

    /// `listVersions` of an app: its releases, newest first. Needs `view`.
    pub async fn list_versions(
        &self,
        ctx: &Context,
        app: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        self.deps
            .store
            .list_versions(ctx.tenant, app, filter, page)
            .await
    }

    /// True when `node` is a web app of the tenant (it has an app row). No permission check:
    /// the operations check `view` themselves.
    pub async fn is_app(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(self.deps.store.get_app(tenant, node).await?.is_some())
    }

    /// Takes the live switch of `app`: the live-release hooks, the release and the repair
    /// after a failed release of one app never run at the same time as another switch of that
    /// app, in this process or in another one (Kimi W-2s run 10b, 1). Without it, the repair of
    /// a failed publish could read the old live manifest, and write its role flags after a
    /// concurrent publish switched and wrote its own.
    pub(crate) async fn lock_live_switch(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<LiveSwitch> {
        self.lock_live_switch_within(tenant, app, LIVE_SWITCH_WAIT)
            .await
    }

    /// [`Self::lock_live_switch`] with a wait of its own (the image sweep waits briefly and
    /// leaves the app to its next run).
    pub(crate) async fn lock_live_switch_within(
        &self,
        tenant: TenantId,
        app: NodeId,
        wait: std::time::Duration,
    ) -> Result<LiveSwitch> {
        let local = tokio::time::timeout(wait, self.live_locks.of(tenant, app).lock_owned())
            .await
            .map_err(|_| live_switch_busy())?;
        let store = self.deps.store.lock_live_switch(tenant, app, wait).await?;
        Ok(LiveSwitch {
            _store: store,
            _local: local,
        })
    }

    /// Refuses a rollback without `force: true` when any live deployment released after `dep`
    /// applied migrations to the live database.
    pub(super) async fn check_rollback_force(
        &self,
        tenant: TenantId,
        app: NodeId,
        dep: &DeploymentRow,
    ) -> Result<()> {
        if !self
            .rollback_crossed_runs(tenant, app, dep)
            .await?
            .is_empty()
        {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "rolling back across a release that ran database migrations requires \
                     force: true",
                )
                .with_hint("force_rollback")
                .with_details(json!({
                    "deployment_id": dep.id,
                    "force_required": true,
                })),
            ));
        }
        Ok(())
    }

    /// The migration runs that live deployments released after `dep` applied to live
    /// databases, newest release first (`{deployment_id, database_id, name}`). Not empty: a
    /// rollback to `dep` needs `force: true`, and an agent's approval records these runs, so it
    /// covers exactly the barrier the person saw (Kimi W-3a-m re-check, 7).
    pub(super) async fn rollback_crossed_runs(
        &self,
        tenant: TenantId,
        app: NodeId,
        dep: &DeploymentRow,
    ) -> Result<Vec<Value>> {
        let mut crossed = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .deps
                .store
                .list_deployments(
                    tenant,
                    app,
                    Some(Environment::Live),
                    crate::paging::PageRequest {
                        cursor,
                        limit: Some(100),
                    },
                )
                .await?;
            let mut reached = false;
            for d in &page.items {
                if d.id == dep.id || (d.created_at, d.id) <= (dep.created_at, dep.id) {
                    reached = true;
                    break;
                }
                for m in d
                    .migrations
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|m| m.get("status").and_then(Value::as_str) == Some("applied"))
                {
                    crossed.push(json!({
                        "deployment_id": d.id,
                        "database_id": m.get("database_id"),
                        "name": m.get("name"),
                    }));
                }
            }
            if reached {
                break;
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(crossed)
    }

    /// Makes `dep` (a ready preview or an older live deployment) live as a new deployment.
    /// `approval` is the approval an agent's publish took (card W-3b): its bindings are compared
    /// with this release's plan under the live switch, and its ID is recorded on the release.
    /// `classes`: what a person confirms with the publish ([`PublishDeployment::classes`]).
    /// `reviewed`: the summary that the person saw, checked once already.
    /// `seen`: the last trash of the app (its journal entry) when the publish was asked for, read
    /// before the app was; a later one ends the release ([`Self::refuse_trashed`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn go_live(
        &self,
        ctx: &Context,
        app: &store::AppRow,
        dep: &DeploymentRow,
        kind: ReleaseKind,
        restored_from: Option<VersionId>,
        approval: Option<super::approvals::ApprovedRelease<'_>>,
        force: bool,
        classes: Option<&[super::approvals::ClassItem]>,
        reviewed: Option<ReviewedSummary<'_>>,
        seen: i64,
    ) -> Result<store::Released> {
        self.release_as(
            ctx,
            app,
            dep,
            kind,
            restored_from,
            approval,
            force,
            None,
            classes,
            reviewed,
            seen,
        )
        .await
    }

    /// [`Self::go_live`], also for the automatic rollback (card W-3c, `auto` set): then `ctx`
    /// is the app's own context ([`super::rollback::app_actor_context`]), the bindings keep only
    /// what the live principal holds now ([`Self::check_auto_rollback_bindings`]), the release
    /// refuses to run when a person turned the automatic rollback off meanwhile, and
    /// `app.rolled_back` gets the reason and the error rates.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn go_live_as(
        &self,
        ctx: &Context,
        app: &store::AppRow,
        dep: &DeploymentRow,
        kind: ReleaseKind,
        restored_from: Option<VersionId>,
        approval: Option<super::approvals::ApprovedRelease<'_>>,
        force: bool,
        auto: Option<store::RollbackDetails>,
        seen: i64,
    ) -> Result<store::Released> {
        self.release_as(
            ctx,
            app,
            dep,
            kind,
            restored_from,
            approval,
            force,
            auto,
            None,
            None,
            seen,
        )
        .await
    }

    /// Reads an old release again: `409 conflict`, reason `version_reclaimed`, when a sweep gave it
    /// up since `dep` was read (card IMAGE-LIFE).
    async fn refuse_given_up(&self, dep: &DeploymentRow) -> Result<()> {
        let now = self
            .deps
            .store
            .get_deployment(dep.tenant_id, dep.app_node_id, dep.id)
            .await?;
        if now.is_none_or(|d| d.artifacts_reclaimed_at.is_some()) {
            return Err(super::image_gc::version_reclaimed(dep.id));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn release_as(
        &self,
        ctx: &Context,
        app: &store::AppRow,
        dep: &DeploymentRow,
        kind: ReleaseKind,
        restored_from: Option<VersionId>,
        approval: Option<super::approvals::ApprovedRelease<'_>>,
        force: bool,
        auto: Option<store::RollbackDetails>,
        classes: Option<&[super::approvals::ClassItem]>,
        reviewed: Option<ReviewedSummary<'_>>,
        seen: i64,
    ) -> Result<store::Released> {
        // Also an automatic rollback, which has a task of its own ([`super::rollback`]): a server
        // that shuts down waits for it too (card PUBLISH-2).
        let _working = self.background.begin();
        // A trash after the person's decision ends the release too.
        let seen = approval.map_or(seen, |a| seen.min(a.trash_seq));
        // Card IMAGE-LIFE (decision 0011-2): refuse a reclaimed version immediately,
        // before anything changes (secrets, migrations, live switch, or rebuild). The request of
        // an agent is refused where it is written (`AppStore::request_app_approval`).
        if dep.artifacts_reclaimed_at.is_some() {
            return Err(super::image_gc::version_reclaimed(dep.id));
        }
        let manifest = dep
            .manifest
            .clone()
            .ok_or_else(|| Error::Internal(format!("deployment {} has no manifest", dep.id)))?;
        // The rules of today, also for an old deployment. But a version that was always on comes back
        // also on a server that keeps no app always on now: then it sleeps like every other one.
        let mut features = self.deploy_features();
        features.always_on |= kind == ReleaseKind::Rollback;
        fail_closed(&manifest, features)?;
        self.check_always_on(ctx.tenant, app.node_id, Some(&manifest), kind)
            .await?;
        if kind == ReleaseKind::Rollback && !force {
            self.check_rollback_force(ctx.tenant, app.node_id, dep)
                .await?;
        }
        let server = node22::is_server(&manifest);
        let image_digest = if server {
            Some(dep.image_digest.clone().ok_or_else(|| {
                Error::Api(
                    ApiError::new(ErrorCode::Conflict, "this deployment has no image")
                        .with_hint("deploy a new preview"),
                )
            })?)
        } else {
            None
        };
        // A release of the release history whose image is lost (card APP-HEAL): the platform
        // rebuilds it from the release's stored source, and the caller tries again then. A
        // release whose image is there, or that cannot be rebuilt, goes on (the early check
        // below and the check under the live switch refuse a missing image).
        self.refuse_a_lost_image(dep).await?;
        // Card IMAGE-LIFE (backlog T-303): check that the image or static files exist
        // BEFORE preparing secrets or running live migrations, so a missing version refuses
        // clearly without changing anything.
        if let Some(digest) = image_digest.as_deref() {
            self.check_image_present(ctx.tenant, app.node_id, digest)
                .await?;
        } else if kind == ReleaseKind::Rollback {
            self.deps
                .sites
                .check_site_present(ctx.tenant, dep.id)
                .await?;
        }
        let (summary_hash, planned_migrations) = match reviewed {
            Some(r) => (Some(r.hash), r.migrations),
            None if kind == ReleaseKind::Publish => {
                let read = self
                    .deployment_migrations(ctx.tenant, dep, &manifest, ArchiveUse::Publish)
                    .await?;
                (None, read)
            }
            None => (None, Vec::new()),
        };
        // Card W-4: every entered secret has a value, and the generated ones get their live
        // values (made when missing) before anything switches. The options of the new manifest
        // (generator, `rotate`, `overlap`) apply under the live switch, and a release that fails
        // puts the live manifest's back (second review of W-4, A; Kimi re-check r1, round 4).
        self.prepare_secrets(ctx, app.node_id, &manifest, Environment::Live)
            .await?;
        // The bindings with the publisher's right for the live principal (card B-1), on the
        // targets the deployment recorded.
        let planned = if auto.is_some() {
            self.check_auto_rollback_bindings(ctx, app.node_id, &manifest)
                .await?
        } else {
            self.check_publish_bindings(ctx, app.node_id, dep.id, &manifest)
                .await?
        };
        super::bindings::refuse_not_ready(&planned)?;
        // Not for a rollback: the topics of the other app may have changed since, and the way back to
        // a version that worked must not depend on them. Such an entry then gets nothing.
        if kind == ReleaseKind::Publish {
            self.check_subscriptions(ctx.tenant, app.node_id, &manifest, &planned)
                .await?;
        }
        if !planned_migrations.is_empty() {
            preview_migrations::check_targets(&manifest, &planned)?;
        }
        let allowed_migrations = self
            .preflight_live_migrations(
                ctx,
                &planned,
                &planned_migrations,
                approval.and_then(|a| a.migrations),
            )
            .await?;
        // The classes a person confirms (DATABASES-1): every new column is named, or nothing
        // runs and the answer lists them.
        let chosen = self
            .person_classes(
                ctx,
                &planned_migrations,
                &planned,
                &allowed_migrations,
                classes,
            )
            .await?;
        let decided = approval.and_then(|a| a.migrations).or(chosen.as_ref());
        // Held until this function returns: the hooks, the release and the repair.
        let _switch = self.lock_live_switch(ctx.tenant, app.node_id).await?;
        // A switch that ran while this one waited: no hook runs for a release that would fail.
        let current = self
            .deps
            .store
            .get_app(ctx.tenant, app.node_id)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        if current.live_deployment_id != app.live_deployment_id {
            return Err(store::live_changed());
        }
        self.refuse_trashed(ctx.tenant, app.node_id, seen).await?;
        // A sweep gave the version up while this one waited (card IMAGE-LIFE).
        if kind == ReleaseKind::Rollback {
            self.refuse_given_up(dep).await?;
        }
        // A person turned the automatic rollback off while it was decided (card W-3c).
        if auto.is_some() && !current.settings.auto_rollback.enabled {
            return Err(store::auto_rollback_disabled());
        }
        // An approved agent publish grants exactly the plan the person approved (card W-3b).
        if let Some(a) = approval {
            self.check_release_plan(ctx.tenant, app, &planned, a)
                .await?;
        }
        // A person's publish that sent `summary_hash` re-verifies under the live switch that
        // nothing changed since the summary was computed (backlog S-107).
        if let Some(expected) = summary_hash {
            let fresh_trash = self.deps.typed.last_trash(ctx.tenant, app.node_id).await?;
            self.verify_publish_summary_hash(
                ctx,
                &current,
                dep,
                fresh_trash,
                &planned_migrations,
                expected,
            )
            .await?;
        }
        let live = match current.live_deployment_id {
            Some(id) => {
                self.deps
                    .store
                    .get_deployment(ctx.tenant, app.node_id, id)
                    .await?
            }
            None => None,
        };
        // An automatic rollback (card W-3d): the target is still the newest proven release, and
        // these are the databases of the live principal, read before the release drops a binding
        // of one. Under the live switch no other release writes the live bindings. A database
        // without an active binding does not count: the target gets no access to it either.
        let mut rollback_databases: Vec<NodeId> = Vec::new();
        if auto.is_some() {
            let live = live.as_ref().ok_or_else(store::live_changed)?;
            let target = super::rollback::proven_target(&*self.deps.store, live)
                .await?
                .filter(|t| t.deployment.id == dep.id)
                .ok_or_else(|| {
                    Error::api(
                        ErrorCode::Conflict,
                        "the rollback target is no longer proven",
                    )
                })?;
            if target.crossed_migration {
                return Err(crate::databases::migrations::rollback_schema_changed());
            }
            // The target gets the databases that the app holds now under the names of its
            // bindings. One that it did not have while it was live proves nothing: it can be a
            // copy, which does not tell what happened to its source (Kimi reviews of W-3d).
            for b in &planned {
                if b.kind == super::bindings::ResolvedKind::Database
                    && !self
                        .was_bound_live(ctx.tenant, app.node_id, b, &target)
                        .await?
                {
                    return Err(crate::databases::migrations::rollback_history_unproven());
                }
            }
            rollback_databases = self.live_databases(ctx.tenant, app.node_id).await?;
            // Right before the release, and before it changes anything: a database that is away is
            // the platform's fault, and no reason to take a version back (card W-3e).
            if let Some(db) = self.db() {
                db.databases
                    .answer(ctx.tenant, &rollback_databases, DATABASE_ANSWER_TIMEOUT)
                    .await?;
            }
        }
        let before = live.and_then(|d| d.manifest);
        let id = Uuid::now_v7();
        // Every write of this release to the live side needs its record (card PUBLISH-2).
        let run = store::RunFence::of_release(id);
        let guard = runs::RunGuard::new(self.deps.store.clone(), ctx.tenant, run);
        // The new live deployment serves the same files: a copy of the index. The old live
        // deployment keeps serving until the store switches.
        // Under the tenant's site lock (shared): the garbage collection never deletes a file
        // of the old index while the copy checks it (backlog W2S-1). The new index has no row
        // until the release; the collection keeps such an index for its grace period. The
        // copy counts against the storage quota (`403 quota_exceeded` when it does not fit).
        // A node22 deployment has no site: its image is copied by digest (card I6-13).
        let index = if server {
            None
        } else {
            let _sites = self
                .lock_sites(ctx.tenant, false, super::static_gc::SITE_LOCK_WAIT)
                .await?;
            // The collection of static sites marks under this lock, not under the live switch.
            if kind == ReleaseKind::Rollback {
                self.refuse_given_up(dep).await?;
            }
            let free = self.static_free_bytes(ctx.tenant).await?;
            Some(
                self.deps
                    .sites
                    .copy_site_within(ctx.tenant, dep.id, id, Some(free))
                    .await?,
            )
        };
        let automatic = auto.is_some();
        let mut auto = auto;
        let mut held = None;
        // Set before the record of the release is written.
        let mut begun: Option<Vec<store::RunMigration>> = None;
        let mut renewal = None;
        let mut migration_rollbacks = Vec::new();
        // An automatic release has a time limit up to its final write (Kimi round 13, finding
        // 1): a start, a hook or a revocation that never ends would otherwise keep the renewed
        // claim of its watch and the live switch for ever. Past the limit the steps stop, and the
        // release fails through the cleanup below (the claim goes back to the deciding tick,
        // which records the try). The final write is not cut off: it commits or not as a whole.
        let release_limit = automatic.then(|| self.auto_release_timeout());
        let checked = async {
            let prepared = async {
                // The automatic release takes the watch's claim from the deciding tick before it
                // changes anything (Kimi round 7, finding 2): under a token of its own and for
                // [`super::rollback::RELEASE_CLAIM_HOLD`], so neither another tick nor the deciding
                // tick's own later writes (after its timeout) end the claim while the starts, the hooks
                // and the revocation of the dropped grants run. The store's final check then cannot
                // refuse a release that already changed things. The setting cannot change meanwhile
                // either: `update_settings` takes the live switch for it. A failed release hands the
                // claim back below.
                if let Some(a) = auto.as_mut() {
                    let live = app
                        .live_deployment_id
                        .ok_or_else(store::auto_rollback_claim_lost)?;
                    let hold = Uuid::now_v7();
                    if !self
                        .deps
                        .store
                        .hand_over_rollback_watch(
                            ctx.tenant,
                            live,
                            a.claim,
                            Some(hold),
                            crate::now() + super::rollback::RELEASE_CLAIM_HOLD,
                        )
                        .await?
                    {
                        return Err(store::auto_rollback_claim_lost());
                    }
                    held = Some((live, a.claim, hold));
                    a.claim = Some(hold);
                    // However long the release takes (Kimi round 8), up to its time limit: a
                    // final write that never ends keeps the watch at most one more hold
                    // (Kimi round 14, finding 2).
                    renewal = Some(super::rollback::ClaimRenewal::start(
                        self.deps.store.clone(),
                        ctx.tenant,
                        live,
                        hold,
                        super::rollback::RELEASE_CLAIM_RENEW_EVERY,
                        super::rollback::RELEASE_CLAIM_HOLD,
                        self.auto_release_timeout(),
                    ));
                }
                // From here on the live side changes. The record lets the sweeper put it right when
                // this server stops before the end (card PUBLISH-2).
                let regrant_live = match (app.live_deployment_id, before.as_ref()) {
                    (Some(live), Some(manifest)) => self
                        .live_bindings_complete(ctx.tenant, app.node_id, manifest)
                        .await?
                        .then_some(live),
                    _ => None,
                };
                let targets = store::RunTargets {
                    release: planned.iter().map(|r| (r.name.clone(), r.target)).collect(),
                    live: match regrant_live {
                        Some(_) => self.live_targets(ctx.tenant, app.node_id).await?,
                        None => Default::default(),
                    },
                };
                let migrations = allowed_migrations
                    .iter()
                    .flat_map(|(db, names)| {
                        names.iter().map(|name| store::RunMigration {
                            database_id: *db,
                            name: name.clone(),
                        })
                    })
                    .collect::<Vec<_>>();
                begun = Some(migrations.clone());
                self.deps
                    .store
                    .begin_release_run(
                        ctx,
                        store::NewReleaseRun {
                            app_node_id: app.node_id,
                            deployment_id: id,
                            regrant_live,
                            migrations,
                            targets,
                            trash_seq: seen,
                        },
                    )
                    .await?;
                // Card W-4: the generated secrets follow the options of the new manifest (no value
                // changes), under the switch that rotations take too. A failure stops the release;
                // a release that fails after this puts the options of the live manifest back below,
                // so a failed publish leaves them as they were (second review of W-4, A), and a
                // release never goes live without its options (Kimi re-check r1 of W-4, round 4).
                // The rules of the secrets once more, under the switch that setAppSecret and
                // deleteAppSecret take too: a secret that changed kind since the first check stops
                // the release instead of going live undelivered (Kimi re-check r1 of W-4, round 6).
                self.prepare_secrets(ctx, app.node_id, &manifest, Environment::Live)
                    .await?;
                self.follow_live_secrets(ctx, app.node_id, &manifest, false)
                    .await?;
                if let Some(index) = &index {
                    let image = index.image()?;
                    // A task of its own: it stops the instance it started also when the
                    // release stops waiting for it (the time limit of an automatic release;
                    // Kimi round 14, finding 1).
                    let (runtime, tenant, app_id) =
                        (self.deps.runtime.clone(), ctx.tenant, app.node_id);
                    tokio::spawn(async move {
                        stages::start_static(
                            &*runtime,
                            tenant,
                            app_id,
                            id,
                            crate::runtime::Environment::Live,
                            image,
                        )
                        .await
                    })
                    .await
                    .map_err(|e| Error::Internal(format!("the static start stopped: {e}")))?
                    .map_err(|e| {
                        Error::Internal(format!("the runtime refused the image: {}", e.message))
                    })?;
                    let check = stages::check_site(index, &manifest);
                    if !check.passed {
                        return Err(Error::Api(
                            ApiError::new(
                                ErrorCode::Conflict,
                                "the site of this deployment does not pass its check",
                            )
                            .with_hint("deploy a new preview"),
                        ));
                    }
                } else if let Some(digest) = image_digest.as_deref()
                    && planned.is_empty()
                {
                    // The image starts once as the live environment before the switch. With
                    // bindings it does not: the live credentials exist only after the switch, and
                    // the preview passed the start with this image (backlog I613-3).
                    let identity = crate::runtime::WorkloadIdentity {
                        tenant: ctx.tenant,
                        app: app.node_id,
                        deployment: id,
                        environment: crate::runtime::Environment::Live,
                    };
                    let refused = |e: StageError| {
                        Error::Api(
                            ApiError::new(
                                ErrorCode::Conflict,
                                format!("the live instance did not start: {}", e.message),
                            )
                            .with_hint(
                                "read the logs of the preview, fix it and deploy a new preview",
                            )
                            .with_details(json!({ "stage": "start", "reason": e.reason })),
                        )
                    };
                    // A build slot of the workspace covers the start (card LIM-1); a publish does
                    // not wait for one inside the request: `429 workspace_limit_reached`. The slot
                    // is the published deployment's (the live row does not exist yet).
                    let build_slot = match crate::apps::limits::BuildSlot::claim(
                        self.deps.store.clone(),
                        &self.deps.config.limits,
                        ctx.tenant,
                        dep.id,
                    )
                    .await?
                    {
                        Ok(slot) => slot,
                        Err(limit) => {
                            return Err(crate::apps::limits::limit_reached("builds", limit));
                        }
                    };
                    // The record of this start (card RT-SEC, backlog T-307): the run token
                    // source gives the start's run a token only while it is open. It ends when
                    // the start passes, and expires when it does not (or when this future is
                    // dropped), or after RELEASE_START_WINDOW at the latest.
                    let window = time::Duration::try_from(
                        crate::apps::sandboxes::RELEASE_START_WINDOW,
                    )
                    .map_err(|e| Error::Internal(format!("the release start window: {e}")))?;
                    self.deps
                        .store
                        .open_release_start(ctx.tenant, app.node_id, id, crate::now() + window)
                        .await?;
                    let record = ReleaseStartRecord {
                        store: Some(self.deps.store.clone()),
                        tenant: ctx.tenant,
                        deployment: id,
                    };
                    let started = async {
                        let spec = self
                            .node22_check_spec(ctx.tenant, identity, &manifest, digest, false)
                            .await?;
                        let lost = build_slot.lost();
                        tokio::select! {
                            c = self.node22_start_check(spec, &manifest, true, Some(build_slot)) => c,
                            () = lost => Err(StageError::new(
                                "start",
                                "build_slot_lost",
                                "the build slot of this space was lost; try again",
                            )),
                        }
                    }
                    .await;
                    record.end(started.is_ok()).await;
                    started.map_err(refused)?;
                }
                let live_migs = self
                    .run_live_migrations(
                        ctx,
                        app.node_id,
                        &guard,
                        &planned,
                        &planned_migrations,
                        decided,
                        &allowed_migrations,
                        &mut migration_rollbacks,
                    )
                    .await?;
                for hook in self.live_hooks() {
                    hook.live_changed(
                        ctx.tenant,
                        app.node_id,
                        before.as_ref(),
                        &manifest,
                        &ctx.actor,
                    )
                    .await?;
                }
                // After the hooks and before the first grant ends: a database whose schema changed
                // since the target went live stops the automatic rollback here. The migration locks
                // stay held until the switch is written (`rollback` module docs, "Locks").
                let migration_locks = if rollback_databases.is_empty() {
                    Default::default()
                } else {
                    let db = self.db().ok_or_else(|| {
                        Error::api(ErrorCode::Unavailable, "database bindings unavailable")
                    })?;
                    crate::databases::migrations::guard_rollback(
                        &*db.databases.deps().store,
                        ctx.tenant,
                        &rollback_databases,
                        crate::databases::migrations::RollbackPoint {
                            app: app.node_id,
                            deployment: dep.id,
                            published_at: dep.published_at.ok_or_else(|| {
                                Error::Internal(format!("release {} has no time", dep.id))
                            })?,
                            runs: &dep.migrations,
                        },
                    )
                    .await?
                };
                // The live grants that this release drops end before it commits (Kimi run 13
                // B-1, finding 1): a failure here stops the release, so no committed release
                // leaves a dropped grant active.
                self.revoke_unplanned_live(ctx, app.node_id, &planned, run)
                    .await?;
                // Card REG-CAP (Kimi review, finding 1): the image is still in the registry when
                // the release commits; a publish that took longer than the sweep's grace time
                // could have lost it. Inside the time limit, because an automatic rollback holds
                // its migration locks here.
                if let Some(digest) = &image_digest {
                    self.check_image_present(ctx.tenant, app.node_id, digest)
                        .await?;
                }
                Ok::<_, Error>((live_migs, migration_locks))
            };
            // The limit would cut a batch of migrations in the middle (backlog T-248, 1): only a
            // publish plans migrations, and only an automatic rollback has a limit.
            debug_assert!(release_limit.is_none() || planned_migrations.is_empty());
            let (live_migs, migration_locks) = match release_limit {
                Some(limit) => tokio::time::timeout(limit, prepared)
                    .await
                    .unwrap_or_else(|_| Err(super::rollback::release_took_too_long())),
                None => prepared.await,
            }?;
            let now = crate::now();
            let d = NewDeployment {
                image_digest: image_digest.clone(),
                id,
                app_node_id: app.node_id,
                environment: Environment::Live,
                state: DeploymentState::Live,
                short_id: super::slugs::short_id(),
                label: dep.label.clone(),
                draft: None,
                source: dep.source.clone(),
                archive: dep.archive.clone(),
                manifest: Some(manifest.clone()),
                stages: stages::release(
                    now,
                    !planned.is_empty(),
                    server,
                    !planned_migrations.is_empty(),
                ),
                migrations: json!(live_migs.runs),
                published_from: Some(dep.id),
                new_chunks: Vec::new(),
                expires_at: None,
            };
            self.deps
                .store
                .release_with_locks(
                    ctx,
                    d,
                    Release {
                        kind,
                        expected_live: app.live_deployment_id,
                        restored_from,
                        rollback_of: (kind == ReleaseKind::Rollback).then_some(dep.id),
                        approval_id: approval.map(|a| a.id),
                        migrations_applied: live_migs.applied_count,
                        rollback: auto,
                    },
                    Some(run),
                    migration_locks,
                )
                .await
        }
        .await;
        match checked {
            Ok(r) => {
                // The live principal's rows follow the new manifest (card B-1): the new grants,
                // and the end of the rows whose tuple a planned binding keeps. The dropped
                // grants ended before the release. A failure here can only leave a grant
                // missing (fail closed) or a row whose tuple stays implied; a person's publish
                // of the live deployment sets both right ([`Self::live_bindings_complete`]),
                // and the repair pass ends a row the live manifest does not plan. It is logged,
                // and the record of the release stays, so the sweeper tries again (card
                // PUBLISH-2).
                let synced = self
                    .sync_live_bindings(ctx, app.node_id, r.deployment.id, &planned, Some(run))
                    .await;
                if let Err(e) = &synced {
                    tracing::error!(tenant = %ctx.tenant, app = %app.node_id, error = %e,
                        "the live bindings of a release could not be written");
                }
                // Card W-4: a schedule that the new live manifest no longer asks for ends now. A
                // failure leaves it to the sweeper, which stops it without a rotation when due.
                if let Err(e) = self
                    .follow_live_secrets(ctx, app.node_id, &manifest, true)
                    .await
                {
                    tracing::warn!(tenant = %ctx.tenant, app = %app.node_id, error = %e,
                        "the secret schedules of a release could not be ended");
                }
                // After the last step that the sweeper would repeat. Only this release's record:
                // an earlier one that was cut off may still have migrations to tell about, and
                // the sweeper gives nothing back for it now.
                if synced.is_ok() {
                    self.end_release_run(ctx, app.node_id, run).await;
                } else if !guard.holds().await {
                    self.leave_to_the_sweeper(ctx, app.node_id, Uuid::now_v7(), Vec::new())
                        .await;
                }
                // Card APP-1: the first publish takes app.yaml's `access` when the publisher
                // may make the app public and a person made the deployment and wrote its
                // app.yaml ([`AppService::apply_manifest_access`]). After the
                // switch, so a failure leaves the app `platform` (fail closed); it is logged,
                // and the web UI then offers the switch.
                if kind == ReleaseKind::Publish
                    && app.live_deployment_id.is_none()
                    && let Err(e) = self
                        .apply_manifest_access(ctx, app.node_id, &manifest, dep)
                        .await
                {
                    tracing::warn!(tenant = %ctx.tenant, app = %app.node_id, error = %e,
                        "the access of app.yaml could not be applied at the first publish");
                }
                if let Some(old) = app.live_deployment_id
                    && !automatic
                    && let Some(notice) = self.sandbox_release_notice()
                {
                    notice.released(old, r.deployment.clone());
                }
                self.notify_changed();
                Ok(r)
            }
            Err(e) => {
                // The automatic release hands the watch's claim back to the deciding tick. The
                // release's own task then records the failure with that tick's token, also when
                // the tick stopped waiting (review of round 7, change 1).
                drop(renewal.take());
                if let Some((live, claim, hold)) = held
                    && let Err(r) = self
                        .deps
                        .store
                        .hand_over_rollback_watch(
                            ctx.tenant,
                            live,
                            Some(hold),
                            claim,
                            crate::now() + super::rollback::WATCH_LEASE,
                        )
                        .await
                {
                    tracing::warn!(tenant = %ctx.tenant, app = %app.node_id, error = %r,
                        "the claim of an automatic rollback watch could not be handed back");
                }
                // Another server took this release over, or a newer one came (card PUBLISH-2): the
                // app serves and writes since, so no database goes back and nothing is repaired
                // here. Also when nobody can tell: then the record is still there.
                let recorded = begun.is_some();
                let mut held_run = None;
                if let Some(migrations) = begun {
                    // Held until the databases are back: nobody takes the release over meanwhile.
                    held_run = guard.hold().await;
                    if held_run.is_none() {
                        self.leave_to_the_sweeper(ctx, app.node_id, id, migrations)
                            .await;
                        if index.is_some()
                            && let Err(d) = self.deps.sites.delete_index(ctx.tenant, id).await
                        {
                            tracing::warn!(tenant = %ctx.tenant, error = %d, "could not delete an unused site index");
                        }
                        return Err(e);
                    }
                }
                // Restore the live databases whose migrations ran before this release failed
                // (the hooks, the release write): the answer tells how (`details.rollback`).
                let report = self
                    .rollback_live_migrations(
                        ctx,
                        crate::databases::migrations::PublishOf {
                            app_id: app.node_id,
                            deployment_id: id,
                        },
                        migration_rollbacks,
                    )
                    .await;
                drop(held_run);
                let e = preview_migrations::with_rollback(e, report);
                // The hooks may have run for a switch that did not happen (card B-2).
                // With wrong flags or secret options the record stays, and the sweeper tries
                // again.
                let mut repaired = self
                    .repair_after_failed_switch(ctx.tenant, app.node_id)
                    .await;
                // Card W-4: the generated secrets follow the live manifest's options again. A
                // failure here is logged; the sweeper tries again, and a due rotation applies the
                // live options itself.
                if let Some(live) = before.as_ref()
                    && let Err(r) = self.follow_live_secrets(ctx, app.node_id, live, true).await
                {
                    tracing::error!(tenant = %ctx.tenant, app = %app.node_id, error = %r,
                        "the secret options of the live release could not be put back");
                    repaired = false;
                }
                // The live grants that this release ended come back, as after a cut. When that
                // fails, the record stays too.
                if repaired
                    && recorded
                    && let Err(r) = self.give_back_after_failure(ctx.tenant, run).await
                {
                    tracing::error!(tenant = %ctx.tenant, app = %app.node_id, error = %r,
                        "the live grants that a failed release ended could not be given back; the sweeper tries again");
                    repaired = false;
                }
                if repaired && recorded {
                    self.end_release_run(ctx, app.node_id, run).await;
                } else if recorded && !guard.holds().await {
                    self.leave_to_the_sweeper(ctx, app.node_id, Uuid::now_v7(), Vec::new())
                        .await;
                }
                // Nothing went live: drop the copied index (the files stay, they are shared).
                if index.is_some()
                    && let Err(d) = self.deps.sites.delete_index(ctx.tenant, id).await
                {
                    tracing::warn!(tenant = %ctx.tenant, error = %d, "could not delete an unused site index");
                }
                Err(e)
            }
        }
    }

    /// Ends the record of a release after its last write. When it is not the release's own any more,
    /// the sweeper looks at the app again. A record that stays by a failure costs one needless
    /// repair.
    async fn end_release_run(&self, ctx: &Context, app: NodeId, run: store::RunFence) {
        let ended = self
            .deps
            .store
            .end_release_run(ctx.tenant, app, Some(run))
            .await;
        match ended {
            Ok(true) => {}
            Ok(false) => {
                self.leave_to_the_sweeper(ctx, app, Uuid::now_v7(), Vec::new())
                    .await;
            }
            // It may be gone already, with a later repair or release: so ask for one more.
            Err(e) => {
                tracing::warn!(tenant = %ctx.tenant, %app, error = %e,
                    "could not end the record of a release; the sweeper will");
                self.leave_to_the_sweeper(ctx, app, run.deployment, Vec::new())
                    .await;
            }
        }
    }

    /// The pending approval of an agent's publish (the JSON of `AppApproval`): a new request,
    /// or the agent's pending one for this deployment when it still matches (card W-3b).
    async fn request_approval(
        &self,
        ctx: &Context,
        app: &store::AppRow,
        dep: &DeploymentRow,
        force: bool,
        public_url: &str,
    ) -> Result<Value> {
        let r = self.requested(ctx, app, dep, force).await?;
        let now = crate::now();
        let (row, _) = self
            .deps
            .store
            .request_app_approval(
                ctx,
                NewApproval {
                    id: Uuid::now_v7(),
                    app_node_id: app.node_id,
                    deployment_id: dep.id,
                    changes: r.changes,
                    bound_archive_hash: dep.archive.content_hash,
                    bound_manifest_hash: r.manifest_hash,
                    bound_bindings: r.bound_bindings,
                    expires_at: now + time::Duration::hours(APPROVAL_HOURS),
                },
                super::approvals::MAX_PENDING_PER_APP,
                now,
            )
            .await?;
        self.view_for(ctx, &row, public_url, crate::now()).await
    }

    /// What ends with previews that expired or were interrupted: their site indexes, their
    /// bindings and the secrets that only they declared.
    async fn after_previews_ended(&self, ended: &[store::ExpiredPreview]) {
        for p in ended {
            if let Err(e) = self.deps.sites.delete_index(p.tenant_id, p.id).await {
                tracing::warn!(tenant = %p.tenant_id, deployment = %p.id, error = %e,
                    "could not delete the site index of an ended preview");
            }
            // An ended preview's bindings end (card B-1; the repair pass catches up).
            if let Err(e) = self
                .end_preview_bindings(p.tenant_id, Some(p.app_node_id))
                .await
            {
                tracing::warn!(tenant = %p.tenant_id, deployment = %p.id, error = %e,
                    "could not end the bindings of an ended preview");
            }
        }
        // Card W-4: the stored secrets that only ended previews declared go, so they hold
        // no place of the app's limit (Kimi re-check r1 of W-4, finding 3).
        let apps: std::collections::BTreeSet<(TenantId, NodeId)> =
            ended.iter().map(|p| (p.tenant_id, p.app_node_id)).collect();
        for (tenant, app) in apps {
            if let Err(e) = self.drop_unused_secrets(tenant, app, &[]).await {
                tracing::warn!(%tenant, app = %app, error = %e,
                    "could not drop the unused secrets of an app after its previews ended");
            }
        }
    }

    /// Ends the expired previews of every tenant, and the ones whose server stopped while their
    /// stages ran, and deletes their site indexes (the sweeper). Returns how many ended. A
    /// platform job: an expiry has no journal entry, the state change is the platform's (the
    /// app's actor, review R14). It also puts the apps right whose release was cut off
    /// ([`Self::finish_cut_releases`]).
    pub async fn sweep_previews(&self) -> Result<usize> {
        let Some(_round) = self.background.begin_round() else {
            return Ok(0);
        };
        let mut total = 0;
        match self.end_interrupted_previews().await {
            Ok(ended) => {
                self.after_previews_ended(&ended).await;
                total += ended.len();
            }
            Err(e) => tracing::warn!(error = %e, "the sweep of interrupted previews failed"),
        }
        if let Err(e) = self.finish_cut_releases().await {
            tracing::warn!(error = %e, "the repair of releases that were cut off failed");
        }
        loop {
            let ended = self.deps.store.expire_previews(crate::now(), 500).await?;
            self.after_previews_ended(&ended).await;
            total += ended.len();
            if ended.len() < 500 {
                break;
            }
        }
        if total > 0 {
            self.notify_changed();
        }
        // The repair pass of bindings (card B-1), bounded per tenant.
        if let Err(e) = self.repair_bindings_round().await {
            tracing::warn!(error = %e, "the binding repair pass failed");
        }
        Ok(total)
    }

    /// Runs [`AppService::sweep_previews`] now and then every `every` (for the server). It
    /// also starts the garbage collection of static sites
    /// ([`AppService::run_static_gc`], backlog W2S-1) in a task of its own, so a long
    /// collection never holds up the expiry of previews. Every loop ends when the server stops
    /// ([`runs::Rounds`]).
    pub async fn run_sweeper(self: Arc<Self>, every: std::time::Duration) {
        let rounds = self.rounds();
        tokio::spawn(self.clone().run_static_gc());
        // The sweep of app images (card REG-CAP) lists the registry: a task of its own too.
        tokio::spawn(self.clone().run_image_sweep());
        // The custom domain verifier (card W-5) asks DNS with timeouts: a task of its own, so a
        // slow DNS server never holds up the expiry of previews.
        tokio::spawn(self.clone().run_domain_verifier());
        loop {
            if let Err(e) = self.sweep_previews().await {
                tracing::warn!(error = %e, "the preview sweeper failed");
            }
            // Scheduled rotations of generated secrets (card W-4).
            match rounds.whole(self.rotate_due_secrets()).await {
                None | Some(Ok(0)) => {}
                Some(Ok(n)) => tracing::info!(rotated = n, "app secrets rotated on schedule"),
                Some(Err(e)) => tracing::warn!(error = %e, "the rotation of app secrets failed"),
            }
            // Static objects that a server of an earlier release wrote into the blob bucket
            // (decision 0008-4) are copied; deletion stays off by default behind
            // `RUUM_STATIC_DELETE_LEGACY` (card IMAGE-LIFE, backlog I6-3D-3).
            if self.deps.sites.has_legacy()
                && let Some(Err(e)) = rounds
                    .cut(self.migrate_legacy_sites(self.delete_legacy_static()))
                    .await
            {
                tracing::warn!(error = %e, "the move of static sites out of the blob bucket failed");
            }
            if !rounds.pause(every).await {
                return;
            }
        }
    }
}

/// The JSON of `AppApproval` now ([`super::approvals::view`]).
pub fn approval_json(a: &store::ApprovalRow, public_url: &str) -> Value {
    super::approvals::view(a, public_url, crate::now())
}

/// The source and the archive bytes of a deployment request.
pub(crate) struct Packed {
    pub source: DeploymentSource,
    pub bytes: Vec<u8>,
}

/// The record of the start before a release (card RT-SEC, backlog T-307;
/// `AppStore::open_release_start`): [`Self::end`] ends it once the start passed. The record of a start
/// that did not pass, or that was dropped (a cancelled release), expires at once: its instance may
/// still stop or start, and the sweep ends the record once nothing of it runs (card PROVSAFE). A
/// record that cannot be ended expires by itself.
struct ReleaseStartRecord {
    store: Option<Arc<dyn store::AppStore>>,
    tenant: TenantId,
    deployment: Uuid,
}

impl ReleaseStartRecord {
    async fn end(mut self, passed: bool) {
        if let Some(store) = self.store.take() {
            end_release_start(&*store, self.tenant, self.deployment, passed).await;
        }
    }
}

impl Drop for ReleaseStartRecord {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let (tenant, deployment) = (self.tenant, self.deployment);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { end_release_start(&*store, tenant, deployment, false).await });
        }
    }
}

async fn end_release_start(
    store: &dyn store::AppStore,
    tenant: TenantId,
    deployment: Uuid,
    passed: bool,
) {
    let ended = if passed {
        store.end_release_start(tenant, deployment).await
    } else {
        store.expire_release_start(tenant, deployment).await
    };
    if let Err(e) = ended {
        tracing::warn!(target: "ruum::apps", %tenant, %deployment, error = %e,
            "could not end the record of a release start; it expires by itself");
    }
}
