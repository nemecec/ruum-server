//! What publishing a version changes, worked out by the server (backlog S-107).
//!
//! [`AppService::compute_publish_changes`] compares a deployment with the live one for both ways an
//! app goes live:
//!
//! 1. The approval of an agent's publish ([`ChangesMode::Approval`], [`AppService::requested`]):
//!    the `changes`, the binding targets and the manifest hash that `app_approvals` is bound to.
//! 2. A person's own publish ([`ChangesMode::Review`], `getAppDeploymentChanges`): the same keys
//!    for the eyes of the caller, with names, public access and a `summary_hash`.
//!    `publishAppDeployment` takes that hash and refuses with `409 conflict`, hint `summary_stale`,
//!    when the publish would change something else by then.
//!
//! # What the caller may not see
//!
//! `edit` on an app gives no `view` on what its bindings name, nor on the folder of its source. The
//! summary leaves such a change out and counts it in `changes.hidden` (`{kind, count, ask}`), where
//! `ask` is a kind of person, never a name. An unchanged binding that the caller cannot see is not
//! counted.
//!
//! An approval ([`AppService::approval_changes_for`]) keeps the bindings, the source and the runs
//! that a forced rollback crosses as the request stored them: names from app.yaml and IDs, which
//! `getAppDeployment` gives an editor of the app too. A page of the release before does not know
//! `hidden`; without these lines its reader would approve what the page does not show. It adds the
//! names that the caller may see and counts the rest in `hidden`. Table changes of a database that
//! the caller cannot see are left out: such a caller cannot approve them (`manage` on every listed
//! database, and none of them in the trash).
//!
//! # The hash
//!
//! `summary_hash` covers what the publish would do, also what is hidden from the caller, so it is a
//! keyed hash ([`super::secrets::AppSecrets::summary_key`]): nobody can try IDs against it. It does
//! not cover what says nothing about the publish and can change at any time: the count of
//! unconfirmed log fields and the names of nodes.

#[cfg(test)]
mod tests;

use super::approvals::{manifest_hash, refuse_unshown_events, release_kind, status_at};
use super::bindings::{Resolved, ResolvedKind, has_bindings};
use super::deployments::canonical;
use super::deployments::preview_migrations::{
    PlannedMigration, ReviewMigrationsPlan, has_migrations,
};
use super::roles::{manifest_roles, valid_role_name};
use super::settings::Access;
use super::store::{
    AppRow, ApprovalRow, BindingKind, BindingQuery, BindingRow, DeploymentRow, ReleaseKind,
};
use super::{AppService, refuse_share_link};
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::tenants::MemberRole;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use time::OffsetDateTime;
use uuid::Uuid;

/// The version of what a `summary_hash` covers.
const SUMMARY_HASH_VERSION: &[u8] = b"ruum publish summary 1\n";

/// For whom [`AppService::compute_publish_changes`] works.
#[derive(Clone, Copy)]
pub(crate) enum ChangesMode<'a> {
    /// The request of an agent, or its use: refuses bindings that the agent's user cannot grant,
    /// changes that the request does not show, and migrations that break the rules. `force`: the
    /// publish's `force` (a rollback across a release that ran migrations).
    Approval { force: bool },
    /// The summary of a person's own publish. `trash_seq`: the last trash of the app.
    Review {
        trash_seq: i64,
        migrations: SummaryMigrations<'a>,
    },
}

/// Where a summary has the migrations of the deployment from.
#[derive(Clone, Copy)]
pub(crate) enum SummaryMigrations<'a> {
    /// It reads the archive, in a slot of the summaries.
    Read,
    /// The caller has read the archive already.
    Known(&'a [PlannedMigration]),
    /// It says nothing about migrations and reads no archive; it gets no `summary_hash`.
    LeftOut,
}

/// The summary that a person reviewed before a publish, and the migrations of the deployment, read
/// for its first check.
pub(crate) struct ReviewedSummary<'a> {
    pub hash: &'a str,
    pub migrations: Vec<PlannedMigration>,
}

/// One grouped redaction notice in `changes.hidden`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HiddenChange {
    pub kind: &'static str,
    pub count: usize,
    pub ask: &'static str,
}

/// What [`AppService::compute_publish_changes`] found.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComputedChanges {
    pub changes: Value,
    pub bound_bindings: Value,
    pub manifest_hash: [u8; 32],
    /// What `summary_hash` covers ([`ChangesMode::Review`] only). Never for the caller: it names
    /// what is hidden.
    fingerprint: Value,
    release_kind: &'static str,
}

/// Response of `getAppDeploymentChanges` (`AppPublishSummary`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PublishSummary {
    pub deployment_id: Uuid,
    pub live_deployment_id: Option<Uuid>,
    pub release_kind: &'static str,
    /// `None` when the migrations were left out: such a summary does not say all that a publish does.
    pub summary_hash: Option<String>,
    pub changes: Value,
}

/// `409 conflict`, hint `summary_stale`: what the publish would change differs from the summary
/// the caller reviewed.
pub(crate) fn summary_stale() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "what this publish would change is no longer the same as the summary you reviewed",
        )
        .with_hint("summary_stale")
        .with_details(json!({ "reason": "summary_changed" })),
    )
}

/// The names of the nodes that one answer asked for: each node is read once. `None`: the caller
/// cannot see it.
#[derive(Default)]
pub(crate) struct SeenNodes(HashMap<NodeId, Option<String>>);

/// Accumulates redaction notices grouped by `(kind, ask)` in deterministic order.
#[derive(Default)]
struct HiddenTracker(BTreeMap<(&'static str, &'static str), usize>);

impl HiddenTracker {
    fn add(&mut self, kind: &'static str, ask: &'static str, n: usize) {
        if n > 0 {
            *self.0.entry((kind, ask)).or_insert(0) += n;
        }
    }

    fn into_vec(self) -> Vec<HiddenChange> {
        self.0
            .into_iter()
            .map(|((kind, ask), count)| HiddenChange { kind, count, ask })
            .collect()
    }
}

// ---------------------------------------------------------------------------- pure diff helpers

/// The roles whose powers the publish changes, by name: `default` (everybody with `view` and no
/// other role gets it) and `grants_roles` (its holders give and take away app roles), before and
/// after. A new role is here when it comes with a power; a removed one is in `roles_removed`.
pub(crate) fn roles_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
    let powers = |m: Option<&Value>, role: &str| {
        let spec = m.and_then(|m| m.get("roles")).and_then(|r| r.get(role));
        let on = |k: &str| spec.and_then(|s| s.get(k)).and_then(Value::as_bool) == Some(true);
        (on("default"), on("grants_roles"))
    };
    new.get("roles")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|roles| roles.keys())
        .filter_map(|role| {
            let (was, now) = (powers(live, role), powers(Some(new), role));
            (was != now).then(|| {
                json!({
                    "role": role,
                    "default": { "from": was.0, "to": now.0 },
                    "grants_roles": { "from": was.1, "to": now.1 },
                })
            })
        })
        .collect()
}

/// Where the server of a manifest may connect: `{any: true, hosts: []}` without `egress.allow`,
/// else `any: false` and the hosts, sorted. `null` for a site without a server, or without a
/// version.
pub(crate) fn egress_of(manifest: Option<&Value>) -> Value {
    let Some(m) = manifest.filter(|m| super::deployments::node22::is_server(m)) else {
        return Value::Null;
    };
    let allow = m
        .get("egress")
        .and_then(|e| e.get("allow"))
        .and_then(Value::as_array);
    let hosts: BTreeSet<&str> = allow
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    json!({ "any": allow.is_none(), "hosts": hosts })
}

/// `{from, to}` ([`egress_of`]; `from` is `null` at a first publish and after a site without a
/// server) when the publish changes where the app's server may connect, else `null`; also for a
/// version without a server.
pub(crate) fn egress_changed(new: &Value, live: Option<&Value>) -> Value {
    let (from, to) = (egress_of(live), egress_of(Some(new)));
    if to.is_null() || from == to {
        return Value::Null;
    }
    json!({ "from": from, "to": to })
}

/// The scheduled jobs that the publish adds, changes or ends, by name, before and after (`null`:
/// not there), with the time limit that a run gets.
pub(crate) fn jobs_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
    let jobs = |m: Option<&Value>| -> BTreeMap<String, Value> {
        m.and_then(|m| m.get("jobs"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, j)| {
                let limit = j
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(super::jobs::DEFAULT_TIMEOUT.as_secs());
                let job = json!({
                    "schedule": j.get("schedule"),
                    "path": j.get("path"),
                    "timeout_seconds": limit,
                });
                (name.clone(), job)
            })
            .collect()
    };
    let (was, now) = (jobs(live), jobs(Some(new)));
    let names: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
    names
        .into_iter()
        .filter(|n| was.get(*n) != now.get(*n))
        .map(|n| json!({ "job": n, "from": was.get(n), "to": now.get(n) }))
        .collect()
}

/// The event subscriptions (`events.subscribes`) that the publish adds, changes or ends, by binding
/// and topic, before and after (`null`: not there). A binding that points somewhere else is in the
/// changes of the bindings.
pub(crate) fn subscriptions_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
    let subs = |m: Option<&Value>| -> BTreeMap<(String, String), Value> {
        m.and_then(|m| m.pointer("/events/subscribes"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let text = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_owned);
                Some((
                    (text("binding")?, text("topic")?),
                    json!({ "path": s.get("path") }),
                ))
            })
            .collect()
    };
    let (was, now) = (subs(live), subs(Some(new)));
    let keys: BTreeSet<&(String, String)> = was.keys().chain(now.keys()).collect();
    keys.into_iter()
        .filter(|k| was.get(*k) != now.get(*k))
        .map(|k| json!({ "binding": k.0, "topic": k.1, "from": was.get(k), "to": now.get(k) }))
        .collect()
}

/// The offered APIs of `app.yaml` that the publish adds, changes or removes, by name, before and
/// after (`null`: not there), with every term that the platform enforces (card APPROVER), read by
/// the parser that the gateways use ([`super::apis::manifest_apis`]). The audience counts only for
/// an `external` API.
pub(crate) fn apis_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
    let apis = |m: Option<&Value>| -> BTreeMap<String, Value> {
        m.map(super::apis::manifest_apis)
            .unwrap_or_default()
            .into_iter()
            .map(|a| {
                let audience: BTreeSet<&String> = a
                    .audience
                    .iter()
                    .filter(|_| a.visibility == "external")
                    .collect();
                let terms = json!({
                    "visibility": a.visibility,
                    "protocol": a.protocol,
                    "audience": audience,
                    "scopes": a.scopes.iter().collect::<BTreeSet<_>>(),
                    "preview_scopes": a.preview_scopes.iter().collect::<BTreeSet<_>>(),
                    "granted_by": a.granted_by,
                });
                (a.name, terms)
            })
            .collect()
    };
    let (was, now) = (apis(live), apis(Some(new)));
    let names: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
    names
        .into_iter()
        .filter(|n| was.get(*n) != now.get(*n))
        .map(|n| json!({ "api": n, "from": was.get(n), "to": now.get(n) }))
        .collect()
}

/// The secret names that a manifest declares (the list form and the object form), sorted.
pub(crate) fn secret_names(m: Option<&Value>) -> BTreeSet<String> {
    m.map(super::secrets::declared)
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.name)
        .collect()
}

/// `{from, to}` when both sides are known and differ, else `null` (also at a first publish).
pub(crate) fn changed_pair(from: Option<&Value>, to: Option<&Value>) -> Value {
    match (from, to) {
        (Some(a), Some(b)) if a != b => json!({ "from": a, "to": b }),
        _ => Value::Null,
    }
}

/// The grant of a binding as the approval and summary compare it.
pub(crate) fn grant_json(
    target: NodeId,
    role: Option<Role>,
    api: &Option<String>,
    scopes: &[String],
    obo: bool,
) -> Value {
    json!({
        "target_node_id": target,
        "role": role,
        "api": api,
        "scopes": scopes,
        "on_behalf_of_user": obo,
    })
}

/// The two sides of the binding comparison by name: the plan a release grants and the live
/// principal's active rows.
pub(crate) fn binding_sides(
    planned: &[Resolved],
    live_rows: &[BindingRow],
) -> (BTreeMap<String, Value>, BTreeMap<String, Value>) {
    let new_side = planned
        .iter()
        .map(|r| {
            (
                r.name.clone(),
                grant_json(r.target, r.role, &r.api, &r.scopes, r.on_behalf_of_user),
            )
        })
        .collect();
    let old_side = live_rows
        .iter()
        .map(|b| {
            (
                b.name.clone(),
                grant_json(
                    b.target_node_id,
                    b.role,
                    &b.api,
                    &b.scopes,
                    b.on_behalf_of_user,
                ),
            )
        })
        .collect();
    (new_side, old_side)
}

/// What an approval binds about bindings (`app_approvals.bound_bindings`).
pub(crate) fn bound_of(
    new_side: &BTreeMap<String, Value>,
    old_side: &BTreeMap<String, Value>,
) -> Value {
    json!({ "plan": new_side, "live_rows": old_side })
}

/// Spec details extracted from one `app.yaml` binding entry for comparison.
fn manifest_binding_grant(target: NodeId, spec: &Value) -> Value {
    if let Some(api) = spec.get("api").and_then(Value::as_str) {
        let scopes: Vec<String> = spec
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let delegate = spec
            .get("delegate")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        grant_json(target, None, &Some(api.to_string()), &scopes, delegate)
    } else {
        let role = match spec.get("role").and_then(Value::as_str) {
            Some("view") => Some(Role::View),
            Some("edit") => Some(Role::Edit),
            _ => None,
        };
        let obo = spec
            .get("on_behalf_of_user")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        grant_json(target, role, &None, &[], obo)
    }
}

/// The folder a deployment came from (`None` for a file upload, which is a new node each time).
fn source_folder(d: &DeploymentRow) -> Option<Value> {
    d.source
        .node_id
        .filter(|_| d.source.kind == "folder")
        .map(|n| json!(n))
}

/// The kind of release `dep` makes for `getAppDeploymentChanges` / `publish_changes`, or `409`.
fn summary_release_kind(
    app: &AppRow,
    dep: &DeploymentRow,
) -> Result<(Option<ReleaseKind>, &'static str)> {
    if app.live_deployment_id == Some(dep.id) {
        return Ok((None, "live"));
    }
    release_kind_of(dep)
}

/// The kind of release `dep` makes, also as `release_kind`, or `409`.
fn release_kind_of(dep: &DeploymentRow) -> Result<(Option<ReleaseKind>, &'static str)> {
    Ok(match release_kind(dep)? {
        k @ ReleaseKind::Publish => (Some(k), "publish"),
        k @ ReleaseKind::Rollback => (Some(k), "rollback"),
    })
}

// ---------------------------------------------------------------------------- the service

impl AppService {
    /// `GET /v1/apps/{node_id}/deployments/{deployment_id}/changes`
    /// (`getAppDeploymentChanges`).
    ///
    /// Needs `edit` on the app (share links refused). Returns the caller-safe publish change
    /// summary and a `summary_hash` that `publishAppDeployment` can verify before going live.
    /// `skip_migrations`: for a page that only shows the other changes; it reads no archive.
    pub async fn publish_changes(
        &self,
        ctx: &Context,
        app_id: NodeId,
        deployment_id: Uuid,
        skip_migrations: bool,
    ) -> Result<PublishSummary> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app_id).await?;
        authz::require(
            &*self.deps.authz,
            &*self.deps.nodes,
            ctx,
            app_id,
            Role::Edit,
        )
        .await?;
        let app = self
            .deps
            .store
            .get_app(ctx.tenant, app_id)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        let dep = self
            .deps
            .store
            .get_deployment(ctx.tenant, app_id, deployment_id)
            .await?
            .ok_or_else(|| Error::not_found("deployment"))?;
        if dep.artifacts_reclaimed_at.is_some() {
            return Err(super::image_gc::version_reclaimed(dep.id));
        }
        let trash_seq = self.deps.typed.last_trash(ctx.tenant, app_id).await?;
        let computed = self
            .compute_publish_changes(
                ctx,
                &app,
                &dep,
                ChangesMode::Review {
                    trash_seq,
                    migrations: if skip_migrations {
                        SummaryMigrations::LeftOut
                    } else {
                        SummaryMigrations::Read
                    },
                },
            )
            .await?;
        let summary_hash = if skip_migrations {
            None
        } else {
            Some(
                self.summary_hash(ctx.tenant, app.node_id, &computed.fingerprint)
                    .await?,
            )
        };
        Ok(PublishSummary {
            deployment_id: dep.id,
            live_deployment_id: app.live_deployment_id,
            release_kind: computed.release_kind,
            summary_hash,
            changes: computed.changes,
        })
    }

    /// `409 summary_stale` unless `expected` is the hash of what publishing `dep` changes now.
    /// `migrations`: those of `dep` (none for a rollback and for the live deployment).
    pub(crate) async fn verify_publish_summary_hash(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        trash_seq: i64,
        migrations: &[PlannedMigration],
        expected: &str,
    ) -> Result<()> {
        let mode = ChangesMode::Review {
            trash_seq,
            migrations: SummaryMigrations::Known(migrations),
        };
        let now = self.compute_publish_changes(ctx, app, dep, mode).await?;
        let hash = self
            .summary_hash(ctx.tenant, app.node_id, &now.fingerprint)
            .await?;
        if hash != expected {
            return Err(summary_stale());
        }
        Ok(())
    }

    /// The keyed hash of `fingerprint` (module docs).
    async fn summary_hash(
        &self,
        tenant: TenantId,
        app: NodeId,
        fingerprint: &Value,
    ) -> Result<String> {
        let secrets = self
            .secrets()
            .ok_or_else(|| Error::Internal("the app secrets are not installed".into()))?;
        let mut h = blake3::Hasher::new_keyed(&secrets.summary_key(tenant, app).await?);
        h.update(SUMMARY_HASH_VERSION);
        h.update(&canonical(fingerprint));
        Ok(format!("blake3:{}", h.finalize().to_hex()))
    }

    /// What publishing `dep` changes against the live deployment of `app` (module docs).
    pub(crate) async fn compute_publish_changes(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        mode: ChangesMode<'_>,
    ) -> Result<ComputedChanges> {
        let tenant = ctx.tenant;
        let (release_kind_opt, release_kind_str) = match mode {
            // An approval of the live deployment is refused, as a release of it.
            ChangesMode::Approval { .. } => release_kind_of(dep)?,
            ChangesMode::Review { .. } => summary_release_kind(app, dep)?,
        };
        let manifest = match mode {
            ChangesMode::Approval { .. } => dep.manifest.clone().unwrap_or(Value::Null),
            ChangesMode::Review { .. } => dep.manifest.clone().ok_or_else(|| {
                Error::Api(
                    ApiError::new(
                        ErrorCode::Conflict,
                        "this deployment has no app.yaml yet; wait until it is ready",
                    )
                    .with_hint("wait for the preview to finish"),
                )
            })?,
        };
        let live = match app.live_deployment_id {
            Some(live_id) => {
                self.deps
                    .store
                    .get_deployment(tenant, app.node_id, live_id)
                    .await?
            }
            None => None,
        };
        let live_source = live.as_ref().and_then(source_folder);
        let live_manifest = live.as_ref().and_then(|d| d.manifest.as_ref());

        if matches!(mode, ChangesMode::Approval { .. }) {
            refuse_unshown_events(&manifest, live_manifest)?;
        }

        let live_rows = self.live_binding_rows(tenant, app).await?;

        let spec_of = |m: Option<&Value>, name: &str| {
            m.and_then(|m| m.get("bindings"))
                .and_then(|b| b.get(name))
                .cloned()
        };
        let binding_names = |m: Option<&Value>| -> Vec<String> {
            let mut names: Vec<String> = m
                .and_then(|m| m.get("bindings"))
                .and_then(Value::as_object)
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            names.sort();
            names
        };
        let (new_names, old_names) = (binding_names(Some(&manifest)), binding_names(live_manifest));

        let mut hidden = HiddenTracker::default();
        let mut seen = SeenNodes::default();
        let mut readable_targets: BTreeMap<String, NodeId> = BTreeMap::new();
        let mut bindings_removed_details: Vec<Value> = Vec::new();
        let mut fingerprint_bindings: BTreeMap<String, Value> = BTreeMap::new();

        let (
            bindings_added,
            bindings_removed,
            bound_bindings,
            migrations_json,
            planned_columns_json,
            unconfirmed_columns,
            migrations_fingerprint,
        ) = match mode {
            ChangesMode::Approval { .. } => {
                // The new side is the plan that the release will grant, with the publisher's right
                // and on the targets that the deployment recorded (a database branch as its
                // source); the old side is what the live principal holds now. A binding is removed
                // and added again when its spec or its grant differs, also when one side has no
                // grant (a restored app has no live rows; Kimi W-3b, 1 and its re-checks).
                let planned = self
                    .check_publish_bindings(ctx, app.node_id, dep.id, &manifest)
                    .await?;
                let (new_side, old_side) = binding_sides(&planned, &live_rows);
                let differs = |name: &str| {
                    spec_of(live_manifest, name) != spec_of(Some(&manifest), name)
                        || old_side.get(name) != new_side.get(name)
                };
                let mut removed: Vec<String> = old_names
                    .iter()
                    .chain(old_side.keys())
                    .filter(|n| differs(n))
                    .cloned()
                    .collect();
                removed.sort();
                removed.dedup();
                let added: Vec<Value> = planned
                    .iter()
                    .filter(|r| new_names.contains(&r.name) && differs(&r.name))
                    .map(|r| {
                        json!({
                            "name": r.name,
                            "kind": match r.kind {
                                ResolvedKind::Api => "api",
                                _ => "node",
                            },
                            "target_node_id": r.target,
                            "role": r.role,
                            "api": r.api,
                            "scopes": r.scopes,
                            "granted_by": ctx.actor,
                        })
                    })
                    .collect();
                let bound = bound_of(&new_side, &old_side);
                let (migs, cols, unconf) = if release_kind_opt == Some(ReleaseKind::Publish)
                    && has_migrations(&manifest)
                {
                    self.plan_approval_migrations(ctx, dep, &manifest, &planned)
                        .await?
                } else {
                    (Vec::new(), Vec::new(), 0)
                };
                (added, removed, bound, migs, cols, unconf, Vec::new())
            }
            ChangesMode::Review { migrations, .. } => {
                let recorded_targets = self.recorded_targets(ctx, app, dep, &manifest).await?;
                // The path of a binding resolves with the user's right, as in the publish.
                let user_ctx = Context {
                    scope: None,
                    ..ctx.clone()
                };
                let (_, old_side) = binding_sides(&[], &live_rows);
                let live_by_name: BTreeMap<&str, &BindingRow> =
                    live_rows.iter().map(|b| (b.name.as_str(), b)).collect();

                let mut added: Vec<Value> = Vec::new();
                let mut removed: Vec<String> = Vec::new();
                let mut new_side_map: BTreeMap<String, Value> = BTreeMap::new();

                for name in &new_names {
                    let Some(spec) = spec_of(Some(&manifest), name) else {
                        continue;
                    };
                    let reference = spec.get("node").and_then(Value::as_str).unwrap_or_default();
                    let recorded = recorded_targets.get(name).copied();
                    let target = self
                        .seen_target(ctx, &user_ctx, app.node_id, reference, recorded, &mut seen)
                        .await?;
                    let is_api = spec.get("api").and_then(Value::as_str).is_some();

                    if let Some((target, target_name)) = target {
                        readable_targets.insert(name.clone(), target);
                        let grant = manifest_binding_grant(target, &spec);
                        fingerprint_bindings.insert(name.clone(), grant.clone());
                        new_side_map.insert(name.clone(), grant.clone());
                        let differs = spec_of(live_manifest, name) != Some(spec.clone())
                            || old_side.get(name) != Some(&grant);
                        if differs {
                            added.push(json!({
                                "name": name,
                                "kind": if is_api { "api" } else { "node" },
                                "target_node_id": target,
                                "target_name": target_name,
                                "role": grant["role"],
                                "api": grant["api"],
                                "scopes": grant["scopes"],
                                "granted_by": ctx.actor,
                            }));
                            if old_names.contains(name) || old_side.contains_key(name) {
                                removed.push(name.clone());
                            }
                        }
                    } else {
                        // Caller cannot view this binding's target (or it could not be resolved).
                        // Compare internally against live rows so an unchanged binding (such as an
                        // unchanged database branch) is not falsely flagged as changed or hidden.
                        let internal_grant = recorded.map(|id| manifest_binding_grant(id, &spec));
                        fingerprint_bindings.insert(
                            name.clone(),
                            internal_grant
                                .clone()
                                .unwrap_or_else(|| json!({ "unresolved": spec })),
                        );
                        let unchanged = match (&internal_grant, old_side.get(name)) {
                            (Some(new_g), Some(old_g)) => {
                                spec_of(live_manifest, name) == Some(spec.clone()) && new_g == old_g
                            }
                            _ => false,
                        };
                        if !unchanged {
                            if is_api {
                                hidden.add("api_binding", "app_manager", 1);
                            } else {
                                hidden.add("binding", "target_owner", 1);
                            }
                        }
                    }
                }

                // Purely removed bindings (in live manifest or live rows, not in new manifest).
                let old_only: BTreeSet<String> = old_names
                    .iter()
                    .chain(old_side.keys())
                    .filter(|n| !new_names.contains(*n))
                    .cloned()
                    .collect();
                for name in old_only {
                    if let Some(old_row) = live_by_name.get(name.as_str()) {
                        match self
                            .node_name(ctx, old_row.target_node_id, &mut seen)
                            .await?
                        {
                            Some(target_name) => {
                                removed.push(name.clone());
                                bindings_removed_details
                                    .push(removed_detail(old_row, &target_name));
                            }
                            None => {
                                hidden.add("binding_removed", ask_of(old_row), 1);
                            }
                        }
                    } else if let Some(old_spec) = spec_of(live_manifest, &name) {
                        let reference = old_spec
                            .get("node")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let is_api = old_spec.get("api").and_then(Value::as_str).is_some();
                        let target = self
                            .seen_target(ctx, &user_ctx, app.node_id, reference, None, &mut seen)
                            .await?;
                        match target {
                            Some((target, target_name)) => {
                                let grant = manifest_binding_grant(target, &old_spec);
                                removed.push(name.clone());
                                bindings_removed_details.push(json!({
                                    "name": name,
                                    "kind": if is_api { "api" } else { "node" },
                                    "target_node_id": target,
                                    "target_name": target_name,
                                    "role": grant["role"],
                                    "api": grant["api"],
                                    "scopes": grant["scopes"],
                                }));
                            }
                            None => {
                                let ask = if is_api {
                                    "app_manager"
                                } else {
                                    "target_owner"
                                };
                                hidden.add("binding_removed", ask, 1);
                            }
                        }
                    }
                }
                removed.sort();
                removed.dedup();
                let bound = bound_of(&new_side_map, &old_side);

                let known = match migrations {
                    SummaryMigrations::Read => Some(None),
                    SummaryMigrations::Known(m) => Some(Some(m)),
                    SummaryMigrations::LeftOut => None,
                };
                let mig_plan = match known {
                    Some(known)
                        if release_kind_opt == Some(ReleaseKind::Publish)
                            && has_migrations(&manifest) =>
                    {
                        self.plan_review_migrations(
                            ctx,
                            dep,
                            &manifest,
                            &recorded_targets,
                            &readable_targets,
                            known,
                        )
                        .await?
                    }
                    _ => ReviewMigrationsPlan::default(),
                };
                hidden.add("migrations", "database_manager", mig_plan.hidden_databases);
                (
                    added,
                    removed,
                    bound,
                    mig_plan.migrations,
                    mig_plan.planned_columns,
                    mig_plan.unconfirmed_columns,
                    mig_plan.fingerprint,
                )
            }
        };

        let role_names = |m: Option<&Value>| -> Vec<String> {
            m.and_then(|m| m.get("roles"))
                .and_then(Value::as_object)
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default()
        };
        let (new_roles, old_roles) = (role_names(Some(&manifest)), role_names(live_manifest));

        let unconfirmed_telemetry_fields = match self.privacy_suggestions() {
            Some(p) => p.count_unconfirmed(tenant, app.node_id).await?,
            None => 0,
        };
        let (new_secrets, old_secrets) =
            (secret_names(Some(&manifest)), secret_names(live_manifest));
        let secrets_added: Vec<&String> = new_secrets.difference(&old_secrets).collect();
        let secrets_removed: Vec<&String> = old_secrets.difference(&new_secrets).collect();
        // Approval requests check live secrets before asking (`check_live_secrets`); in Review
        // mode we report every missing entered secret by name only (never values).
        let secrets_missing = match mode {
            ChangesMode::Approval { .. } => Vec::new(),
            ChangesMode::Review { .. } => {
                self.missing_live_secrets(tenant, app.node_id, &manifest)
                    .await?
            }
        };

        let raw_crossed = match (release_kind_opt, mode) {
            (Some(ReleaseKind::Rollback), ChangesMode::Review { .. })
            | (Some(ReleaseKind::Rollback), ChangesMode::Approval { force: true }) => {
                self.rollback_crossed_runs(tenant, app.node_id, dep).await?
            }
            _ => Vec::new(),
        };

        let raw_source = changed_pair(live_source.as_ref(), source_folder(dep).as_ref());
        let (source_val, source_names) = match mode {
            ChangesMode::Approval { .. } => (raw_source.clone(), None),
            ChangesMode::Review { .. } => {
                self.redact_source_pair(ctx, &raw_source, &mut seen, &mut hidden)
                    .await?
            }
        };

        let public_access = match mode {
            ChangesMode::Approval { .. } => None,
            ChangesMode::Review { .. } => {
                Some(self.compute_public_access(ctx, app, dep, &manifest).await?)
            }
        };

        let mut changes = json!({
            "bindings_added": bindings_added,
            "bindings_removed": bindings_removed,
            "roles_added": new_roles.iter().filter(|r| !old_roles.contains(r)).collect::<Vec<_>>(),
            "roles_removed": old_roles.iter().filter(|r| !new_roles.contains(r)).collect::<Vec<_>>(),
            "roles_changed": roles_changed(&manifest, live_manifest),
            "runtime": changed_pair(
                live_manifest.and_then(|m| m.get("runtime")),
                manifest.get("runtime"),
            ),
            "source": source_val,
            "egress": egress_changed(&manifest, live_manifest),
            "jobs_changed": jobs_changed(&manifest, live_manifest),
            "apis_changed": apis_changed(&manifest, live_manifest),
            "secrets_added": secrets_added,
            "secrets_removed": secrets_removed,
            "secrets_missing": secrets_missing,
            "migrations": migrations_json,
            "planned_columns": planned_columns_json,
            "unconfirmed_telemetry_fields": unconfirmed_telemetry_fields,
            "unconfirmed_columns": unconfirmed_columns,
        });

        match mode {
            ChangesMode::Approval { .. } => {
                // Both keys are left out otherwise, so a request and its use must agree on
                // `force` ([`super::approvals::check_bound`], review W-3a-m 1, Kimi 7).
                if !raw_crossed.is_empty() {
                    changes["force"] = json!(true);
                    changes["force_across"] = json!(raw_crossed);
                }
            }
            ChangesMode::Review { .. } => {
                // Not in an approval: there [`refuse_unshown_events`] refuses such a change.
                changes["subscriptions_changed"] =
                    json!(subscriptions_changed(&manifest, live_manifest));
                changes["bindings_removed_details"] = Value::Array(bindings_removed_details);
                if let Some(names) = source_names {
                    changes["source_names"] = names;
                }
                if let Some(pa) = &public_access {
                    changes["public_access"] = pa.clone();
                }
                changes["force_required"] = json!(!raw_crossed.is_empty());
                if !raw_crossed.is_empty() {
                    let visible = self
                        .redact_crossed_runs(ctx, &raw_crossed, &mut seen, &mut hidden)
                        .await?;
                    changes["force_across"] = json!(visible);
                }
                changes["hidden"] = json!(hidden.into_vec());
            }
        }

        let fingerprint = match mode {
            ChangesMode::Approval { .. } => Value::Null,
            ChangesMode::Review { trash_seq, .. } => json!({
                "deployment_id": dep.id,
                "archive_hash": hex::encode(dep.archive.content_hash),
                "manifest_hash": hex::encode(manifest_hash(&manifest)),
                "live_deployment_id": app.live_deployment_id,
                "trash_seq": trash_seq,
                "bindings": fingerprint_bindings,
                "live_bindings": binding_sides(&[], &live_rows).1,
                "secrets_missing": secrets_missing,
                "migrations": migrations_fingerprint,
                // With the class that each column has now, as an approval (T-595).
                "planned_columns": changes["planned_columns"],
                "crossed_runs": raw_crossed,
                "public_access": public_access,
            }),
        };
        Ok(ComputedChanges {
            changes,
            bound_bindings,
            manifest_hash: manifest_hash(&manifest),
            fingerprint,
            release_kind: release_kind_str,
        })
    }

    /// The targets that `dep` recorded for its bindings, by name; a database branch as its source.
    async fn recorded_targets(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        manifest: &Value,
    ) -> Result<BTreeMap<String, NodeId>> {
        if !has_bindings(manifest) {
            return Ok(BTreeMap::new());
        }
        let rows = self
            .deps
            .store
            .list_bindings(
                ctx.tenant,
                &BindingQuery {
                    app: Some(app.node_id),
                    deployment: Some(dep.id),
                    limit: 500,
                    ..Default::default()
                },
            )
            .await?;
        let sources = self.branch_sources(ctx.tenant, &rows).await?;
        Ok(rows
            .into_iter()
            .filter(|b| matches!(b.kind, BindingKind::Node | BindingKind::Api))
            .map(|b| (b.name, b.target_node_id))
            .chain(sources)
            .collect())
    }

    /// What publishing `dep` as `ctx` does to the public access and the public role of the app, by
    /// the rules of [`AppService::apply_manifest_access`]. Whether the space may have public apps is
    /// checked last: only its owners and admins learn it.
    pub(crate) async fn compute_public_access(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        manifest: &Value,
    ) -> Result<Value> {
        let first_publish = app.live_deployment_id.is_none();
        let app_is_public = app.settings.access == Access::Public;
        let manifest_asks_public =
            manifest.get("access").and_then(Value::as_str) == Some(Access::Public.as_str());
        let manifest_public_role = manifest
            .get("public_role")
            .and_then(Value::as_str)
            .filter(|r| valid_role_name(r) && manifest_roles(manifest).iter().any(|m| m.name == *r))
            .map(str::to_string);

        // Only the first publish takes them from app.yaml.
        let reads_yaml = first_publish && (manifest_asks_public || manifest_public_role.is_some());
        let by_person = reads_yaml
            && ctx.actor.is_user()
            && dep.created_by.is_user()
            // Never "it stays private" because a version could not be read.
            && self.manifest_by_person_checked(ctx, &dep.source).await?;
        let has_manage = if by_person {
            let d = &self.deps;
            match authz::require(&*d.authz, &*d.nodes, ctx, app.node_id, Role::Manage).await {
                Ok(_) => true,
                Err(Error::Api(e))
                    if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
                {
                    false
                }
                // Never "it stays private" because the right could not be read.
                Err(e) => return Err(e),
            }
        } else {
            false
        };

        let mut opens_public = false;
        let mut blocked_reason: Option<&'static str> = None;

        if first_publish && !app_is_public && manifest_asks_public {
            if !by_person {
                blocked_reason = Some("by_agent");
            } else if !has_manage {
                blocked_reason = Some("no_manage");
            } else {
                let role = self.tenant_role(ctx).await?;
                if !matches!(role, Some(MemberRole::Owner | MemberRole::Admin)) {
                    blocked_reason = Some("not_admin");
                } else {
                    let approved = self
                        .deps
                        .store
                        .tenant_settings(ctx.tenant)
                        .await?
                        .is_some_and(|t| t.public_apps_approved);
                    if !approved {
                        blocked_reason = Some("not_approved");
                    } else {
                        opens_public = true;
                    }
                }
            }
        }

        let (public_role, public_role_added) = if let Some(existing) = &app.settings.public_role {
            let declared = manifest_roles(manifest).iter().any(|m| m.name == *existing);
            (declared.then(|| existing.clone()), None)
        } else if first_publish && let Some(role) = manifest_public_role {
            // `apply_manifest_access` applies `public_role` when person-authorship and `manage`
            // pass AND any requested `access: public` is not refused.
            let access_blocked = !app_is_public && manifest_asks_public && !opens_public;
            if by_person && has_manage && !access_blocked {
                (Some(role.clone()), Some(role))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        Ok(json!({
            "first_publish": first_publish,
            "app_is_public": app_is_public,
            "manifest_asks_public": manifest_asks_public,
            "opens_public": opens_public,
            "blocked_reason": blocked_reason,
            "public_role": public_role,
            "public_role_added": public_role_added,
        }))
    }

    /// The `changes` of an approval request for the caller of `ctx` (module docs). `seen`: the nodes
    /// that the same answer read before.
    pub(crate) async fn approval_changes_for(
        &self,
        ctx: &Context,
        row: &ApprovalRow,
        at: OffsetDateTime,
        seen: &mut SeenNodes,
    ) -> Result<Value> {
        let mut changes = row.changes.clone();
        if !changes.is_object() {
            return Ok(changes);
        }
        let mut hidden = HiddenTracker::default();
        let list = |changes: &Value, key: &str| -> Vec<Value> {
            changes
                .get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        // Later the live version is another one, and its rows say nothing about this request.
        let open = matches!(status_at(row, at), "pending" | "approved");

        let mut added = list(&changes, "bindings_added");
        for b in &mut added {
            let name = match id_of(b, "target_node_id") {
                Some(id) => self.node_name(ctx, id, seen).await?,
                None => None,
            };
            match name {
                Some(name) => b["target_name"] = json!(name),
                None if b.get("kind").and_then(Value::as_str) == Some("api") => {
                    hidden.add("api_binding", "app_manager", 1);
                }
                None => hidden.add("binding", "target_owner", 1),
            }
        }
        let gone: Vec<Value> = list(&changes, "bindings_removed")
            .into_iter()
            .filter(|name| !added.iter().any(|b| b.get("name") == Some(name)))
            .collect();
        changes["bindings_added"] = Value::Array(added);

        if open {
            let app = self.deps.store.get_app(ctx.tenant, row.app_node_id).await?;
            if let (Some(app), false) = (&app, gone.is_empty()) {
                let live = self.live_binding_rows(ctx.tenant, app).await?;
                let mut details = Vec::new();
                for b in live.iter().filter(|b| gone.contains(&json!(b.name))) {
                    match self.node_name(ctx, b.target_node_id, seen).await? {
                        Some(name) => details.push(removed_detail(b, &name)),
                        None => hidden.add("binding_removed", ask_of(b), 1),
                    }
                }
                changes["bindings_removed_details"] = Value::Array(details);
            }
            let dep = self
                .deps
                .store
                .get_deployment(ctx.tenant, row.app_node_id, row.deployment_id)
                .await?;
            if let (Some(app), Some(dep)) = (&app, &dep)
                && let Some(manifest) = dep.manifest.as_ref()
            {
                // The agent publishes, not the reader.
                let agent = Context {
                    tenant: ctx.tenant,
                    actor: row.requested_by,
                    scope: None,
                    idempotency_key: None,
                };
                changes["public_access"] = self
                    .compute_public_access(&agent, app, dep, manifest)
                    .await?;
            }
        }

        let source = changes.get("source").cloned().unwrap_or(Value::Null);
        let (_, names) = self
            .redact_source_pair(ctx, &source, seen, &mut hidden)
            .await?;
        if let Some(names) = names {
            changes["source_names"] = names;
        }

        let mut hidden_dbs: BTreeSet<NodeId> = BTreeSet::new();
        for key in ["migrations", "planned_columns"] {
            let mut visible = Vec::new();
            for item in list(&changes, key) {
                match id_of(&item, "database_id") {
                    Some(id) if self.node_name(ctx, id, seen).await?.is_none() => {
                        hidden_dbs.insert(id);
                    }
                    _ => visible.push(item),
                }
            }
            if key == "planned_columns" {
                changes["unconfirmed_columns"] = json!(visible.len());
            }
            changes[key] = Value::Array(visible);
        }
        hidden.add("migrations", "database_manager", hidden_dbs.len());

        let crossed = list(&changes, "force_across");
        if !crossed.is_empty() {
            // The runs stay as the request stored them: `manage` on their databases is not needed
            // to approve, so a page that does not know `hidden` must still show them.
            self.redact_crossed_runs(ctx, &crossed, seen, &mut hidden)
                .await?;
            changes["force_required"] = json!(true);
        }
        changes["hidden"] = json!(hidden.into_vec());
        Ok(changes)
    }

    /// The name of node `id` when `ctx` may see it (with the scope of an agent): `None` when it is
    /// gone, in the trash, or not for the caller. A failed read is an error, never "hidden".
    async fn node_name(
        &self,
        ctx: &Context,
        id: NodeId,
        seen: &mut SeenNodes,
    ) -> Result<Option<String>> {
        if let Some(known) = seen.0.get(&id) {
            return Ok(known.clone());
        }
        let name = match self.deps.nodes.get(ctx, id).await {
            Ok(n) => n.trashed_at.is_none().then_some(n.name),
            Err(Error::Api(e))
                if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
            {
                None
            }
            Err(e) => return Err(e),
        };
        seen.0.insert(id, name.clone());
        Ok(name)
    }

    /// The target of a binding and its name, when `ctx` may see it: the `recorded` node, else what
    /// `reference` names for the user of `user_ctx` (as [`Self::resolve_target`]).
    async fn seen_target(
        &self,
        ctx: &Context,
        user_ctx: &Context,
        app: NodeId,
        reference: &str,
        recorded: Option<NodeId>,
        seen: &mut SeenNodes,
    ) -> Result<Option<(NodeId, String)>> {
        let id = match recorded {
            Some(id) => id,
            None => match self.resolve_target(user_ctx, app, reference, None).await? {
                Some(n) => n.id,
                None => return Ok(None),
            },
        };
        Ok(self.node_name(ctx, id, seen).await?.map(|name| (id, name)))
    }

    /// The source change when `ctx` may see both folders, with their names; else nothing, and a
    /// hidden change.
    async fn redact_source_pair(
        &self,
        ctx: &Context,
        source: &Value,
        seen: &mut SeenNodes,
        hidden: &mut HiddenTracker,
    ) -> Result<(Value, Option<Value>)> {
        if source.is_null() {
            return Ok((Value::Null, None));
        }
        if let (Some(from), Some(to)) = (id_of(source, "from"), id_of(source, "to")) {
            let from = self.node_name(ctx, from, seen).await?;
            let to = self.node_name(ctx, to, seen).await?;
            if let (Some(from), Some(to)) = (from, to) {
                return Ok((source.clone(), Some(json!({ "from": from, "to": to }))));
            }
        }
        hidden.add("source", "app_manager", 1);
        Ok((Value::Null, None))
    }

    /// The runs of `crossed` on databases that `ctx` may see; the other databases are counted.
    async fn redact_crossed_runs(
        &self,
        ctx: &Context,
        crossed: &[Value],
        seen: &mut SeenNodes,
        hidden: &mut HiddenTracker,
    ) -> Result<Vec<Value>> {
        let mut visible = Vec::with_capacity(crossed.len());
        let mut hidden_dbs: BTreeSet<Option<NodeId>> = BTreeSet::new();
        for run in crossed {
            let id = id_of(run, "database_id");
            let name = match id {
                Some(id) => self.node_name(ctx, id, seen).await?,
                None => None,
            };
            if name.is_some() {
                visible.push(run.clone());
            } else {
                hidden_dbs.insert(id);
            }
        }
        hidden.add("rollback_migrations", "database_manager", hidden_dbs.len());
        Ok(visible)
    }
}

/// The node ID at `key` of `v`.
fn id_of(v: &Value, key: &str) -> Option<NodeId> {
    let id = v.get(key)?.as_str()?;
    Uuid::parse_str(id).ok().map(NodeId)
}

/// An entry of `bindings_removed_details` for the live row `b`.
fn removed_detail(b: &BindingRow, target_name: &str) -> Value {
    json!({
        "name": b.name,
        "kind": if b.kind == BindingKind::Api { "api" } else { "node" },
        "target_node_id": b.target_node_id,
        "target_name": target_name,
        "role": b.role,
        "api": b.api,
        "scopes": b.scopes,
    })
}

/// Whom to ask about the target of `b`.
fn ask_of(b: &BindingRow) -> &'static str {
    if b.kind == BindingKind::Api {
        "app_manager"
    } else {
        "target_owner"
    }
}
