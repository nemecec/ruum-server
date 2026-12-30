//! Server-computed publish change summaries for web apps (backlog S-107).
//!
//! One function ([`AppService::compute_publish_changes`]) computes what publishing a deployment
//! changes against the live deployment for **both** ways an app goes live:
//!
//! 1. **An agent's publish approval** ([`ChangesMode::Approval`], called by
//!    [`AppService::requested`] in [`super::approvals`]): produces the exact `CHANGE_KEYS`
//!    payload, `bound_bindings`, and `manifest_hash` that `app_approvals` binds to (keeping
//!    `BOUND_VERSION` and `REVIEW_RULES` unchanged).
//! 2. **A person's publish review** ([`ChangesMode::Review`], called by
//!    [`AppService::publish_changes`] for `GET /v1/apps/{node_id}/deployments/{deployment_id}/changes`
//!    and verified again by `publishAppDeployment` via `summary_hash`): produces the caller-safe
//!    change summary plus `public_access`, `hidden`, `force_required`, `bindings_removed_details`,
//!    `source_names`, and `summary_hash`.
//!
//! # Privacy for callers with fewer rights
//!
//! A caller with `edit` on the app may lack `view` on a binding target, a bound database, or a
//! source folder. Neither `getAppDeploymentChanges` nor `getAppApproval` / `listAppApprovals`
//! ever leaks a name, node ID, database ID, migration name, or column name that the caller may
//! not read. Instead, unreadable changes are stripped and replaced by entries in `changes.hidden`
//! (`{ kind, count, ask }`) saying that something changes that they cannot see and whom to ask.
//! Unchanged bindings (including preview `database_branch` rows whose source matches the live
//! database) are compared on the server without revealing unreadable targets and are never
//! falsely reported as changes.

#[cfg(test)]
mod tests;

use super::approvals::{manifest_hash, refuse_unshown_events};
use super::bindings::{Resolved, ResolvedKind, has_bindings};
use super::deployments::canonical;
use super::deployments::preview_migrations::has_migrations;
use super::roles::{manifest_roles, valid_role_name};
use super::settings::Access;
use super::store::{
    AppRow, ApprovalRow, BindingKind, BindingQuery, BindingRow, DeploymentRow, DeploymentState,
    Environment, ReleaseKind,
};
use super::{AppService, refuse_share_link};
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::tenants::MemberRole;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
use uuid::Uuid;

/// Domain prefix for `summary_hash` (changes when the publish fingerprint inputs change).
const SUMMARY_HASH_VERSION: &[u8] = b"ruum publish summary 1\n";

/// How [`AppService::compute_publish_changes`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangesMode {
    /// Agent approval request / bound verification (`approvals::requested`): fails closed on
    /// unreadable bindings, unshown events, or migration checks, and keeps the exact stored
    /// `CHANGE_KEYS` shape.
    Approval,
    /// Person's publish summary (`getAppDeploymentChanges`) and `summary_hash` re-check on
    /// `publishAppDeployment`: redacts unreadable targets, databases, and source folders into
    /// `hidden` instead of leaking or failing with 403.
    Review,
}

/// One grouped redaction notice in `changes.hidden`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HiddenChange {
    pub kind: &'static str,
    pub count: usize,
    pub ask: &'static str,
}

/// Outcome of computing what publishing a deployment changes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComputedChanges {
    pub changes: Value,
    pub bound_bindings: Value,
    pub manifest_hash: [u8; 32],
    pub summary_hash: String,
    pub release_kind: &'static str,
    pub live_deployment_id: Option<Uuid>,
}

/// Response of `getAppDeploymentChanges` (`AppPublishSummary`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PublishSummary {
    pub deployment_id: Uuid,
    pub live_deployment_id: Option<Uuid>,
    pub release_kind: &'static str,
    pub summary_hash: String,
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
    if app.live_deployment_id == Some(dep.id)
        && dep.environment == Environment::Live
        && dep.state == DeploymentState::Live
    {
        return Ok((None, "live"));
    }
    match (dep.environment, dep.state) {
        (Environment::Preview, DeploymentState::Ready) => Ok((Some(ReleaseKind::Publish), "publish")),
        (Environment::Live, DeploymentState::Superseded | DeploymentState::RolledBack) => {
            Ok((Some(ReleaseKind::Rollback), "rollback"))
        }
        _ => Err(Error::Api(
            ApiError::new(
                ErrorCode::Conflict,
                format!(
                    "a {} deployment in state {} cannot go live",
                    dep.environment.as_str(),
                    dep.state.as_str()
                ),
            )
            .with_hint("publish a ready preview, or an earlier live deployment"),
        )),
    }
}

fn hex_of(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

// ---------------------------------------------------------------------------- the service

impl AppService {
    /// `GET /v1/apps/{node_id}/deployments/{deployment_id}/changes`
    /// (`getAppDeploymentChanges`).
    ///
    /// Needs `edit` on the app (share links refused). Returns the caller-safe publish change
    /// summary and a `summary_hash` that `publishAppDeployment` can verify before going live.
    pub async fn publish_changes(
        &self,
        ctx: &Context,
        app_id: NodeId,
        deployment_id: Uuid,
        force: bool,
    ) -> Result<PublishSummary> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app_id).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app_id, Role::Edit).await?;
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
            .compute_publish_changes(ctx, &app, &dep, force, trash_seq, ChangesMode::Review)
            .await?;
        Ok(PublishSummary {
            deployment_id: dep.id,
            live_deployment_id: computed.live_deployment_id,
            release_kind: computed.release_kind,
            summary_hash: computed.summary_hash,
            changes: computed.changes,
        })
    }

    /// Verifies that `expected_hash` matches what publishing `dep` on `app` would change now.
    /// Returns `409 summary_stale` if anything changed since the summary was computed.
    pub(crate) async fn verify_publish_summary_hash(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        force: bool,
        trash_seq: i64,
        expected_hash: &str,
    ) -> Result<()> {
        let computed = self
            .compute_publish_changes(ctx, app, dep, force, trash_seq, ChangesMode::Review)
            .await?;
        if computed.summary_hash != expected_hash {
            return Err(summary_stale());
        }
        Ok(())
    }

    /// The single core function that computes what publishing `dep` changes against the live
    /// deployment of `app`, used by both agent approval requests ([`ChangesMode::Approval`]) and
    /// person publish summaries / re-checks ([`ChangesMode::Review`]).
    pub(crate) async fn compute_publish_changes(
        &self,
        ctx: &Context,
        app: &AppRow,
        dep: &DeploymentRow,
        force: bool,
        trash_seq: i64,
        mode: ChangesMode,
    ) -> Result<ComputedChanges> {
        let tenant = ctx.tenant;
        let (release_kind_opt, release_kind_str) = summary_release_kind(app, dep)?;
        let manifest = match mode {
            ChangesMode::Approval => dep.manifest.clone().unwrap_or(Value::Null),
            ChangesMode::Review => dep.manifest.clone().ok_or_else(|| {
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

        if mode == ChangesMode::Approval {
            refuse_unshown_events(&manifest, live_manifest)?;
        }

        let live_rows = if app.live_deployment_id.is_some() {
            self.deps
                .store
                .list_bindings(
                    tenant,
                    &BindingQuery {
                        principal: Some(app.node_id.0),
                        active_only: true,
                        limit: 500,
                        ..Default::default()
                    },
                )
                .await?
        } else {
            Vec::new()
        };

        let dep_rows = if has_bindings(&manifest) {
            self.deps
                .store
                .list_bindings(
                    tenant,
                    &BindingQuery {
                        app: Some(app.node_id),
                        deployment: Some(dep.id),
                        limit: 500,
                        ..Default::default()
                    },
                )
                .await?
        } else {
            Vec::new()
        };
        let branch_sources = self.branch_sources(tenant, &dep_rows).await?;
        let recorded_targets: BTreeMap<String, NodeId> = dep_rows
            .iter()
            .filter(|b| matches!(b.kind, BindingKind::Node | BindingKind::Api))
            .map(|b| (b.name.clone(), b.target_node_id))
            .chain(branch_sources.into_iter())
            .collect();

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
        let (new_names, old_names) = (
            binding_names(Some(&manifest)),
            binding_names(live_manifest),
        );

        let user_ctx = Context {
            scope: None,
            ..ctx.clone()
        };
        let mut hidden = HiddenTracker::default();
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
            ChangesMode::Approval => {
                let planned = if has_bindings(&manifest) {
                    self.check_bindings(
                        ctx,
                        app.node_id,
                        &manifest,
                        Environment::Live,
                        &recorded_targets,
                    )
                    .await?
                } else {
                    Vec::new()
                };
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
                let (migs, cols, unconf) =
                    if release_kind_opt == Some(ReleaseKind::Publish) && has_migrations(&manifest) {
                        self.plan_approval_migrations(ctx, dep, &manifest, &planned)
                            .await?
                    } else {
                        (Vec::new(), Vec::new(), 0)
                    };
                for (name, g) in &new_side {
                    fingerprint_bindings.insert(name.clone(), g.clone());
                }
                (added, removed, bound, migs, cols, unconf, Vec::new())
            }
            ChangesMode::Review => {
                let old_side: BTreeMap<String, Value> = live_rows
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
                let live_by_name: BTreeMap<&str, &BindingRow> =
                    live_rows.iter().map(|b| (b.name.as_str(), b)).collect();

                let mut added: Vec<Value> = Vec::new();
                let mut removed: Vec<String> = Vec::new();
                let mut new_side_map: BTreeMap<String, Value> = BTreeMap::new();
                let mut hidden_names: BTreeSet<String> = BTreeSet::new();

                for name in &new_names {
                    let Some(spec) = spec_of(Some(&manifest), name) else {
                        continue;
                    };
                    let reference = spec.get("node").and_then(Value::as_str).unwrap_or_default();
                    let recorded = recorded_targets.get(name).copied();
                    let viewed_node = match self
                        .resolve_target(&user_ctx, app.node_id, reference, recorded)
                        .await?
                    {
                        Some(n) => self.viewable_node(ctx, n.id).await?,
                        None => None,
                    };
                    let is_api = spec.get("api").and_then(Value::as_str).is_some();

                    if let Some(node) = viewed_node {
                        readable_targets.insert(name.clone(), node.id);
                        let grant = manifest_binding_grant(node.id, &spec);
                        fingerprint_bindings.insert(name.clone(), grant.clone());
                        new_side_map.insert(name.clone(), grant.clone());
                        let differs = spec_of(live_manifest, name) != Some(spec.clone())
                            || old_side.get(name) != Some(&grant);
                        if differs {
                            let api_name = spec.get("api").and_then(Value::as_str);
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
                            let role = if is_api {
                                None
                            } else {
                                match spec.get("role").and_then(Value::as_str) {
                                    Some("view") => Some(Role::View),
                                    Some("edit") => Some(Role::Edit),
                                    _ => None,
                                }
                            };
                            added.push(json!({
                                "name": name,
                                "kind": if is_api { "api" } else { "node" },
                                "target_node_id": node.id,
                                "target_name": node.name,
                                "role": role,
                                "api": api_name,
                                "scopes": scopes,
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
                                spec_of(live_manifest, name) == Some(spec.clone())
                                    && new_g == old_g
                            }
                            _ => false,
                        };
                        if !unchanged {
                            hidden_names.insert(name.clone());
                            if is_api {
                                hidden.add("api_binding", "app_manager", 1);
                            } else {
                                hidden.add("binding", "target_owner", 1);
                            }
                        }
                    }
                }

                // Purely removed bindings (in live manifest or live rows, not in new manifest).
                let mut old_only: BTreeSet<String> = old_names
                    .iter()
                    .chain(old_side.keys())
                    .filter(|n| !new_names.contains(*n) && !hidden_names.contains(*n))
                    .cloned()
                    .collect();
                for name in std::mem::take(&mut old_only) {
                    if let Some(old_row) = live_by_name.get(name.as_str()) {
                        match self.viewable_node(ctx, old_row.target_node_id).await? {
                            Some(node) => {
                                removed.push(name.clone());
                                bindings_removed_details.push(json!({
                                    "name": old_row.name,
                                    "kind": match old_row.kind {
                                        BindingKind::Api => "api",
                                        _ => "node",
                                    },
                                    "target_node_id": old_row.target_node_id,
                                    "target_name": node.name,
                                    "role": old_row.role,
                                    "api": old_row.api,
                                    "scopes": old_row.scopes,
                                }));
                            }
                            None => {
                                let ask = if old_row.kind == BindingKind::Api {
                                    "app_manager"
                                } else {
                                    "target_owner"
                                };
                                hidden.add("binding_removed", ask, 1);
                            }
                        }
                    } else if let Some(old_spec) = spec_of(live_manifest, &name) {
                        let reference = old_spec
                            .get("node")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let is_api = old_spec.get("api").and_then(Value::as_str).is_some();
                        let viewed = match self
                            .resolve_target(&user_ctx, app.node_id, reference, None)
                            .await?
                        {
                            Some(n) => self.viewable_node(ctx, n.id).await?,
                            None => None,
                        };
                        match viewed {
                            Some(node) => {
                                removed.push(name.clone());
                                bindings_removed_details.push(json!({
                                    "name": name,
                                    "kind": if is_api { "api" } else { "node" },
                                    "target_node_id": node.id,
                                    "target_name": node.name,
                                    "role": old_spec.get("role"),
                                    "api": old_spec.get("api"),
                                    "scopes": old_spec.get("scopes").cloned().unwrap_or_else(|| json!([])),
                                }));
                            }
                            None => {
                                let ask = if is_api { "app_manager" } else { "target_owner" };
                                hidden.add("binding_removed", ask, 1);
                            }
                        }
                    }
                }
                removed.sort();
                removed.dedup();
                let bound = bound_of(&new_side_map, &old_side);

                let mig_plan = if release_kind_opt == Some(ReleaseKind::Publish)
                    && has_migrations(&manifest)
                {
                    self.plan_review_migrations(
                        ctx,
                        dep,
                        &manifest,
                        &recorded_targets,
                        &readable_targets,
                    )
                    .await?
                } else {
                    Default::default()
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
            ChangesMode::Approval => Vec::new(),
            ChangesMode::Review => {
                self.missing_live_secrets(tenant, app.node_id, &manifest)
                    .await?
            }
        };

        let raw_crossed = if release_kind_opt == Some(ReleaseKind::Rollback) {
            self.rollback_crossed_runs(tenant, app.node_id, dep).await?
        } else {
            Vec::new()
        };
        let force_required = !raw_crossed.is_empty();

        let raw_source = changed_pair(live_source.as_ref(), source_folder(dep).as_ref());
        let (source_val, source_names) = match mode {
            ChangesMode::Approval => (raw_source.clone(), None),
            ChangesMode::Review => {
                self.redact_source_pair(ctx, &raw_source, &mut hidden)
                    .await?
            }
        };

        let visible_crossed = match mode {
            ChangesMode::Approval => {
                if force {
                    raw_crossed.clone()
                } else {
                    Vec::new()
                }
            }
            ChangesMode::Review => {
                self.redact_crossed_runs(ctx, &raw_crossed, &mut hidden)
                    .await?
            }
        };

        let public_access = if mode == ChangesMode::Review {
            Some(
                self.compute_public_access(ctx, ctx, app, dep, &manifest)
                    .await?,
            )
        } else {
            None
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
            ChangesMode::Approval => {
                if force && !raw_crossed.is_empty() {
                    changes["force"] = json!(true);
                    changes["force_across"] = Value::Array(visible_crossed);
                }
            }
            ChangesMode::Review => {
                changes["bindings_removed_details"] = Value::Array(bindings_removed_details);
                if let Some(names) = source_names {
                    changes["source_names"] = names;
                }
                if let Some(pa) = &public_access {
                    changes["public_access"] = pa.clone();
                }
                changes["force_required"] = json!(force_required);
                if force_required {
                    if force {
                        changes["force"] = json!(true);
                    }
                    changes["force_across"] = Value::Array(visible_crossed);
                }
                changes["hidden"] = json!(hidden.into_vec());
            }
        }

        let dep_manifest_hash = manifest_hash(&manifest);
        let live_manifest_hash = live_manifest.map(manifest_hash);
        let summary_hash = compute_summary_hash(&json!({
            "app_id": app.node_id,
            "deployment_id": dep.id,
            "archive_hash": hex_of(&dep.archive.content_hash),
            "manifest_hash": hex_of(&dep_manifest_hash),
            "live_deployment_id": app.live_deployment_id,
            "live_manifest_hash": live_manifest_hash.as_ref().map(hex_of),
            "release_kind": release_kind_str,
            "force": force,
            "trash_seq": trash_seq,
            "bindings_plan": fingerprint_bindings,
            "live_bindings": live_rows
                .iter()
                .map(|b| (
                    b.name.clone(),
                    grant_json(b.target_node_id, b.role, &b.api, &b.scopes, b.on_behalf_of_user),
                ))
                .collect::<BTreeMap<_, _>>(),
            "secrets_missing": secrets_missing,
            "migrations": migrations_fingerprint,
            "crossed_runs": raw_crossed,
            "public_access": public_access,
        }));

        Ok(ComputedChanges {
            changes,
            bound_bindings,
            manifest_hash: dep_manifest_hash,
            summary_hash,
            release_kind: release_kind_str,
            live_deployment_id: app.live_deployment_id,
        })
    }

    /// Computes what publishing `dep` will do to the app's public access and public role, using
    /// the exact same rules as [`AppService::apply_manifest_access`].
    ///
    /// Checks `by_agent`, `no_manage`, and `not_admin` before `public_apps_approved` so a caller
    /// who is not a space owner/admin never learns the tenant's approval flag.
    pub(crate) async fn compute_public_access(
        &self,
        _viewer_ctx: &Context,
        publisher_ctx: &Context,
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
            .filter(|r| {
                valid_role_name(r) && manifest_roles(manifest).iter().any(|m| m.name == *r)
            })
            .map(str::to_string);

        let by_person = publisher_ctx.actor.is_user()
            && dep.created_by.is_user()
            && self.manifest_by_person(publisher_ctx, &dep.source).await;
        let has_manage = if by_person {
            authz::require(
                &*self.deps.authz,
                &*self.deps.nodes,
                publisher_ctx,
                app.node_id,
                Role::Manage,
            )
            .await
            .is_ok()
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
                let role = self.tenant_role(publisher_ctx).await?;
                if !matches!(role, Some(MemberRole::Owner | MemberRole::Admin)) {
                    blocked_reason = Some("not_admin");
                } else {
                    let approved = self
                        .deps
                        .store
                        .tenant_settings(publisher_ctx.tenant)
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

    /// Renders an [`ApprovalRow`] for the calling viewer (`getAppApproval` and `listAppApprovals`),
    /// enriching readable targets/folders with their names and redacting any binding target,
    /// database, or source folder that the viewer cannot `view` into `changes.hidden`.
    pub(crate) async fn view_approval_for_caller(
        &self,
        ctx: &Context,
        row: &ApprovalRow,
        public_url: &str,
        at: OffsetDateTime,
    ) -> Result<Value> {
        let mut out = super::approvals::view(row, public_url, at);
        let Some(changes) = out.get_mut("changes").and_then(Value::as_object_mut) else {
            return Ok(out);
        };
        let mut hidden = HiddenTracker::default();
        let mut hidden_binding_names: BTreeSet<String> = BTreeSet::new();

        // 1. Redact / enrich `bindings_added`.
        let added = changes
            .get("bindings_added")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut visible_added = Vec::with_capacity(added.len());
        for mut item in added {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let is_api = item.get("kind").and_then(Value::as_str) == Some("api");
            let target = item
                .get("target_node_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .map(NodeId);
            match target {
                Some(id) => match self.viewable_node(ctx, id).await? {
                    Some(node) => {
                        item["target_name"] = json!(node.name);
                        visible_added.push(item);
                    }
                    None => {
                        hidden_binding_names.insert(name);
                        if is_api {
                            hidden.add("api_binding", "app_manager", 1);
                        } else {
                            hidden.add("binding", "target_owner", 1);
                        }
                    }
                },
                None => {
                    hidden_binding_names.insert(name);
                    hidden.add("binding", "target_owner", 1);
                }
            }
        }
        changes.insert("bindings_added".into(), Value::Array(visible_added));

        // 2. Redact / enrich `bindings_removed`.
        let removed: Vec<String> = changes
            .get("bindings_removed")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let added_names: BTreeSet<String> = changes
            .get("bindings_added")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        let live_rows = if !removed.is_empty() {
            self.deps
                .store
                .list_bindings(
                    ctx.tenant,
                    &BindingQuery {
                        principal: Some(row.app_node_id.0),
                        active_only: true,
                        limit: 500,
                        ..Default::default()
                    },
                )
                .await?
        } else {
            Vec::new()
        };
        let live_by_name: BTreeMap<&str, &BindingRow> =
            live_rows.iter().map(|b| (b.name.as_str(), b)).collect();
        let mut visible_removed: Vec<String> = Vec::new();
        let mut removed_details: Vec<Value> = Vec::new();
        for name in removed {
            if hidden_binding_names.contains(&name) {
                continue;
            }
            if added_names.contains(&name) {
                // Binding was changed and its new target is readable to the viewer.
                visible_removed.push(name);
                continue;
            }
            if let Some(old_row) = live_by_name.get(name.as_str()) {
                match self.viewable_node(ctx, old_row.target_node_id).await? {
                    Some(node) => {
                        visible_removed.push(name);
                        removed_details.push(json!({
                            "name": old_row.name,
                            "kind": match old_row.kind {
                                BindingKind::Api => "api",
                                _ => "node",
                            },
                            "target_node_id": old_row.target_node_id,
                            "target_name": node.name,
                            "role": old_row.role,
                            "api": old_row.api,
                            "scopes": old_row.scopes,
                        }));
                    }
                    None => {
                        let ask = if old_row.kind == BindingKind::Api {
                            "app_manager"
                        } else {
                            "target_owner"
                        };
                        hidden.add("binding_removed", ask, 1);
                    }
                }
            } else {
                // Live binding was already removed/revoked since the request; keep the name from
                // the manifest (the viewer has edit on the app).
                visible_removed.push(name);
            }
        }
        changes.insert("bindings_removed".into(), json!(visible_removed));
        changes.insert(
            "bindings_removed_details".into(),
            Value::Array(removed_details),
        );

        // 3. Redact / enrich `source`.
        let raw_source = changes.get("source").cloned().unwrap_or(Value::Null);
        let (source_val, source_names) = self
            .redact_source_pair(ctx, &raw_source, &mut hidden)
            .await?;
        changes.insert("source".into(), source_val);
        if let Some(names) = source_names {
            changes.insert("source_names".into(), names);
        }

        // 4. Redact `migrations` and `planned_columns` by database view rights.
        let migs = changes
            .get("migrations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let cols = changes
            .get("planned_columns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut db_ids: BTreeSet<Uuid> = BTreeSet::new();
        for item in migs.iter().chain(cols.iter()) {
            if let Some(id) = item
                .get("database_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                db_ids.insert(id);
            }
        }
        let mut readable_dbs: BTreeSet<Uuid> = BTreeSet::new();
        let mut hidden_dbs = 0usize;
        for id in db_ids {
            match self.viewable_node(ctx, NodeId(id)).await? {
                Some(_) => {
                    readable_dbs.insert(id);
                }
                None => {
                    hidden_dbs += 1;
                }
            }
        }
        hidden.add("migrations", "database_manager", hidden_dbs);
        let has_readable_db = |item: &Value| {
            item.get("database_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .is_some_and(|id| readable_dbs.contains(&id))
        };
        let visible_migs: Vec<Value> = migs.into_iter().filter(has_readable_db).collect();
        let visible_cols: Vec<Value> = cols.into_iter().filter(has_readable_db).collect();
        changes.insert("unconfirmed_columns".into(), json!(visible_cols.len()));
        changes.insert("migrations".into(), Value::Array(visible_migs));
        changes.insert("planned_columns".into(), Value::Array(visible_cols));

        // 5. Redact `force_across` by database view rights.
        let raw_crossed = changes
            .get("force_across")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let force_required =
            changes.get("force").and_then(Value::as_bool) == Some(true) || !raw_crossed.is_empty();
        changes.insert("force_required".into(), json!(force_required));
        if !raw_crossed.is_empty() {
            let visible_crossed = self
                .redact_crossed_runs(ctx, &raw_crossed, &mut hidden)
                .await?;
            changes.insert("force_across".into(), Value::Array(visible_crossed));
        }

        // 6. Attach `public_access` computed for the requesting actor (agent).
        if let Some(app_row) = self
            .deps
            .store
            .get_app(ctx.tenant, row.app_node_id)
            .await?
            && let Some(dep_row) = self
                .deps
                .store
                .get_deployment(ctx.tenant, row.app_node_id, row.deployment_id)
                .await?
            && let Some(manifest) = dep_row.manifest.as_ref()
        {
            let publisher_ctx = Context {
                tenant: ctx.tenant,
                actor: row.requested_by,
                scope: None,
                idempotency_key: None,
            };
            let pa = self
                .compute_public_access(ctx, &publisher_ctx, &app_row, &dep_row, manifest)
                .await?;
            changes.insert("public_access".into(), pa);
        }

        changes.insert("hidden".into(), json!(hidden.into_vec()));
        Ok(out)
    }

    /// Reads `id` with `ctx` (including any agent scope): returns `Ok(None)` when the node is
    /// missing, trashed, or unreadable (`404`/`403`), and propagates real store/internal errors.
    async fn viewable_node(
        &self,
        ctx: &Context,
        id: NodeId,
    ) -> Result<Option<crate::nodes::Node>> {
        match self.deps.nodes.get(ctx, id).await {
            Ok(n) if n.trashed_at.is_none() => Ok(Some(n)),
            Ok(_) => Ok(None),
            Err(Error::Api(e))
                if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Checks whether `ctx` can `view` both folders of a `{from, to}` source change.
    /// Returns `(Value::Null, None)` and records a hidden item if either folder is unreadable.
    async fn redact_source_pair(
        &self,
        ctx: &Context,
        raw_source: &Value,
        hidden: &mut HiddenTracker,
    ) -> Result<(Value, Option<Value>)> {
        let Some(obj) = raw_source.as_object() else {
            return Ok((Value::Null, None));
        };
        let from_id = obj
            .get("from")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(NodeId);
        let to_id = obj
            .get("to")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(NodeId);
        let (Some(from_id), Some(to_id)) = (from_id, to_id) else {
            hidden.add("source", "app_manager", 1);
            return Ok((Value::Null, None));
        };
        let from_node = self.viewable_node(ctx, from_id).await?;
        let to_node = self.viewable_node(ctx, to_id).await?;
        match (from_node, to_node) {
            (Some(a), Some(b)) => {
                Ok((raw_source.clone(), Some(json!({ "from": a.name, "to": b.name }))))
            }
            _ => {
                hidden.add("source", "app_manager", 1);
                Ok((Value::Null, None))
            }
        }
    }

    /// Filters `force_across` entries to databases `ctx` can `view`, recording one hidden
    /// `rollback_migrations` entry per unreadable database.
    async fn redact_crossed_runs(
        &self,
        ctx: &Context,
        raw_crossed: &[Value],
        hidden: &mut HiddenTracker,
    ) -> Result<Vec<Value>> {
        if raw_crossed.is_empty() {
            return Ok(Vec::new());
        }
        let mut checked: BTreeMap<Uuid, bool> = BTreeMap::new();
        let mut visible = Vec::with_capacity(raw_crossed.len());
        let mut hidden_dbs = 0usize;
        for run in raw_crossed {
            let db_id = run
                .get("database_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            match db_id {
                Some(id) => {
                    let can_view = match checked.get(&id).copied() {
                        Some(v) => v,
                        None => {
                            let ok = self.viewable_node(ctx, NodeId(id)).await?.is_some();
                            checked.insert(id, ok);
                            if !ok {
                                hidden_dbs += 1;
                            }
                            ok
                        }
                    };
                    if can_view {
                        visible.push(run.clone());
                    }
                }
                None => {
                    hidden_dbs += 1;
                }
            }
        }
        hidden.add("rollback_migrations", "database_manager", hidden_dbs);
        Ok(visible)
    }
}

fn compute_summary_hash(fingerprint: &Value) -> String {
    let mut h = blake3::Hasher::new();
    h.update(SUMMARY_HASH_VERSION);
    h.update(&canonical(fingerprint));
    format!("blake3:{}", h.finalize().to_hex())
}
