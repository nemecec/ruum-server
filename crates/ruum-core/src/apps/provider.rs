//! The provider `ruum.webapp` (`providers::Provider`, card W-1): the typed node type `webapp`.
//!
//! The control plane of an app is ready as soon as its row exists, so the provider reports the
//! typed node `ready` at create (observed version = desired version, so the reconciler leaves it
//! alone); `App.status` adds `provisioning` until the first live deployment (see
//! [`super::AppService`]). The lifecycle hooks:
//!
//! - `copied`: a new app for the copy (the platform made the node and its `typed_nodes` row): a
//!   free slug from the source's slug, the source's settings with `access: platform` (making a
//!   copy public is a new decision of a person), and, when the copier is not a person,
//!   `telemetry_mode` and `raw_copy_days` at their defaults (also a person's choice), no
//!   deployment. A preview of the source's live
//!   archive comes with card W-2: the provider records that intent in the status detail
//!   (`copy_of`, `preview_from`), with no runtime call.
//! - `trashed`: the app is `suspended` (reason `trashed`); the gateway answers a status page.
//!   The [`LifecycleHook`]s run first (card B-1: the app's bindings end, `app_trashed`).
//! - `restored`: the app is back (`ready` for the control plane). The [`LifecycleHook`]s run
//!   (card B-1 keeps the bindings revoked until a person publishes again).
//! - `purged`: the purge hooks of later cards run first (stop the instances, delete the images;
//!   nothing runs in W-1), then the rows of the app go. Its slug stays used.
//!
//! The manifest of the typed node is a placeholder (`{}`): the app manifest travels in each
//! deployment archive (`app.schema.json`), and [`Provider::validate_manifest`] checks such an
//! `app.yaml`.

use super::manifest;
use super::plan::AppPlanLimits;
use super::slugs::{self, SlugKind};
use super::store::{AppStore, NewApp, SlugState};
use super::{NODE_TYPE, PROVIDER_ID};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId, VersionId};
use crate::paging::PageRequest;
use crate::providers::store::{
    TypedNodeStore, applied, report_first, report_next, settled, status,
};
use crate::providers::{
    ActorPair, ApplyManifestRequest, CheckRequest, CheckResult, CreateTypedNodeRequest, DeliveryId,
    ExportRequest, HookDelivery, HookKind, HookResult, PlatformApi, Provider, ProviderDescriptor,
    ProviderPrincipalKind, ProviderState, ProviderStatus, ProviderVersionPage, Reply,
    RestoreRequest, StatusReport, TypeDescriptor, TypeRoles, UploadTarget, ValidateRequest,
    ValidationResult, conflict, node_not_found,
};
use crate::tenants::Plan;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};

/// What the purge of an app runs before its rows go (stop the instances, delete the images).
/// Later cards add theirs (R-2a, W-2); the provider runs them in order, and a failure keeps the
/// rows, so the platform retries the hook.
#[async_trait]
pub trait PurgeHook: Send + Sync {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()>;
}

/// What the trash and the restore of an app run besides the provider's status report (card
/// B-1: the trash ends the app's bindings). A failure fails the hook, so the platform delivers
/// it again; a hook must therefore tolerate a second call.
#[async_trait]
pub trait LifecycleHook: Send + Sync {
    async fn app_trashed(&self, tenant: TenantId, app: NodeId) -> Result<()>;
    async fn app_restored(&self, tenant: TenantId, app: NodeId) -> Result<()>;
}

/// The [`PlatformApi`] calls the provider does not make in W-1 (the check API, uploads).
pub struct NoPlatformCalls;

#[async_trait]
impl PlatformApi for NoPlatformCalls {
    async fn report_status(&self, _report: StatusReport) -> Result<()> {
        Err(Error::Internal("no status store".into()))
    }

    async fn check_access(&self, _req: CheckRequest) -> Result<CheckResult> {
        Err(Error::Internal("the check API is not wired".into()))
    }

    async fn write_upload(
        &self,
        _tenant: TenantId,
        _upload: &UploadTarget,
        _bytes: Vec<u8>,
    ) -> Result<NodeId> {
        Err(Error::Internal("the upload API is not wired".into()))
    }
}

/// The provider `ruum.webapp`.
pub struct WebAppProvider {
    store: Arc<dyn AppStore>,
    typed: Arc<dyn TypedNodeStore>,
    platform: Arc<dyn PlatformApi>,
    purge_hooks: RwLock<Vec<Arc<dyn PurgeHook>>>,
    lifecycle_hooks: RwLock<Vec<Arc<dyn LifecycleHook>>>,
}

impl WebAppProvider {
    pub fn new(
        store: Arc<dyn AppStore>,
        typed: Arc<dyn TypedNodeStore>,
        platform: Arc<dyn PlatformApi>,
    ) -> Self {
        Self {
            store,
            typed,
            platform,
            purge_hooks: RwLock::new(Vec::new()),
            lifecycle_hooks: RwLock::new(Vec::new()),
        }
    }

    /// Adds a trash and restore hook (card B-1's bindings).
    pub fn add_lifecycle_hook(&self, hook: Arc<dyn LifecycleHook>) {
        self.lifecycle_hooks
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(hook);
    }

    fn lifecycle_hooks(&self) -> Vec<Arc<dyn LifecycleHook>> {
        self.lifecycle_hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Adds a purge hook (a later card's work at purge).
    pub fn add_purge_hook(&self, hook: Arc<dyn PurgeHook>) {
        self.purge_hooks
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(hook);
    }

    /// Reports a state of the node, one generation after the stored one ([`report_next`]). The
    /// observed version is the desired one: the placeholder manifest never needs work.
    async fn report(
        &self,
        tenant: TenantId,
        node: NodeId,
        state: ProviderState,
        reason: Option<&str>,
        detail: Option<Map<String, Value>>,
    ) -> Result<()> {
        report_next(&*self.typed, &*self.platform, tenant, node, &|row| {
            let mut s = status(node, state, 0, Some(row.desired_version));
            s.reason = reason.map(str::to_string);
            s.detail = detail.clone();
            Some(s)
        })
        .await
        .map(|_| ())
    }

    /// Stores the answer of a create ([`report_first`]).
    pub async fn report_created(&self, tenant: TenantId, status: &ProviderStatus) -> Result<()> {
        report_first(&*self.typed, &*self.platform, tenant, status)
            .await
            .map(|_| ())
    }

    /// The node is ready with `version`, one generation after the stored status.
    async fn ready(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Reply<ProviderStatus>> {
        let row = self.typed.get(tenant, node).await?;
        Ok(Reply::Done(applied(node, version, row.as_ref())))
    }

    async fn copied(&self, hook: &HookDelivery) -> Result<()> {
        let (Some(source), Some(target)) = (hook.node_id, hook.target_node_id) else {
            return Err(crate::providers::bad_request(
                "copied needs node_id and target_node_id",
            ));
        };
        let tenant = hook.tenant_id;
        let copied = self.store.get_app(tenant, target).await?.is_some();
        let Some(src) = self.store.get_app(tenant, source).await? else {
            if copied {
                return Ok(()); // a retry; the source is gone since
            }
            return Err(node_not_found(source));
        };
        if copied {
            // A retry: the row was written, and its report may be missing.
            return self
                .report_copy(tenant, source, target, src.live_deployment_id)
                .await;
        }
        let ctx = Context {
            tenant,
            actor: actor_of(hook.by),
            scope: None,
            idempotency_key: None,
        };
        let mut settings = src.settings;
        settings.access = super::settings::Access::Platform;
        settings.public_role = None;
        // Full telemetry and the raw copy are a person's choice for an app and its end users
        // (design 9.6, review R9). An agent cannot make an app with them through `createApp`,
        // so a copy that a person did not make starts with the defaults (review W-1, 2).
        if hook.by.actor.kind != ProviderPrincipalKind::User {
            let defaults = super::settings::AppSettings::default();
            settings.telemetry_mode = defaults.telemetry_mode;
            settings.raw_copy_days = defaults.raw_copy_days;
        }
        let mut done = None;
        for slug in slugs::candidates(&src.slug, SlugKind::App, 200) {
            if self.store.slug_state(tenant, &slug, target).await? != SlugState::Free {
                continue;
            }
            if let Some(row) = self
                .store
                .insert_app(
                    &ctx,
                    NewApp {
                        node_id: target,
                        slug,
                        settings: settings.clone(),
                    },
                )
                .await?
            {
                done = Some(row);
                break;
            }
        }
        if done.is_none() {
            return Err(super::store::no_free_slug());
        }
        self.report_copy(tenant, source, target, src.live_deployment_id)
            .await
    }

    /// Reports that the copy is ready and what it was made from, once, and not over a state that a hook
    /// of the copy gave it.
    async fn report_copy(
        &self,
        tenant: TenantId,
        source: NodeId,
        target: NodeId,
        live: Option<uuid::Uuid>,
    ) -> Result<()> {
        let mut detail = Map::new();
        detail.insert("copy_of".into(), json!(source));
        if let Some(live) = live {
            detail.insert("preview_from".into(), json!(live));
        }
        report_next(&*self.typed, &*self.platform, tenant, target, &|row| {
            if settled(row) || row.detail.contains_key("copy_of") {
                return None;
            }
            let mut s = status(target, ProviderState::Ready, 0, Some(row.desired_version));
            s.detail = Some(detail.clone());
            Some(s)
        })
        .await
        .map(|_| ())
    }
}

/// The platform principal pair of a hook.
fn actor_of(by: ActorPair) -> Actor {
    let kind = match by.actor.kind {
        ProviderPrincipalKind::User => PrincipalKind::User,
        ProviderPrincipalKind::Group => PrincipalKind::Group,
        ProviderPrincipalKind::App | ProviderPrincipalKind::Provider => PrincipalKind::App,
        ProviderPrincipalKind::Agent => PrincipalKind::Agent,
        ProviderPrincipalKind::ShareLink => PrincipalKind::ShareLink,
    };
    Actor {
        actor: PrincipalRef {
            kind,
            id: PrincipalId(by.actor.id),
        },
        on_behalf_of: by.on_behalf_of.map(UserId),
    }
}

/// The plan of a validation request. A missing or unknown plan gets the smallest limits (fail
/// closed), never the largest.
fn plan_of(s: Option<&str>) -> Plan {
    match s {
        Some("team") => Plan::Team,
        Some("personal") => Plan::Personal,
        _ => Plan::Free,
    }
}

#[async_trait]
impl Provider for WebAppProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            id: PROVIDER_ID.into(),
            name: "Web apps".into(),
            base_url: None,
            open_url: None,
            types: vec![TypeDescriptor {
                type_name: NODE_TYPE.into(),
                display_name: Some("Web app".into()),
                icon: Some("app".into()),
                extension: None,
                manifest_schema: manifest::SCHEMA_ID.into(),
                roles: TypeRoles {
                    view: "Use the app".into(),
                    comment: None,
                    edit: "Deploy previews, publish and read telemetry".into(),
                    manage: "Change settings, secrets, domains and API keys".into(),
                },
                child_types: Vec::new(),
            }],
            hooks: vec![
                HookKind::Copied,
                HookKind::Trashed,
                HookKind::Restored,
                HookKind::Purged,
            ],
            features: Vec::new(),
        }
    }

    async fn validate_manifest(
        &self,
        _delivery: DeliveryId,
        req: ValidateRequest,
    ) -> Result<ValidationResult> {
        Ok(manifest::validate(
            &req.manifest,
            &AppPlanLimits::of(plan_of(req.plan.as_deref())),
        ))
    }

    async fn create_typed_node(
        &self,
        _delivery: DeliveryId,
        req: CreateTypedNodeRequest,
    ) -> Result<Reply<ProviderStatus>> {
        self.ready(req.tenant_id, req.node_id, req.version_id).await
    }

    async fn apply_manifest(
        &self,
        _delivery: DeliveryId,
        node: crate::ids::NodeId,
        req: ApplyManifestRequest,
    ) -> Result<Reply<ProviderStatus>> {
        self.ready(req.tenant_id, node, req.version_id).await
    }

    async fn get_typed_node_status(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<ProviderStatus> {
        let row = self
            .typed
            .get(tenant, node)
            .await?
            .ok_or_else(|| node_not_found(node))?;
        Ok(ProviderStatus {
            node_id: node,
            state: row.state,
            generation: row.generation,
            observed_version_id: row.observed_version,
            reason: row.reason,
            message: row.message,
            detail: Some(row.detail),
            export: None,
            at: row.state_at,
        })
    }

    async fn deliver_hook(
        &self,
        _delivery: DeliveryId,
        hook: HookDelivery,
    ) -> Result<Reply<HookResult>> {
        let tenant = hook.tenant_id;
        match hook.hook {
            HookKind::Copied => self.copied(&hook).await?,
            HookKind::Trashed => {
                if let Some(node) = hook.node_id
                    && self.store.get_app(tenant, node).await?.is_some()
                {
                    // The instances stop (card TRASHSTOP) and the bindings end first: a trashed app
                    // keeps no grant (card B-1). One hook that fails does not hold back the next.
                    let mut failed = None;
                    for h in self.lifecycle_hooks() {
                        if let Err(e) = h.app_trashed(tenant, node).await {
                            failed.get_or_insert(e);
                        }
                    }
                    if let Some(e) = failed {
                        return Err(e);
                    }
                    self.report(
                        tenant,
                        node,
                        ProviderState::Suspended,
                        Some("trashed"),
                        None,
                    )
                    .await?;
                }
            }
            HookKind::Restored => {
                let node = hook
                    .node_id
                    .ok_or_else(|| crate::providers::bad_request("restored needs node_id"))?;
                if self.store.get_app(tenant, node).await?.is_none() {
                    return Err(node_not_found(node));
                }
                for h in self.lifecycle_hooks() {
                    h.app_restored(tenant, node).await?;
                }
                self.report(tenant, node, ProviderState::Ready, None, None)
                    .await?;
            }
            HookKind::Purged => {
                if let Some(node) = hook.node_id {
                    let hooks: Vec<Arc<dyn PurgeHook>> = self
                        .purge_hooks
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    for h in hooks {
                        h.app_purged(tenant, node).await?;
                    }
                    self.store.remove_app(tenant, node).await?;
                }
            }
            _ => {}
        }
        Ok(Reply::Done(HookResult { done: true }))
    }

    async fn list_provider_versions(
        &self,
        _tenant: TenantId,
        _node: NodeId,
        _page: PageRequest,
    ) -> Result<ProviderVersionPage> {
        // The versions of an app are its live deployments, which are versions of the node
        // (`app_release_v1`), not provider versions.
        Ok(ProviderVersionPage {
            items: Vec::new(),
            next_cursor: None,
            window: None,
        })
    }

    async fn restore_provider_version(
        &self,
        _delivery: DeliveryId,
        _node: NodeId,
        _req: RestoreRequest,
    ) -> Result<ProviderStatus> {
        Err(conflict(
            "a web app is rolled back with publishAppDeployment or restoreVersion",
        ))
    }

    async fn export_typed_node(
        &self,
        _delivery: DeliveryId,
        _node: NodeId,
        _req: ExportRequest,
    ) -> Result<ProviderStatus> {
        Err(conflict("web apps have no export"))
    }
}
