//! The plan change of the platform admin console (card PLAN-ADMIN, design 4.3 and 12.3).
//!
//! A platform admin sets a space's plan (`free`, `personal` or `team`) with a reason. The change
//! and its audit entry ([`PLAN_CHANGED`]) are written in one transaction
//! ([`crate::tenants::TenantStore::set_plan_audited`]). Every limit check reads the plan of the
//! tenant row when it runs, so the new limits apply at once.
//!
//! # A smaller plan
//!
//! A change can make limits lower (a smaller plan, or a table of `RUUM_PLAN_LIMITS` where a
//! limit of the new plan is lower). The rules, and why:
//!
//! - **Over a count: refused.** When the space holds more than a lower limit of the new plan
//!   allows (apps, members, agents, the agents of one guest, storage, databases or branches),
//!   the change is `409 conflict` with the hint `plan_over_limits` and `details.over` (each
//!   `limit`, `used` and `max`). There is no override. The code has no state "over the plan":
//!   nothing would be deleted, but the space would hold what its plan does not allow, with no
//!   notice to its people and no way out but deletion. Design 21.7 (dunning: "read-only, never
//!   deletion without notice") and the rule that user data is never dropped silently ask for
//!   the space's people to choose what goes, first. A limit that does not get lower never
//!   refuses: an upgrade of a space that is already over its plan goes through.
//! - **Other lower limits: confirmed.** Lower limits that act later (version history and the
//!   trash: older versions go at the next save of each file; the largest file and database;
//!   memory, instances, archive size, previews and telemetry of apps: at the next publish or
//!   the next clean-up) make the change `409 conflict` with the hint `plan_lower_limits` and
//!   `details.lower` (each `limit`, `from` and `to`; `null` is no limit) and
//!   `details.confirmation`. The admin reads the list and sends the change again with
//!   `confirmation` set to that value. The value is bound to the plan of the space at the
//!   refusal, the new plan and the exact list ([`confirmation_of`]): when any of them changed
//!   in between (another admin changed the plan, or a team got members), the confirmation does
//!   not match and the answer is a fresh refusal with the new list, so the admin never
//!   confirms a list they did not see (independent Kimi review of PLAN-ADMIN, finding 2). The
//!   audit entry lists them (`data.lower_limits`), so the space's people see what got smaller.
//!   A larger plan can have one too: Free keeps versions for 30 days with no count, Personal
//!   and Team at most 100 or 500 per file, so a move from Free lists `version_count`.
//!
//! The counts are read under the limit lock of the tenant (card PLAN-2, `tenants::hold`), and
//! the write runs in the transaction of that lock: every operation that adds to a counted item
//! (agents, also on re-enable; members; apps; databases; branches) and every commit of file
//! content takes the same lock and reads the plan under it, and static-site writers check
//! their quota under the site lock of the tenant, which the change takes exclusively when the
//! storage limit gets lower. So nothing that counts is added between the check and the write,
//! and every operation after the change reads the new plan.
//!
//! # While servers of the release before PLAN-2 run
//!
//! A server of the release before card PLAN-2 reads the plan before it takes its lock, and it
//! re-enables agents without a limit check, and it prunes versions by the plan alone (no
//! grace). While such a server runs (the rollout of the release with PLAN-2, or a rollback to
//! the release before it), a change that lowers any limit can leave a space above its new
//! plan or lose versions before the stated date, whatever this release locks. Two gates:
//!
//! - The old servers serve this admin route too, without any gate in their code. So migration
//!   0044 adds a trigger that refuses every change of `tenants.plan` by a transaction that did
//!   not set `ruum.plan_change` to `gated`; only this release's `set_plan_audited` sets it, after
//!   the gate below. An old server can change no plan at all once the migration ran (Kimi
//!   re-check of card PLAN-2c).
//! - This release's servers: the server setting `RUUM_PLAN_DOWNGRADES`
//!   ([`downgrades_setting`]) gates every change with a lower limit. Unset or `paused` refuses
//!   it with `409 conflict` and the hint `plan_downgrades_paused` ([`downgrades_paused`]); `on`
//!   allows it.
//!
//! A change with no lower limit (an upgrade from Personal to Team) passes this release's gate:
//! an old server that read the plan before it only refuses more than the new plan would. The
//! operator sets `on` only when no server of the release before PLAN-2 runs any more (the
//! release rule of migration 0044), and sets it back to `paused` before a rollback to that
//! release. Every later release has the limit lock and the grace, so a rollout from this
//! release on needs no pause (Kimi re-check of PLAN-2 on the run 38 main, finding 2).
//!
//! A lower version limit (`version_days`, `version_count`) does not remove versions at once:
//! the history of the plan before stays for [`crate::tenants::hold::VERSION_GRACE_DAYS`] days
//! ([`VersionGrace`]); the refusal `plan_lower_limits` says so (`details.versions_kept_days`)
//! and the audit entry names the date (`data.versions_kept_until`). See `tenants::hold` for
//! why.

use super::{OWNERS_SHOWN, PlatformAdmin, REASON_MAX, WRITE_SIGN_IN_MINUTES, sign_in_again};
use crate::Services;
use crate::actor::{Actor, Context};
use crate::agents::guest_agent_limit;
use crate::apps::plan::AppPlanLimits;
use crate::audit::NewAuditEntry;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::check_name;
use crate::ids::TenantId;
use crate::tenants::{
    DatabaseUsage, MemberRole, Plan, Usage, VersionGrace, database_limits, tenant_limits,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU8, Ordering};

/// The audit action of a plan change.
pub const PLAN_CHANGED: &str = "platform.plan_changed";

/// The gate of changes with a lower limit (`RUUM_PLAN_DOWNGRADES`, see the module docs): not
/// set (a process that never read the setting, as unit tests), open, or paused.
static DOWNGRADES: AtomicU8 = AtomicU8::new(DOWNGRADES_UNSET);
const DOWNGRADES_UNSET: u8 = 0;
const DOWNGRADES_OPEN: u8 = 1;
const DOWNGRADES_PAUSED: u8 = 2;

/// Reads `RUUM_PLAN_DOWNGRADES`: `on` opens the gate (`true`); unset, empty or `paused` keeps
/// it closed (`false`), so a server that nobody configured refuses lower limits while a server
/// of the release before PLAN-2 may still run. Any other value is an error at start.
pub fn downgrades_setting(value: Option<&str>) -> Result<bool> {
    match value.map(str::trim) {
        None | Some("") | Some("paused") => Ok(false),
        Some("on") => Ok(true),
        Some(_) => Err(Error::Internal(
            "RUUM_PLAN_DOWNGRADES must be `on` or `paused`".into(),
        )),
    }
}

/// Sets the gate of this process (`identity::setup::install`, from [`downgrades_setting`]).
pub fn configure_downgrades(open: bool) {
    DOWNGRADES.store(
        if open {
            DOWNGRADES_OPEN
        } else {
            DOWNGRADES_PAUSED
        },
        Ordering::Relaxed,
    );
}

/// Whether changes with a lower limit may run. A process that never set the gate (unit tests,
/// tools) has it open; the server always sets it at start.
fn downgrades_open() -> bool {
    DOWNGRADES.load(Ordering::Relaxed) != DOWNGRADES_PAUSED
}

/// `409 conflict`, hint `plan_downgrades_paused`: changes with a lower limit wait until no
/// server of the release before PLAN-2 runs (`RUUM_PLAN_DOWNGRADES`).
pub fn downgrades_paused() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "plan changes that lower a limit are paused while servers of an older release may \
             run",
        )
        .with_hint("plan_downgrades_paused"),
    )
}

/// A change of plan (`PlanChange` of the admin contract).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub plan: Plan,
    pub reason: String,
    /// `details.confirmation` of the refusal `plan_lower_limits`: the admin read the lower
    /// limits of `details.lower` ([`confirmation_of`]).
    #[serde(default)]
    pub confirmation: Option<String>,
}

/// A limit that the new plan makes lower. `from` and `to` are numbers (bytes, days or counts,
/// as the name says), booleans (`app_always_on`) or `null` (no limit).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LowerLimit {
    pub limit: &'static str,
    pub from: Value,
    pub to: Value,
}

/// A count of the space that is over a lower limit of the new plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct OverLimit {
    pub limit: &'static str,
    pub used: i64,
    pub max: i64,
}

/// What a space holds, for [`over_limits`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub apps: u32,
    pub usage_members: u32,
    pub agents: u32,
    /// The most live agents that one guest owns: each guest has their own limit
    /// (`agents::guest_agent_limit`, the limit `guest_agents`), apart from `agents`.
    pub guest_agents: u32,
    pub storage_bytes: i64,
    pub databases: DatabaseUsage,
}

impl Counts {
    fn of(usage: &Usage, guest_agents: u32, apps: u32, databases: DatabaseUsage) -> Self {
        Self {
            apps,
            usage_members: usage.members,
            agents: usage.agents,
            guest_agents,
            storage_bytes: usage.storage_bytes,
            databases,
        }
    }
}

/// One limit of both plans: `None` is no limit.
struct Pair {
    limit: &'static str,
    from: Option<i64>,
    to: Option<i64>,
}

fn pair(limit: &'static str, from: Option<impl Into<i64>>, to: Option<impl Into<i64>>) -> Pair {
    Pair {
        limit,
        from: from.map(Into::into),
        to: to.map(Into::into),
    }
}

impl Pair {
    /// The new limit is lower: a limit where there was none, or a smaller one.
    fn lower(&self) -> bool {
        match (self.from, self.to) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(f), Some(t)) => t < f,
        }
    }
}

/// Every numeric limit of `from` and `to` for a tenant with `members` members (team limits grow
/// per member), by name. The names of `details.lower`, `details.over` and the audit entry.
fn pairs(from: Plan, to: Plan, members: u32) -> Vec<Pair> {
    let (o, n) = (tenant_limits(from, members), tenant_limits(to, members));
    let (od, nd) = (database_limits(from, members), database_limits(to, members));
    let (oa, na) = (AppPlanLimits::of(from), AppPlanLimits::of(to));
    vec![
        pair(
            "storage_bytes",
            Some(o.storage_bytes),
            Some(n.storage_bytes),
        ),
        pair(
            "max_file_bytes",
            Some(o.max_file_bytes),
            Some(n.max_file_bytes),
        ),
        pair("version_days", o.version_days, n.version_days),
        pair("version_count", o.version_count, n.version_count),
        pair("trash_days", Some(o.trash_days), Some(n.trash_days)),
        pair(
            "admin_restore_days",
            Some(o.admin_restore_days),
            Some(n.admin_restore_days),
        ),
        pair("agents", Some(o.agents), Some(n.agents)),
        // Each guest's own agent limit: the allowance of one member, not per member on team
        // (Kimi re-check of PLAN-2 on the run 38 main, finding 1).
        pair(
            "guest_agents",
            Some(guest_agent_limit(from)),
            Some(guest_agent_limit(to)),
        ),
        pair("members", o.members, n.members),
        pair(
            "databases.postgres.count",
            od.postgres.count,
            nd.postgres.count,
        ),
        pair(
            "databases.postgres.size_bytes",
            od.postgres.size_bytes,
            nd.postgres.size_bytes,
        ),
        pair("databases.sqlite.count", od.sqlite.count, nd.sqlite.count),
        pair(
            "databases.sqlite.size_bytes",
            od.sqlite.size_bytes,
            nd.sqlite.size_bytes,
        ),
        pair("databases.branches", od.branches, nd.branches),
        pair("apps", oa.apps, na.apps),
        pair(
            "app_preview_days",
            Some(oa.preview_days),
            Some(na.preview_days),
        ),
        pair(
            "app_max_archive_bytes",
            Some(oa.max_archive_bytes),
            Some(na.max_archive_bytes),
        ),
        pair(
            "app_max_archive_files",
            Some(oa.max_archive_files),
            Some(na.max_archive_files),
        ),
        pair("app_memory_mb", Some(oa.memory_mb), Some(na.memory_mb)),
        pair(
            "app_max_instances",
            Some(oa.max_instances),
            Some(na.max_instances),
        ),
        pair(
            "app_telemetry_days",
            Some(oa.telemetry_days),
            Some(na.telemetry_days),
        ),
    ]
}

/// The limits that a change from `from` to `to` makes lower, for a tenant with `members`
/// members. Empty for the same plan and for a plan whose every limit is the same or higher.
pub fn lower_limits(from: Plan, to: Plan, members: u32) -> Vec<LowerLimit> {
    let mut v: Vec<LowerLimit> = pairs(from, to, members)
        .into_iter()
        .filter(Pair::lower)
        .map(|p| LowerLimit {
            limit: p.limit,
            from: json!(p.from),
            to: json!(p.to),
        })
        .collect();
    let (oa, na) = (AppPlanLimits::of(from), AppPlanLimits::of(to));
    if oa.always_on && !na.always_on {
        v.push(LowerLimit {
            limit: "app_always_on",
            from: json!(true),
            to: json!(false),
        });
    }
    v
}

/// The counts of the space that are over a limit that the change from `from` to `to` makes
/// lower. A count at the limit is not over; a limit that does not get lower is never checked.
pub fn over_limits(from: Plan, to: Plan, c: &Counts) -> Vec<OverLimit> {
    let used = |limit: &str| -> Option<i64> {
        Some(match limit {
            "apps" => i64::from(c.apps),
            "members" => i64::from(c.usage_members),
            "agents" => i64::from(c.agents),
            "guest_agents" => i64::from(c.guest_agents),
            "storage_bytes" => c.storage_bytes,
            "databases.postgres.count" => i64::from(c.databases.postgres.count),
            "databases.sqlite.count" => i64::from(c.databases.sqlite.count),
            "databases.branches" => i64::from(c.databases.branches),
            _ => return None,
        })
    };
    pairs(from, to, c.usage_members)
        .into_iter()
        .filter(Pair::lower)
        .filter_map(|p| {
            let max = p.to?;
            let used = used(p.limit)?;
            (used > max).then_some(OverLimit {
                limit: p.limit,
                used,
                max,
            })
        })
        .collect()
}

/// `409 conflict`, hint `plan_over_limits`: the space holds more than the new plan allows.
fn over_error(over: &[OverLimit]) -> Error {
    let names: Vec<&str> = over.iter().map(|o| o.limit).collect();
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!(
                "the space holds more than the new plan allows ({}); its people must remove \
                 some first",
                names.join(", ")
            ),
        )
        .with_hint("plan_over_limits")
        .with_details(json!({ "over": over })),
    )
}

/// The confirmation of a change from `from` to `to` with the lower limits `lower`: the SHA-256
/// (hex) of the three. A confirmation names exactly what the admin was shown; any other plan
/// before the change, other plan or other list has another value.
pub fn confirmation_of(from: Plan, to: Plan, lower: &[LowerLimit]) -> String {
    use sha2::{Digest, Sha256};
    let body = json!({ "v": 1, "from": from, "to": to, "lower": lower });
    hex::encode(Sha256::digest(body.to_string().as_bytes()))
}

/// A time as RFC 3339 (UTC), as the answers write it.
fn rfc3339(t: time::OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// `409 conflict`, hint `plan_lower_limits`: the new plan has lower limits; send the change
/// again with `confirmation` set to `details.confirmation`.
/// When a version limit is in `lower`, `details.versions_kept_days` says how long the old
/// version history stays after the change ([`VersionGrace`], card PLAN-2).
fn lower_error(lower: &[LowerLimit], confirmation: String) -> Error {
    let mut details = json!({ "lower": lower, "confirmation": confirmation });
    if lower
        .iter()
        .any(|l| l.limit == "version_days" || l.limit == "version_count")
    {
        details["versions_kept_days"] = json!(crate::tenants::hold::VERSION_GRACE_DAYS);
    }
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the new plan has lower limits; read them and confirm the change",
        )
        .with_hint("plan_lower_limits")
        .with_details(details),
    )
}

/// Sets the plan of `tenant`, with a reason (see the module docs). Platform admins only; the
/// admin's sign-in must be at most [`WRITE_SIGN_IN_MINUTES`] old (`403`, hint
/// `platform_admin_sign_in_again`); an unknown tenant is `404`; a reason that is empty, longer
/// than [`REASON_MAX`] or holds control characters is `422`. The same plan again changes
/// nothing and writes no entry (a retry is safe). `client` is for the server log line only.
pub async fn set_plan(
    services: &Services,
    admin: &PlatformAdmin,
    tenant: TenantId,
    req: PlanRequest,
    client: &crate::audit::events::ClientInfo,
) -> Result<super::AdminTenant> {
    change_plan(services, admin, tenant, req, client, downgrades_open()).await
}

/// [`set_plan`] with the gate of changes with a lower limit given (`downgrades`: open).
async fn change_plan(
    services: &Services,
    admin: &PlatformAdmin,
    tenant: TenantId,
    req: PlanRequest,
    client: &crate::audit::events::ClientInfo,
    downgrades: bool,
) -> Result<super::AdminTenant> {
    if crate::now() - admin.signed_in_at > time::Duration::minutes(WRITE_SIGN_IN_MINUTES) {
        return Err(sign_in_again());
    }
    let reason = check_name("the reason", &req.reason, REASON_MAX)?;
    let t = services.tenants.find(tenant).await?;
    if t.plan == req.plan {
        let owners = services
            .tenants
            .owners_of(&[t.id], OWNERS_SHOWN)
            .await?
            .remove(&t.id);
        return super::admin_tenant(services, t, owners).await;
    }
    // Lock order: the site lock of the tenant (exclusive), then its limit lock. The site lock
    // is needed only when the storage limit gets lower: static-site writers check their quota
    // under it (shared), so none writes between the count below and the change. A move from
    // Free lowers only the version count and must not wait for the object store (Kimi review
    // of PLAN-ADMIN, round 2).
    let members_before = services.tenants.usage_of(t.id).await?.members;
    let lower_before = lower_limits(t.plan, req.plan, members_before);
    // The gate first, before any lock (see the module docs); checked again under the hold.
    if !lower_before.is_empty() && !downgrades {
        return Err(downgrades_paused());
    }
    let sites_lower = lower_before.iter().any(|l| l.limit == "storage_bytes");
    let _sites = if sites_lower {
        Some(
            services
                .apps
                .lock_sites(t.id, true, crate::apps::static_gc::SITE_LOCK_WAIT)
                .await?,
        )
    } else {
        None
    };
    // The bytes of the static sites, read under the site lock (it keeps them as they are) and
    // before the limit lock: a listing of the object store can take seconds, and every file
    // commit of the space waits for the limit lock (review of PLAN-2, required change 3). The
    // listing runs only when the storage limit gets lower (Kimi review of PLAN-ADMIN, round 2):
    // a move from Free lowers only the version count, and an object store that does not
    // answer must not block it.
    let site_bytes = if sites_lower {
        Some(services.apps.sites().stored_bytes(t.id).await?)
    } else {
        None
    };
    // The limit lock (card PLAN-2, T-314): no count of the space grows, and no other plan
    // change runs, from here to the write. The plan read under it must be the one read above
    // (the confirmation names it).
    let hold = services.tenants.hold_limits(t.id).await?;
    if hold.plan != t.plan {
        return Err(crate::tenants::plan_changed());
    }
    let usage = services.tenants.usage_of(t.id).await?;
    let lower = lower_limits(t.plan, req.plan, usage.members);
    if lower.iter().any(|l| l.limit == "storage_bytes") && !sites_lower {
        // The member count changed between the two reads, and with it the storage limits:
        // the site lock is not held. The admin sends the change again.
        return Err(crate::tenants::plan_changed());
    }
    if !lower.is_empty() && !downgrades {
        return Err(downgrades_paused());
    }
    if !lower.is_empty() {
        // Copies whose app row is not written yet count too (card LIMITS-3, T-319).
        let apps = services.apps.plan_count(t.id).await?;
        let databases = services.databases.usage(t.id).await?;
        // Read under the hold too: a guest's registration and re-enable take the limit lock.
        let guest_agents = services.tenants.most_guest_agents(t.id).await?;
        let mut counts = Counts::of(&usage, guest_agents, apps, databases);
        // The storage quota counts files and the objects of static sites, as
        // `AppService::static_free_bytes` does (Kimi review of PLAN-ADMIN, round 1, finding 2).
        if let Some(sites) = site_bytes {
            counts.storage_bytes = counts
                .storage_bytes
                .saturating_add(i64::try_from(sites).unwrap_or(i64::MAX));
        }
        let over = over_limits(t.plan, req.plan, &counts);
        if !over.is_empty() {
            return Err(over_error(&over));
        }
        // The confirmation must name this plan before the change, this plan and this list.
        let confirmation = confirmation_of(t.plan, req.plan, &lower);
        if req.confirmation.as_deref() != Some(confirmation.as_str()) {
            return Err(lower_error(&lower, confirmation));
        }
    }
    // A lower version limit keeps the old history until a stated date (card PLAN-2, T-316).
    let grace = VersionGrace::after_change(
        &tenant_limits(t.plan, usage.members),
        &tenant_limits(req.plan, usage.members),
        services.tenants.version_grace(t.id).await?.as_ref(),
        crate::now(),
    );
    // Recorded, not refused, as for approvals: the only admin may change a space they belong to.
    let role: Option<MemberRole> = services.tenants.role_of(t.id, admin.user).await?;
    let ctx = Context {
        tenant: t.id,
        actor: Actor::user(admin.user),
        scope: None,
        idempotency_key: None,
    };
    // No `.client(..)` and no sign-in identity: the tenant reads the entry (design 8.5).
    let mut data = json!({
        "plan": req.plan,
        "reason": reason,
        "admin_role_in_tenant": role,
        "lower_limits": lower,
    });
    if let Some(g) = &grace {
        data["versions_kept_until"] = json!(rfc3339(g.until));
    }
    let entry = NewAuditEntry::new(PLAN_CHANGED)
        .target("tenant", t.id)
        .data(data);
    let after = services
        .tenants
        .set_plan_audited(&ctx, hold, req.plan, grace, entry)
        .await?;
    tracing::info!(
        tenant = %t.id,
        admin = %admin.user,
        ip = client.ip.as_deref().unwrap_or("-"),
        before = ?t.plan,
        after = ?after.plan,
        "a platform admin changed the plan of a tenant"
    );
    let owners = services
        .tenants
        .owners_of(&[after.id], OWNERS_SHOWN)
        .await?
        .remove(&after.id);
    super::admin_tenant(services, after, owners).await
}

#[cfg(test)]
mod tests;
