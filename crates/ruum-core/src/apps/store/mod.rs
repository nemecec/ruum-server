//! The stores of the apps area (card W-1): the tenant settings of the apps domain, the app rows,
//! the retired slugs and the deployments (tables `tenant_app_settings`, `apps`,
//! `retired_app_slugs`, `app_deployments` of migration 0011).
//!
//! One trait, [`AppStore`], with an in-memory implementation ([`memory::MemoryAppStore`]) and a
//! Postgres one ([`postgres::PgAppStore`]); one conformance suite (`conformance`) runs against
//! both. Every method names its tenant and reads and writes only that tenant's rows; the
//! Postgres statements filter by `tenant_id` and run in a transaction of the tenant (forced
//! row-level security on every table of 0011).
//!
//! Slugs ([`super::slugs`]): a tenant slug is unique across tenants and never given to another
//! tenant (the global indexes `tenant_app_settings_slug_idx` and `retired_app_slugs_tenant_idx`);
//! an app slug is unique in its tenant, and a slug is recorded as used (`retired_app_slugs`, kind
//! `app`, with its app node) when it is given, so it is never given to another app of the tenant,
//! also after that app is purged. The same app node gets its slug back (a restore).
//!
//! Former addresses (card ADDR-1, the person's decision of 2026-12-05 item 1): a slug that the
//! tenant used for an app that is gone may be given to another app **of the same tenant** when a
//! person asks for it explicitly ([`AppStore::insert_app_reusing`]); the retired row then names
//! the new app. A former address may show a "moved" page that links to another app of the
//! tenant ([`AppStore::set_moved_from`]); the gateway reads it through its own narrow lookup.

pub mod memory;
pub mod postgres;

#[cfg(test)]
pub(crate) mod conformance;

use super::settings::AppSettings;
use crate::actor::{Actor, Context};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::journal::ChangeInfo;
use crate::paging::{Cursor, Page, PageRequest};
use crate::versions::{Version, VersionFilter};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

/// The apps-domain settings of a tenant (`tenant_app_settings`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantAppSettings {
    pub tenant_id: TenantId,
    /// The tenant part of every app address.
    pub slug: String,
    /// `Tenant.app_approval.public_apps`: a Ruum platform admin approved public apps.
    pub public_apps_approved: bool,
    /// `Tenant.app_approval.custom_domains`.
    pub custom_domains_approved: bool,
}

/// `entry` with `data.before` and `data.after`: the approvals before and after a change (no
/// settings row counts as both off). [`AppStore::set_approval_audited`] sets them, so the entry
/// says what really changed.
pub fn with_approval_states(
    mut entry: crate::audit::NewAuditEntry,
    before: Option<&TenantAppSettings>,
    after: &TenantAppSettings,
) -> crate::audit::NewAuditEntry {
    let state = |s: Option<&TenantAppSettings>| {
        serde_json::json!({
            "public_apps": s.is_some_and(|s| s.public_apps_approved),
            "custom_domains": s.is_some_and(|s| s.custom_domains_approved),
        })
    };
    if !entry.data.is_object() {
        entry.data = serde_json::json!({});
    }
    entry.data["before"] = state(before);
    entry.data["after"] = state(Some(after));
    entry
}

/// A change of the platform admin's approvals (the admin console, card C-4; the fixtures).
#[derive(Clone, Debug, Default)]
pub struct ApprovalChange {
    pub public_apps: Option<bool>,
    pub custom_domains: Option<bool>,
    /// The platform admin's identity in the admin console (not a tenant principal).
    pub by: String,
}

/// What a slug is in a tenant, for one app node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlugState {
    /// Nobody has it, or this app node had it before (a restore).
    Free,
    /// Another app of the tenant has it now.
    InUse(NodeId),
    /// Another app of the tenant had it and is gone: never given again. Also while the gone
    /// app's row is still there: the Postgres store sees that its node is a purge tombstone,
    /// and the service checks that the node exists (review W-2s, 1).
    Retired,
}

/// A former app address of a tenant: a slug of `retired_app_slugs` (kind `app`) that no app row
/// of the tenant holds (card ADDR-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredSlug {
    pub slug: String,
    /// The name of the app that last held it, when recorded (not for rows from before 0029).
    pub app_name: Option<String>,
    /// The app whose address the "moved" page links to.
    pub moved_to: Option<NodeId>,
}

/// The most former addresses one app can show a "moved" page for.
pub const MAX_MOVED_FROM: usize = 20;

/// The row of a web app node (`apps`).
#[derive(Clone, Debug, PartialEq)]
pub struct AppRow {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub slug: String,
    pub settings: AppSettings,
    pub live_deployment_id: Option<Uuid>,
    /// When the slug was fixed (the first live deployment).
    pub slug_fixed_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// A new app row.
#[derive(Clone, Debug)]
pub struct NewApp {
    pub node_id: NodeId,
    pub slug: String,
    pub settings: AppSettings,
}

/// `AppEnvironment`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Live,
    Preview,
}

impl Environment {
    pub fn as_str(self) -> &'static str {
        match self {
            Environment::Live => "live",
            Environment::Preview => "preview",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "live" => Some(Environment::Live),
            "preview" => Some(Environment::Preview),
            _ => None,
        }
    }
}

/// `AppDeploymentState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentState {
    Pending,
    Running,
    Ready,
    Live,
    Failed,
    Superseded,
    Expired,
    RolledBack,
}

impl DeploymentState {
    pub fn as_str(self) -> &'static str {
        match self {
            DeploymentState::Pending => "pending",
            DeploymentState::Running => "running",
            DeploymentState::Ready => "ready",
            DeploymentState::Live => "live",
            DeploymentState::Failed => "failed",
            DeploymentState::Superseded => "superseded",
            DeploymentState::Expired => "expired",
            DeploymentState::RolledBack => "rolled_back",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => DeploymentState::Pending,
            "running" => DeploymentState::Running,
            "ready" => DeploymentState::Ready,
            "live" => DeploymentState::Live,
            "failed" => DeploymentState::Failed,
            "superseded" => DeploymentState::Superseded,
            "expired" => DeploymentState::Expired,
            "rolled_back" => DeploymentState::RolledBack,
            _ => return None,
        })
    }

    /// True while the stages run: the state will change by itself.
    pub fn is_moving(self) -> bool {
        matches!(self, DeploymentState::Pending | DeploymentState::Running)
    }
}

/// One file of a folder source (`AppDeployment.source.files`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFile {
    pub node_id: NodeId,
    pub version_id: VersionId,
    pub path: String,
}

/// `AppDeployment.source`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentSource {
    /// `file`, `folder` (`build` in step 4). An open set.
    pub kind: String,
    pub node_id: Option<NodeId>,
    pub version_id: Option<VersionId>,
    /// `folder` only: the file versions that were packed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<SourceFile>>,
}

/// The archive of a deployment: the chunk list (the format of `versions.manifest` of
/// `chunks_v1`), its hash and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    pub content_hash: [u8; 32],
    pub size: i64,
    pub chunks: Vec<u8>,
}

/// A row of `app_deployments`.
#[derive(Clone, Debug, PartialEq)]
pub struct DeploymentRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub environment: Environment,
    pub state: DeploymentState,
    pub short_id: String,
    /// The version of the app node of a live deployment.
    pub version_id: Option<VersionId>,
    pub label: Option<String>,
    pub draft: Option<String>,
    pub source: DeploymentSource,
    pub archive: Archive,
    /// The parsed `app.yaml`; `None` until the stage `validate` is done.
    pub manifest: Option<Value>,
    /// `AppDeployment.stages` (a JSON array).
    pub stages: Value,
    /// `AppDeployment.migrations` (a JSON array of `AppMigrationRun`, card W-3a-m).
    pub migrations: Value,
    /// `AppDeployment.check`.
    pub check_result: Option<Value>,
    pub published_from: Option<Uuid>,
    pub approval_id: Option<Uuid>,
    pub created_by: Actor,
    pub created_at: OffsetDateTime,
    pub published_at: Option<OffsetDateTime>,
    pub expires_at: Option<OffsetDateTime>,
    /// The image of a server runtime (`node22`): the digest of the manifest the builder pushed
    /// to the app's repository (`sha256:<64 hex>`, card I6-13). `None` for a static app and
    /// until the stage `image` is done. A release copies it from the deployment it publishes.
    pub image_digest: Option<String>,
    /// When the platform marked this old live release's registry image or static files as
    /// reclaimed (card IMAGE-LIFE, decision 0011-2). Set BEFORE any image or static object is
    /// deleted so a crash mid-sweep never leaves a version that looks usable while its files
    /// are gone. `None` for every usable version and every preview.
    pub artifacts_reclaimed_at: Option<OffsetDateTime>,
}

/// A live deployment with scheduled jobs ([`AppStore::live_job_apps`], card R-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LiveJobs {
    pub tenant_id: TenantId,
    pub app_id: NodeId,
    pub deployment_id: Uuid,
}

/// A live deployment whose manifest asks that an instance always runs
/// ([`AppStore::always_on_apps`], card LR-5a).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AlwaysOn {
    pub tenant_id: TenantId,
    pub app_id: NodeId,
    pub deployment_id: Uuid,
}

/// What the tree and the platform say of an app ([`AppStore::standing`], card TRASHSTOP).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppStanding {
    /// Its node is in the trash (also inside a folder that is), purged, or gone.
    pub trashed: bool,
    /// The state of the typed node and its reason; `None`: no such row.
    pub state: Option<(crate::providers::ProviderState, Option<String>)>,
}

/// A deployment of an app that may have an instance ([`AppStore::app_sandboxes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppSandbox {
    pub deployment_id: Uuid,
    pub environment: Environment,
    /// The instance that its slot names.
    pub instance: Option<Uuid>,
    /// The instance of a start that has not ended.
    pub pending: Option<Uuid>,
    /// The lease of that start runs.
    pub lease_live: bool,
    /// It is the start before a release, whose deployment has no row yet
    /// ([`AppStore::open_release_start`]). `lease_live` is then true until the lease of a start after
    /// the end of its record: a start that did not pass can still make its instance.
    pub release_start: bool,
}

/// How long the record of a start before a release stays after its end when no sweep ends it.
pub const RELEASE_START_KEPT: time::Duration = time::Duration::days(1);

/// The start before a release whose instance must stop ([`AppStore::stray_release_starts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrayReleaseStart {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    /// Until when its record counts. Once that is past and nothing of it runs, the record can end.
    pub until: OffsetDateTime,
}

impl StrayReleaseStart {
    /// Its place in the order of the pages.
    pub fn key(&self) -> (TenantId, Uuid) {
        (self.tenant_id, self.deployment_id)
    }
}

/// A sandbox slot that names an instance of a deployment that no longer serves
/// ([`AppStore::retired_sandbox_slots`], card LR-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetiredSandboxSlot {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    pub environment: Environment,
    pub instance_id: Uuid,
    /// It is the instance of a start whose lease ran out, not one that ran.
    pub pending: bool,
    pub secrets_rev: Option<i64>,
}

impl RetiredSandboxSlot {
    /// Its place in the order of the pages.
    pub fn key(&self) -> (TenantId, Uuid) {
        (self.tenant_id, self.deployment_id)
    }
}

/// A new deployment. A `live` one with state `live` is a release: the store writes a version of
/// the app node (encoding `app_release_v1`), makes it the app's live deployment and fixes the
/// slug, in one transaction.
#[derive(Clone, Debug)]
pub struct NewDeployment {
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub environment: Environment,
    pub state: DeploymentState,
    pub short_id: String,
    pub label: Option<String>,
    pub draft: Option<String>,
    pub source: DeploymentSource,
    pub archive: Archive,
    pub manifest: Option<Value>,
    pub stages: Value,
    /// `AppDeployment.migrations` (a JSON array of `AppMigrationRun`, card W-3a-m).
    pub migrations: Value,
    pub published_from: Option<Uuid>,
    pub expires_at: Option<OffsetDateTime>,
    /// The image of a server runtime (see [`DeploymentRow::image_digest`]): set by a release
    /// of a `node22` deployment, `None` for a new preview (its stage `image` sets it).
    pub image_digest: Option<String>,
    /// The archive chunks this deployment stored in the blob store. The Postgres store records
    /// them in `chunks` in the deployment's transaction, so the chunk garbage collection frees
    /// them once no release or live preview names them (review W-2s, 3). The in-memory store
    /// keeps no chunk rows (its blob store's collection does not read deployments).
    pub new_chunks: Vec<crate::blobs::ChunkRef>,
}

/// The check of an image digest before a store writes it: `sha256:` and 64 lower-case hex
/// characters (the column has the same check).
pub fn check_image_digest(digest: &str) -> Result<()> {
    let ok = digest.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if ok {
        Ok(())
    } else {
        Err(Error::Internal(
            "an image digest must be sha256:<64 hex>".into(),
        ))
    }
}

impl NewDeployment {
    /// True for a release (see the type docs).
    pub fn is_release(&self) -> bool {
        self.environment == Environment::Live && self.state == DeploymentState::Live
    }
}

/// What kind of release [`AppStore::release`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseKind {
    /// A ready preview goes live.
    Publish,
    /// An older live deployment (or a version of the app) goes live again.
    Rollback,
}

impl ReleaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ReleaseKind::Publish => "publish",
            ReleaseKind::Rollback => "rollback",
        }
    }
}

/// Why a rollback happened (`app.rolled_back.reason` in `app.rolled_back.schema.json`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RollbackReason {
    #[default]
    Manual,
    ErrorRate,
    FailedCheck,
}

impl RollbackReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RollbackReason::Manual => "manual",
            RollbackReason::ErrorRate => "error_rate",
            RollbackReason::FailedCheck => "failed_check",
        }
    }

    /// True when the platform performed the rollback automatically (the replaced deployment's
    /// state becomes `rolled_back` instead of `superseded`, `openapi.yaml`).
    pub fn is_automatic(self) -> bool {
        !matches!(self, RollbackReason::Manual)
    }
}

/// Details of an automatic rollback carried into [`Release`] (card W-3c).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RollbackDetails {
    pub reason: RollbackReason,
    pub error_rate_before: Option<f64>,
    pub error_rate_after: Option<f64>,
    /// The `claim_token` of the watch as the watcher's tick claimed it (`None`: a watch that
    /// no tick claimed). An automatic release goes through only while the watch of the live
    /// deployment still watches and still holds this token, checked under the release's locks,
    /// so a tick whose claim ran out never rolls back over another tick's decision (Kimi round
    /// 5). Not stored.
    pub claim: Option<Uuid>,
}

/// How long after a publish the automatic rollback watches a new live deployment (15 minutes,
/// `docs/STEP3.md`, `contracts/openapi.yaml`).
pub const ROLLBACK_WATCH_WINDOW: time::Duration = time::Duration::minutes(15);

/// The state of a post-publish automatic rollback watch (`app_rollback_watches.state`, card W-3c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollbackWatchState {
    Watching,
    RolledBack,
    MigrationBlocked,
    RollbackBlocked,
    Passed,
    Superseded,
}

impl RollbackWatchState {
    pub fn as_str(self) -> &'static str {
        match self {
            RollbackWatchState::Watching => "watching",
            RollbackWatchState::RolledBack => "rolled_back",
            RollbackWatchState::MigrationBlocked => "migration_blocked",
            RollbackWatchState::RollbackBlocked => "rollback_blocked",
            RollbackWatchState::Passed => "passed",
            RollbackWatchState::Superseded => "superseded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "watching" => RollbackWatchState::Watching,
            "rolled_back" => RollbackWatchState::RolledBack,
            "migration_blocked" => RollbackWatchState::MigrationBlocked,
            "rollback_blocked" => RollbackWatchState::RollbackBlocked,
            "passed" => RollbackWatchState::Passed,
            "superseded" => RollbackWatchState::Superseded,
            _ => return None,
        })
    }
}

/// One row of `app_rollback_watches` (card W-3c).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackWatch {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    pub previous_deployment_id: Uuid,
    pub published_at: OffsetDateTime,
    pub watch_until: OffsetDateTime,
    pub migrations_applied: i32,
    pub state: RollbackWatchState,
    pub crash_count: i32,
    pub unhealthy_count: i32,
    pub last_crashed_instance: Option<Uuid>,
    pub resolved_at: Option<OffsetDateTime>,
    pub reason: Option<String>,
    pub issue_node_id: Option<NodeId>,
    pub rolled_back_to_id: Option<Uuid>,
    /// Failed evaluations or rollback tries so far (back-off, card W-3c review 6).
    pub attempts: i32,
    /// The watcher leaves the watch alone until this time (`None`: at once).
    pub next_attempt_at: Option<OffsetDateTime>,
    /// The last evaluation that left the watch watching: the watcher takes the watches checked
    /// longest ago first, so the same watches never take every tick (Kimi round 2, finding 5).
    pub checked_at: Option<OffsetDateTime>,
    /// A tick of the watcher took the watch until this time; other ticks leave it alone
    /// (Kimi round 3, finding 3).
    pub claimed_until: Option<OffsetDateTime>,
    /// The claim's token: the watcher's writes of that tick carry it, so a tick whose claim
    /// ran out (another tick took the watch) changes nothing (Kimi round 4, finding 4). A
    /// resolved watch keeps its last token and `claimed_until`; nothing checks them then (the
    /// release needs `watching`, and the issue retries are not fenced; review of round 3, note 3).
    pub claim_token: Option<Uuid>,
    /// What the watch's issue says, stored before the watch is resolved, so a later try at a
    /// lost issue opens the same issue (card W-3c, `rollback::IssuePlan`).
    pub issue_plan: Option<serde_json::Value>,
    /// Tries at a lost issue so far, and when the next one is due.
    pub issue_attempts: i32,
    pub issue_retry_at: Option<OffsetDateTime>,
    /// When Ruum suggested to go back (card W-3s): a mark, not a state. The watch goes on.
    pub suggested_at: Option<OffsetDateTime>,
    /// What the suggestion saw ([`RollbackSignal`]; text, so a value of a newer release reads).
    pub signal: Option<String>,
    /// The issue of the suggestion. The issue of the watch's end is `issue_node_id`.
    pub suggestion_issue_id: Option<NodeId>,
    /// The starts that the start check made (card W-3f1, `rollback::check`), each counted before
    /// it begins.
    pub check_starts: i32,
    /// The starts in a row that ended with a fault of the app.
    pub check_failures: i32,
    /// The last result of the start check ([`StartCheckResult`]; text, so a value of a newer
    /// release reads). A record only: nothing decides on it.
    pub check_result: Option<String>,
    /// When the last start was counted, or the last result was recorded.
    pub check_at: Option<OffsetDateTime>,
}

/// What the start check of a publish found (card W-3f1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartCheckResult {
    /// The app runs and passes its health check.
    Ok,
    /// The app itself ended or fails its health check.
    Failed,
    /// No statement on the app: a limit, the runtime, the image or the platform was in the way.
    Unknown,
}

impl StartCheckResult {
    pub fn as_str(self) -> &'static str {
        match self {
            StartCheckResult::Ok => "ok",
            StartCheckResult::Failed => "failed",
            StartCheckResult::Unknown => "unknown",
        }
    }
}

/// What the watcher saw (`App.release_watch.signal`, `app.rollback_suggested`; an open set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollbackSignal {
    ErrorRate,
    Crashes,
    Unhealthy,
}

impl RollbackSignal {
    pub fn as_str(self) -> &'static str {
        match self {
            RollbackSignal::ErrorRate => "error_rate",
            RollbackSignal::Crashes => "crashes",
            RollbackSignal::Unhealthy => "unhealthy",
        }
    }
}

/// Why Ruum could not go back on its own, next to the missing proof
/// (`app.rollback_suggested.blocked_by`; an open set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionBlock {
    Migration,
    NoProvenRelease,
    /// No slot of one gateway in the hour before the publish had enough people.
    NoDataBefore,
}

impl SuggestionBlock {
    pub fn as_str(self) -> &'static str {
        match self {
            SuggestionBlock::Migration => "migration",
            SuggestionBlock::NoProvenRelease => "no_proven_release",
            SuggestionBlock::NoDataBefore => "no_data_before",
        }
    }
}

/// A suggestion to go back ([`AppStore::suggest_rollback`], card W-3s).
#[derive(Clone, Copy, Debug)]
pub struct RollbackSuggestion<'a> {
    pub signal: RollbackSignal,
    /// The proven release that Ruum would go back to.
    pub target: Option<Uuid>,
    pub blocked_by: Option<SuggestionBlock>,
    /// What the issue of the suggestion says (`rollback::IssuePlan`).
    pub plan: &'a serde_json::Value,
}

impl RollbackSuggestion<'_> {
    /// The journal entry of the suggestion about the live `deployment`.
    fn entry(&self, deployment: Uuid) -> (crate::journal::EventType, Value) {
        (
            crate::journal::EventType::AppRollbackSuggested,
            serde_json::json!({
                "deployment_id": deployment,
                "target_deployment_id": self.target,
                "signal": self.signal.as_str(),
                "blocked_by": self.blocked_by.map(SuggestionBlock::as_str),
            }),
        )
    }
}

/// One gateway's cumulative counts of one live deployment in one counting slot
/// (`app_gateway_metrics`, card W-3c). Writing the same slot again keeps the larger value of
/// each field, so a resent report never counts twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GatewayMetricSlot {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    /// The sending gateway process.
    pub gateway_id: Uuid,
    /// The start of the gateway's counting slot.
    pub slot_at: OffsetDateTime,
    pub requests: u64,
    pub upstream_5xx: u64,
    pub gateway_5xx: u64,
    /// Distinct admitted people and partner keys with a counted request.
    pub sources: u64,
    /// Distinct admitted people and partner keys that got a counted server error.
    pub error_sources: u64,
    /// Other visitors (anonymous, signed-in outsiders; all together one visitor) made a
    /// counted request.
    pub anonymous: bool,
    /// Other visitors got a counted server error.
    pub anonymous_error: bool,
    /// How many of `sources` are people (`0` from a gateway older than card W-3e).
    pub people: u64,
    /// People that got a `5xx` answer of the app itself (never one of the gateway).
    pub error_people: u64,
}

impl GatewayMetricSlot {
    /// Whether the counts can be stored: no error count above its total, no anonymous error
    /// without an anonymous request, and every count fits the database (`bigint`).
    pub fn is_valid(&self) -> bool {
        let fits = |v: u64| i64::try_from(v).is_ok();
        fits(self.requests)
            && fits(self.sources)
            && self.upstream_5xx <= self.requests
            && self.gateway_5xx <= self.requests
            && self.sources <= self.requests
            && self.error_sources <= self.sources
            && self.people <= self.sources
            && self.error_people <= self.people
            && self.error_people <= self.error_sources
            && self.error_people <= self.upstream_5xx
            && (!self.anonymous_error || self.anonymous)
            && (self.requests > 0)
    }
}

/// Server-side HTTP counts of one deployment over a time window (card W-3c).
///
/// The request counts are sums over the gateways and slots (for the issue text only). The
/// visitor counts are the **largest** count of one gateway's slot: each gateway process and
/// slot counts a person once, but the same person can reach several gateway replicas (an L4
/// load balancer spreads connections) or two slots, so a sum could count one person several
/// times. The largest count is a lower bound of the distinct visitors (review of round 2,
/// finding 2). When the load balancer spreads real traffic evenly, every replica sees most of
/// the visitors, so a real outage still reaches the floor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GatewayMetricTotals {
    /// Largest number of visitors one slot can attribute to app responses even if each
    /// gateway error in that slot affected a different visitor.
    pub min_upstream_error_visitors: u64,
    pub requests: u64,
    pub gateway_5xx: u64,
    pub upstream_5xx: u64,
    /// Distinct admitted people and partner keys: the largest count of one gateway's slot.
    pub sources: u64,
    /// Distinct admitted people and partner keys with a server error: the largest count of one
    /// gateway's slot.
    pub error_sources: u64,
    /// Some other visitor made a request (all other visitors are one visitor).
    pub anonymous: bool,
    pub anonymous_error: bool,
    /// Distinct people: the largest count of one gateway's slot.
    pub people: u64,
    /// Distinct people with a `5xx` answer of the app itself: the largest count of one
    /// gateway's slot. The floor of the automatic rollback (card W-3e).
    pub error_people: u64,
}

impl GatewayMetricTotals {
    /// Server-side `5xx` answers (informational; the rule counts visitors).
    pub fn errors_5xx(self) -> u64 {
        self.gateway_5xx.saturating_add(self.upstream_5xx)
    }

    /// Visitors with a counted request: admitted people and partner keys, plus one for all
    /// other visitors together.
    pub fn visitors(self) -> u64 {
        self.sources.saturating_add(u64::from(self.anonymous))
    }

    /// Visitors that got a counted server error (all other visitors together count once).
    pub fn visitors_with_errors(self) -> u64 {
        self.error_sources
            .saturating_add(u64::from(self.anonymous_error))
    }

    /// The share of visitors that got a server error, in `0.0..=1.0` (`0.0` without visitors).
    /// Neither a flood of failing requests nor a flood of good requests of one visitor moves it
    /// by more than one visitor.
    pub fn error_rate(self) -> f64 {
        let all = self.visitors();
        if all == 0 {
            0.0
        } else {
            (self.visitors_with_errors() as f64 / all as f64).clamp(0.0, 1.0)
        }
    }
}

/// The wait before the next try at a lost issue of a rollback watch after `attempts` tries:
/// one minute, doubled per try, at most 15 minutes (the Postgres store computes the same).
pub fn issue_retry_delay(attempts: i32) -> time::Duration {
    let doublings = attempts.clamp(0, 4) as u32;
    (time::Duration::minutes(1) * 2i32.pow(doublings)).min(time::Duration::minutes(15))
}

/// How [`AppStore::release`] writes a release.
#[derive(Clone, Debug)]
pub struct Release {
    pub kind: ReleaseKind,
    /// The live deployment the caller checked (and called the hooks with). When the app's live
    /// deployment is another one under the row lock, the release is `409 conflict` and nothing
    /// is written.
    pub expected_live: Option<Uuid>,
    /// The version a `restoreVersion` restores (`versions.restored_from`).
    pub restored_from: Option<VersionId>,
    /// The deployment a rollback brings back (`app.rolled_back.to_deployment_id` is the new
    /// release; this is the old one it copies), for the journal.
    pub rollback_of: Option<Uuid>,
    /// The approval an agent's publish used (W-3b).
    pub approval_id: Option<Uuid>,
    /// How many new migrations ran on live databases during this release (W-3a-m).
    pub migrations_applied: usize,
    /// Automatic rollback metadata (card W-3c); `None` for manual publishes and manual rollbacks.
    pub rollback: Option<RollbackDetails>,
}

/// What [`AppStore::release`] wrote.
#[derive(Clone, Debug)]
pub struct Released {
    pub deployment: DeploymentRow,
    pub version: Version,
    /// The change of the version entry (`version.created` or `version.restored`).
    pub change: ChangeInfo,
}

/// A new approval request of an agent's publish (`app_approvals`, decision 0006-4).
#[derive(Clone, Debug)]
pub struct NewApproval {
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    /// `AppApproval.changes` (names only).
    pub changes: Value,
    pub bound_archive_hash: [u8; 32],
    /// BLAKE3 of a version and the canonical JSON of the parsed manifest ([`crate::apps::approvals`]).
    pub bound_manifest_hash: [u8; 32],
    /// The binding targets resolved at preview time (none until card B-1).
    pub bound_bindings: Value,
    pub expires_at: OffsetDateTime,
}

/// A row of `app_approvals`.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    /// `pending`, `approved`, `denied`, `expired`, `used`.
    pub status: String,
    pub changes: Value,
    pub bound_archive_hash: [u8; 32],
    /// The hash of the request; a decision to approve changes it ([`crate::apps::approvals`]).
    pub bound_manifest_hash: [u8; 32],
    pub bound_bindings: Value,
    pub requested_by: Actor,
    pub decided_by: Option<Uuid>,
    pub decided_at: Option<OffsetDateTime>,
    pub comment: Option<String>,
    /// A pending request: 24 hours after it was made; an approved one: 15 minutes after the
    /// decision (card W-3b). Past it the request reads as `expired`.
    pub expires_at: OffsetDateTime,
    /// When a publish used the approval (status `used`).
    pub used_at: Option<OffsetDateTime>,
    /// The telemetry fields the decider confirmed with the decision (`TelemetryFieldClass`).
    pub telemetry_fields: Value,
    /// The column classes the decider confirmed (`DecideAppApprovalRequest.classes`), stored
    /// for the migrations of the publish (card W-3a-m).
    pub classes: Value,
    /// The last trash of the app when the person decided (its journal entry, 0: none;
    /// [`crate::providers::store::TypedNodeStore::last_trash`]). A later one ends the approval (card
    /// PUBLISH-2). A decision that a server of the release before wrote has none and reads as 0: it
    /// ends for an app that ever was in the trash, and the agent asks again.
    pub trash_seq: i64,
    pub created_at: OffsetDateTime,
}

/// Which approvals [`AppStore::list_approvals`] returns (card W-3b).
#[derive(Clone, Copy, Debug, Default)]
pub struct ApprovalQuery {
    /// Only the requests of this agent.
    pub requested_by: Option<crate::ids::PrincipalId>,
    /// Only approvals with this status at the time of the list (`pending`, `approved`,
    /// `denied`, `expired`, `used`; a pending or approved row past `expires_at` is `expired`).
    pub status: Option<&'static str>,
}

/// A decision of a person on an agent's publish request ([`AppStore::decide_approval`]). The
/// permission checks are done.
#[derive(Clone, Debug)]
pub struct ApprovalDecision {
    pub approve: bool,
    pub comment: Option<String>,
    /// Stored on the row (approve only).
    pub telemetry_fields: Value,
    /// Stored on the row (approve only).
    pub classes: Value,
    /// See [`ApprovalRow::trash_seq`]. Read before the decision reads anything of the app.
    pub trash_seq: i64,
    /// The `data` of `app.approval_decided`.
    pub event: Value,
}

/// A preview that the sweeper ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpiredPreview {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub id: Uuid,
}

/// A preview whose stages have no runner any more ([`AppStore::stale_previews`]), with its
/// stages as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct StalePreview {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub id: Uuid,
    pub stages: Value,
}

/// A publish or a rollback that is changing the live side of an app, or that a stopped server
/// left half way (card PUBLISH-2, `app_release_runs`; [`AppStore::begin_release_run`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseRun {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    /// The new live deployment. It has a row only once the release committed.
    pub deployment_id: Uuid,
    /// Who published.
    pub actor: Actor,
    /// The version that was live with all its grants when the release began.
    pub regrant_live: Option<Uuid>,
    /// The migrations that the release was about to run on live databases.
    pub migrations: Vec<RunMigration>,
    /// The targets of the live bindings, as the release found them.
    pub targets: RunTargets,
    /// Who may act for this record now: the release itself (its deployment ID), or the sweep that
    /// took it over ([`AppStore::take_release_run`]).
    pub owner: Uuid,
    /// The last trash of the app when the release was asked for
    /// ([`crate::providers::store::TypedNodeStore::last_trash`]). A later one ends the fence: after
    /// a restore a person publishes again.
    pub trash_seq: i64,
    pub started_at: OffsetDateTime,
}

impl ReleaseRun {
    pub fn fence(&self) -> RunFence {
        RunFence {
            deployment: self.deployment_id,
            owner: self.owner,
        }
    }
}

/// The right to change the live side for a [`ReleaseRun`]. A write with a fence happens only while
/// the record is there and has this owner, checked in the transaction of the write: so a release
/// that lost its live switch without a sign (the lock's connection broke) writes nothing after a
/// sweep took its record over or the trash ended it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunFence {
    pub deployment: Uuid,
    pub owner: Uuid,
}

impl RunFence {
    /// The fence of the release `deployment` itself.
    pub fn of_release(deployment: Uuid) -> Self {
        Self {
            deployment,
            owner: deployment,
        }
    }
}

/// How long a write of a release record waits for one that is held
/// ([`AppStore::hold_release_run`]).
pub const RUN_HELD_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The error of a write whose [`RunFence`] does not hold any more; nothing was written.
pub fn release_run_lost() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this publish was stopped: another server took it over, or the app went to the trash",
        )
        .with_hint("read the app again and repeat the publish"),
    )
}

/// The target node of each live binding, by the binding's name. The repair of a cut release grants
/// on these nodes only: a path of the manifest could name another node by now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTargets {
    /// Of the version that the release makes live.
    pub release: std::collections::BTreeMap<String, NodeId>,
    /// Of the version that was live before ([`ReleaseRun::regrant_live`]).
    pub live: std::collections::BTreeMap<String, NodeId>,
}

/// A migration of a [`ReleaseRun`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMigration {
    pub database_id: NodeId,
    pub name: String,
}

/// What [`AppStore::begin_release_run`] records; the actor is the caller's.
#[derive(Clone, Debug)]
pub struct NewReleaseRun {
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    pub regrant_live: Option<Uuid>,
    pub migrations: Vec<RunMigration>,
    pub targets: RunTargets,
    /// See [`ReleaseRun::trash_seq`].
    pub trash_seq: i64,
}

/// How many different versions before the live one stay available to go back to (decision 0011-2,
/// card IMAGE-LIFE, backlogs T-304 and W2S-4).
///
/// The rule: the live version and the last 10 different versions before it stay, in the order in
/// which they last went live. Going back to a version makes it the newest one again (a rollback is
/// a release of its own), and releases with the same content (the same image, or for a static app
/// the same archive) count once and stay or go together; an image and its rebuild are the same content. A release that an open approval request
/// names stays too: for the whole time of the request, or of its approval, also when the clock of the
/// server that wrote its end (`expires_at`) is behind (`app_approvals.kept_until`, the store's clock).
pub const KEPT_RELEASES: usize = 10;

/// Which periodic sweep holds a row in `app_sweep_leases` (card IMAGE-LIFE, backlog T-303).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SweepKind {
    ImageGc,
    StaticGc,
}

impl SweepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ImageGc => "image_gc",
            Self::StaticGc => "static_gc",
        }
    }
}

/// A deployment as the garbage collection of static sites sees it
/// ([`AppStore::static_deployments`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticDeployment {
    pub id: Uuid,
    pub app_node_id: NodeId,
    /// The site of the deployment may still be served or deployed again: a live deployment that
    /// the platform keeps ([`KEPT_RELEASES`]), or a preview that has not ended (`pending`,
    /// `running`, `ready`). A failed, expired or superseded preview never comes back.
    pub reachable: bool,
    /// A static release behind the kept ones ([`KEPT_RELEASES`]). It is not `reachable`, but only
    /// `RUUM_APP_VERSION_RECLAIM` lets the collection free it. A release of a server runtime is
    /// never one: the image sweep decides about it.
    pub old_release: bool,
    /// The platform gave the release up (`artifacts_reclaimed_at`).
    pub reclaimed: bool,
    /// When the deployment was created, while it is `pending` or `running` (its stages may
    /// still write its site); `None` in every other state.
    pub in_flight_since: Option<OffsetDateTime>,
}

impl StaticDeployment {
    /// The one rule of both stores. `retained`: the release is among the kept ones
    /// ([`KEPT_RELEASES`]); `server`: its runtime has an image.
    pub(crate) fn of(
        d: (Uuid, NodeId, Environment, DeploymentState, OffsetDateTime),
        published: bool,
        server: bool,
        retained: bool,
        reclaimed: bool,
    ) -> Self {
        let (id, app_node_id, environment, state, created_at) = d;
        let starts = matches!(state, DeploymentState::Pending | DeploymentState::Running);
        let live = environment == Environment::Live;
        let past = live && published && !starts && state != DeploymentState::Live;
        let old_release = past && !server && (reclaimed || !retained);
        Self {
            id,
            app_node_id,
            reachable: (live || starts || state == DeploymentState::Ready)
                && !old_release
                && !(past && reclaimed),
            old_release,
            reclaimed,
            in_flight_since: starts.then_some(created_at),
        }
    }
}

/// A deployment as the sweep of app images sees it ([`AppStore::image_deployments`], card
/// REG-CAP and card IMAGE-LIFE).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageDeployment {
    pub id: Uuid,
    pub app_node_id: NodeId,
    /// The digest of its image (`sha256:...`), once its stage `image` stored it (a release
    /// copies the digest of the preview it publishes).
    pub image_digest: Option<String>,
    /// Its image may still run or run again: a live deployment that the platform keeps
    /// ([`KEPT_RELEASES`]; also one whose lost image is being rebuilt), a preview that has not
    /// ended (`pending`, `running`, `ready`), or a deployment whose sandbox slot still counts as
    /// running (its time or its start lease runs). A failed, expired, superseded or rolled back
    /// preview never comes back.
    pub keep: bool,
    /// The sweep deleted its image (or found it gone) already
    /// ([`AppStore::mark_images_swept`]).
    pub swept: bool,
    /// A sweep saw it not kept before ([`AppStore::mark_images_unkept`]).
    pub unkept: bool,
    /// It has not been kept for longer than [`ImageClock::grace`] (the store's clock): only
    /// then may the sweep delete its image.
    pub ripe: bool,
    /// It is `pending` or `running` and younger than [`ImageClock::drain`]: a build of it may
    /// still push an image.
    pub in_flight: bool,
    /// It is a release of the release history: a live deployment with an app version (card
    /// APP-HEAL: only its lost image is rebuilt).
    pub release: bool,
    /// Its state is `live`: the release the app serves now.
    pub live: bool,
    /// A release behind the kept ones ([`KEPT_RELEASES`]). It is not `keep`, but only
    /// `RUUM_APP_VERSION_RECLAIM` lets the sweep delete its image.
    pub old_release: bool,
    /// The platform gave the release up (`artifacts_reclaimed_at`).
    pub reclaimed: bool,
    /// An earlier sweep could not delete its image (backlog T-311): others go first.
    pub delete_failed: bool,
    pub created_at: OffsetDateTime,
}

/// What started a rebuild of a lost app image (card APP-HEAL, `app_image_heals.trigger`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HealTrigger {
    /// A start of the deployment's sandbox failed with `image_not_found`.
    Start,
    /// The sweep of app images found the image of a kept release missing.
    Sweep,
    /// A rollback (or a publish) to a release whose image is missing.
    Release,
    /// An operator's `ruum-server image-heal` command.
    Command,
}

impl HealTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Sweep => "sweep",
            Self::Release => "release",
            Self::Command => "command",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "start" => Self::Start,
            "sweep" => Self::Sweep,
            "release" => Self::Release,
            "command" => Self::Command,
            other => return Err(Error::Internal(format!("unknown heal trigger {other:?}"))),
        })
    }
}

/// The state of a rebuild of a lost app image (card APP-HEAL, `app_image_heals.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HealState {
    /// It runs under its claim (`claimed_until`).
    Running,
    /// The image is back: the deployment names the new digest.
    Done,
    /// It failed for a reason that may pass (a busy builder, the registry, a build error); a
    /// later trigger may try again after [`HealBound::retry_after`].
    Failed,
    /// The stored source of the deployment is gone or does not match its checksum: no rebuild
    /// can bring the image back, and none is tried again.
    SourceGone,
}

impl HealState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::SourceGone => "source_gone",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "source_gone" => Self::SourceGone,
            other => return Err(Error::Internal(format!("unknown heal state {other:?}"))),
        })
    }
}

/// One row of `app_image_heals` (card APP-HEAL): the audit record of one rebuild of a lost app
/// image by the platform (actor: the app, no person).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageHeal {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    pub trigger: HealTrigger,
    pub state: HealState,
    /// The digest the deployment named when the rebuild began (its lost image).
    pub old_digest: String,
    /// The digest of the rebuilt image (`done` only).
    pub new_digest: Option<String>,
    /// A machine-readable reason of `failed` and `source_gone` (`snake_case`).
    pub reason: Option<String>,
    pub started_at: OffsetDateTime,
    pub ended_at: Option<OffsetDateTime>,
    /// The token of the claim of a `running` rebuild: only its holder ends it.
    pub claim_token: Uuid,
    /// The issue that told the app's owner (`source_gone`, or a `failed` that needs a person).
    pub issue_node_id: Option<NodeId>,
}

/// The bounds of [`AppStore::begin_image_heal`] (card APP-HEAL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealBound {
    /// The window of the count of rebuilds per tenant.
    pub window: std::time::Duration,
    /// The most rebuilds of the tenant that may begin in one window (every begun one counts,
    /// also one that failed or was abandoned).
    pub max: u32,
    /// How long after a `failed` rebuild of a deployment the next one may begin.
    pub retry_after: std::time::Duration,
    /// How long a `running` rebuild holds its claim; after it another may take over.
    pub lease: std::time::Duration,
}

/// The answer of [`AppStore::begin_image_heal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealBegin {
    /// This caller holds the new `running` row and does the rebuild.
    Started(ImageHeal),
    /// Another rebuild of the deployment runs under a live claim.
    Running,
    /// The deployment no longer names `old_digest` as a release (a rebuild ended, or the row
    /// is not a release of the release history): nothing to do.
    Changed,
    /// A rebuild of the deployment found its source gone (the row of that rebuild): no
    /// rebuild begins again.
    SourceGone(ImageHeal),
    /// A rebuild of the deployment failed less than [`HealBound::retry_after`] ago.
    Waiting,
    /// The tenant began `count` rebuilds in the window, at least the bound.
    Bounded { count: u32 },
}

/// The times of [`AppStore::image_deployments`] (card REG-CAP).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageClock {
    /// How long a deployment must not have been kept before its image may go.
    pub grace: std::time::Duration,
    /// How long a `pending` or `running` deployment counts as a build in flight.
    pub drain: std::time::Duration,
}

/// The storage a tenant uses outside the apps area, for the quota of static sites
/// ([`AppStore::storage_usage`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageUsage {
    /// The bytes of the tenant's files (the sum of the node sizes, as the blob store counts
    /// them for its own quota check).
    pub file_bytes: i64,
    /// The members of the tenant who count for a team plan's storage (not guests).
    pub members: u32,
}

// ---------------------------------------------------------------------------- bindings (B-1)

/// `app_binding_kind`: what a binding row gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingKind {
    /// A role on a node (`node#viewer|editor@app:<principal>`).
    Node,
    /// A preview's role on a branch of a bound database (card B-1d, after D-5).
    DatabaseBranch,
    /// Scopes of another app's API (`app_api_scope`, card B-3).
    Api,
}

impl BindingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingKind::Node => "node",
            BindingKind::DatabaseBranch => "database_branch",
            BindingKind::Api => "api",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "node" => BindingKind::Node,
            "database_branch" => BindingKind::DatabaseBranch,
            "api" => BindingKind::Api,
            _ => return None,
        })
    }
}

/// Why a binding ended (`app_bindings.revoke_reason`, `app.binding_revoked.reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RevokeReason {
    /// A published version no longer has the binding (or has it with another target).
    Dropped,
    /// The preview expired, was superseded or failed.
    PreviewExpired,
    /// The app went to the trash.
    AppTrashed,
    /// The target node is gone.
    TargetGone,
}

impl RevokeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RevokeReason::Dropped => "dropped",
            RevokeReason::PreviewExpired => "preview_expired",
            RevokeReason::AppTrashed => "app_trashed",
            RevokeReason::TargetGone => "target_gone",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "dropped" => RevokeReason::Dropped,
            "preview_expired" => RevokeReason::PreviewExpired,
            "app_trashed" => RevokeReason::AppTrashed,
            "target_gone" => RevokeReason::TargetGone,
            _ => return None,
        })
    }
}

/// A row of `app_bindings`: the grant that one binding of a deployment gives its principal.
#[derive(Clone, Debug, PartialEq)]
pub struct BindingRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_node_id: NodeId,
    /// The deployment that granted the row (a kept live binding keeps its first deployment).
    pub deployment_id: Uuid,
    /// The app principal: the app node ID (live) or the preview's deployment ID.
    pub principal_id: Uuid,
    pub name: String,
    pub kind: BindingKind,
    pub target_node_id: NodeId,
    /// `view` or `edit`; `None` for an API binding.
    pub role: Option<crate::authz::Role>,
    pub api: Option<String>,
    pub scopes: Vec<String>,
    pub on_behalf_of_user: bool,
    /// The deployer (or publisher) who held the role (decision 0006-3).
    pub granted_by: Actor,
    pub created_at: OffsetDateTime,
    pub revoked_at: Option<OffsetDateTime>,
    pub revoke_reason: Option<RevokeReason>,
}

impl BindingRow {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// A new binding row ([`AppStore::grant_bindings`]); the grant records the caller as
/// `granted_by`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewBinding {
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub deployment_id: Uuid,
    pub principal_id: Uuid,
    pub name: String,
    pub kind: BindingKind,
    pub target_node_id: NodeId,
    pub role: Option<crate::authz::Role>,
    pub api: Option<String>,
    pub scopes: Vec<String>,
    pub on_behalf_of_user: bool,
}

/// Which binding rows [`AppStore::list_bindings`] reads (every given field must match).
#[derive(Clone, Debug, Default)]
pub struct BindingQuery {
    pub app: Option<NodeId>,
    pub principal: Option<Uuid>,
    pub deployment: Option<Uuid>,
    pub target: Option<NodeId>,
    /// Only rows that are not revoked.
    pub active_only: bool,
    /// Only rows with an ID after this one (a keyset page; IDs are UUIDv7, so ID order is
    /// the order of the grants).
    pub after: Option<Uuid>,
    /// At most this many rows, oldest first.
    pub limit: u32,
}

/// The data of `app.binding_granted`.
pub fn binding_granted_data(b: &BindingRow) -> Value {
    serde_json::json!({
        "deployment_id": b.deployment_id,
        "binding": b.name,
        "principal_id": b.principal_id,
        "target_node_id": b.target_node_id,
        "role": b.role,
        "api": b.api,
        "scopes": b.scopes,
    })
}

/// The data of `app.binding_revoked`.
pub fn binding_revoked_data(b: &BindingRow, reason: RevokeReason) -> Value {
    serde_json::json!({
        "binding": b.name,
        "principal_id": b.principal_id,
        "target_node_id": b.target_node_id,
        "reason": reason.as_str(),
    })
}

/// The `reason` of `app.deployment_failed` for a preview whose server stopped
/// ([`AppStore::interrupt_preview`]).
pub const INTERRUPTED: &str = "interrupted";

/// How long a running preview's lease holds without a renewal (card PUBLISH-2). A preview that
/// starts to run gets it with its row. Provisional (PUB2-D1).
pub const PREVIEW_LEASE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The encoding of a release version (decision 0006-2).
pub const RELEASE_ENCODING: &str = "app_release_v1";

/// The canonical JSON of a release version (`versions.manifest` with `app_release_v1`).
pub fn release_manifest(d: &NewDeployment) -> Vec<u8> {
    let v = serde_json::json!({
        "deployment_id": d.id,
        "archive": {
            "content_hash": hex::encode(d.archive.content_hash),
            "size": d.archive.size,
            "chunks": hex::encode(&d.archive.chunks),
        },
        "app_manifest": d.manifest.clone().unwrap_or(Value::Null),
    });
    serde_json::to_vec(&v).unwrap_or_default()
}

/// The version of a release: the row the store writes into `versions` (encoding
/// [`RELEASE_ENCODING`]) and the manifest bytes.
pub fn release_version(
    ctx: &Context,
    d: &NewDeployment,
    restored_from: Option<VersionId>,
    at: OffsetDateTime,
) -> (Version, Vec<u8>) {
    let bytes = release_manifest(d);
    let version = Version {
        id: VersionId::new(),
        tenant_id: ctx.tenant,
        node_id: d.app_node_id,
        size_bytes: bytes.len() as i64,
        content_hash: crate::blobs::Hash::of(&bytes),
        content_type: Some("application/json".into()),
        restored_from,
        label: d.label.clone(),
        actor: ctx.actor,
        created_at: at,
    };
    (version, bytes)
}

/// The journal entries of a release, in order: `version.created` (or `version.restored`),
/// `app.deployed`, and for a rollback `app.rolled_back` (`manual`, `error_rate` or `failed_check`).
pub fn release_entries(
    d: &NewDeployment,
    version: &Version,
    previous: Option<(Uuid, Option<VersionId>)>,
    r: &Release,
) -> Vec<(crate::journal::EventType, Value)> {
    use crate::journal::EventType;
    let previous_version = previous.and_then(|(_, v)| v);
    let mut out = Vec::new();
    match version.restored_from {
        Some(from) => out.push((
            EventType::VersionRestored,
            serde_json::json!({
                "version_id": version.id,
                "restored_from": from,
                "previous_version_id": previous_version,
            }),
        )),
        None => out.push((
            EventType::VersionCreated,
            serde_json::json!({
                "version_id": version.id,
                "previous_version_id": previous_version,
                "size_bytes": version.size_bytes,
                "content_hash": version.content_hash,
                "content_type": version.content_type,
                "coalesced": false,
            }),
        )),
    }
    out.push((
        EventType::AppDeployed,
        serde_json::json!({
            "deployment_id": d.id,
            "environment": "live",
            "version_id": version.id,
            "previous_deployment_id": previous.map(|(p, _)| p),
            "kind": r.kind.as_str(),
            "migrations_applied": r.migrations_applied,
            "approval_id": r.approval_id,
        }),
    ));
    if r.kind == ReleaseKind::Rollback
        && let Some((from, _)) = previous
    {
        let rb = r.rollback.unwrap_or(RollbackDetails {
            reason: RollbackReason::Manual,
            error_rate_before: None,
            error_rate_after: None,
            claim: None,
        });
        out.push((
            EventType::AppRolledBack,
            serde_json::json!({
                "from_deployment_id": from,
                "to_deployment_id": d.id,
                "reason": rb.reason.as_str(),
                "error_rate_before": rb.error_rate_before,
                "error_rate_after": rb.error_rate_after,
            }),
        ));
    }
    out
}

/// The data of `app.deployed` for a ready preview.
pub fn preview_deployed_data(id: Uuid) -> Value {
    serde_json::json!({
        "deployment_id": id,
        "environment": "preview",
        "version_id": null,
        "previous_deployment_id": null,
        "kind": "preview",
        "migrations_applied": 0,
        "approval_id": null,
    })
}

/// The data of `app.deployment_failed`.
pub fn deployment_failed_data(
    id: Uuid,
    environment: Environment,
    stage: &str,
    reason: &str,
) -> Value {
    serde_json::json!({
        "deployment_id": id,
        "environment": environment.as_str(),
        "stage": stage,
        "reason": reason,
    })
}

/// The data of `app.settings_changed`.
pub fn settings_changed_data(changed: &[&str], settings: &AppSettings) -> Value {
    serde_json::json!({
        "changed": changed,
        "access": settings.access.as_str(),
        "public_role": settings.public_role,
        "telemetry_mode": settings.telemetry_mode.as_str(),
    })
}

/// The shared slot of a sandbox deployment's one instance (card I6-15; table `sandbox_slots`
/// of migration 0023). One row per `(tenant, deployment, environment)` across all server
/// replicas: `instance` is the instance that serves; `pending` is an instance that a replica is
/// starting under a lease. At most one of the two is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxSlot {
    pub instance: Option<Uuid>,
    pub pending: Option<Uuid>,
    /// Whether the lease of `pending` still runs (the store's clock decides).
    pub lease_live: bool,
    /// The app's secret revision read before the spec of `instance` was made (card W-4).
    pub secrets_rev: Option<i64>,
    /// The instances and pending starts that claims of this slot replaced, newest last, at most
    /// [`SLOT_RETIRED_KEPT`] (Kimi re-check 3 of I6-15): the sweep stops such an instance when
    /// the driver still lists it live (a stalled start that went on after its takeover). An
    /// instance the slot never named (one of a release before I6-15) is never stopped by it.
    pub retired: Vec<Uuid>,
    /// The version of the slot's running time (card LIM-1): it changes with every admission
    /// and every mark, so [`AppStore::mark_sandbox_idle`] clears only the time it saw (a
    /// compare and set). `None`: the slot does not count by its time.
    pub activity: Option<i64>,
}

/// How many replaced IDs a sandbox slot keeps ([`SandboxSlot::retired`]).
pub const SLOT_RETIRED_KEPT: usize = 16;

/// A claim of a sandbox slot for a start (card I6-15, [`AppStore::claim_sandbox_slot`]).
#[derive(Clone, Copy, Debug)]
pub struct SlotClaim {
    /// The instance ID the start will use.
    pub pending: Uuid,
    /// The claim's own token: only its holder ends the start.
    pub token: Uuid,
    /// How long the start may take before another replica may take the slot over.
    pub lease: std::time::Duration,
    /// The slot's instance that the caller found stopped or gone: it may be replaced.
    pub replaces: Option<Uuid>,
    /// The slot's abandoned start (its lease ran out), whose instance the caller found gone or
    /// stopped (it stops what the driver made of it first): it may be replaced.
    pub abandoned: Option<Uuid>,
}

/// When an instance that ended may be replaced (card SANDBOX-2, RUNTIME-2;
/// [`AppStore::admit_sandbox_restart`]). Every time counts from the slot's last restart. The
/// numbers are provisional.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestartPolicy {
    /// After the first, second, third and every later crash in a row: how long after the last
    /// restart the next one may come. The first crash is replaced at once.
    pub crash: [std::time::Duration; 4],
    /// After an end that the platform caused (a lost node, a launch that failed): only so long
    /// that a start which always fails does not become a storm of pods.
    pub platform: std::time::Duration,
    /// A crash this long after the last restart counts as the first one again.
    pub quiet: std::time::Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        let s = std::time::Duration::from_secs;
        Self {
            crash: [s(10), s(30), s(120), s(300)],
            platform: s(5),
            quiet: s(600),
        }
    }
}

impl RestartPolicy {
    /// Whether a restart may come now: the crashes in a row to record with it, or `None` (not
    /// yet). `last`: the crashes in a row at the last restart and the time since; `None` when
    /// the slot had none. An end that the platform caused is no crash: it does not count, and
    /// it does not wait for the crashes before it.
    pub fn step(&self, last: Option<(u32, std::time::Duration)>, crash: bool) -> Option<u32> {
        let Some((crashes, since)) = last else {
            return Some(u32::from(crash));
        };
        let wait = match (crash, crashes) {
            (false, _) => self.platform,
            (true, 0) => std::time::Duration::ZERO,
            (true, n) => self.crash[(n as usize).min(self.crash.len()) - 1],
        };
        if since < wait {
            return None;
        }
        let before = if since >= self.quiet { 0 } else { crashes };
        Some(before.saturating_add(u32::from(crash)).min(1_000))
    }
}

/// The answer of [`AppStore::claim_sandbox_slot_within`] (card LIM-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotClaimed {
    /// Claimed and admitted: the slot names the claim's pending start, and counts as running.
    Claimed,
    /// Lost: the slot as it is (another instance or another start). Nothing changed.
    Lost(SandboxSlot),
    /// The claim would win, but the workspace runs `limit` already: nothing changed.
    Full { limit: u32 },
}

/// The answer of a workspace limit (card LIM-1, [`AppStore::admit_sandbox`] and
/// [`AppStore::claim_build_slot`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Admitted: the slot counts from now on.
    Admitted,
    /// The workspace runs `limit` already (its own limit, else the server's): nothing changed.
    Full { limit: u32 },
}

/// A committed change of raw retention, or None when an app is purged.
pub type RawRetentionHook = std::sync::Arc<dyn Fn(TenantId, NodeId, Option<u32>) + Send + Sync>;

/// The store of the apps area. See the module docs.
#[async_trait]
pub trait AppStore: Send + Sync {
    /// The memory backend applies retention reductions inside its settings lock.
    /// PostgreSQL uses the settings trigger in migration 0031.
    fn set_raw_retention_hook(&self, _hook: RawRetentionHook) {}

    /// The apps-domain settings of a tenant, if it has any yet.
    async fn tenant_settings(&self, tenant: TenantId) -> Result<Option<TenantAppSettings>>;

    /// The settings of several tenants with one query, each under its own tenant; a tenant without
    /// settings is not in the answer. The caller names only tenants that the principal may see: the
    /// tenants of a user (`listTenants`) or, for a platform admin, all.
    async fn settings_of_tenants(
        &self,
        tenants: &[TenantId],
    ) -> Result<HashMap<TenantId, TenantAppSettings>>;

    /// The settings of the tenant; when it has none, makes them with the first of `candidates`
    /// that no tenant has or had (each one valid by [`super::slugs`]), and records that slug as
    /// used. `conflict` when every candidate is taken.
    async fn ensure_tenant_settings(
        &self,
        tenant: TenantId,
        candidates: &[String],
    ) -> Result<TenantAppSettings>;

    /// Changes the platform admin's approvals of a tenant (makes the settings row if needed,
    /// with `candidates` as in [`AppStore::ensure_tenant_settings`]).
    async fn set_approval(
        &self,
        tenant: TenantId,
        candidates: &[String],
        change: ApprovalChange,
    ) -> Result<TenantAppSettings>;

    /// Wires the closing of the tenant's project publications when its public-apps approval is
    /// withdrawn (card V-1a, T-199; `crate::publication` module docs, "A revoked approval").
    /// [`AppStore::set_approval`] and [`AppStore::set_approval_audited`] close them whenever a
    /// change sets `public_apps` to off. The in-memory store calls `cleanup` after the change;
    /// the Postgres store closes them in the change's own transaction (it gets no `cleanup`)
    /// and uses `authz` only to
    /// apply the tuple deletions right after the commit (without it, the outbox worker applies
    /// them). The default does nothing.
    fn set_publication_cleanup(
        &self,
        _cleanup: Option<std::sync::Arc<dyn crate::publication::PublicationCleanup>>,
        _authz: std::sync::Arc<dyn crate::authz::Authz>,
    ) {
    }

    /// [`AppStore::set_approval`] together with its audit entry (the admin console, card
    /// ADMIN-1): `entry` goes to the tenant of `ctx` with the actor of `ctx`, and its `data` gets
    /// `before` and `after` (the approvals, [`with_approval_states`]). The Postgres store reads
    /// `before` from the locked row and writes the change and the entry in one transaction, so a
    /// failed audit write changes nothing and concurrent changes each record their own
    /// transition. The default (the memory store) checks the entry first, changes the approvals,
    /// records the entry with `audit`, and puts the approvals back when the record fails.
    async fn set_approval_audited(
        &self,
        candidates: &[String],
        change: ApprovalChange,
        ctx: &Context,
        entry: crate::audit::NewAuditEntry,
        audit: &dyn crate::audit::AuditLog,
    ) -> Result<TenantAppSettings> {
        let entry = entry.normalized()?;
        let before = self.tenant_settings(ctx.tenant).await?;
        let by = change.by.clone();
        let t = self.set_approval(ctx.tenant, candidates, change).await?;
        let entry = with_approval_states(entry, before.as_ref(), &t);
        if let Err(e) = audit.record(ctx, entry).await {
            let back = ApprovalChange {
                public_apps: Some(before.as_ref().is_some_and(|b| b.public_apps_approved)),
                custom_domains: Some(before.as_ref().is_some_and(|b| b.custom_domains_approved)),
                by,
            };
            self.set_approval(ctx.tenant, candidates, back).await?;
            return Err(e);
        }
        Ok(t)
    }

    /// What `slug` is in the tenant for the app node `node`.
    async fn slug_state(&self, tenant: TenantId, slug: &str, node: NodeId) -> Result<SlugState>;

    /// Whether an app host can serve, so it may get a certificate: a tenant has the tenant slug
    /// `tenant_slug` now, it has an app with the slug `app_slug` that is not in the trash (the
    /// in-memory store sees no trash), and
    /// - without `short_id` (the live host): the app has a live deployment;
    /// - with `short_id` (a preview host `<short id>--<app>`): a preview of *that* app has that
    ///   short ID, is `pending`, `running` or `ready` (a fresh preview gets its certificate
    ///   before its first request) and has not expired.
    ///
    /// Spans tenants: the edge asks it before it gets a certificate for an app host
    /// (`ruum_api::internal` tls-ask, card I-6), so a made-up name (any short ID in front of a
    /// known app, review of I-6 1) never costs a certificate. It reveals one bit and no ID.
    async fn app_host_known(
        &self,
        tenant_slug: &str,
        app_slug: &str,
        short_id: Option<&str>,
    ) -> Result<bool>;

    /// Inserts the row of a new app and records its slug as used, in one unit. `None` when the
    /// slug is taken (by another app, or used before by another app): nothing is written.
    async fn insert_app(&self, ctx: &Context, app: NewApp) -> Result<Option<AppRow>>;

    /// Inserts the row of a new app with a former address of the tenant (`createApp` with
    /// `reuse_retired_address`, card ADDR-1), in one unit: the retired row of `app.slug` moves
    /// to the new node, its recorded name is cleared and its "moved" page ends. `None` when an
    /// app row holds the slug (also the row of a deleted app whose purge has not finished) or
    /// the slug was never used in the tenant: nothing is written. `entry` (the audit entry of
    /// the reuse) is recorded in the same unit: in Postgres in the transaction of the change,
    /// in memory through `audit`, and the change is undone when that record fails (Kimi review
    /// of ADDR-1, finding 2).
    async fn insert_app_reusing(
        &self,
        ctx: &Context,
        app: NewApp,
        audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Option<AppRow>>;

    /// Records `name` as the name of the app `node` on its slug's retired row (so a later
    /// refusal can name the app). Does nothing when the row names another node.
    async fn note_app_name(
        &self,
        tenant: TenantId,
        slug: &str,
        node: NodeId,
        name: &str,
    ) -> Result<()>;

    /// The former address `slug` of the tenant; `None` when the tenant never used it or an app
    /// row holds it now.
    async fn retired_slug(&self, tenant: TenantId, slug: &str) -> Result<Option<RetiredSlug>>;

    /// The former addresses of the tenant, by slug (the cursor is the last slug of the page).
    async fn list_retired_slugs(
        &self,
        tenant: TenantId,
        page: PageRequest,
    ) -> Result<Page<RetiredSlug>>;

    /// Changes which former addresses of the tenant of `ctx` show a "moved" page linking to the
    /// app `target`: `change.add` starts a page at each (one that links to `target` already
    /// stays), `change.remove` ends this app's page at each (others are untouched). Atomic per
    /// address, so a stale or repeated request never ends a page it does not name (Kimi
    /// re-check 4 of ADDR-1). In one unit with the audit entry `entry` (as
    /// [`AppStore::insert_app_reusing`]), recording the user of `ctx` and the time; rows are
    /// locked in slug order. Every added slug must be a former address of the tenant (else
    /// `422 validation_failed`, hint `/add/<index>`) whose page links to no other app (else
    /// `409 conflict`, hint `moved_elsewhere`); an app shows at most [`MAX_MOVED_FROM`] pages
    /// (`422`, hint `/add`); nothing is written on an error. `not_found` when `target` has no
    /// app row in the tenant. The answer is the app's whole list after the change, by slug.
    async fn set_moved_from(
        &self,
        ctx: &Context,
        target: NodeId,
        change: &MovedChange,
        audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Vec<String>>;

    /// The row of an app node.
    async fn get_app(&self, tenant: TenantId, node: NodeId) -> Result<Option<AppRow>>;

    /// The number of app rows of the tenant (apps in the trash count; purged ones do not).
    async fn count_apps(&self, tenant: TenantId) -> Result<u32>;

    /// A page of the node IDs of every app of `tenant` (trashed apps included: their rows stay
    /// until the purge), in ID order after `after` (card G-4, backlog T-183: the erasure job
    /// marks every app of the tenant, not only apps where the person has raw-copy keys).
    async fn list_app_ids(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>>;

    /// A page of the live deployments with `jobs` (not empty) in their manifest, of every tenant, in
    /// (tenant, app) order after `after` (card R-5). A platform job (the scheduler), not a tenant
    /// call. An app in the trash may be in the page: the caller checks that the app serves.
    async fn live_job_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<LiveJobs>>;

    /// A page of the live deployments of server apps with `resources.min_instances` above 0, of every
    /// tenant, in (tenant, app) order after `after`: the apps of a tenant from the oldest one on (card
    /// LR-5a). For the keeper of the platform, not for a tenant's call. It says only what the manifests
    /// ask for: the caller checks the plan and [`super::run_gate::RunGate`], so an app in the trash can
    /// be in the page.
    async fn always_on_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<AlwaysOn>>;

    /// Turns the places of always-on apps on, or off with `None` (the default): the limit at a
    /// release and the kept place of [`super::limits::AlwaysOnPlaces`]. Only where a keeper runs (card
    /// LR-5b). `plans` says whether the plan of a workspace allows it, for a store that does not hold the
    /// tenants; the Postgres store reads the plan in the transaction of its count.
    fn set_always_on(&self, plans: Option<super::keeper::PlanAllows>);

    /// The always-on apps of a workspace now, without its lock: for a refusal before a release changes
    /// anything ([`Self::release_with_locks`] asks again under the lock). `None` while
    /// [`Self::set_always_on`] is off.
    async fn always_on_places(
        &self,
        tenant: TenantId,
    ) -> Result<Option<super::limits::AlwaysOnPlaces>>;

    /// What the store knows of the live deployment `deployment` of the always-on app `app`, for its
    /// status. `None` while [`Self::set_always_on`] is off.
    async fn always_on_standing(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        default_limit: u32,
    ) -> Result<Option<super::limits::AlwaysOnStanding>>;

    /// Stores new settings and writes `app.settings_changed` (with `data`) in the same unit,
    /// only when the stored settings are still `expected` (a compare-and-swap under a row lock).
    /// `Ok(None)` when they changed since the caller read them: nothing is written, and the
    /// caller reads the row again and runs the settings rules again on it. Without this, a
    /// write based on an old copy could put back a value that the rules refuse on the current
    /// row (an agent restoring `telemetry_mode: full`, or a member restoring `access: public`).
    /// `not_found` for an app of another tenant.
    async fn update_settings(
        &self,
        ctx: &Context,
        node: NodeId,
        expected: &AppSettings,
        settings: &AppSettings,
        data: Value,
    ) -> Result<Option<(AppRow, ChangeInfo)>>;

    /// Deletes the rows of a purged app (its deployments and the app row). Its slug stays used.
    async fn remove_app(&self, tenant: TenantId, node: NodeId) -> Result<()>;

    /// Inserts a deployment (a release also writes its version; see [`NewDeployment`]).
    async fn insert_deployment(&self, ctx: &Context, d: NewDeployment) -> Result<DeploymentRow>;

    /// [`AppStore::insert_deployment`] for a deployment made from file versions read a moment
    /// ago (card APP-HEAL, backlog T-286): `None`, and nothing is written, when content
    /// maintenance deleted one of them since (or deletes it now). From the insert on, the row
    /// holds them. The in-memory store keeps no versions, so it checks nothing.
    async fn insert_deployment_of_source(
        &self,
        ctx: &Context,
        d: NewDeployment,
    ) -> Result<Option<DeploymentRow>> {
        self.insert_deployment(ctx, d).await.map(Some)
    }

    /// Marks the chunks of an archive that the tenant already has, before the caller looks which
    /// of them it must store: the garbage collection then leaves them alone
    /// (`blobs::gc`, "Reuse"; backlog S-47). The in-memory store has no chunk records and only
    /// notes the call.
    async fn mark_chunks(&self, tenant: TenantId, chunks: &[crate::blobs::Hash]) -> Result<()>;

    /// One deployment of an app.
    async fn get_deployment(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: Uuid,
    ) -> Result<Option<DeploymentRow>>;

    /// The release replaced by a watchless release, from its app.deployed event.
    async fn previous_release(&self, dep: &DeploymentRow) -> Result<Option<Uuid>>;

    /// The deployments of an app, newest first.
    async fn list_deployments(
        &self,
        tenant: TenantId,
        node: NodeId,
        environment: Option<Environment>,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>>;

    /// The open previews of an app, newest first: preview deployments that are `pending`,
    /// `running` or `ready` and not expired at `now`. The filter is part of the query, so a
    /// page never fills with ended previews and an old open preview is never left out (card
    /// SEC-2, backlog P-158). With `ready_only`, only `ready` ones (the `previews` of the
    /// `App` answer). The cursor is the one of [`Self::list_deployments`].
    async fn list_open_previews(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        ready_only: bool,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>>;

    /// The `secrets` key of the manifest of each open preview of an app (card LIM-1, backlog
    /// T-129): the rows, the order and the cursor of [`Self::list_open_previews`] (not
    /// `ready_only`), but each row is only that key (`None`: the manifest has none), so a row
    /// costs little to read (`declared_by_app` of the secrets reads it).
    async fn open_preview_secrets(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        page: PageRequest,
    ) -> Result<Page<Option<Value>>>;

    /// Sets the state of a deployment. False when it does not exist in the tenant.
    async fn set_deployment_state(
        &self,
        tenant: TenantId,
        id: Uuid,
        state: DeploymentState,
    ) -> Result<bool>;

    /// Stores the stages of a deployment whose stages run (`pending` or `running`), and sets
    /// it `running`. False when it does not exist in the tenant or does not run any more.
    async fn update_stages(&self, tenant: TenantId, id: Uuid, stages: &Value) -> Result<bool>;

    /// Records the image of a running preview (its stage `image`, card I6-13): `digest` is
    /// `sha256:<64 hex>`. Only a deployment that runs (`pending` or `running`) and has no image
    /// yet takes it; false otherwise (also when it does not exist in the tenant).
    async fn set_image_digest(&self, tenant: TenantId, id: Uuid, digest: &str) -> Result<bool>;

    /// The shared instance slot of a sandbox deployment (card I6-15), if it has one.
    async fn sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<SandboxSlot>>;

    /// Claims the slot for a start (card I6-15). It wins when the slot is free: no instance or
    /// the one in `claim.replaces`, and no start or the abandoned one in `claim.abandoned`
    /// whose lease ran out. A win adds the replaced instance and pending start to `retired`. The winner's slot names `claim.pending` under `claim.token` until
    /// [`Self::end_sandbox_start`]. `Ok(None)`: claimed; `Ok(Some(slot))`: lost, with the slot
    /// as it is. The deployment must exist in the tenant.
    async fn claim_sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
    ) -> Result<Option<SandboxSlot>>;

    /// [`Self::claim_sandbox_slot`] under the workspace limit on running sandboxes (card LIM-1),
    /// in one transaction under the workspace's lock, so no other write can come between the
    /// admission and the claim (Kimi review of LIM-1, run 24, finding 1). A claim that loses
    /// needs no place: [`SlotClaimed::Lost`] with the slot as it is. A claim that would win is
    /// admitted as by [`Self::admit_sandbox`] first: at the limit nothing changes
    /// ([`SlotClaimed::Full`]); under it, the claim wins and the slot counts as running until
    /// `active_for` from now ([`SlotClaimed::Claimed`]). The deployment must exist in the
    /// tenant.
    async fn claim_sandbox_slot_within(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<SlotClaimed>;

    /// Ends the start of the claim `token`: `Some(instance)` serves from now on (with the
    /// secret revision of its spec); `None` frees the slot (nothing was made; it no longer
    /// counts against the workspace limit, card LIM-1). False when the claim is not the slot's
    /// any more (its lease ran out and another replica took over).
    async fn end_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        instance: Option<Uuid>,
        secrets_rev: Option<i64>,
    ) -> Result<bool>;

    /// Renews the lease of the claim `token` until `lease` from now (card W-3f1: a start that
    /// holds the slot until the app is healthy). False when the claim is not the slot's any more
    /// or its lease ran out: a lease that ran out never comes back, as another replica may act on it
    /// already.
    async fn renew_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Ends the lease of the claim `token` now, and keeps its pending instance: the outcome of
    /// the start is not known (a timeout, a cancel), so the next replica stops whatever the
    /// driver made of it before it takes the slot over.
    async fn abandon_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
    ) -> Result<()>;

    /// Sets the slot's instance (a registration of an instance that was started elsewhere).
    async fn put_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        secrets_rev: Option<i64>,
    ) -> Result<()>;

    /// Clears the slot's instance when it is `instance` (it was stopped; it no longer counts
    /// against the workspace limit, card LIM-1). False otherwise.
    async fn clear_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
    ) -> Result<bool>;

    /// The next `limit` slots of all tenants, in the order of their keys after `after` (`None`:
    /// from the first), that name an instance and whose deployment no longer serves: not the live
    /// one of its app, and no preview that is ready or still runs its stages before its expiry
    /// (card LR-4), or whose app is in the trash (card TRASHSTOP). For the sweep of the platform,
    /// not for a tenant's call.
    async fn retired_sandbox_slots(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<RetiredSandboxSlot>>;

    /// The trash and the state of an app, in one read: for [`super::run_gate::RunGate`] only, which
    /// says whether the app may run. An app that does not exist counts as trashed.
    async fn standing(&self, tenant: TenantId, app: NodeId) -> Result<AppStanding>;

    /// The deployments of `app` that may have an instance: every one whose slot names an instance or
    /// a start, the live one and every open preview (card TRASHSTOP), and every start before a release
    /// that has a record and no deployment yet, expired or not. Not one that runs no sandbox.
    async fn app_sandboxes(&self, tenant: TenantId, app: NodeId) -> Result<Vec<AppSandbox>>;

    /// Gives a store that does not hold the tree its nodes and typed nodes, for
    /// [`Self::standing`]. The Postgres store reads the tables.
    fn set_tree(
        &self,
        _nodes: std::sync::Arc<dyn crate::nodes::NodeStore>,
        _typed: std::sync::Arc<dyn crate::providers::store::TypedNodeStore>,
    ) {
    }

    /// Whether the slot's instance `ended`, which ended by itself, may be replaced now (card
    /// SANDBOX-2, RUNTIME-2; `crash`: the app caused the end). True records the restart by
    /// `policy`, once per instance: asked again for the same instance (another request, another
    /// replica, a start that was refused) it stays true and counts nothing. False: not yet. A
    /// slot that does not name `ended` any more answers true: the claim decides. The store's
    /// clock decides.
    async fn admit_sandbox_restart(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        ended: Uuid,
        crash: bool,
        policy: RestartPolicy,
    ) -> Result<bool>;

    /// The last instance of the slot that was replaced after a crash of the app, and when (the
    /// automatic rollback looks at it: the slot names the new instance at once).
    async fn last_sandbox_crash(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<(Uuid, OffsetDateTime)>>;

    /// The workspace limit on running sandboxes (card LIM-1): under the workspace's lock, counts
    /// the other slots of the tenant that run (their `active_until` is in the future, or a start
    /// holds a live lease). Under the limit (the tenant's own, else `default_limit`), this slot
    /// counts as running until `active_for` from now (the row is made when it has none) and the
    /// answer is [`Admission::Admitted`]; at the limit nothing changes. The store's clock
    /// decides. The deployment must exist in the tenant. A kept always-on app counts as one place, also
    /// while it is down ([`super::limits`]).
    async fn admit_sandbox(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Admission>;

    /// Moves the slot's `active_until` to `active_for` from now (never earlier): its instance
    /// `instance` is in use. A slot whose time ran out takes a place again only under the
    /// workspace limit, as in [`Self::admit_sandbox`]: another deployment may have its place, and
    /// `Full` changes nothing. A slot whose time still runs keeps its place, also over a lowered
    /// limit. `None`, and nothing changes, when the slot does not name that instance (any more): a
    /// place is never held for one that was cleared or replaced since the caller looked (card
    /// LR-2).
    async fn mark_sandbox_active(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Option<Admission>>;

    /// The slot's instance `instance` scaled to zero, stopped or ended: it no longer counts as
    /// running. Only when the slot still names that instance and its running time is still the
    /// version `seen` ([`SandboxSlot::activity`], read before the caller asked the runtime): an
    /// admission or a mark that came after (a wake by another replica) is kept.
    async fn mark_sandbox_idle(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        seen: i64,
    ) -> Result<()>;

    /// The workspace limit on builds (card LIM-1): under the workspace's lock, counts the build
    /// slots of the tenant whose lease runs, other than the deployment's own. Under the limit
    /// (the tenant's own, else `default_limit`), the deployment holds a slot under `token` until
    /// `lease` from now and the answer is [`Admission::Admitted`]; at the limit nothing changes.
    /// A deployment that holds a slot under another token takes it over only when its lease ran
    /// out. The deployment must exist in the tenant.
    async fn claim_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
        default_limit: u32,
    ) -> Result<Admission>;

    /// Moves the lease of the build slot of `token` to `lease` from now. False when the slot is
    /// not the token's any more (it was released, or its lease ran out and another claim took
    /// it).
    async fn renew_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Frees the build slot of `token`. Nothing when the slot is not the token's.
    async fn release_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
    ) -> Result<()>;

    /// A preview whose stages passed: state `ready` with its stages and check result, and
    /// `app.deployed` (kind `preview`), in one unit. With a `draft` label, the older ready
    /// previews of the app with that label become `superseded`; when a newer preview with that
    /// label is ready already, this one becomes `superseded` instead. Returns the final state.
    /// `not_found` when the deployment is not a running preview of the tenant.
    async fn finish_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
    ) -> Result<DeploymentState>;

    /// A deployment whose stage `stage` failed: state `failed`, its stages and check result, and
    /// `app.deployment_failed` (reason a snake_case code), in one unit. `not_found` when the
    /// deployment does not run any more: a late run never changes a deployment that ended.
    async fn fail_deployment(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
        stage: &str,
        reason: &str,
    ) -> Result<()>;

    /// Writes a release in one unit: inserts `d` (environment and state `live`), its version
    /// ([`release_version`]), makes it the app's live deployment, supersedes the old live one,
    /// fixes the slug and writes [`release_entries`]. `409 conflict` (nothing written) when the
    /// live deployment is not `r.expected_live` any more.
    async fn release(&self, ctx: &Context, d: NewDeployment, r: Release) -> Result<Released> {
        self.release_of_run(ctx, d, r, None).await
    }

    /// [`Self::release`] while `fence` holds, else [`release_run_lost`] and nothing written.
    async fn release_of_run(
        &self,
        ctx: &Context,
        d: NewDeployment,
        r: Release,
        fence: Option<RunFence>,
    ) -> Result<Released> {
        self.release_with_locks(ctx, d, r, fence, Default::default())
            .await
    }

    /// The release transaction also owns the rollback's migration locks. A release whose manifest asks
    /// to be always on is counted under the lock of the workspace
    /// ([`super::limits::AlwaysOnPlaces::admit_release`], card LR-5b). While [`Self::set_always_on`] is off,
    /// nothing is refused, but an app still waits behind the one that has the place. When it waits too long
    /// for a lock: `409 conflict`, reason `space_busy`, with `Retry-After`, and nothing is written.
    async fn release_with_locks(
        &self,
        ctx: &Context,
        d: NewDeployment,
        r: Release,
        fence: Option<RunFence>,
        locks: crate::databases::migrations::RollbackLocks,
    ) -> Result<Released>;

    /// Takes the live-switch lock of `app` across processes and holds it until the guard
    /// drops (Kimi W-2s run 10b, 1): the service runs the live-release hooks, the release and
    /// the repair after a failed release under it. Waits at most `wait`, then `409 conflict`.
    /// The in-memory store lives in one process, where the service's own lock is enough, so
    /// its guard holds nothing.
    async fn lock_live_switch(
        &self,
        tenant: TenantId,
        app: NodeId,
        wait: std::time::Duration,
    ) -> Result<LiveSwitchLock>;

    /// Inserts the approval request of an agent's publish (status `pending`).
    async fn insert_approval(&self, ctx: &Context, a: NewApproval) -> Result<ApprovalRow>;

    /// The publish request of the agent in `ctx` (card W-3b, provisional W3B-D4): a pending
    /// request of the same agent (and `on_behalf_of`) for the same deployment that has not
    /// expired at `at` and has the same bound hashes, bindings and `changes` is returned with
    /// `false` and nothing is written; else, when the app has fewer than `max_pending` pending
    /// requests at `at`, a new one is inserted (`true`); else `409 conflict`. Requests of one
    /// app are serialized, so two at once make one row. A release that a sweep gave up is refused
    /// first, also when an equal request is there (`409`, reason `version_reclaimed`).
    async fn request_app_approval(
        &self,
        ctx: &Context,
        a: NewApproval,
        max_pending: usize,
        at: OffsetDateTime,
    ) -> Result<(ApprovalRow, bool)>;

    /// One approval of `app` in the tenant.
    async fn get_approval(
        &self,
        tenant: TenantId,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<ApprovalRow>>;

    /// The approvals of `app`, newest first (by ID, a UUIDv7; the cursor is the ID of the last
    /// item), with the status of each at `at`.
    async fn list_approvals(
        &self,
        tenant: TenantId,
        app: NodeId,
        q: ApprovalQuery,
        page: PageRequest,
        at: OffsetDateTime,
    ) -> Result<Page<ApprovalRow>>;

    /// Decides a request that is pending at `at`, as the user of `ctx`, in ONE unit: the
    /// status, `decided_by`, `decided_at`, `comment`, for approve the telemetry fields, the
    /// classes and the use window (`expires_at` 15 minutes after the decision), and the entry
    /// `app.approval_decided` with `d.event`. `404` when the approval is not of that app of the
    /// tenant; `409 conflict` when it is not pending at `at` (also when another decision came
    /// first).
    async fn decide_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        d: ApprovalDecision,
        at: OffsetDateTime,
    ) -> Result<crate::journal::Written<ApprovalRow>>;

    /// Uses an approval once for a publish (card W-3b): marks it `used` with `used_at` = `at`
    /// only when it is of `app` and `deployment` in the tenant, `approved`, not used, its
    /// `expires_at` is after `at`, and it was requested by exactly the actor pair of `ctx` (the
    /// agent and its user). `None` (nothing written) otherwise. Takes of one approval are
    /// serialized: of two at once exactly one gets the row.
    async fn take_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        deployment: Uuid,
        at: OffsetDateTime,
    ) -> Result<Option<ApprovalRow>>;

    /// The release versions of an app node (encoding `app_release_v1`), newest first. No
    /// permission check.
    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>>;

    /// A release version of an app node and the deployment it was written for.
    async fn release_of(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<(Version, Uuid)>>;

    /// Ends the ready previews of every tenant whose `expires_at` is before `now` (state
    /// `expired`), at most `limit`, and returns them. A platform job (the sweeper), not a
    /// tenant call.
    async fn expire_previews(&self, now: OffsetDateTime, limit: u32)
    -> Result<Vec<ExpiredPreview>>;

    /// The server that runs the stages of a preview says that it still does: its lease runs
    /// for `lease` from now (card PUBLISH-2). False when the preview does not run any more.
    async fn renew_preview_run(
        &self,
        tenant: TenantId,
        id: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// The previews of every tenant whose stages have no runner any more, at most `limit`: they
    /// are `pending` or `running`, and their lease ran out or they are past their `expires_at`.
    /// A preview without a lease (a server of the release before leases made it) counts only
    /// with `unleased`, when it is older than that. A platform job (the sweeper), not a tenant
    /// call.
    async fn stale_previews(
        &self,
        unleased: Option<std::time::Duration>,
        limit: u32,
    ) -> Result<Vec<StalePreview>>;

    /// [`Self::fail_deployment`] of a preview that is still stale ([`Self::stale_previews`] with
    /// the same `unleased`), checked in the write itself. False, and nothing written, when it
    /// is not: its runner renewed the lease, or it ended.
    async fn interrupt_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        stage: &str,
        unleased: Option<std::time::Duration>,
    ) -> Result<bool>;

    /// How many `pending` or `running` previews of every tenant have no lease and are older than
    /// `unleased` ([`Self::stale_previews`]). A platform job (the sweeper), not a tenant call.
    async fn count_unleased_previews(&self, unleased: std::time::Duration) -> Result<u64>;

    /// Records that a release (the actor of `ctx`) begins to change the live side of its app
    /// (card PUBLISH-2). The caller holds the live switch. The older records of the app stay, but
    /// each gets another owner: a release that lost its switch and still runs writes nothing over
    /// this one.
    async fn begin_release_run(&self, ctx: &Context, run: NewReleaseRun) -> Result<()>;

    /// Asks the sweep to put the live side of an app right, for a release that lost its record: a
    /// record that nobody owns yet. When `run.deployment_id` has a record, that one stays as it is
    /// and only gets a new owner: a sweep that repairs now cannot end it, and one more follows.
    async fn request_release_repair(&self, ctx: &Context, run: NewReleaseRun) -> Result<()>;

    /// Takes the record of `deployment` over: from now on only the fence of the returned record
    /// holds, so the release that made it, if it still runs, writes nothing more. The caller holds
    /// the live switch. `None` when the record ended.
    async fn take_release_run(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<ReleaseRun>>;

    /// Holds the record of `run` until the guard drops, for a step that must not go on after
    /// another server took the record over (the restore of a live database): taking it,
    /// ending it and beginning a newer release wait, and fail after [`RUN_HELD_WAIT`]. `None`
    /// when the fence does not hold. The in-memory store lives in one process, where nothing takes a
    /// record from a release that runs; it only checks the fence.
    async fn hold_release_run(
        &self,
        tenant: TenantId,
        run: RunFence,
    ) -> Result<Option<LiveSwitchLock>>;

    /// Gives every record of `app` from before the trash `trash_seq` another owner, and waits for one
    /// that is held ([`Self::hold_release_run`]): after this no such release writes or restores
    /// anything. The records stay for the sweeper. For the trash hook, under the live switch.
    async fn disown_release_runs(
        &self,
        tenant: TenantId,
        app: NodeId,
        trash_seq: i64,
    ) -> Result<()>;

    /// Ends the record of `run`, if that owner still has it; with `None` every record of `app`. True
    /// when it ended one.
    async fn end_release_run(
        &self,
        tenant: TenantId,
        app: NodeId,
        run: Option<RunFence>,
    ) -> Result<bool>;

    /// The record of `deployment`, if it is still there.
    async fn release_run(&self, tenant: TenantId, deployment: Uuid) -> Result<Option<ReleaseRun>>;

    /// The records of every tenant, at most `limit`: releases that run now and the ones a stopped
    /// server left. The one that was made or taken over the longest ago comes first, so records
    /// that cannot be repaired never keep the others out. A platform job (the sweeper), not a tenant call.
    async fn release_runs(&self, limit: u32) -> Result<Vec<ReleaseRun>>;

    /// Every deployment of the tenant, with whether its static site is still reachable (see
    /// [`StaticDeployment::reachable`]). For the garbage collection of static sites (backlog
    /// W2S-1). No permission check.
    async fn static_deployments(&self, tenant: TenantId) -> Result<Vec<StaticDeployment>>;

    /// Every deployment of the tenant (or of `app` only when `app` is `Some`, backlog T-303)
    /// that has an image, or that may still push one (it runs, or its image was never
    /// recorded), for the sweep of app images (card REG-CAP and IMAGE-LIFE; see
    /// [`ImageDeployment`]). Rows whose image the sweep deleted already and that are not kept
    /// are left out. No permission check.
    async fn image_deployments(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        clock: ImageClock,
    ) -> Result<Vec<ImageDeployment>>;

    /// Records that the images of these deployments of the tenant are gone from the registry
    /// (the sweep deleted them or found them gone), so later sweeps skip them. Rows of other
    /// tenants are never touched. No permission check.
    async fn mark_images_swept(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()>;

    /// `unkept`: records now (the store's clock) as the time a sweep first saw these
    /// deployments not kept, where none is recorded; otherwise clears it (they are kept again).
    /// Rows of other tenants are never touched. No permission check.
    async fn mark_images_unkept(&self, tenant: TenantId, ids: &[Uuid], unkept: bool) -> Result<()>;

    /// Marks old live releases of `tenant` as reclaimed (`artifacts_reclaimed_at = now()`)
    /// BEFORE their image or static site files are deleted (card IMAGE-LIFE, decision 0011-2).
    /// Marks whole versions: every release with the content of one of `ids`, or none of them. Never
    /// marks a version that is `live`, rows of another tenant, or a version whose
    /// content an open approval request names (also one made since the caller read the rows: a
    /// request and this mark take turns on the row, and [`AppStore::request_app_approval`]
    /// refuses a marked release). Returns the newly marked rows, also those that `ids` does not name;
    /// the caller deletes nothing of the others. No permission check.
    async fn mark_versions_reclaimed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<Vec<Uuid>>;

    /// Records that a sweep's manifest delete failed for these deployments of `tenant`
    /// (`image_delete_failed_at = now()`, backlog T-311), so later sweeps try never-failed
    /// candidates first. Rows of other tenants are never touched. No permission check.
    async fn mark_images_delete_failed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()>;

    /// Claims the platform-wide lease for periodic sweep `kind` for `lease` (backlog T-303:
    /// two server replicas never run the same sweep twice). Returns `true` iff `holder` won
    /// the lease (no unexpired claim and cooldown passed).
    async fn claim_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Extends a held sweep lease for `lease` while the sweep runs. Returns `false` if the
    /// lease expired or another replica holds it.
    async fn renew_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Ends a held sweep lease and sets the cooldown (`next_run_at = now + cooldown`) so no
    /// other replica immediately runs the same sweep again.
    async fn finish_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        cooldown: std::time::Duration,
    ) -> Result<()>;

    /// When `app` of `tenant`, which had a server runtime once, was purged (`app_image_purge_tombstones`, backlog T-301), or
    /// `None` when no purge tombstone exists.
    async fn purge_tombstone(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<OffsetDateTime>>;

    /// The apps of `tenant` that have a purge tombstone: their repositories may still hold images
    /// (a build that pushed after the purge), which count for the tenant's quota.
    async fn purged_apps(&self, tenant: TenantId) -> Result<Vec<NodeId>>;

    /// At most `limit` purge tombstones of every tenant that are older than `age`, the oldest
    /// first (the platform's own clean-up; the store's clock).
    async fn old_purge_tombstones(
        &self,
        age: std::time::Duration,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId)>>;

    /// Deletes the purge tombstone of `app` of `tenant`: no build can push any more, and its
    /// repository holds no image.
    async fn clear_purge_tombstone(&self, tenant: TenantId, app: NodeId) -> Result<()>;

    /// The IDs of the deployments of `app` (only that app's), in ID order, after `after`
    /// (`None`: from the first), at most `limit`. A keyset page for the purge of the app's
    /// static sites (backlog W2S-4): its cost does not grow with the deployments of the tenant
    /// or with the pages before it. No permission check.
    async fn app_deployment_ids_after(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>>;

    /// The cursor of the purge of `app`'s static sites: the last deployment ID (in ID order)
    /// whose index is deleted, or `None` before the first page (backlog W2S-4).
    async fn static_purge_cursor(&self, tenant: TenantId, app: NodeId) -> Result<Option<Uuid>>;

    /// Stores the cursor of the purge of `app`'s static sites (committed when it returns).
    /// [`AppStore::remove_app`] removes it with the app's rows.
    async fn set_static_purge_cursor(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Uuid,
    ) -> Result<()>;

    /// The storage the tenant uses for its files, and its member count (backlog W2S-1: the
    /// quota of static sites). The in-memory store sees no files: it answers what
    /// `set_storage_usage` (tests) stored, else nothing used.
    async fn storage_usage(&self, tenant: TenantId) -> Result<StorageUsage>;

    /// Takes the site lock of the tenant across processes and holds it until the guard drops:
    /// shared (`exclusive` false) while a deployment writes a site or copies an index, exclusive
    /// while the garbage collection of the tenant's static objects runs (backlog W2S-1). Waits
    /// at most `wait`, then `409 conflict`. The in-memory store lives in one process, where the
    /// service's own lock is enough, so its guard holds nothing.
    async fn lock_static_sites(
        &self,
        tenant: TenantId,
        exclusive: bool,
        wait: std::time::Duration,
    ) -> Result<LiveSwitchLock>;

    // ------------------------------------------------------------------ bindings (B-1)

    /// Inserts binding rows (the caller is `granted_by`), an `app.binding_granted` entry for
    /// each, and their tuples ([`super::bindings::binding_tuple`] and the principal tuples of
    /// [`super::bindings::principal_tuples`]) in one unit: the Postgres store writes the tuples
    /// through the outbox of the same transaction, so a row and its tuple never stay apart; the
    /// in-memory store writes the engine after the rows and takes the rows back when the engine
    /// refuses. `not_found` when a deployment or a target is not of the tenant.
    async fn grant_bindings(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        rows: Vec<NewBinding>,
    ) -> Result<Vec<BindingRow>> {
        self.grant_bindings_of_run(ctx, authz, rows, None).await
    }

    /// [`Self::grant_bindings`] while `fence` holds, else [`release_run_lost`].
    async fn grant_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        rows: Vec<NewBinding>,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>>;

    /// Ends the rows of `ids` that are still active: `revoked_at`, `revoke_reason`, an
    /// `app.binding_revoked` entry each (the caller is the actor) and the delete of each tuple
    /// that no other active row of the same principal still implies. The row is marked before
    /// its tuple goes (Postgres: one transaction and its outbox). Returns the rows it ended.
    async fn revoke_bindings(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        ids: &[Uuid],
        reason: RevokeReason,
    ) -> Result<Vec<BindingRow>> {
        self.revoke_bindings_of_run(ctx, authz, ids, reason, None)
            .await
    }

    /// [`Self::revoke_bindings`] while `fence` holds, else [`release_run_lost`].
    async fn revoke_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        ids: &[Uuid],
        reason: RevokeReason,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>>;

    /// The binding rows of the tenant that match `q`, oldest first, at most `q.limit`.
    async fn list_bindings(&self, tenant: TenantId, q: &BindingQuery) -> Result<Vec<BindingRow>>;

    /// The active `database_branch` rows of the app's binding `name` whose preview has the
    /// draft label `draft`, oldest first, at most `limit` (card B-1d: a preview of the same
    /// draft reuses the masked branch of the one it supersedes).
    async fn draft_branch_bindings(
        &self,
        tenant: TenantId,
        app: NodeId,
        name: &str,
        draft: &str,
        limit: u32,
    ) -> Result<Vec<BindingRow>>;

    /// The active rows of the tenant's previews that ended (their deployment is not
    /// `pending`, `running` or `ready`), of one app or of all, at most `limit`.
    async fn ended_preview_bindings(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<BindingRow>>;

    /// The distinct targets of the tenant's active binding rows, after `after`, at most
    /// `limit`, in ID order (the main repair pass of [`super::bindings`]). A target whose rows
    /// are all revoked is not listed here, so the main pass does not grow with the revoked
    /// history (Kimi run 13 B-1, finding 3); the slow pass finds those in pages of rows.
    async fn binding_targets(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>>;

    /// The tenants with binding rows (active or not), after `after`, at most `limit`, in ID
    /// order. A platform job (the repair pass), not a tenant call. Postgres walks the tenants
    /// and asks for one row each, so the cost does not grow with the binding history.
    async fn binding_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>>;

    /// Deletes the oldest `limit` binding rows of a purged app (active or not) and the tuples
    /// of the active ones and of their principals, in one unit (Postgres: one transaction and
    /// its outbox). Returns how many rows went; the purge hook calls it again until it returns
    /// less than `limit`, so one transaction stays bounded however long the app's history is
    /// (Kimi run 13 B-1, finding 4), and a retry goes on after the last committed batch.
    async fn delete_app_bindings(
        &self,
        tenant: TenantId,
        authz: &dyn crate::authz::Authz,
        app: NodeId,
        limit: u32,
    ) -> Result<usize>;

    // --------------------------------------------------------- automatic rollback (W-3c)

    /// Stores cumulative per-slot counts from `ruum-gateway` (`app_gateway_metrics`). A row of
    /// the same deployment, gateway and slot keeps the larger value of each field, so the same
    /// report stored twice changes nothing. Only the app's **current** live deployment of
    /// `tenant` is accepted; slots of other tenants, apps or deployments and invalid counts
    /// ([`GatewayMetricSlot::is_valid`]) are skipped.
    ///
    /// A slot that starts before the end of its deployment's rollback watch is **frozen** at
    /// that end: a report received at `received_at` (the core's clock) at or after
    /// `watch_until` is skipped for it. Its cumulative counts could hold requests after the
    /// window, and a request after the window must never count (Kimi round 2, finding 3).
    /// Every request of a report received before `watch_until` was made before it. Returns how
    /// many slots were stored.
    async fn record_gateway_metrics(
        &self,
        tenant: TenantId,
        slots: &[GatewayMetricSlot],
        received_at: OffsetDateTime,
    ) -> Result<usize>;

    /// The counts of `deployment` of `(tenant, app)` over slots that start in `[from, to)`:
    /// requests summed, visitors as the largest count of one slot ([`GatewayMetricTotals`]).
    async fn gateway_metric_totals(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<GatewayMetricTotals>;

    /// Deletes rows of `app_gateway_metrics` whose slot starts before `before` across tenants
    /// (platform job).
    async fn prune_gateway_metrics(&self, before: OffsetDateTime) -> Result<usize>;

    /// Active (`watching`) rollback watches across tenants that are due at `now`
    /// (`next_attempt_at` empty or passed, and no tick's claim runs past `now`), the ones
    /// checked longest ago first (never checked first, then by `checked_at`, then by
    /// `published_at`): at most `per_tenant` of one tenant and at most `limit` in all (platform
    /// job). The limit per tenant applies before the overall one, so one tenant's many watches
    /// never keep another tenant's out.
    async fn list_active_rollback_watches(
        &self,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>>;

    /// The watches [`AppStore::list_active_rollback_watches`] would answer, claimed for one tick
    /// until `until` (`claimed_until`) with a new `claim_token` in the same statement: a tick
    /// of another server replica does not get them while the claim holds (platform job). The
    /// whole due rule is checked again on each row the statement locks, so a watch that another
    /// tick claimed or deferred meanwhile is not returned (Kimi round 4, finding 3).
    async fn claim_rollback_watches(
        &self,
        now: OffsetDateTime,
        until: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>>;

    /// Resolved watches that should have an issue (`rolled_back`, `migration_blocked`,
    /// `rollback_blocked`) but have none, resolved in `[after, before)`, whose next try is due
    /// at `now` (`issue_retry_at`): at most `per_tenant` of one tenant and `limit` in all
    /// (platform job). The rows are taken tenant by tenant: first every tenant's first row, then
    /// every tenant's second, and so on; within that the fewest tries first, then the earliest.
    /// So however many tenants hold rows that never get an issue, a tenant with a due row is
    /// never kept out by them for long: each pick adds a try (Kimi round 4, finding 2). Each returned watch is claimed in the same statement: one
    /// more `issue_attempts`, and `issue_retry_at` one minute later, doubled per try, at most 15
    /// minutes (Kimi round 2, finding 6; round 3, finding 2).
    async fn claim_rollback_issue_retries(
        &self,
        after: OffsetDateTime,
        before: OffsetDateTime,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>>;

    /// Stores the issue plan of an active (`watching`) watch, before it is resolved.
    ///
    /// `claim` is the `claim_token` of the watch the caller evaluated (`None` for a watch that
    /// no tick claimed): the watcher's writes change the watch only while its token is still
    /// the stored one, so a tick whose claim ran out and that another tick took over changes
    /// nothing (Kimi round 4, finding 4). The same holds for [`Self::defer_rollback_watch`],
    /// [`Self::touch_rollback_watch`], [`Self::update_rollback_watch_signals`] and
    /// [`Self::resolve_rollback_watch`].
    async fn set_rollback_watch_plan(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        plan: &serde_json::Value,
    ) -> Result<()>;

    /// Records a failed evaluation or rollback try of an active watch: one more `attempts`
    /// (added in the store, so a try of another replica is never overwritten), and the time
    /// before which the watcher leaves it alone (it only moves later). Ends the tick's claim
    /// (only while `claim` holds).
    async fn defer_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        next_attempt_at: OffsetDateTime,
    ) -> Result<()>;

    /// Records that an active watch was evaluated at `at` and still watches (`checked_at`).
    /// Ends the tick's claim (only while `claim` holds).
    async fn touch_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        at: OffsetDateTime,
    ) -> Result<()>;

    /// Hands the claim of an active watch from token `from` to token `to` until `until`, and
    /// answers whether it did: only while the watch still watches and holds a non-null `from`. The
    /// automatic release takes the claim this way before it changes anything (Kimi round 7,
    /// finding 2), so neither the deciding tick's own later writes nor another tick can end
    /// the claim while the release runs; a failed release hands it back.
    async fn hand_over_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        from: Option<Uuid>,
        to: Option<Uuid>,
        until: OffsetDateTime,
    ) -> Result<bool>;

    /// Counts one start of the start check (card W-3f1), before it begins: one more
    /// `check_starts`, and `check_at`. Only while the watch still watches and holds the non-null
    /// `claim`; answers whether it did.
    async fn count_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool>;

    /// Records the result of the start check and ends the claim (also `checked_at`): `failed` adds
    /// one to `check_failures`, `ok` sets it to zero, `unknown` leaves it. Only while the watch
    /// still watches and holds the non-null `claim`; answers whether it did.
    async fn end_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        result: StartCheckResult,
        at: OffsetDateTime,
    ) -> Result<bool>;

    /// One rollback watch of `deployment` in `tenant`.
    async fn get_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<RollbackWatch>>;

    /// Updates crash and unhealthy-check observations on an active (`watching`) rollback watch
    /// (only while `claim` holds).
    #[allow(clippy::too_many_arguments)]
    async fn update_rollback_watch_signals(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        crash_count: i32,
        unhealthy_count: i32,
        last_crashed_instance: Option<Uuid>,
    ) -> Result<()>;

    /// Transitions an active (`watching`) rollback watch to a terminal state. Returns `true`
    /// iff the row was still `watching`, `claim` still held, and the row was updated.
    #[allow(clippy::too_many_arguments)]
    async fn resolve_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        state: RollbackWatchState,
        now: OffsetDateTime,
        reason: Option<&str>,
        issue_node_id: Option<NodeId>,
        rolled_back_to_id: Option<Uuid>,
    ) -> Result<bool>;

    /// Records the issue node opened for a resolved rollback watch (`app_rollback_watches.issue_node_id`).
    async fn set_rollback_watch_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()>;

    /// Marks an active watch with a suggestion to go back (card W-3s) and writes
    /// `app.rollback_suggested` in the same transaction; the actor is the app. Answers whether it
    /// did: only while the watch still watches, `claim` holds, it has no suggestion yet and the
    /// automatic rollback of the app is on (read under the lock that a settings change takes). The
    /// state and the claim stay as they are.
    async fn suggest_rollback(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        now: OffsetDateTime,
        suggestion: RollbackSuggestion<'_>,
    ) -> Result<bool>;

    /// Records the issue of a watch's suggestion (`suggestion_issue_id`).
    async fn set_rollback_suggestion_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()>;

    /// The watch of the newest watched publish of `app` (`App.release_watch`).
    async fn latest_rollback_watch(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<RollbackWatch>>;

    /// Records the start before a release (card RT-SEC, backlog T-307;
    /// `app_release_starts`): the release of app `app` starts the image as the live
    /// environment of `deployment`, which has no row yet, until at most `until`. The sweep ends the
    /// records that expired, once their instance is gone; those that expired longer than
    /// [`RELEASE_START_KEPT`] ago go here. `not_found` when the app is not in the tenant.
    async fn open_release_start(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        until: OffsetDateTime,
    ) -> Result<()>;

    /// Whether the start before a release of `deployment` of app `app` is recorded and has not
    /// expired at `now` ([`Self::open_release_start`]).
    async fn release_start_open(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool>;

    /// Ends the record of the start before a release of `deployment`: the start passed, or nothing of
    /// it runs any more. Nothing when there is none.
    async fn end_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()>;

    /// The start before a release of `deployment` did not pass: its record counts no longer
    /// ([`Self::release_start_open`]) and stays for the sweep, which looks for what still runs of it.
    async fn expire_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()>;

    /// The next `limit` starts before a release, of all tenants in the order of their keys after
    /// `after`, whose instance must not run on: the record expired at `now` (the server process that
    /// started it is gone), or the app is in the trash. Not one whose deployment was written: it is a
    /// release like any other. For the sweep of the platform, not for a tenant's call.
    async fn stray_release_starts(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<StrayReleaseStart>>;

    /// Until when a start before a release without a record still counts by the age of its ID
    /// (card RT-SEC, backlog T-307; expand, then contract, design 12.7): a core of the previous
    /// release makes such starts without a record during the rolling deploy that brings
    /// `app_release_starts`. [`RELEASE_START_COMPAT`] after its migration was installed; `None`
    /// when the store has no migration record (the memory store: never).
    async fn release_start_compat_until(&self) -> Result<Option<OffsetDateTime>>;

    /// Begins a rebuild of the lost image of a release (card APP-HEAL), in one unit under the
    /// tenant's lock of rebuilds (Postgres: one transaction with an advisory lock): the
    /// deployment `deployment` of `app` must be a release of the release history (it has an app
    /// version) that names `old_digest`, and `app` must not be in the trash (Postgres only: the
    /// in-memory store keeps no nodes), else [`HealBegin::Changed`]. Its last rebuild decides
    /// next: a `running` one under a live claim is [`HealBegin::Running`]; one whose claim ran
    /// out ends `failed` (`abandoned`) here; a `source_gone` one is [`HealBegin::SourceGone`];
    /// a `failed` one that ended less than `bound.retry_after` ago is [`HealBegin::Waiting`].
    /// Then the tenant's rebuilds that began in `bound.window` are counted: at `limit` (at most
    /// `bound.max`) or more, [`HealBegin::Bounded`]. Otherwise a new `running` row with a new
    /// claim token, held for `bound.lease`, is [`HealBegin::Started`]. No permission check.
    #[allow(clippy::too_many_arguments)]
    async fn begin_image_heal(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        trigger: HealTrigger,
        old_digest: &str,
        bound: HealBound,
        limit: u32,
    ) -> Result<HealBegin>;

    /// Ends the `running` rebuild `id` of the tenant that `token` claimed, with `state` (not
    /// `running`), the new digest (`done`) and a reason. False when the row is not `running`
    /// or another claim holds it (nothing changes then).
    async fn end_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        state: HealState,
        new_digest: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool>;

    /// Records the issue that told the owner about the rebuild `id` of the tenant.
    async fn set_image_heal_issue(&self, tenant: TenantId, id: Uuid, issue: NodeId) -> Result<()>;

    /// The rebuilds of the tenant's deployment `deployment`, newest first (the audit record;
    /// tests and the operator's command). No permission check.
    async fn image_heals(&self, tenant: TenantId, deployment: Uuid) -> Result<Vec<ImageHeal>>;

    /// Whether a rebuild of an image of `app` runs under a live claim (the purge of the app
    /// waits for it: it may still push). No permission check.
    async fn image_heal_running(&self, tenant: TenantId, app: NodeId) -> Result<bool>;

    /// Holds the claim of a running rebuild for `lease` from now. False when the claim ran out,
    /// was taken over or its rebuild ended: a claim that ran out is never revived, since the
    /// purge of the app may have gone on without waiting for it.
    async fn renew_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Moves the release of the rebuild `heal` (a row with an app version) from its lost image
    /// `heal.old_digest` to the rebuilt image `new` (card APP-HEAL): only while it still names
    /// the lost one and while `heal` runs under its live claim, in one unit. Every other release
    /// of the app that names the lost image moves with it (card IMAGE-LIFE). The two images stay
    /// connected: releases that name one or the other are one version ([`KEPT_RELEASES`]). Their sweep marks are cleared (the new image is kept
    /// as the rows are). False otherwise. `new` is checked as [`check_image_digest`].
    ///
    /// The change is in the tenant's audit log, in the same unit ([`image_rebuilt_entry`], actor:
    /// the app): Postgres writes the entry in its transaction and ignores `audit`; the in-memory
    /// store records it in `audit` and puts the digest back when that fails.
    async fn replace_image_digest(
        &self,
        heal: &ImageHeal,
        new: &str,
        audit: &dyn crate::audit::AuditLog,
    ) -> Result<bool>;
}

/// The audit entry of [`AppStore::replace_image_digest`]: the release of `heal` names the image
/// `new` instead of the lost one. IDs, digests and the trigger only (`command`: an operator
/// asked). `moved`: every release that moved; those besides the one of `heal`, if any, are in
/// `other_deployment_ids`.
pub(crate) fn image_rebuilt_entry(
    heal: &ImageHeal,
    new: &str,
    moved: &[Uuid],
) -> crate::audit::NewAuditEntry {
    let mut data = serde_json::json!({
        "deployment_id": heal.deployment_id,
        "rebuild_id": heal.id,
        "old_digest": heal.old_digest,
        "new_digest": new,
        "trigger": heal.trigger.as_str(),
    });
    let others: Vec<&Uuid> = moved.iter().filter(|d| **d != heal.deployment_id).collect();
    if !others.is_empty() {
        data["other_deployment_ids"] = serde_json::json!(others);
    }
    crate::audit::NewAuditEntry::new(crate::audit::events::actions::APP_IMAGE_REBUILT)
        .target("node", heal.app_node_id)
        .data(data)
}

/// The name of the migration that brings `app_release_starts`, as sqlx records it (the file name
/// after its number, with spaces). Not its number, which can change before the merge.
pub(crate) const RELEASE_START_MIGRATION: &str = "app release starts";

/// How long after the migration of `app_release_starts` a start before a release without a
/// record still counts by the age of its ID ([`AppStore::release_start_compat_until`]): longer
/// than the rolling deploy that brings it (the migration step, then two rollouts of at most
/// 10 minutes each).
pub const RELEASE_START_COMPAT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `409 conflict` (hint `auto_rollback_disabled`) when an automatic rollback reaches the
/// release after a person turned the automatic rollback off (card W-3c).
pub(crate) fn auto_rollback_disabled() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the automatic rollback is off",
        )
        .with_hint("auto_rollback_disabled"),
    )
}

/// `409 conflict` (hint `auto_rollback_claim_lost`) when an automatic rollback reaches the
/// release but the watch of the live deployment no longer watches or another tick of the
/// watcher took it over (card W-3c, Kimi round 5).
pub(crate) fn auto_rollback_claim_lost() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "another check of the automatic rollback decides",
        )
        .with_hint(AUTO_ROLLBACK_CLAIM_LOST),
    )
}

/// The hint of [`auto_rollback_claim_lost`].
pub const AUTO_ROLLBACK_CLAIM_LOST: &str = "auto_rollback_claim_lost";

/// `409 conflict` when the site lock of a tenant stays taken (a site is written, or the
/// garbage collection of static sites runs).
pub(crate) fn sites_busy() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the static sites of this space are being cleaned up or written",
        )
        .with_hint("try again in a minute")
        .with_retry_after(30),
    )
}

// ---------------------------------------------------------------------------- cursors

/// The cursor of a deployment list: its time and ID.
pub fn deployment_cursor(d: &DeploymentRow) -> Cursor {
    open_preview_cursor(d.created_at, d.id)
}

/// The cursor of a deployment list from a row's time and ID ([`deployment_cursor`]).
pub fn open_preview_cursor(created_at: OffsetDateTime, id: Uuid) -> Cursor {
    use base64::Engine as _;
    Cursor(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
            "d1.{}.{}",
            created_at.unix_timestamp_nanos(),
            id
        )),
    )
}

/// The position of a deployment cursor.
pub fn decode_deployment_cursor(c: &Cursor) -> Result<(OffsetDateTime, Uuid)> {
    use base64::Engine as _;
    let bad = || {
        Error::Api(
            crate::error::ApiError::new(
                crate::error::ErrorCode::BadRequest,
                "the cursor is not valid",
            )
            .with_hint("pass the next_cursor of the last page, or no cursor to start over"),
        )
    };
    let text = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c.0.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(bad)?;
    let mut parts = text.splitn(3, '.');
    if parts.next() != Some("d1") {
        return Err(bad());
    }
    let nanos: i128 = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    let id: Uuid = parts.next().and_then(|i| i.parse().ok()).ok_or_else(bad)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| bad())?;
    Ok((at, id))
}

/// One page of `items` (at most `limit + 1`, newest first).
pub(crate) fn page_of(mut items: Vec<DeploymentRow>, limit: usize) -> Page<DeploymentRow> {
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(deployment_cursor)
    } else {
        None
    };
    Page { items, next_cursor }
}

/// One page of versions (at most `limit + 1`, newest first).
pub(crate) fn version_page(items: &mut Vec<Version>, limit: usize) -> Page<Version> {
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(crate::blobs::logic::version_cursor)
    } else {
        None
    };
    Page {
        items: std::mem::take(items),
        next_cursor,
    }
}

/// The guard of [`AppStore::lock_live_switch`] and [`AppStore::lock_static_sites`]: the lock
/// is held until it drops.
pub struct LiveSwitchLock {
    _held: Option<Box<dyn std::any::Any + Send>>,
}

impl LiveSwitchLock {
    /// A guard that holds nothing (a store of one process).
    pub fn unheld() -> Self {
        Self { _held: None }
    }

    /// A guard that holds `lock` (for example a transaction with an advisory lock) until it
    /// drops.
    pub fn held(lock: Box<dyn std::any::Any + Send>) -> Self {
        Self { _held: Some(lock) }
    }
}

/// `409 conflict` when the live deployment changed while a release was checked.
pub(crate) fn live_changed() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the live deployment changed at the same time",
        )
        .with_hint("read the app again and repeat the publish"),
    )
}

/// `conflict` when no candidate slug is free.
pub(crate) fn no_free_slug() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "no free address was found for this name",
        )
        .with_hint("choose another name"),
    )
}

/// `422`: `add[index]` is not a former address of the tenant (card ADDR-1).
pub(crate) fn not_a_former_address(index: usize) -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::ValidationFailed,
            "this is not a former app address of this space, or an app has it now",
        )
        .with_hint(format!("/add/{index}")),
    )
}

/// `409`: the "moved" page of a former address links to another app already (card ADDR-1).
pub(crate) fn moved_elsewhere(slug: &str) -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            format!("the former address {slug} already shows a moved page for another app"),
        )
        .with_hint("moved_elsewhere")
        .with_details(serde_json::json!({ "slug": slug })),
    )
}

/// What [`AppStore::set_moved_from`] changes (`SetAppMovedFromRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovedChange {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

impl MovedChange {
    /// Checks the lists: each at most [`MAX_MOVED_FROM`] valid app slugs without repeats, and
    /// no slug in both (`422`, hint `/add/<i>` or `/remove/<i>`). The answer is both lists
    /// sorted (the order in which the stores lock).
    pub fn checked(&self) -> Result<(Vec<String>, Vec<String>)> {
        let add = sorted_slugs(&self.add, "add")?;
        let remove = sorted_slugs(&self.remove, "remove")?;
        if let Some(s) = add.iter().find(|s| remove.contains(s)) {
            return Err(Error::Api(
                crate::error::ApiError::new(
                    crate::error::ErrorCode::ValidationFailed,
                    "a former address is both added and removed",
                )
                .with_hint(format!("/remove/{}", input_index(&self.remove, s))),
            ));
        }
        Ok((add, remove))
    }

    /// The index of an added slug in the caller's list (for the `/add/<index>` hint).
    pub(crate) fn add_index(&self, slug: &str) -> usize {
        input_index(&self.add, slug)
    }
}

fn sorted_slugs(list: &[String], field: &str) -> Result<Vec<String>> {
    use super::slugs::{SlugKind, is_valid};
    if list.len() > MAX_MOVED_FROM {
        return Err(Error::Api(
            crate::error::ApiError::new(
                crate::error::ErrorCode::ValidationFailed,
                format!("at most {MAX_MOVED_FROM} former addresses per request"),
            )
            .with_hint(format!("/{field}")),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, s) in list.iter().enumerate() {
        if !is_valid(s, SlugKind::App) || !seen.insert(s.clone()) {
            return Err(Error::Api(
                crate::error::ApiError::new(
                    crate::error::ErrorCode::ValidationFailed,
                    "not an app address slug, or named twice",
                )
                .with_hint(format!("/{field}/{i}")),
            ));
        }
    }
    Ok(seen.into_iter().collect())
}

/// `422`, hint `/add`: the app would show more than [`MAX_MOVED_FROM`] pages.
pub(crate) fn too_many_moved() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::ValidationFailed,
            format!("an app shows at most {MAX_MOVED_FROM} moved pages"),
        )
        .with_hint("/add"),
    )
}

/// The index of `slug` in the caller's list (for the hints).
pub(crate) fn input_index(slugs: &[String], slug: &str) -> usize {
    slugs.iter().position(|s| s == slug).unwrap_or(0)
}
