//! The provider `ruum.issue` (`providers::Provider`, card X-1): the typed node type `issue`.
//!
//! An issue needs no outside resource, so the provider reports a node `ready` at once, with
//! the observed version equal to the desired one. Its own state is the row of `issues`:
//!
//! - `createTypedNode` (also the reconciler's retry): the row from the content, and
//!   `issue.created` with the creator as actor, once ([`IssueStore::insert_created`]).
//! - `applyManifest`: nothing to do (the service writes the row with the version).
//! - `copied`: a row for the copy from its copied content, with no counts, and never the report
//!   rows or attachments (review R12). A copy of a `monitoring` or `report` issue is neither the
//!   error group (the fingerprint has one issue per app) nor a platform issue, so the provider
//!   writes a version of the copy that drops the fingerprint and takes the copier as the source
//!   (`person` or `agent`). The row of a copy links the app only while the app has its row.
//! - `getTypedNodeStatus`: `404` while the issue has no row (the reconciler then sends the
//!   create again; a copy waits for `copied`).
//! - `trashed` / `restored`: the row stays (an error issue keeps counting); the status is
//!   `suspended` / `ready`. `listIssues` leaves trashed issues out.
//! - `purged`: the reveal requests, the report and the row go ([`IssueStore::remove`]).

use super::store::{IssueRow, IssueStore, VersionWrite};
use super::{IssueContent, IssueSource, NODE_TYPE, PROVIDER_ID, SCHEMA_ID};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId, VersionId};
use crate::paging::PageRequest;
use crate::providers::store::{
    TypedNodeStore, applied, generation_after, report_first, report_next, settled, status,
};
use crate::providers::{
    ActorPair, ApplyManifestRequest, CreateTypedNodeRequest, DeliveryId, ExportRequest,
    HookDelivery, HookKind, HookResult, PlatformApi, Problem, Provider, ProviderDescriptor,
    ProviderPrincipalKind, ProviderState, ProviderStatus, ProviderVersionPage, Reply,
    RestoreRequest, TypeDescriptor, TypeRoles, ValidateRequest, ValidationResult, conflict,
    node_not_found,
};
use async_trait::async_trait;
use std::sync::Arc;

/// The provider `ruum.issue`.
pub struct IssueProvider {
    store: Arc<dyn IssueStore>,
    typed: Arc<dyn TypedNodeStore>,
    platform: Arc<dyn PlatformApi>,
}

/// The platform principal pair of a hook or a provider request.
pub(crate) fn actor_of(by: ActorPair) -> Actor {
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

fn ctx_of(tenant: TenantId, by: ActorPair) -> Context {
    Context {
        tenant,
        actor: actor_of(by),
        scope: None,
        idempotency_key: None,
    }
}

impl IssueProvider {
    pub fn new(
        store: Arc<dyn IssueStore>,
        typed: Arc<dyn TypedNodeStore>,
        platform: Arc<dyn PlatformApi>,
    ) -> Self {
        Self {
            store,
            typed,
            platform,
        }
    }

    /// Reports a state of the node with the desired version, one generation after the stored one
    /// ([`report_next`]).
    async fn report(
        &self,
        tenant: TenantId,
        node: NodeId,
        state: ProviderState,
        reason: Option<&str>,
    ) -> Result<()> {
        report_next(&*self.typed, &*self.platform, tenant, node, &|row| {
            let mut s = status(node, state, 0, Some(row.desired_version));
            s.reason = reason.map(str::to_string);
            Some(s)
        })
        .await
        .map(|_| ())
    }

    /// Stores the answer of a create ([`report_first`]).
    pub(super) async fn report_created(
        &self,
        tenant: TenantId,
        status: &ProviderStatus,
    ) -> Result<()> {
        report_first(&*self.typed, &*self.platform, tenant, status)
            .await
            .map(|_| ())
    }

    /// Reports that the issue is ready with the content of `version`, which the caller wrote. Not
    /// when a newer version came since (its writer reports it), and not over the state of an issue in
    /// the trash (the restore reports it).
    pub(super) async fn report_version(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<()> {
        report_next(&*self.typed, &*self.platform, tenant, node, &|row| {
            (row.desired_version == version && !settled(row))
                .then(|| status(node, ProviderState::Ready, 0, Some(version)))
        })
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

    /// The row of a new issue and its `issue.created`, once.
    async fn created(&self, tenant: TenantId, node: NodeId, by: ActorPair) -> Result<()> {
        let (manifest, _) = self
            .store
            .content(tenant, node)
            .await?
            .ok_or_else(|| node_not_found(node))?;
        let content = IssueContent::from_manifest(&manifest)
            .ok_or_else(|| Error::Internal(format!("issue {node}: the content does not read")))?;
        // A create the reconciler sends again may come after the purge of the app (third Kimi
        // review of X-1): the row links the app only while the app has its row.
        let row = self.new_row(tenant, node, &content, crate::now()).await?;
        self.store.insert_created(&ctx_of(tenant, by), &row).await?;
        Ok(())
    }

    async fn copied(&self, hook: &HookDelivery) -> Result<()> {
        let Some(target) = hook.target_node_id else {
            return Err(crate::providers::bad_request("copied needs target_node_id"));
        };
        let tenant = hook.tenant_id;
        let existing = self.store.get(tenant, target).await?;
        let (manifest, head) = self
            .store
            .content(tenant, target)
            .await?
            .ok_or_else(|| node_not_found(target))?;
        let mut content = IssueContent::from_manifest(&manifest).ok_or_else(|| {
            Error::Internal(format!("issue {target}: the copied content does not read"))
        })?;
        let now = crate::now();
        let platform = matches!(
            content.source,
            IssueSource::Monitoring | IssueSource::Report
        );
        if platform || content.links.fingerprint.is_some() {
            // The copy is a snapshot filed by the copier: not the error group, and not a
            // platform issue (only the platform files `monitoring` and `report` issues, with
            // the app as actor; Kimi review of X-1, finding 4). This runs on the content, also
            // when the copy has a row already, so no row can keep a copied platform source
            // (second Kimi review of X-1, finding 1). A change in between is `409`, and the
            // delivery is tried again.
            content.links.fingerprint = None;
            if platform {
                content.source = if hook.by.is_agent() {
                    IssueSource::Agent
                } else {
                    IssueSource::Person
                };
            }
            let row = match existing {
                Some(mut r) => {
                    r.apply(&content, now);
                    r
                }
                None => self.new_row(tenant, target, &content, now).await?,
            };
            // The version writes the row too, so a retry after a failure finds the content
            // still to change and writes it again.
            self.store
                .write_version(
                    &ctx_of(tenant, hook.by),
                    VersionWrite {
                        node: target,
                        manifest: content.to_manifest()?,
                        row,
                        expected_head: Some(head),
                        if_revision: None,
                        status_change: None,
                        report_hold: None,
                    },
                )
                .await?;
        } else if existing.is_none() {
            let row = self.new_row(tenant, target, &content, now).await?;
            self.store.insert_row(&row).await?;
        }
        // Not over a state that a hook of the copy gave it.
        report_next(&*self.typed, &*self.platform, tenant, target, &|row| {
            (!settled(row))
                .then(|| status(target, ProviderState::Ready, 0, Some(row.desired_version)))
        })
        .await
        .map(|_| ())
    }

    /// A new row from the content (a create, also one the reconciler sends again, or a copy),
    /// with the app link only while the app has its row: the row of an issue whose app was
    /// purged links no app; the content keeps the link as history (Kimi review of X-1,
    /// finding 4).
    async fn new_row(
        &self,
        tenant: TenantId,
        node: NodeId,
        content: &IssueContent,
        now: time::OffsetDateTime,
    ) -> Result<IssueRow> {
        let mut row = IssueRow::new(tenant, node, content, now);
        if let Some(app) = row.app_node_id
            && !self.store.app_exists(tenant, app).await?
        {
            row.app_node_id = None;
        }
        Ok(row)
    }
}

#[async_trait]
impl Provider for IssueProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            id: PROVIDER_ID.into(),
            name: "Issues".into(),
            base_url: None,
            open_url: None,
            types: vec![TypeDescriptor {
                type_name: NODE_TYPE.into(),
                display_name: Some("Issue".into()),
                icon: Some("issue".into()),
                extension: None,
                manifest_schema: SCHEMA_ID.into(),
                roles: TypeRoles {
                    view: "Read the issue".into(),
                    comment: Some("Comment, and file issues in the folder".into()),
                    edit: "Change status, assignee, fields and mute; read error events and \
                           report attachments"
                        .into(),
                    manage: "Delete the issue".into(),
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
        // The template rules need the caller's view of the template, so they run in the
        // service; here the shape of `issue.schema.json`.
        Ok(match super::check_schema(&req.manifest) {
            Ok(()) => ValidationResult {
                valid: true,
                normalized: Some(req.manifest),
                problems: Vec::new(),
            },
            Err(_) => ValidationResult {
                valid: false,
                normalized: None,
                problems: vec![Problem {
                    pointer: String::new(),
                    code: "invalid_issue".into(),
                    message: "the content does not match issue.schema.json".into(),
                    hint: None,
                }],
            },
        })
    }

    async fn create_typed_node(
        &self,
        _delivery: DeliveryId,
        req: CreateTypedNodeRequest,
    ) -> Result<Reply<ProviderStatus>> {
        self.created(req.tenant_id, req.node_id, req.by).await?;
        self.ready(req.tenant_id, req.node_id, req.version_id).await
    }

    async fn apply_manifest(
        &self,
        _delivery: DeliveryId,
        node: NodeId,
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
        // The provider's own state is the issue row. Without it the create never reached the
        // provider (or failed after the node was committed): `404`, so the reconciler sends
        // `createTypedNode` again, which writes the row and `issue.created` once. A copy waits
        // for its `copied` hook instead (the reconciler's copy-target guard). Second Kimi review
        // of X-1, finding 3.
        // A trashed issue without a row (also the hidden tombstone of a purge, whose hook has
        // deleted the row) keeps its stored status: a create sent again would race the purge
        // and leave the tombstone (third Kimi review of X-1). `insert_created` also refuses a
        // trashed node.
        if self.store.get(tenant, node).await?.is_none() {
            if self.store.is_live(tenant, node).await? {
                return Err(node_not_found(node));
            }
        } else if row.state == ProviderState::Provisioning && row.observed_version.is_none() {
            // The row exists but its first status was never stored (the store failed after the
            // create): the issue is ready with the desired version.
            return Ok(status(
                node,
                ProviderState::Ready,
                generation_after(Some(&row)),
                Some(row.desired_version),
            ));
        }
        Ok(ProviderStatus {
            node_id: node,
            state: row.state,
            generation: row.generation,
            observed_version_id: row.observed_version,
            reason: row.reason,
            message: row.message,
            detail: None,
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
                    && self.store.get(tenant, node).await?.is_some()
                {
                    self.report(tenant, node, ProviderState::Suspended, Some("trashed"))
                        .await?;
                }
            }
            HookKind::Restored => {
                let node = hook
                    .node_id
                    .ok_or_else(|| crate::providers::bad_request("restored needs node_id"))?;
                if self.store.get(tenant, node).await?.is_none() {
                    return Err(node_not_found(node));
                }
                self.report(tenant, node, ProviderState::Ready, None)
                    .await?;
            }
            HookKind::Purged => {
                if let Some(node) = hook.node_id {
                    self.store.remove(tenant, node).await?;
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
        // The versions of an issue are its manifest versions (node versions).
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
        Err(conflict("an issue is changed with updateIssue"))
    }

    async fn export_typed_node(
        &self,
        _delivery: DeliveryId,
        _node: NodeId,
        _req: ExportRequest,
    ) -> Result<ProviderStatus> {
        Err(conflict("issues have no export"))
    }
}

/// The purge of an app: its issues lose the row's app link (card X-1; the foreign key of
/// `issues.app_node_id`).
pub struct AppPurged {
    store: Arc<dyn IssueStore>,
}

impl AppPurged {
    pub fn new(store: Arc<dyn IssueStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl crate::apps::provider::PurgeHook for AppPurged {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.store.app_purged(tenant, app).await
    }
}
