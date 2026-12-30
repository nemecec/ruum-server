//! Approvals of agents' publishes (card W-3b; design 11.1, decision 0006-4, review S5 and R14):
//! `listAppApprovals`, `getAppApproval` (with `wait`), `decideAppApproval`, and the use of an
//! approved `approval_id` in `publishAppDeployment`.
//!
//! # The request
//!
//! An agent's publish of a ready preview, or of an older live deployment (a rollback), answers
//! `202` with a pending request ([`super::deployments`]). The row of `app_approvals` is bound to
//! the deployment's archive hash, the hash of its parsed manifest (BLAKE3 of [`BOUND_VERSION`] and the
//! canonical JSON), the binding targets the preview resolved (card B-1) and `changes`, what the publish
//! changes against the live deployment ([`AppService::requested`]). A second publish call of
//! the same agent (and the same user it acts for) for the same deployment, while its request is
//! pending and all of that still matches (`changes` by [`CHANGE_KEYS`]), returns that request; no second row is made. An app
//! has at most [`MAX_PENDING_PER_APP`] pending requests; past that the publish is `409
//! conflict` (provisional W3B-D4).
//!
//! A publish that adds or changes topics or event subscriptions is refused for an agent (`409
//! conflict`, hint `events_need_a_person`, [`refuse_unshown_events`]), when it asks and when it uses an
//! approval: `changes` does not name them yet, so the person would approve what the page does not
//! show (card EVT-A).
//!
//! # Time (provisional W3B-D1)
//!
//! A pending request expires [`super::deployments::APPROVAL_HOURS`] after it was made. An
//! approved one can be used once, within [`USE_WITHIN_MINUTES`] of `decided_at`: the decision
//! moves `expires_at` there. A pending or approved row past its `expires_at` reads as `expired`
//! ([`status_at`]); nothing writes `expired` and no sweeper is needed (as card A-2).
//!
//! # The decision (`decideAppApproval`, users only)
//!
//! Agents, apps and share links get `403 user_required`. The decider is the user the agent acts
//! for, or a person with `manage` on the app, and holds `edit` on the app; for `approve` also
//! `manage` on every database that the request lists (`changes.migrations`,
//! `changes.planned_columns`) and that the decision's `classes` name. Else `403
//! permission_denied`; the error names no database. A request that is not pending is `409
//! conflict`. `comment` has at most 500 characters and no NUL. `telemetry_fields` are confirmed as
//! `confirmAppTelemetryFields` confirms them (`manage` on the app, the same rules) before the
//! decision is stored; when that is refused, the request stays pending. `classes` must each name
//! a planned column of the request (else `422` with the pointer of the entry) and are stored on
//! the row. A deny takes neither (`422`). The decision writes `app.approval_decided` (IDs, the
//! decision and the count of confirmed telemetry fields) in the same transaction as the row.
//!
//! An approval names the version of the review rules that the page of the person knows
//! (`review_rules`, [`REVIEW_RULES`]). A page that stayed open while Ruum was updated names an older
//! one, or none: it did not show all that the request names, so it is `409 conflict`, hint
//! `approval_stale`, before anything is written, and the request stays pending (independent Kimi
//! review of card APPROVER). A deny needs no version.
//!
//! # The use (`publishAppDeployment` with `approval_id`)
//!
//! Only an agent's publish uses an approval; a person's publish ignores `approval_id` and runs
//! with the person's own checks. For an agent, before anything goes live:
//!
//! 1. the deployment can go live (a ready preview, or an older live deployment);
//! 2. the approval is of this app in the tenant, of exactly this deployment, requested by the
//!    same agent acting for the same user (provisional W3B-D2: any API key of that agent),
//!    `approved`, not used, and decided less than [`USE_WITHIN_MINUTES`] ago ([`check_use`]),
//!    and the app did not go to the trash since the decision ([`ApprovalRow::trash_seq`]);
//! 3. what the request computes now is what the approval is bound to: the archive hash, the
//!    manifest hash as the decision left it ([`decided_hash`]), the binding targets and `changes`
//!    ([`check_bound`]);
//! 4. the store takes the approval (`used`, with `used_at`) in one statement that checks 2
//!    again, so of two publishes with one approval exactly one gets it;
//! 5. the release runs as the person's publish does ([`AppService::go_live`]), with the agent as
//!    actor (and its user as `on_behalf_of`), and records the approval
//!    (`DeploymentRow.approval_id`, `app.deployed.approval_id`).
//!
//! Each refusal of 1 to 4 is `409 conflict`, hint `approval_stale`, and nothing goes live. An
//! approval that is not of this app, deployment, tenant or agent gets the same answer as a
//! missing one, so an agent learns nothing of other requests. Provisional W3B-D3: the approval
//! is taken before the release (the release needs it taken before the migrations of card
//! W-3a-m run); a release that then fails leaves it used, and the agent asks again.
//!
//! # The hand-over to card W-3a-m
//!
//! One decision covers the D-2 migration approvals of the publish (decision 0006-4: the person
//! is asked once, `write_live` of an agent included). After step 4 the publish calls
//! [`AppService::approved_migrations`] with the taken approval: it returns, per database, the
//! migrations the request listed, the classes the decider confirmed and who decided. The publish
//! then runs each migration through `DatabaseService::run_migration` as covered by this decision
//! (the decider held `manage` on every listed database when deciding). Card W-3a-m does this
//! with the `MigrationRun` field `decided` (backlog W3B-5, option "decided elsewhere"): each run
//! records the approval ID on `database.migration_applied` and confirms the decider's classes
//! of the columns that run made as the decider's.

#[cfg(test)]
mod tests;

use super::deployments::preview_migrations::has_migrations;
use super::store::{
    ApprovalDecision, ApprovalQuery, ApprovalRow, DeploymentRow, DeploymentState, Environment,
    ReleaseKind,
};
use super::{AppService, refuse_share_link};
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::databases::access::approvals::DecidedClass;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, UserId};
use crate::journal::Written;
use crate::paging::{Cursor, Page, PageRequest};
use ruum_dbengine::DataClass;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// How long an approved publish can be used, from the decision (provisional W3B-D1).
pub const USE_WITHIN_MINUTES: i64 = 15;
/// The most pending publish requests of one app (provisional W3B-D4).
pub const MAX_PENDING_PER_APP: usize = 50;
/// The longest comment of a decision.
pub const COMMENT_MAX_CHARS: usize = 500;
/// The most entries of `classes` and of `telemetry_fields` in one decision.
pub const DECISION_ITEMS_MAX: usize = 2000;

// ---------------------------------------------------------------------------- the model

/// The status of `a` at `at` (`ApprovalStatus`): a pending or approved row past its
/// `expires_at` is `expired`.
pub fn status_at(a: &ApprovalRow, at: OffsetDateTime) -> &'static str {
    match a.status.as_str() {
        "pending" | "approved" if at >= a.expires_at => "expired",
        "pending" => "pending",
        "approved" => "approved",
        "denied" => "denied",
        "used" => "used",
        _ => "expired",
    }
}

/// The JSON of `AppApproval` at `at`. `review_url` names IDs only.
pub fn view(a: &ApprovalRow, public_url: &str, at: OffsetDateTime) -> Value {
    let fmt = |t: OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    json!({
        "id": a.id,
        "app_id": a.app_node_id,
        "deployment_id": a.deployment_id,
        "status": status_at(a, at),
        "changes": a.changes,
        "requested_by": a.requested_by,
        "decided_by": a.decided_by,
        "decided_at": a.decided_at.map(fmt),
        "comment": a.comment,
        "review_url": format!(
            "{}/t/{}/apps/{}/approvals/{}",
            public_url.trim_end_matches('/'),
            a.tenant_id,
            a.app_node_id,
            a.id
        ),
        "expires_at": fmt(a.expires_at),
        "created_at": fmt(a.created_at),
    })
}

/// Times in Postgres have microseconds; both stores keep that precision, so a row reads back
/// equal to what was written.
fn micros(t: OffsetDateTime) -> OffsetDateTime {
    t.replace_nanosecond(t.nanosecond() / 1000 * 1000)
        .unwrap_or(t)
}

/// The row after a decision at `at` by `user` (both stores).
pub(crate) fn decided(
    mut a: ApprovalRow,
    user: UserId,
    d: &ApprovalDecision,
    at: OffsetDateTime,
) -> ApprovalRow {
    let at = micros(at);
    if d.approve {
        a.status = "approved".into();
        a.bound_manifest_hash = decided_hash(&a.bound_manifest_hash);
        a.expires_at = at + time::Duration::minutes(USE_WITHIN_MINUTES);
        a.telemetry_fields = d.telemetry_fields.clone();
        a.classes = d.classes.clone();
    } else {
        a.status = "denied".into();
    }
    a.decided_by = Some(user.0);
    a.decided_at = Some(at);
    a.comment = d.comment.clone();
    a.trash_seq = d.trash_seq;
    a
}

/// Pages a list that is sorted newest first; the cursor is the ID of the last item.
pub(crate) fn page_of(mut items: Vec<ApprovalRow>, limit: usize) -> Page<ApprovalRow> {
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|a| Cursor(a.id.to_string()))
    } else {
        None
    };
    Page {
        items,
        next_cursor: next,
    }
}

pub(crate) fn parse_cursor(page: &PageRequest) -> Result<Option<Uuid>> {
    page.cursor
        .as_ref()
        .map(|c| {
            c.0.parse::<Uuid>().map_err(|_| {
                Error::Api(
                    ApiError::new(ErrorCode::BadRequest, "the cursor is not valid")
                        .with_hint("use next_cursor of the previous page"),
                )
            })
        })
        .transpose()
}

// ---------------------------------------------------------------------------- errors

pub(crate) fn approval_not_found() -> Error {
    Error::not_found("app approval")
}

/// `409` for a decision of a request that is not pending.
pub(crate) fn not_pending() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this publish request was decided already or has expired",
        )
        .with_hint("list the pending requests (listAppApprovals)"),
    )
}

/// `409` for a publish request past [`MAX_PENDING_PER_APP`].
pub(crate) fn too_many_pending() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!("this app has {MAX_PENDING_PER_APP} publish requests that wait for a person"),
        )
        .with_hint("ask a person to decide the pending requests, or wait until they expire"),
    )
}

/// `409 conflict`, hint `approval_stale`: the approval does not allow this publish.
fn stale(message: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::Conflict, message).with_hint("approval_stale"))
}

/// `409` for an approval from a page that does not know the review rules of this server: the person
/// did not see all that the request names. `details.reason` tells the page to ask for a reload.
fn old_review_page() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this page does not show all that the request names, because Ruum was updated; reload \
             the page and review the request again",
        )
        .with_hint("approval_stale")
        .with_details(json!({ "reason": "review_rules" })),
    )
}

/// The answer for an approval that is missing, or of another app, deployment, tenant or agent:
/// one message, so an agent learns nothing of requests it did not make.
fn unusable() -> Error {
    stale("this approval does not allow this publish; publish without approval_id to ask again")
}

fn invalid(message: &str, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(pointer.to_string())
            .with_details(json!({ "pointer": pointer })),
    )
}

fn not_a_decider() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "only the user the agent acts for or a person with manage on the app may decide \
             this publish request",
        )
        .with_hint("ask the agent's user or a manager of the app"),
    )
}

fn needs_database_manage() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "approving this publish needs manage on every database that it changes",
        )
        .with_hint("ask a person with manage on the databases of the app to decide it"),
    )
}

// ---------------------------------------------------------------------------- the checks

/// What an agent's publish request of a deployment computes ([`AppService::requested`]): the
/// `changes` against the live deployment, the binding targets and the manifest hash.
#[derive(Clone, Debug, PartialEq)]
pub struct Requested {
    pub changes: Value,
    pub bound_bindings: Value,
    pub manifest_hash: [u8; 32],
}

/// The version of what an approval is bound to, in its manifest hash. Give it a new number with every
/// change of [`CHANGE_KEYS`] or of the checks of a use: a server of the release before does not know the
/// new rule, so during a rollout it must refuse the approval (its own hash differs) and not take
/// it by the old rules (Kimi r23). The agent asks again.
const BOUND_VERSION: &[u8] = b"ruum approval 5\n";

/// The number of [`BOUND_VERSION`], as a page names it with an approval (`review_rules`): the version
/// that its code was written for, never a number that it read from the server. The web page has it as
/// `REVIEW_RULES` in `web/src/pages/apps/changes.ts`; a test compares the three.
pub const REVIEW_RULES: u32 = 5;

/// The hash of a parsed manifest that an approval is bound to: BLAKE3 of [`BOUND_VERSION`] and the
/// canonical JSON.
fn manifest_hash(manifest: &Value) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(BOUND_VERSION);
    h.update(&super::deployments::canonical(manifest));
    *h.finalize().as_bytes()
}

/// What a decision to approve makes of the hash of the request (`bound_manifest_hash`), and what a
/// use expects: so an approval works only when the server that made the request, the one that took
/// the decision and the one that publishes know the same [`BOUND_VERSION`]. During a rollout an older
/// server can decide a new request without showing all that it names; it leaves the hash as it was,
/// and the use refuses it (Kimi, card APPROVER, 1).
fn decided_hash(requested: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"ruum approved\n");
    h.update(requested);
    *h.finalize().as_bytes()
}

/// The parts of `changes` that say what the publish does. The counts of unconfirmed fields are
/// left out: they change when telemetry comes in, not when the publish changes.
const CHANGE_KEYS: &[&str] = &[
    "bindings_added",
    "bindings_removed",
    "roles_added",
    "roles_removed",
    // The powers of roles, the runtime and the source (card PUBLISH-2, WEB-1). A request of a
    // server before these keys has none of them, so it is stale: the person did not see them.
    "roles_changed",
    "runtime",
    "source",
    // What the server may reach and the scheduled jobs (Kimi, third review, 1): the live version can
    // lose a job or an address between the decision and the use. As above for an older request.
    "egress",
    "jobs_changed",
    // The APIs that the app offers and the secrets that it asks for (card APPROVER): the live
    // version can close or narrow an API, or drop a secret, between the decision and the use. As
    // above for an older request.
    "apis_changed",
    "secrets_added",
    "secrets_removed",
    "secrets_missing",
    "migrations",
    "planned_columns",
    // Present only for a forced rollback across a release that ran migrations: `true`, and
    // the runs it crosses (a new release with migrations makes the approval stale).
    "force",
    "force_across",
];

/// Both `changes` name the same publish (also for a repeated request, in both stores: a log field
/// that comes in between two calls makes no second request).
pub(crate) fn same_changes(a: &Value, b: &Value) -> bool {
    CHANGE_KEYS.iter().all(|k| a.get(k) == b.get(k))
}

/// The roles whose powers the publish changes, by name: `default` (everybody with `view` and no
/// other role gets it) and `grants_roles` (its holders give and take away app roles), before and
/// after. A new role is here when it comes with a power; a removed one is in `roles_removed`.
fn roles_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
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

/// Where the server of a manifest may connect: `{any: true, hosts: []}` without `egress.allow`, else
/// `any: false` and the hosts, sorted. `null` for a site without a server, or without a version.
fn egress_of(manifest: Option<&Value>) -> Value {
    let Some(m) = manifest.filter(|m| super::deployments::node22::is_server(m)) else {
        return Value::Null;
    };
    let allow = m
        .get("egress")
        .and_then(|e| e.get("allow"))
        .and_then(Value::as_array);
    let hosts: std::collections::BTreeSet<&str> = allow
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    json!({ "any": allow.is_none(), "hosts": hosts })
}

/// `{from, to}` ([`egress_of`]; `from` is `null` at a first publish and after a site without a
/// server) when the publish changes where the app's server may connect, else `null`; also for a
/// version without a server.
fn egress_changed(new: &Value, live: Option<&Value>) -> Value {
    let (from, to) = (egress_of(live), egress_of(Some(new)));
    if to.is_null() || from == to {
        return Value::Null;
    }
    json!({ "from": from, "to": to })
}

/// The scheduled jobs that the publish adds, changes or ends, by name, before and after (`null`:
/// not there), with the time limit that a run gets.
fn jobs_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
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
    let names: std::collections::BTreeSet<&String> = was.keys().chain(now.keys()).collect();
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
fn apis_changed(new: &Value, live: Option<&Value>) -> Vec<Value> {
    use std::collections::BTreeSet;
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

/// Refuses the publish of an agent that changes something about events that the request does not
/// show (module docs): the topics of an `events` API with their scopes, and any difference in
/// `events.subscribes`. That an `events` API goes away, and its other terms, are in
/// `apis_changed`. The card that shows topics and subscriptions in `changes` removes this, with new
/// [`CHANGE_KEYS`] and a new [`BOUND_VERSION`].
fn refuse_unshown_events(new: &Value, live: Option<&Value>) -> Result<()> {
    // By API name; the topics are `None` in a version from before card EVT-A.
    fn topics(m: &Value) -> BTreeMap<&str, Option<&Value>> {
        m.get("apis")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(_, a)| a.get("protocol").and_then(Value::as_str) == Some("events"))
            .map(|(name, a)| (name.as_str(), a.get("topics")))
            .collect()
    }
    fn subscribes(m: &Value) -> &[Value] {
        m.pointer("/events/subscribes")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }
    let was = live.map(topics).unwrap_or_default();
    let pointer = match topics(new)
        .iter()
        .find(|(name, t)| was.get(*name) != Some(*t))
    {
        Some((name, _)) => format!("/apis/{name}"),
        None if subscribes(new) != live.map(subscribes).unwrap_or_default() => {
            "/events/subscribes".to_owned()
        }
        None => return Ok(()),
    };
    Err(Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "an agent cannot publish new or changed topics and event subscriptions yet, because the \
             approval does not show them; ask a person to publish this version",
        )
        .with_hint("events_need_a_person")
        .with_details(json!({ "pointer": pointer })),
    ))
}

/// The secret names that a manifest declares (the list form and the object form), sorted.
fn secret_names(m: Option<&Value>) -> std::collections::BTreeSet<String> {
    m.map(super::secrets::declared)
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.name)
        .collect()
}

/// `{from, to}` when both sides are known and differ, else `null` (also at a first publish).
fn changed_pair(from: Option<&Value>, to: Option<&Value>) -> Value {
    match (from, to) {
        (Some(a), Some(b)) if a != b => json!({ "from": a, "to": b }),
        _ => Value::Null,
    }
}

/// Step 2 of the use (module docs): the approval of `actor`'s publish of `deployment` at `at`.
/// The identity comes first, so an agent learns nothing of another agent's request.
pub fn check_use(
    a: &ApprovalRow,
    actor: &Actor,
    deployment: Uuid,
    at: OffsetDateTime,
) -> Result<()> {
    // Another agent, or the same agent acting for another user (provisional W3B-D2).
    if a.requested_by != *actor {
        return Err(unusable());
    }
    if a.deployment_id != deployment {
        return Err(unusable());
    }
    match status_at(a, at) {
        "approved" => {}
        "pending" => {
            return Err(stale(
                "this publish request waits for a person's decision; give its review_url to \
                 your user",
            ));
        }
        "denied" => return Err(stale("a person denied this publish request")),
        "used" => {
            return Err(stale(
                "this approval was used already; an approval allows one publish",
            ));
        }
        _ => return Err(stale("this approval has expired")),
    }
    let decided = a
        .decided_at
        .ok_or_else(|| Error::Internal(format!("approval {} has no decided_at", a.id)))?;
    if at >= decided + time::Duration::minutes(USE_WITHIN_MINUTES) {
        return Err(stale(
            "this approval is older than 15 minutes; publish without approval_id to ask again",
        ));
    }
    Ok(())
}

/// Step 3 of the use (module docs): what the publish resolves now is what the person approved
/// (review S5).
pub fn check_bound(a: &ApprovalRow, archive_hash: &[u8; 32], now: &Requested) -> Result<()> {
    if a.bound_archive_hash != *archive_hash {
        return Err(stale(
            "the deployment's archive is not the one the person approved; publish without \
             approval_id to ask again",
        ));
    }
    if a.bound_manifest_hash != decided_hash(&now.manifest_hash) {
        return Err(stale(
            "the deployment's app.yaml is not the one the person approved, or Ruum was updated \
             since the request; publish without approval_id to ask again",
        ));
    }
    if a.bound_bindings != now.bound_bindings {
        return Err(stale(
            "the bindings resolve to other targets than the person approved; publish without \
             approval_id to ask again",
        ));
    }
    if !same_changes(&a.changes, &now.changes) {
        return Err(stale(
            "the publish would change other things than the person approved (the live \
             deployment changed since the request); publish without approval_id to ask again",
        ));
    }
    Ok(())
}

/// The kind of release `dep` makes, or `409 conflict` (the rules of `publishAppDeployment`).
fn release_kind(dep: &DeploymentRow) -> Result<ReleaseKind> {
    match (dep.environment, dep.state) {
        (Environment::Preview, DeploymentState::Ready) => Ok(ReleaseKind::Publish),
        (Environment::Live, DeploymentState::Superseded | DeploymentState::RolledBack) => {
            Ok(ReleaseKind::Rollback)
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

// ---------------------------------------------------------------------------- requests

/// `ApprovalStatus` of a request (the `status` filter of `listAppApprovals`).
pub fn parse_status(s: &str) -> Option<&'static str> {
    ["pending", "approved", "denied", "expired", "used"]
        .into_iter()
        .find(|x| *x == s)
}

/// `approve` or `deny`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approve,
    Deny,
}

/// `TelemetryFieldClass` of a decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryFieldItem {
    pub field: String,
    pub kind: String,
    pub class: String,
}

/// An entry of `DecideAppApprovalRequest.classes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassItem {
    pub database_id: Uuid,
    pub schema: String,
    pub table: String,
    pub column: String,
    pub class: DataClass,
}

/// `DecideAppApprovalRequest`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideAppApproval {
    pub decision: DecisionKind,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub telemetry_fields: Option<Vec<TelemetryFieldItem>>,
    #[serde(default)]
    pub classes: Option<Vec<ClassItem>>,
    /// The review rules that the page knows ([`REVIEW_RULES`]); an approval needs them.
    #[serde(default)]
    pub review_rules: Option<u32>,
}

/// A migration that an approved publish runs (card W-3a-m).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedMigration {
    /// The binding of the manifest that names the database.
    pub binding: String,
    pub name: String,
}

/// What an approved publish hands over to card W-3a-m ([`AppService::approved_migrations`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedMigrations {
    /// `None` for the classes a person confirms with their own publish (card PUBLISH-2).
    pub approval_id: Option<Uuid>,
    /// The person who decided: the classes are confirmed as theirs, and the migrations run as
    /// covered by their decision.
    pub decided_by: UserId,
    pub databases: Vec<ApprovedDatabase>,
}

/// The migrations and the decider's classes of one database of an approved publish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedDatabase {
    pub database_id: NodeId,
    pub migrations: Vec<ApprovedMigration>,
    pub classes: Vec<DecidedClass>,
}

/// The database IDs that `changes` lists (`migrations` and `planned_columns`).
fn listed_databases(changes: &Value) -> Result<Vec<Uuid>> {
    let mut out = Vec::new();
    for key in ["migrations", "planned_columns"] {
        for item in changes
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let id = item
                .get("database_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or_else(|| {
                    Error::Internal(format!("an approval lists {key} without a database_id"))
                })?;
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    Ok(out)
}

/// The key of a planned column or a class: database, schema, table, column.
fn column_key(db: Uuid, schema: &str, table: &str, column: &str) -> (Uuid, String, String, String) {
    (db, schema.into(), table.into(), column.into())
}

/// The planned columns of `changes`.
fn planned_items(changes: &Value) -> &[Value] {
    changes
        .get("planned_columns")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The key of a planned column as an approval lists it.
fn planned_key(c: &Value) -> Option<(Uuid, String, String, String)> {
    let s = |k: &str| c.get(k).and_then(Value::as_str);
    let db = s("database_id")?.parse::<Uuid>().ok()?;
    Some(column_key(db, s("schema")?, s("table")?, s("column")?))
}

/// `422` unless each class names another one of the `planned` columns.
fn check_classes(planned: &[Value], classes: &[ClassItem]) -> Result<()> {
    let keys: Vec<_> = planned.iter().filter_map(planned_key).collect();
    let mut seen = Vec::with_capacity(classes.len());
    for (i, c) in classes.iter().enumerate() {
        let key = column_key(c.database_id, &c.schema, &c.table, &c.column);
        if !keys.contains(&key) {
            return Err(invalid(
                "a class names a column that the publish does not plan",
                &format!("/classes/{i}"),
            ));
        }
        if seen.contains(&key) {
            return Err(invalid("a column is named twice", &format!("/classes/{i}")));
        }
        seen.push(key);
    }
    Ok(())
}

/// The classes that the person `user` confirms with their own publish of `planned` columns
/// (card PUBLISH-2, DATABASES-1). Every planned column needs one: else `409 conflict`, hint
/// `classes_needed`, with the columns in `details.planned_columns`, and nothing runs.
pub(super) fn confirmed_by_publisher(
    user: UserId,
    planned: &[Value],
    classes: &[ClassItem],
) -> Result<ApprovedMigrations> {
    if classes.len() > DECISION_ITEMS_MAX {
        return Err(invalid("at most 2000 classes", "/classes"));
    }
    check_classes(planned, classes)?;
    // Every class names another planned column, so equal counts cover them all.
    if classes.len() < planned.len() {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::Conflict,
                "this publish makes or changes table columns; choose who may see each of them",
            )
            .with_hint("classes_needed")
            .with_details(json!({ "planned_columns": planned })),
        ));
    }
    let mut out: BTreeMap<Uuid, (usize, ApprovedDatabase)> = BTreeMap::new();
    for c in classes {
        database_entry(&mut out, c.database_id)
            .classes
            .push(DecidedClass {
                schema: c.schema.clone(),
                table: c.table.clone(),
                column: c.column.clone(),
                class: c.class,
            });
    }
    Ok(ApprovedMigrations {
        approval_id: None,
        decided_by: user,
        databases: out.into_values().map(|(_, d)| d).collect(),
    })
}

/// A rewrite of a `confirmAppTelemetryFields` refusal: its pointers name `/fields`, the
/// decision's are under `/telemetry_fields`.
fn telemetry_pointer(e: Error) -> Error {
    match e {
        Error::Api(mut a) if a.code == ErrorCode::ValidationFailed => {
            let moved = |p: &str| match p.strip_prefix("/fields") {
                Some(rest) => format!("/telemetry_fields{rest}"),
                None => p.to_string(),
            };
            if let Some(h) = a.hint.as_deref() {
                a.hint = Some(moved(h));
            }
            if let Some(Value::String(p)) = a.details.as_mut().and_then(|d| d.get_mut("pointer")) {
                *p = moved(p);
            }
            Error::Api(a)
        }
        other => other,
    }
}

/// The grant of a binding as the approval compares it.
fn grant_json(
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
fn binding_sides(
    planned: &[super::bindings::Resolved],
    live_rows: &[super::store::BindingRow],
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
fn bound_of(new_side: &BTreeMap<String, Value>, old_side: &BTreeMap<String, Value>) -> Value {
    json!({ "plan": new_side, "live_rows": old_side })
}

/// A test seam: a publish with the approval of `.0` stops after the take, before the release,
/// signals `.1` and waits for `.2`.
#[cfg(test)]
type UsePause = (
    Uuid,
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
);

#[cfg(test)]
pub(crate) static USE_PAUSE: std::sync::Mutex<Option<UsePause>> = std::sync::Mutex::new(None);

#[cfg(test)]
async fn use_pause(id: Uuid) {
    let pause = USE_PAUSE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|p| p.0 == id);
    if let Some((_, entered, release)) = pause {
        entered.notify_one();
        release.notified().await;
    }
}

/// The approval a release uses ([`AppService::go_live`]): its ID, recorded on the release, and
/// the bindings it is bound to, compared with the plan the release grants under the live switch,
/// plus any approved migrations and decider classes (card W-3b / W-3a-m).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ApprovedRelease<'a> {
    pub id: Uuid,
    pub bound_bindings: &'a Value,
    pub migrations: Option<&'a ApprovedMigrations>,
    /// [`ApprovalRow::trash_seq`]: a later trash ends the approval too (card PUBLISH-2).
    pub trash_seq: i64,
}

// ---------------------------------------------------------------------------- the service

impl AppService {
    /// The live principal's active binding rows (none before the first publish).
    async fn live_binding_rows(
        &self,
        tenant: crate::ids::TenantId,
        app: &super::store::AppRow,
    ) -> Result<Vec<super::store::BindingRow>> {
        if app.live_deployment_id.is_none() {
            return Ok(Vec::new());
        }
        self.deps
            .store
            .list_bindings(
                tenant,
                &super::store::BindingQuery {
                    principal: Some(app.node_id.0),
                    active_only: true,
                    limit: 500,
                    ..Default::default()
                },
            )
            .await
    }

    /// The check of a release with an approval, under the live switch (Kimi W-3b re-check 3):
    /// the plan the release grants (`planned`, the one it revokes and grants by) and the live
    /// rows now are exactly what the approval is bound to; else `approval_stale` and nothing of
    /// the release happens (the approval stays used, provisional W3B-D3).
    pub(crate) async fn check_release_plan(
        &self,
        tenant: crate::ids::TenantId,
        app: &super::store::AppRow,
        planned: &[super::bindings::Resolved],
        approved: ApprovedRelease<'_>,
    ) -> Result<()> {
        let live_rows = self.live_binding_rows(tenant, app).await?;
        let (new_side, old_side) = binding_sides(planned, &live_rows);
        if bound_of(&new_side, &old_side) != *approved.bound_bindings {
            return Err(stale(
                "the bindings resolve to other targets than the person approved; publish without \
                 approval_id to ask again",
            ));
        }
        Ok(())
    }

    /// What an agent's publish request of `dep` computes now (module docs): `changes` against
    /// the live deployment of `app`, the preview's binding targets and the manifest hash. The
    /// request stores it; the use compares it again ([`check_bound`]).
    ///
    /// `force`: the publish's `force` (a rollback across a release that ran migrations). When
    /// the rollback crosses such a release, `changes.force` is `true` and `changes.force_across`
    /// lists the crossed runs (the decider sees which newer schema the databases keep);
    /// otherwise both keys are left out, so a request and its use
    /// must agree on it ([`check_bound`], review W-3a-m 1, Kimi 7).
    pub(crate) async fn requested(
        &self,
        ctx: &Context,
        app: &super::store::AppRow,
        dep: &DeploymentRow,
        force: bool,
    ) -> Result<Requested> {
        let tenant = ctx.tenant;
        let manifest = dep.manifest.clone().unwrap_or(Value::Null);
        let live = match app.live_deployment_id {
            Some(live) => {
                self.deps
                    .store
                    .get_deployment(tenant, app.node_id, live)
                    .await?
            }
            None => None,
        };
        // The folder the code comes from (a file upload is a new node each time and says nothing).
        let folder = |d: &DeploymentRow| {
            d.source
                .node_id
                .filter(|_| d.source.kind == "folder")
                .map(|n| json!(n))
        };
        let live_source = live.as_ref().and_then(folder);
        let live_manifest = live.and_then(|d| d.manifest);
        refuse_unshown_events(&manifest, live_manifest.as_ref())?;
        let roles = |m: Option<&Value>| -> Vec<String> {
            m.and_then(|m| m.get("roles"))
                .and_then(Value::as_object)
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default()
        };
        let (new_roles, old_roles) = (roles(Some(&manifest)), roles(live_manifest.as_ref()));
        // The bindings (Kimi W-3b, 1 and its re-checks): the new side is the plan the release
        // will grant (`check_publish_bindings` with the publisher, on the targets the deployment
        // recorded: a preview's rows, or an older release's rows for a rollback; a database
        // branch as its source); the old side is what the live principal holds now (its active
        // rows). A binding is removed and added again when its manifest spec or its resolved
        // grant differs, also when one side has no grant (a restored app has no live rows).
        let planned = self
            .check_publish_bindings(ctx, app.node_id, dep.id, &manifest)
            .await?;
        let live_rows = self.live_binding_rows(tenant, app).await?;
        let (new_side, old_side) = binding_sides(&planned, &live_rows);
        let spec = |m: Option<&Value>, name: &str| {
            m.and_then(|m| m.get("bindings"))
                .and_then(|b| b.get(name))
                .cloned()
        };
        let names = |m: Option<&Value>| -> Vec<String> {
            m.and_then(|m| m.get("bindings"))
                .and_then(Value::as_object)
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default()
        };
        let (new_names, old_names) = (names(Some(&manifest)), names(live_manifest.as_ref()));
        let differs = |name: &str| {
            spec(live_manifest.as_ref(), name) != spec(Some(&manifest), name)
                || old_side.get(name) != new_side.get(name)
        };
        let mut bindings_removed: Vec<String> = old_names
            .iter()
            .chain(old_side.keys())
            .filter(|n| differs(n))
            .cloned()
            .collect();
        bindings_removed.sort();
        bindings_removed.dedup();
        let bindings_added: Vec<Value> = planned
            .iter()
            .filter(|r| new_names.contains(&r.name) && differs(&r.name))
            .map(|r| {
                json!({
                    "name": r.name,
                    "kind": match r.kind {
                        super::bindings::ResolvedKind::Api => "api",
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
        let bound_bindings = bound_of(&new_side, &old_side);
        let (migrations_json, planned_columns_json, unconfirmed_columns) =
            if release_kind(dep)? == ReleaseKind::Publish && has_migrations(&manifest) {
                self.plan_approval_migrations(ctx, dep, &manifest, &planned)
                    .await?
            } else {
                (Vec::new(), Vec::new(), 0)
            };
        // `secrets_missing` stays empty: the publish checks the live secrets before it asks.
        let unconfirmed_telemetry_fields = match self.privacy_suggestions() {
            Some(p) => p.count_unconfirmed(tenant, app.node_id).await?,
            None => 0,
        };
        let (new_secrets, old_secrets) = (
            secret_names(Some(&manifest)),
            secret_names(live_manifest.as_ref()),
        );
        let secrets_added: Vec<&String> = new_secrets.difference(&old_secrets).collect();
        let secrets_removed: Vec<&String> = old_secrets.difference(&new_secrets).collect();
        let crossed = if release_kind(dep)? == ReleaseKind::Rollback && force {
            self.rollback_crossed_runs(tenant, app.node_id, dep).await?
        } else {
            Vec::new()
        };
        let mut changes = json!({
            "bindings_added": bindings_added,
            "bindings_removed": bindings_removed,
            "roles_added": new_roles.iter().filter(|r| !old_roles.contains(r)).collect::<Vec<_>>(),
            "roles_removed": old_roles.iter().filter(|r| !new_roles.contains(r)).collect::<Vec<_>>(),
            "roles_changed": roles_changed(&manifest, live_manifest.as_ref()),
            "runtime": changed_pair(
                live_manifest.as_ref().and_then(|m| m.get("runtime")),
                manifest.get("runtime"),
            ),
            "source": changed_pair(live_source.as_ref(), folder(dep).as_ref()),
            "egress": egress_changed(&manifest, live_manifest.as_ref()),
            "jobs_changed": jobs_changed(&manifest, live_manifest.as_ref()),
            "apis_changed": apis_changed(&manifest, live_manifest.as_ref()),
            "secrets_added": secrets_added,
            "secrets_removed": secrets_removed,
            "secrets_missing": [],
            "migrations": migrations_json,
            "planned_columns": planned_columns_json,
            "unconfirmed_telemetry_fields": unconfirmed_telemetry_fields,
            "unconfirmed_columns": unconfirmed_columns,
        });
        if !crossed.is_empty() {
            changes["force"] = json!(true);
            changes["force_across"] = Value::Array(crossed);
        }
        Ok(Requested {
            changes,
            bound_bindings,
            manifest_hash: manifest_hash(&manifest),
        })
    }

    /// The publish of `dep` by the agent of `ctx` with the approval `id` (steps 1 to 5 of the
    /// module docs). `app` is the app row the publish read first, `seen` the last trash of the app
    /// before that ([`Self::go_live`]).
    pub(crate) async fn publish_approved(
        &self,
        ctx: &Context,
        app: &super::store::AppRow,
        dep: &DeploymentRow,
        id: Uuid,
        force: bool,
        seen: i64,
    ) -> Result<super::store::Released> {
        let kind = release_kind(dep)?;
        let a = self
            .deps
            .store
            .get_approval(ctx.tenant, app.node_id, id)
            .await?
            .ok_or_else(unusable)?;
        check_use(&a, &ctx.actor, dep.id, crate::now())?;
        // A restore gives no access back, and neither does a decision from before the trash.
        // The journal says what came first, not the clocks of two machines.
        self.refuse_trashed(ctx.tenant, app.node_id, a.trash_seq)
            .await?;
        if kind == ReleaseKind::Rollback && !force {
            self.check_rollback_force(ctx.tenant, app.node_id, dep)
                .await?;
        }
        let now = self.requested(ctx, app, dep, force).await?;
        check_bound(&a, &dep.archive.content_hash, &now)?;
        // A rollback to a release whose image is lost waits for its rebuild (card APP-HEAL).
        // Asked before the approval is taken: the answer invites the same call again, and the
        // person does not approve twice.
        self.refuse_a_lost_image(dep).await?;
        let taken = self
            .deps
            .store
            .take_approval(ctx, app.node_id, id, dep.id, crate::now())
            .await?
            .ok_or_else(unusable)?;
        self.notify_changed();
        #[cfg(test)]
        use_pause(id).await;
        let approved_migs = if kind == ReleaseKind::Publish {
            Some(self.approved_migrations(ctx, app.node_id, taken.id).await?)
        } else {
            None
        };
        let restored_from = match kind {
            ReleaseKind::Rollback => dep.version_id,
            ReleaseKind::Publish => None,
        };
        self.go_live(
            ctx,
            app,
            dep,
            kind,
            restored_from,
            Some(ApprovedRelease {
                id: taken.id,
                bound_bindings: &taken.bound_bindings,
                migrations: approved_migs.as_ref(),
                trash_seq: taken.trash_seq,
            }),
            force,
            None,
            seen,
        )
        .await
    }

    /// The app node for an approval operation: `view` (else `404`), then `edit` (else `403`).
    async fn approvals_app(&self, ctx: &Context, app: NodeId) -> Result<crate::nodes::Node> {
        refuse_share_link(ctx)?;
        let node = self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Edit).await?;
        Ok(node)
    }

    /// Whether the caller reads `a`: a person reads every request of an app they edit; an agent
    /// (or any other principal) only its own.
    fn reads(ctx: &Context, a: &ApprovalRow) -> bool {
        ctx.actor.is_user() || a.requested_by.actor == ctx.actor.actor
    }

    /// `listAppApprovals`: `edit` on the app; an agent sees only the requests it made. Newest
    /// first, with the standard cursor and limit.
    pub async fn list_approvals(
        &self,
        ctx: &Context,
        app: NodeId,
        status: Option<&'static str>,
        page: PageRequest,
        public_url: &str,
    ) -> Result<Page<Value>> {
        self.approvals_app(ctx, app).await?;
        let now = crate::now();
        let q = ApprovalQuery {
            requested_by: (!ctx.actor.is_user()).then_some(ctx.actor.actor.id),
            status,
        };
        let p = self
            .deps
            .store
            .list_approvals(ctx.tenant, app, q, page, now)
            .await?;
        Ok(Page {
            items: p
                .items
                .iter()
                .filter(|a| Self::reads(ctx, a))
                .map(|a| view(a, public_url, now))
                .collect(),
            next_cursor: p.next_cursor,
        })
    }

    /// `getAppApproval`: `edit` on the app; an agent gets `404` for a request it did not make.
    /// With `wait` (capped as `getAppDeployment`'s long poll) the call returns as soon as the
    /// status changes, else after the wait with the same state. Only a `pending` or `approved`
    /// request can still change (a decision, a use, its expiry); a request in a final state
    /// (`denied`, `used`, `expired`) returns at once, so a waited read of an old request does
    /// not hold the call or read the store again (review of W-3b, 1).
    pub async fn get_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        wait: Duration,
        public_url: &str,
    ) -> Result<Value> {
        self.approvals_app(ctx, app).await?;
        let store = &self.deps.store;
        let read = || async {
            store
                .get_approval(ctx.tenant, app, id)
                .await?
                .filter(|row| Self::reads(ctx, row))
                .ok_or_else(approval_not_found)
        };
        let first = read().await?;
        let start = crate::now();
        let wait = wait.min(self.deps.config.max_wait).min(super::MAX_WAIT);
        let status = status_at(&first, start);
        if wait.is_zero() || !matches!(status, "pending" | "approved") {
            return Ok(view(&first, public_url, start));
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let a = read().await?;
            let at = crate::now();
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if status_at(&a, at) != status || left.is_zero() {
                return Ok(view(&a, public_url, at));
            }
            // A pending or approved request also changes when it expires. Here the status is
            // still the first one (pending or approved), so `expires_at` is ahead: past it, the
            // status read above would have been `expired` and the call would have returned.
            let to_expiry = Duration::try_from(a.expires_at - at).unwrap_or(Duration::ZERO);
            let nap = left
                .min(self.deps.config.poll_every)
                .min(to_expiry.max(Duration::from_millis(10)));
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(nap) => {}
            }
        }
    }

    /// `decideAppApproval` (users only). See the module docs. The order: `403 user_required`,
    /// `404` (the app and the request), `422` (the body), `403` (the decider and `edit`), `422`
    /// (the classes against the request's planned columns), `403` (the databases), `409` (a
    /// trashed app, a request that is not pending, an approval from an old page).
    pub async fn decide_approval(
        &self,
        s: &crate::Services,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        req: DecideAppApproval,
        public_url: &str,
    ) -> Result<Written<Value>> {
        let user = crate::actor::require_user_actor(ctx)?;
        let d = &self.deps;
        // Before anything is read: a trash after this ends the decision, also one that commits
        // while the person decides.
        let trash_seq = d.typed.last_trash(ctx.tenant, app).await?;
        let node = self.app_node(ctx, app).await?;
        #[cfg(test)]
        super::bindings::database::Pause::hold(&self.pause_after_entry).await;
        let a = d
            .store
            .get_approval(ctx.tenant, app, id)
            .await?
            .ok_or_else(approval_not_found)?;
        // The body.
        let approve = req.decision == DecisionKind::Approve;
        crate::text::check_optional_free_text(
            req.comment.as_deref(),
            "comment",
            "/comment",
            COMMENT_MAX_CHARS,
        )?;
        let telemetry = req.telemetry_fields.unwrap_or_default();
        let classes = req.classes.unwrap_or_default();
        if telemetry.len() > DECISION_ITEMS_MAX {
            return Err(invalid(
                "at most 2000 telemetry fields",
                "/telemetry_fields",
            ));
        }
        if classes.len() > DECISION_ITEMS_MAX {
            return Err(invalid("at most 2000 classes", "/classes"));
        }
        if !approve && !telemetry.is_empty() {
            return Err(invalid(
                "telemetry_fields go with approve only",
                "/telemetry_fields",
            ));
        }
        if !approve && !classes.is_empty() {
            return Err(invalid("classes go with approve only", "/classes"));
        }
        // Who decides (decision 0006-4), with every right the publish needs.
        let role = authz::role_on(&*d.authz, &*d.nodes, ctx, app).await?;
        let agents_user = a.requested_by.on_behalf_of == Some(user);
        if !(agents_user || role.is_some_and(|r| r >= Role::Manage)) {
            return Err(not_a_decider());
        }
        authz::require(&*d.authz, &*d.nodes, ctx, app, Role::Edit).await?;
        // The classes against the request's planned columns, only for a caller who may decide
        // (no oracle of planned columns for others; Kimi W-3b, 4).
        check_classes(planned_items(&a.changes), &classes)?;
        if approve {
            let mut databases = listed_databases(&a.changes)?;
            for c in &classes {
                if !databases.contains(&c.database_id) {
                    databases.push(c.database_id);
                }
            }
            for db in databases {
                let r = authz::role_on(&*d.authz, &*d.nodes, ctx, NodeId(db)).await?;
                if !r.is_some_and(|r| r >= Role::Manage) {
                    return Err(needs_database_manage());
                }
            }
            // Card B-3b: an agent's publish that adds an API binding requires the human approver
            // to be allowed to grant that API binding (`manage` on the called app, or an active
            // holder of the called API's `granted_by` role).
            if let Some(added) = a.changes.get("bindings_added").and_then(Value::as_array) {
                for b in added {
                    if b.get("kind").and_then(Value::as_str) != Some("api") {
                        continue;
                    }
                    let Some(target) = b
                        .get("target_node_id")
                        .and_then(Value::as_str)
                        .and_then(|s| Uuid::parse_str(s).ok())
                        .map(NodeId)
                    else {
                        return Err(super::bindings::binding_not_allowed(
                            b.get("name").and_then(Value::as_str).unwrap_or_default(),
                        ));
                    };
                    let Some(api) = b.get("api").and_then(Value::as_str) else {
                        return Err(super::bindings::binding_not_allowed(
                            b.get("name").and_then(Value::as_str).unwrap_or_default(),
                        ));
                    };
                    if !self.can_approve_api_binding(ctx, target, api).await? {
                        return Err(super::bindings::binding_not_allowed(
                            b.get("name").and_then(Value::as_str).unwrap_or_default(),
                        ));
                    }
                }
            }
        }
        if node.trashed_at.is_some() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is in the trash")
                    .with_hint("restore the app first (restoreNode)"),
            ));
        }
        let now = crate::now();
        if status_at(&a, now) != "pending" {
            return Err(not_pending());
        }
        if approve && req.review_rules != Some(REVIEW_RULES) {
            return Err(old_review_page());
        }
        // The telemetry fields, as confirmAppTelemetryFields (manage, the same rules). A
        // refusal leaves the request pending.
        let confirmed = if telemetry.is_empty() {
            0
        } else {
            let items = telemetry
                .iter()
                .map(|t| crate::telemetry::query::ConfirmItem {
                    field: t.field.clone(),
                    kind: t.kind.clone(),
                    class: t.class.clone(),
                })
                .collect();
            s.telemetry
                .confirm_fields(s, ctx, app, items)
                .await
                .map_err(telemetry_pointer)?
                .len()
        };
        let event = json!({
            "approval_id": a.id,
            "deployment_id": a.deployment_id,
            "agent_id": a.requested_by.actor.id,
            "decision": if approve { "approve" } else { "deny" },
            "telemetry_fields_confirmed": confirmed,
        });
        let decision = ApprovalDecision {
            approve,
            comment: req.comment,
            telemetry_fields: json_of(&telemetry)?,
            classes: json_of(&classes)?,
            trash_seq,
            event,
        };
        let w = d
            .store
            .decide_approval(ctx, app, id, decision, crate::now())
            .await?;
        self.notify_changed();
        Ok(Written {
            value: view(&w.value, public_url, crate::now()),
            change: w.change,
        })
    }

    /// The hand-over to card W-3a-m (module docs): for the approval `id` that the publish of the
    /// agent in `ctx` took less than [`USE_WITHIN_MINUTES`] ago, the decider, and the migrations
    /// the request listed and the classes the decider confirmed, per database (in the order the
    /// request lists them). Any other approval is `409 conflict`, hint `approval_stale` (`404` when it
    /// is not of `app` in the tenant).
    pub async fn approved_migrations(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
    ) -> Result<ApprovedMigrations> {
        let a = self
            .deps
            .store
            .get_approval(ctx.tenant, app, id)
            .await?
            .ok_or_else(approval_not_found)?;
        let now = crate::now();
        let recent = a
            .used_at
            .is_some_and(|t| now < t + time::Duration::minutes(USE_WITHIN_MINUTES));
        if a.requested_by != ctx.actor || a.status != "used" || !recent {
            return Err(unusable());
        }
        let mut out: BTreeMap<Uuid, (usize, ApprovedDatabase)> = BTreeMap::new();
        for db in listed_databases(&a.changes)? {
            database_entry(&mut out, db);
        }
        for m in a
            .changes
            .get("migrations")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
            let (Some(db), Some(binding), Some(name)) = (
                s("database_id").and_then(|d| d.parse::<Uuid>().ok()),
                s("binding"),
                s("name"),
            ) else {
                return Err(Error::Internal(format!(
                    "approval {} lists a migration without its fields",
                    a.id
                )));
            };
            database_entry(&mut out, db)
                .migrations
                .push(ApprovedMigration { binding, name });
        }
        let classes: Vec<ClassItem> = serde_json::from_value(a.classes.clone())
            .map_err(|e| Error::Internal(format!("the classes of approval {}: {e}", a.id)))?;
        for c in classes {
            database_entry(&mut out, c.database_id)
                .classes
                .push(DecidedClass {
                    schema: c.schema,
                    table: c.table,
                    column: c.column,
                    class: c.class,
                });
        }
        let mut list: Vec<(usize, ApprovedDatabase)> = out.into_values().collect();
        list.sort_by_key(|(n, _)| *n);
        let decided_by = a
            .decided_by
            .map(UserId)
            .ok_or_else(|| Error::Internal(format!("approval {} has no decided_by", a.id)))?;
        Ok(ApprovedMigrations {
            approval_id: Some(a.id),
            decided_by,
            databases: list.into_iter().map(|(_, d)| d).collect(),
        })
    }
}

/// A value as JSON (the decision's lists, stored on the row).
fn json_of<T: Serialize>(v: &T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| Error::Internal(e.to_string()))
}

/// The entry of `db` in the hand-over list, made (in first-seen order) when missing.
fn database_entry(
    out: &mut BTreeMap<Uuid, (usize, ApprovedDatabase)>,
    db: Uuid,
) -> &mut ApprovedDatabase {
    let n = out.len();
    &mut out
        .entry(db)
        .or_insert_with(|| {
            (
                n,
                ApprovedDatabase {
                    database_id: NodeId(db),
                    migrations: Vec::new(),
                    classes: Vec::new(),
                },
            )
        })
        .1
}
