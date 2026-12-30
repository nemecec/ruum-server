//! The conformance suites of `AgentStore` and `OAuthServer` (in memory and Postgres).

use super::oauth::*;
use super::*;
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::error::ErrorCode;
use crate::identity::secret::pkce_challenge;
use crate::identity::tests::{Area, code, ctx, user};
use crate::identity::{TokenType, User};
use crate::tenants::{MemberRole, Tenant};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "http://127.0.0.1:33418/callback";

struct Team {
    tenant: Tenant,
    owner: User,
    member: User,
}

async fn team(a: &Area) -> Team {
    let owner = user(a, "owner").await;
    let tenant = a
        .tenants
        .create_team(&Actor::user(owner.id), "Agents Inc".into())
        .await
        .unwrap();
    let member = user(a, "member").await;
    let (_i, token) = a
        .tenants
        .invite(
            &ctx(tenant.id, owner.id),
            member.email.clone(),
            MemberRole::Member,
            None,
        )
        .await
        .unwrap();
    a.tenants
        .accept_invitation(&Actor::user(member.id), &token)
        .await
        .unwrap();
    Team {
        tenant,
        owner,
        member,
    }
}

fn scope(subtree: Option<NodeId>, max_role: Role) -> AgentScope {
    AgentScope {
        subtree,
        max_role,
        expires_at: None,
        budget: Budget::default(),
    }
}

fn new_agent(name: &str, subtree: Option<NodeId>) -> NewAgent {
    NewAgent {
        name: name.into(),
        description: Some("does things".into()),
        scope: scope(subtree, Role::Edit),
    }
}

/// The context of an agent acting for `owner`.
fn as_agent(tenant: TenantId, agent: &Agent) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: agent.id.into(),
            },
            on_behalf_of: Some(agent.owner_id),
        },
        scope: Some(agent.scope.as_scope()),
        idempotency_key: None,
    }
}

async fn agents_belong_to_their_owner(a: Area) {
    let t = team(&a).await;
    let (tid, oc, mc) = (
        t.tenant.id,
        ctx(t.tenant.id, t.owner.id),
        ctx(t.tenant.id, t.member.id),
    );
    let agent = a
        .agents
        .register(
            &mc,
            new_agent("garden builder", Some(t.tenant.root_node_id)),
        )
        .await
        .unwrap();
    assert_eq!(agent.owner_id, t.member.id);
    assert_eq!(agent.scope.subtree, Some(t.tenant.root_node_id));
    let mine = a
        .agents
        .register(&oc, new_agent("owner's", None))
        .await
        .unwrap();
    // The member sees its agent; the owner (an admin) sees all; the member does not see others.
    assert_eq!(
        a.agents
            .list(&mc, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        a.agents
            .list(&oc, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    assert_eq!(
        a.agents
            .list(&oc, Some(t.member.id), PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(code(a.agents.get(&mc, mine.id).await), ErrorCode::NotFound);
    assert_eq!(a.agents.get(&oc, agent.id).await.unwrap().id, agent.id);
    // An agent sees itself in the list, but not its record.
    let ac = as_agent(tid, &agent);
    let listed = a
        .agents
        .list(&ac, None, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].id, agent.id);
    assert_eq!(
        code(a.agents.get(&ac, agent.id).await),
        ErrorCode::PermissionDenied
    );
    // Only the owner changes it; an agent never.
    let changed = a
        .agents
        .update(
            &mc,
            agent.id,
            AgentUpdate {
                name: Some("renamed".into()),
                description: Some(None),
                scope: Some(scope(None, Role::View)),
            },
        )
        .await
        .unwrap();
    assert_eq!(changed.name, "renamed");
    assert_eq!(changed.description, None);
    assert_eq!(changed.scope.max_role, Role::View);
    assert_eq!(
        code(a.agents.update(&oc, agent.id, AgentUpdate::default()).await),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        code(
            a.agents
                .update(
                    &ac,
                    agent.id,
                    AgentUpdate {
                        scope: Some(scope(None, Role::Manage)),
                        ..AgentUpdate::default()
                    }
                )
                .await
        ),
        ErrorCode::UserRequired
    );
    assert_eq!(
        code(a.agents.register(&ac, new_agent("child", None)).await),
        ErrorCode::UserRequired
    );
    // Disable (admin) and enable (owner).
    let d = a.agents.set_disabled(&oc, agent.id, true).await.unwrap();
    assert_eq!(d.disabled_reason, Some(DisabledReason::ByAdmin));
    assert_eq!(
        code(a.agents.authenticate(tid, agent.id).await),
        ErrorCode::AgentDisabled
    );
    assert_eq!(
        code(a.agents.set_disabled(&oc, agent.id, false).await),
        ErrorCode::PermissionDenied
    );
    let e = a.agents.set_disabled(&mc, agent.id, false).await.unwrap();
    assert!(e.disabled_at.is_none());
    assert_eq!(
        a.agents.authenticate(tid, agent.id).await.unwrap().id,
        agent.id
    );
    assert!(
        a.agents
            .activity(&mc, agent.id, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        code(
            a.agents
                .register(
                    &mc,
                    NewAgent {
                        name: "".into(),
                        description: None,
                        scope: scope(None, Role::View)
                    }
                )
                .await
        ),
        ErrorCode::ValidationFailed
    );
}

async fn a_scope_subtree_stays_in_the_tenant(a: Area) {
    let t = team(&a).await;
    let other = team(&a).await;
    let mc = ctx(t.tenant.id, t.member.id);
    assert_eq!(
        code(
            a.agents
                .register(&mc, new_agent("escape", Some(other.tenant.root_node_id)))
                .await
        ),
        ErrorCode::NotFound
    );
    let agent = a.agents.register(&mc, new_agent("ok", None)).await.unwrap();
    assert_eq!(
        code(
            a.agents
                .update(
                    &mc,
                    agent.id,
                    AgentUpdate {
                        scope: Some(scope(Some(other.tenant.root_node_id), Role::View)),
                        ..AgentUpdate::default()
                    }
                )
                .await
        ),
        ErrorCode::NotFound
    );
    // Another tenant's agent is not found.
    assert_eq!(
        code(
            a.agents
                .get(&ctx(other.tenant.id, other.owner.id), agent.id)
                .await
        ),
        ErrorCode::NotFound
    );
}

async fn the_agent_limit_holds(a: Area) {
    let solo = user(&a, "solo").await;
    let c = ctx(solo.home_tenant_id, solo.id);
    // The free plan allows two agents.
    a.agents.register(&c, new_agent("one", None)).await.unwrap();
    let two = a.agents.register(&c, new_agent("two", None)).await.unwrap();
    assert_eq!(
        code(a.agents.register(&c, new_agent("three", None)).await),
        ErrorCode::PlanLimitReached
    );
    // A disabled agent does not count.
    a.agents.set_disabled(&c, two.id, true).await.unwrap();
    a.agents
        .register(&c, new_agent("three", None))
        .await
        .unwrap();
}

/// Card PLAN-2, T-315: a re-enabled agent counts against the agent limit as a new one does,
/// so disable, register and re-enable never go over the limit. The guest's own limit holds the
/// same way.
async fn reenabling_counts_against_the_agent_limit(a: Area) {
    let solo = user(&a, "solo").await;
    let c = ctx(solo.home_tenant_id, solo.id);
    // The free plan allows two agents.
    a.agents.register(&c, new_agent("one", None)).await.unwrap();
    let two = a.agents.register(&c, new_agent("two", None)).await.unwrap();
    a.agents.set_disabled(&c, two.id, true).await.unwrap();
    let three = a
        .agents
        .register(&c, new_agent("three", None))
        .await
        .unwrap();
    assert_eq!(
        code(a.agents.set_disabled(&c, two.id, false).await),
        ErrorCode::PlanLimitReached
    );
    let still = a.agents.get(&c, two.id).await.unwrap();
    assert!(
        still.disabled_at.is_some(),
        "the refused agent stays disabled"
    );
    assert_eq!(a.tenants.usage(&c).await.unwrap().agents, 2);
    // With a free place, the agent comes back.
    a.agents.set_disabled(&c, three.id, true).await.unwrap();
    let back = a.agents.set_disabled(&c, two.id, false).await.unwrap();
    assert!(back.disabled_at.is_none());
    // Enabling an agent that is not disabled needs no place.
    a.agents.set_disabled(&c, two.id, false).await.unwrap();

    // A guest: the guest limit counts the guest's own agents.
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let guest = user(&a, "guest").await;
    let (_i, token) = a
        .tenants
        .invite(&oc, guest.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    let gc = ctx(tid, guest.id);
    let own = guest_agent_limit(t.tenant.plan);
    let mut ids = Vec::new();
    for i in 0..own {
        let ag = a
            .agents
            .register(&gc, new_agent(&format!("guest {i}"), None))
            .await
            .unwrap();
        ids.push(ag.id);
    }
    a.agents.set_disabled(&gc, ids[0], true).await.unwrap();
    a.agents
        .register(&gc, new_agent("guest again", None))
        .await
        .unwrap();
    assert_eq!(
        code(a.agents.set_disabled(&gc, ids[0], false).await),
        ErrorCode::PlanLimitReached
    );
}

/// Card PLAN-2, T-314: while the limit lock of a tenant is held (a plan change, or another
/// counted write), a registration and a re-enable wait, and they read the plan only after it:
/// a plan written under the lock is the one they check.
async fn counted_agent_writes_wait_for_the_limit_lock(a: Area) {
    use std::time::Duration;
    let solo = user(&a, "solo").await;
    let tenant = solo.home_tenant_id;
    let c = ctx(tenant, solo.id);
    a.agents.register(&c, new_agent("one", None)).await.unwrap();
    let two = a.agents.register(&c, new_agent("two", None)).await.unwrap();
    a.agents.set_disabled(&c, two.id, true).await.unwrap();
    // The space moves to Personal under the lock; a registration and a re-enable wait.
    let hold = a.tenants.hold_limits(tenant).await.unwrap();
    assert_eq!(hold.plan, crate::tenants::Plan::Free);
    let (agents, rc) = (a.agents.clone(), c.clone());
    let register =
        tokio::spawn(async move { agents.register(&rc, new_agent("three", None)).await });
    let (agents, ec) = (a.agents.clone(), c.clone());
    let enable = tokio::spawn(async move { agents.set_disabled(&ec, two.id, false).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!register.is_finished(), "a registration waits for the lock");
    assert!(!enable.is_finished(), "a re-enable waits for the lock");
    let entry = crate::audit::NewAuditEntry::new("platform.plan_changed")
        .target("tenant", tenant)
        .data(serde_json::json!({ "plan": "personal" }));
    a.tenants
        .set_plan_audited(&c, hold, crate::tenants::Plan::Personal, None, entry)
        .await
        .unwrap();
    // Both read Personal (more than two agents), so both go through.
    let registered = tokio::time::timeout(Duration::from_secs(10), register)
        .await
        .expect("the registration goes on")
        .unwrap();
    let enabled = tokio::time::timeout(Duration::from_secs(10), enable)
        .await
        .expect("the re-enable goes on")
        .unwrap();
    registered.unwrap();
    enabled.unwrap();
    assert_eq!(a.tenants.usage(&c).await.unwrap().agents, 3);
}

/// Card PLAN-2, T-314, with real concurrency: registrations and a smaller plan race. The plan
/// change counts under the limit lock and writes in it (as `admin::set_plan` does): either it
/// is refused because the space holds too many agents, or the space ends with at most the
/// new limit. Never above it.
async fn registrations_and_a_smaller_plan_never_end_over_the_limit(a: Area) {
    use crate::tenants::{Plan, tenant_limits};
    for round in 0..6 {
        let solo = user(&a, &format!("racer{round}")).await;
        let tenant = solo.home_tenant_id;
        let c = ctx(tenant, solo.id);
        let admin = user(&a, &format!("admin{round}")).await;
        let actx = ctx(tenant, admin.id);
        // Personal first (no limit check: the hold is the whole plan change here).
        let hold = a.tenants.hold_limits(tenant).await.unwrap();
        a.tenants
            .set_plan_audited(
                &actx,
                hold,
                Plan::Personal,
                None,
                crate::audit::NewAuditEntry::new("platform.plan_changed")
                    .target("tenant", tenant)
                    .data(serde_json::json!({})),
            )
            .await
            .unwrap();
        a.agents
            .register(&c, new_agent("first", None))
            .await
            .unwrap();
        let free_max = tenant_limits(Plan::Free, 1).agents;
        let mut tasks = Vec::new();
        for i in 0..4 {
            let (agents, rc) = (a.agents.clone(), c.clone());
            tasks.push(tokio::spawn(async move {
                agents
                    .register(&rc, new_agent(&format!("r{i}"), None))
                    .await
            }));
        }
        let (tenants, ac) = (a.tenants.clone(), actx.clone());
        let change = tokio::spawn(async move {
            let hold = tenants.hold_limits(tenant).await?;
            let used = tenants.usage_of(tenant).await?.agents;
            if used > free_max {
                return Ok(false);
            }
            tenants
                .set_plan_audited(
                    &ac,
                    hold,
                    Plan::Free,
                    None,
                    crate::audit::NewAuditEntry::new("platform.plan_changed")
                        .target("tenant", tenant)
                        .data(serde_json::json!({})),
                )
                .await
                .map(|_| true)
        });
        for t in tasks {
            let _ = t.await.unwrap();
        }
        let changed: crate::error::Result<bool> = change.await.unwrap();
        let changed = changed.unwrap();
        let plan = a.tenants.find(tenant).await.unwrap().plan;
        let live = a.tenants.usage_of(tenant).await.unwrap().agents;
        if changed {
            assert_eq!(plan, Plan::Free);
            assert!(live <= free_max, "round {round}: {live} agents on Free");
        } else {
            assert_eq!(plan, Plan::Personal);
        }
    }
}

/// A team of a new owner with one guest, moved to Personal (no limit check: the hold is the
/// whole plan change here). Returns the tenant, the owner's and the guest's contexts.
async fn personal_team_with_guest(a: &Area, tag: &str) -> (TenantId, Context, Context) {
    let owner = user(a, &format!("owner-{tag}")).await;
    let tenant = a
        .tenants
        .create_team(&Actor::user(owner.id), format!("Guests {tag}"))
        .await
        .unwrap();
    let oc = ctx(tenant.id, owner.id);
    let guest = user(a, &format!("guest-{tag}")).await;
    let (_i, token) = a
        .tenants
        .invite(&oc, guest.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    let hold = a.tenants.hold_limits(tenant.id).await.unwrap();
    a.tenants
        .set_plan_audited(
            &oc,
            hold,
            crate::tenants::Plan::Personal,
            None,
            crate::audit::NewAuditEntry::new("platform.plan_changed")
                .target("tenant", tenant.id)
                .data(serde_json::json!({})),
        )
        .await
        .unwrap();
    (tenant.id, oc, ctx(tenant.id, guest.id))
}

/// Kimi re-check of PLAN-2 on the run 38 main, finding 1: the plan change reads the most live
/// agents of one guest (`TenantStore::most_guest_agents`), and a guest over the guest limit of
/// the new plan blocks it (`admin::plan::over_limits`); at the limit it does not.
async fn a_smaller_plan_sees_each_guests_agents(a: Area) {
    use crate::admin::plan::{Counts, over_limits};
    use crate::tenants::Plan;
    let (tid, oc, gc) = personal_team_with_guest(&a, "count").await;
    assert_eq!(a.tenants.most_guest_agents(tid).await.unwrap(), 0);
    // The owner's agents are the tenant's, not a guest's.
    a.agents
        .register(&oc, new_agent("owner's", None))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for i in 0..3 {
        ids.push(
            a.agents
                .register(&gc, new_agent(&format!("guest {i}"), None))
                .await
                .unwrap()
                .id,
        );
    }
    assert_eq!(a.tenants.most_guest_agents(tid).await.unwrap(), 3);
    assert_eq!(a.tenants.usage_of(tid).await.unwrap().agents, 1);
    let counts = |guest_agents| Counts {
        usage_members: 1,
        agents: 1,
        guest_agents,
        ..Counts::default()
    };
    let over = over_limits(Plan::Personal, Plan::Free, &counts(3));
    assert_eq!(over.len(), 1, "{over:?}");
    assert_eq!(
        (over[0].limit, over[0].used, over[0].max),
        ("guest_agents", 3, 2)
    );
    // A disabled agent does not count: at the limit, nothing is over.
    a.agents.set_disabled(&gc, ids[0], true).await.unwrap();
    let most = a.tenants.most_guest_agents(tid).await.unwrap();
    assert_eq!(most, 2);
    assert_eq!(
        over_limits(Plan::Personal, Plan::Free, &counts(most)),
        vec![]
    );
}

/// Card CORE-3, backlog T-333: a member who becomes a guest keeps at most the agents that a
/// guest may own. Over that count the change is `409 guest_agents_over_limit` with the numbers,
/// and nothing changes (no role, no agent); at the limit it goes through. A guest who becomes a
/// member is not checked against it, and neither is a change between other roles.
async fn a_member_with_too_many_agents_does_not_become_a_guest(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let mc = ctx(tid, t.member.id);
    let max = guest_agent_limit(t.tenant.plan);
    let mut ids = Vec::new();
    for i in 0..=max {
        let ag = a
            .agents
            .register(&mc, new_agent(&format!("m{i}"), None))
            .await;
        ids.push(ag.unwrap().id);
    }
    let e = a
        .tenants
        .set_member_role(&oc, t.member.id, MemberRole::Guest)
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert_eq!(e.hint.as_deref(), Some("guest_agents_over_limit"));
    assert_eq!(
        e.details.as_deref(),
        Some(&serde_json::json!({
            "over": [{ "limit": "guest_agents", "used": max + 1, "max": max }]
        }))
    );
    let role = || async { a.tenants.role_of(tid, t.member.id).await.unwrap() };
    assert_eq!(role().await, Some(MemberRole::Member));
    for id in &ids {
        assert!(a.agents.get(&mc, *id).await.unwrap().disabled_at.is_none());
    }
    // Other role changes do not look at the guest limit.
    for r in [MemberRole::Admin, MemberRole::Member] {
        a.tenants
            .set_member_role(&oc, t.member.id, r)
            .await
            .unwrap();
    }
    // An admin turns one agent off; at the limit the change goes through.
    a.agents.set_disabled(&oc, ids[0], true).await.unwrap();
    a.tenants
        .set_member_role(&oc, t.member.id, MemberRole::Guest)
        .await
        .unwrap();
    assert_eq!(role().await, Some(MemberRole::Guest));
    assert_eq!(a.tenants.most_guest_agents(tid).await.unwrap(), max);
    // The guest cannot turn it on again: the guest limit holds from now on.
    assert_eq!(
        code(a.agents.set_disabled(&mc, ids[0], false).await),
        ErrorCode::PlanLimitReached
    );
}

/// T-333 with real concurrency: a member's registrations race the change to guest. Both take the
/// limit lock, so the person never ends as a guest above the guest limit.
async fn registrations_and_a_change_to_guest_never_end_over_the_limit(a: Area) {
    for _ in 0..4 {
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let mc = ctx(tid, t.member.id);
        let max = guest_agent_limit(t.tenant.plan);
        for i in 1..max {
            a.agents
                .register(&mc, new_agent(&format!("m{i}"), None))
                .await
                .unwrap();
        }
        let tasks: Vec<_> = (0..4)
            .map(|i| {
                let (agents, mc) = (a.agents.clone(), mc.clone());
                tokio::spawn(async move {
                    let _ = agents
                        .register(&mc, new_agent(&format!("r{i}"), None))
                        .await;
                })
            })
            .collect();
        let changed = a
            .tenants
            .set_member_role(&oc, t.member.id, MemberRole::Guest)
            .await
            .is_ok();
        for task in tasks {
            task.await.unwrap();
        }
        let most = a.tenants.most_guest_agents(tid).await.unwrap();
        assert!(!changed || most <= max, "a guest with {most} agents");
    }
}

/// Kimi re-check of PLAN-2 on the run 38 main, finding 1, with real concurrency: a guest's
/// registrations and a smaller plan race. The change reads the guests' agents under the limit
/// lock and writes in it (as `admin::set_plan` does): either it is refused, or the guest ends
/// with at most the new guest limit. Never above it.
async fn guest_registrations_and_a_smaller_plan_never_end_over_the_limit(a: Area) {
    use crate::tenants::Plan;
    for round in 0..6 {
        let (tenant, oc, gc) = personal_team_with_guest(&a, &format!("race{round}")).await;
        a.agents
            .register(&gc, new_agent("first", None))
            .await
            .unwrap();
        let free_max = guest_agent_limit(Plan::Free);
        let mut tasks = Vec::new();
        for i in 0..4 {
            let (agents, rc) = (a.agents.clone(), gc.clone());
            tasks.push(tokio::spawn(async move {
                agents
                    .register(&rc, new_agent(&format!("r{i}"), None))
                    .await
            }));
        }
        let (tenants, ac) = (a.tenants.clone(), oc.clone());
        let change = tokio::spawn(async move {
            let hold = tenants.hold_limits(tenant).await?;
            if tenants.most_guest_agents(tenant).await? > free_max {
                return Ok(false);
            }
            tenants
                .set_plan_audited(
                    &ac,
                    hold,
                    Plan::Free,
                    None,
                    crate::audit::NewAuditEntry::new("platform.plan_changed")
                        .target("tenant", tenant)
                        .data(serde_json::json!({})),
                )
                .await
                .map(|_| true)
        });
        for t in tasks {
            let _ = t.await.unwrap();
        }
        let changed: crate::error::Result<bool> = change.await.unwrap();
        let changed = changed.unwrap();
        let plan = a.tenants.find(tenant).await.unwrap().plan;
        let most = a.tenants.most_guest_agents(tenant).await.unwrap();
        if changed {
            assert_eq!(plan, Plan::Free);
            assert!(
                most <= free_max,
                "round {round}: {most} guest agents on Free"
            );
        } else {
            assert_eq!(plan, Plan::Personal);
        }
    }
}

/// A guest's agents have their own limit and do not use up the tenant's (security review of
/// 2026-11-06: a guest without grants filled the host's agent limit, and the owner got
/// `plan_limit_reached`).
async fn guests_cannot_use_up_the_tenant_agent_limit(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let guest = user(&a, "guest").await;
    let (_i, token) = a
        .tenants
        .invite(&oc, guest.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    assert_eq!(
        a.tenants.role_of(tid, guest.id).await.unwrap(),
        Some(MemberRole::Guest)
    );
    let gc = ctx(tid, guest.id);
    let own = guest_agent_limit(t.tenant.plan);
    let team_limit = crate::tenants::tenant_limits(t.tenant.plan, 2).agents;
    assert!(own < team_limit);
    let mut first = None;
    for i in 0..own {
        let ag = a
            .agents
            .register(&gc, new_agent(&format!("guest {i}"), None))
            .await
            .unwrap();
        first.get_or_insert(ag.id);
    }
    // The guest reaches their own limit ...
    assert_eq!(
        code(a.agents.register(&gc, new_agent("one more", None)).await),
        ErrorCode::PlanLimitReached
    );
    // ... and the tenant's agents are untouched: the owner and the member register up to the
    // tenant's limit, and the guest's agents are not in the usage.
    let mc = ctx(tid, t.member.id);
    for i in 0..team_limit {
        let c = if i % 2 == 0 { &oc } else { &mc };
        a.agents
            .register(c, new_agent(&format!("team {i}"), None))
            .await
            .unwrap();
    }
    assert_eq!(a.tenants.usage(&oc).await.unwrap().agents, team_limit);
    assert_eq!(
        code(a.agents.register(&oc, new_agent("over", None)).await),
        ErrorCode::PlanLimitReached
    );
    // A disabled agent of the guest frees a place for the guest only.
    a.agents
        .set_disabled(&gc, first.unwrap(), true)
        .await
        .unwrap();
    a.agents
        .register(&gc, new_agent("again", None))
        .await
        .unwrap();
    assert_eq!(
        code(a.agents.register(&oc, new_agent("over", None)).await),
        ErrorCode::PlanLimitReached
    );
}

/// While the tenant policy has `allow_guests: false`, a guest registers no new agent, neither
/// with `registerAgent` nor with the OAuth consent (`new_agent`); members still do (decision
/// 0002-2).
async fn guests_register_no_agents_while_guests_are_off(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let guest = user(&a, "guest").await;
    let (_i, token) = a
        .tenants
        .invite(&oc, guest.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    let gc = ctx(tid, guest.id);
    let kept = a
        .agents
        .register(&gc, new_agent("before", None))
        .await
        .unwrap();
    a.tenants
        .update(
            &oc,
            None,
            Some(crate::tenants::TenantPolicyChange {
                allow_guests: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        code(a.agents.register(&gc, new_agent("after", None)).await),
        ErrorCode::PermissionDenied
    );
    let client = register_client(&a).await;
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    let consent = |new_agent: NewAgent| Consent {
        request: sealed.clone(),
        approve: true,
        tenant_id: Some(tid),
        agent_id: None,
        new_agent: Some(new_agent),
    };
    assert_eq!(
        code(
            a.oauth
                .consent(&Actor::user(guest.id), consent(new_agent("oauth", None)))
                .await
        ),
        ErrorCode::PermissionDenied
    );
    // Members are not guests: they still register agents, also through the consent.
    let mc = ctx(tid, t.member.id);
    a.agents
        .register(&mc, new_agent("member", None))
        .await
        .unwrap();
    a.oauth
        .consent(
            &Actor::user(t.member.id),
            consent(new_agent("member oauth", None)),
        )
        .await
        .unwrap();
    // The guest's agent from before stays (the policy refuses only new agents).
    assert!(
        a.agents
            .get(&gc, kept.id)
            .await
            .unwrap()
            .disabled_at
            .is_none()
    );
}

async fn keys_exchange_for_short_tokens(a: Area) {
    let t = team(&a).await;
    let (tid, oc, mc) = (
        t.tenant.id,
        ctx(t.tenant.id, t.owner.id),
        ctx(t.tenant.id, t.member.id),
    );
    let agent = a
        .agents
        .register(&mc, new_agent("script", None))
        .await
        .unwrap();
    let (key, secret) = a
        .agents
        .create_key(&mc, agent.id, Some("laptop".into()), None)
        .await
        .unwrap();
    assert!(secret.starts_with(API_KEY_PREFIX));
    assert_eq!(secret.len(), API_KEY_PREFIX.len() + 43);
    assert!(secret.starts_with(&key.prefix));
    assert!(key.expires_at > crate::now() + time::Duration::days(89));
    // Admins list and revoke keys, but only the owner makes them.
    assert_eq!(
        code(a.agents.create_key(&oc, agent.id, None, None).await),
        ErrorCode::PermissionDenied
    );
    assert_eq!(a.agents.list_keys(&oc, agent.id).await.unwrap().len(), 1);
    assert_eq!(
        code(
            a.agents
                .create_key(
                    &mc,
                    agent.id,
                    None,
                    Some(crate::now() + time::Duration::days(400))
                )
                .await
        ),
        ErrorCode::ValidationFailed
    );
    let token = a.agents.exchange_key(&secret).await.unwrap();
    assert_eq!(token.expires_in, ACCESS_TOKEN_SECONDS);
    assert_eq!(token.issued_token_type.as_deref(), Some(ACCESS_TOKEN_TYPE));
    let claims = a.tokens.verify(&token.access_token).unwrap();
    assert_eq!(claims.typ, TokenType::Agent);
    assert_eq!(claims.tid, Some(tid));
    assert_eq!(claims.obo, Some(t.member.id));
    assert_eq!(claims.agent, Some(agent.id));
    assert!(claims.scope.is_none(), "agent tokens carry no scope");
    assert_eq!(
        code(a.agents.exchange_key("ruum_agent_unknown").await),
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        code(a.agents.exchange_key("garbage").await),
        ErrorCode::Unauthenticated
    );
    // A disabled agent gets no token.
    a.agents.set_disabled(&mc, agent.id, true).await.unwrap();
    assert_eq!(
        code(a.agents.exchange_key(&secret).await),
        ErrorCode::AgentDisabled
    );
    a.agents.set_disabled(&mc, agent.id, false).await.unwrap();
    // A revoked key gets no token.
    a.agents.revoke_key(&oc, agent.id, key.id).await.unwrap();
    assert_eq!(
        code(a.agents.exchange_key(&secret).await),
        ErrorCode::Unauthenticated
    );
    assert!(
        a.agents.list_keys(&mc, agent.id).await.unwrap()[0]
            .revoked_at
            .is_some()
    );
    // Decision 0003-4: each exchange is audited in the agent's tenant, as the agent for its
    // owner; a refused known key with its reason; an unknown key names no tenant.
    let entries = crate::identity::tests::audit_actions(&a, tid).await;
    let used: Vec<_> = entries
        .iter()
        .filter(|e| e.action == "agent.key_used")
        .collect();
    assert_eq!(used.len(), 1);
    assert_eq!(used[0].actor.actor.id.0, agent.id.0);
    assert_eq!(used[0].actor.on_behalf_of, Some(t.member.id));
    assert_eq!(
        used[0].target_id.as_deref(),
        Some(key.id.to_string().as_str())
    );
    let refused: Vec<&str> = entries
        .iter()
        .filter(|e| e.action == "agent.key_refused")
        .map(|e| e.data["reason"].as_str().unwrap())
        .collect();
    assert_eq!(refused, vec!["agent_disabled", "revoked"]);
    assert_eq!(
        code(a.agents.revoke_key(&oc, agent.id, AgentKeyId::new()).await),
        ErrorCode::NotFound
    );
}

async fn register_client(a: &Area) -> OAuthClient {
    a.oauth
        .register_client(ClientRegistration {
            client_name: "Claude".into(),
            redirect_uris: vec![REDIRECT.into()],
            grant_types: vec![],
            response_types: vec![],
            token_endpoint_auth_method: None,
            client_uri: None,
            logo_uri: None,
            software_id: None,
            software_version: None,
        })
        .await
        .unwrap()
}

fn request(client: &OAuthClient, a: &Area) -> AuthorizationRequest {
    AuthorizationRequest {
        client_id: client.client_id.clone(),
        redirect_uri: REDIRECT.into(),
        code_challenge: pkce_challenge(VERIFIER),
        state: Some("xyz".into()),
        resource: a.tokens.audience().to_string(),
        expires_at: crate::now() + time::Duration::minutes(10),
    }
}

fn query_param(url: &str, name: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

async fn oauth_code_flow_with_pkce_and_rotation(a: Area) {
    let t = team(&a).await;
    let member = Actor::user(t.member.id);
    // Registration rules.
    let bad = a
        .oauth
        .register_client(ClientRegistration {
            client_name: "evil".into(),
            redirect_uris: vec!["http://evil.example/cb".into()],
            grant_types: vec![],
            response_types: vec![],
            token_endpoint_auth_method: None,
            client_uri: None,
            logo_uri: None,
            software_id: None,
            software_version: None,
        })
        .await
        .unwrap_err();
    assert_eq!(bad.error, "invalid_redirect_uri");
    let client = register_client(&a).await;
    assert!(client.client_id.starts_with(CLIENT_PREFIX));
    assert_eq!(
        a.oauth
            .get_client(&client.client_id)
            .await
            .unwrap()
            .client_name,
        "Claude"
    );
    let mut wrong = request(&client, &a);
    wrong.redirect_uri = "http://127.0.0.1:1/other".into();
    assert!(a.oauth.start_authorization(wrong).await.is_err());

    // Denial.
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    // The request lives as long as a sign-in, which can come before the consent (backlog T-556).
    let claims = URL_SAFE_NO_PAD.decode(sealed.split('.').nth(1).unwrap());
    let claims: serde_json::Value = serde_json::from_slice(&claims.unwrap()).unwrap();
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        crate::identity::LOGIN_SECONDS
    );
    assert_eq!(
        a.oauth.open_request(&sealed).unwrap().client_id,
        client.client_id
    );
    let denied = a
        .oauth
        .consent(
            &member,
            Consent {
                request: sealed.clone(),
                approve: false,
                tenant_id: None,
                agent_id: None,
                new_agent: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        query_param(&denied, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(query_param(&denied, "state").as_deref(), Some("xyz"));

    // Approval with a new agent.
    let approve = |agent_id: Option<AgentId>, new_agent: Option<NewAgent>| Consent {
        request: sealed.clone(),
        approve: true,
        tenant_id: Some(t.tenant.id),
        agent_id,
        new_agent,
    };
    assert_eq!(
        code(a.oauth.consent(&member, approve(None, None)).await),
        ErrorCode::ValidationFailed
    );
    let stranger = user(&a, "stranger").await;
    assert_eq!(
        code(
            a.oauth
                .consent(
                    &Actor::user(stranger.id),
                    approve(None, Some(new_agent("x", None)))
                )
                .await
        ),
        ErrorCode::NotFound
    );
    let redirect = a
        .oauth
        .consent(&member, approve(None, Some(new_agent("mcp", None))))
        .await
        .unwrap();
    assert!(redirect.starts_with(REDIRECT));
    let code_value = query_param(&redirect, "code").unwrap();
    assert_eq!(query_param(&redirect, "state").as_deref(), Some("xyz"));

    let exchange = |code: &str, verifier: &str| TokenRequest::AuthorizationCode {
        code: code.into(),
        code_verifier: verifier.into(),
        client_id: client.client_id.clone(),
        redirect_uri: REDIRECT.into(),
        resource: None,
    };
    // A wrong verifier spends the code.
    let wrong_verifier = "a".repeat(43);
    assert_eq!(
        a.oauth
            .token(exchange(&code_value, &wrong_verifier))
            .await
            .unwrap_err()
            .error,
        "invalid_grant"
    );
    assert_eq!(
        a.oauth
            .token(exchange(&code_value, VERIFIER))
            .await
            .unwrap_err()
            .error,
        "invalid_grant"
    );

    // A second consent binds the same agent again; this time the code works once.
    let agents = a
        .agents
        .list(&ctx(t.tenant.id, t.member.id), None, PageRequest::default())
        .await
        .unwrap();
    let agent = agents
        .items
        .iter()
        .find(|x| x.name == "mcp")
        .unwrap()
        .clone();
    let redirect = a
        .oauth
        .consent(&member, approve(Some(agent.id), None))
        .await
        .unwrap();
    let code_value = query_param(&redirect, "code").unwrap();
    let tokens = a
        .oauth
        .token(exchange(&code_value, VERIFIER))
        .await
        .unwrap();
    let claims = a.tokens.verify(&tokens.access.access_token).unwrap();
    assert_eq!(claims.agent, Some(agent.id));
    assert_eq!(claims.aud, a.tokens.audience());
    let refresh = tokens.refresh_token.unwrap();
    assert!(refresh.starts_with(REFRESH_PREFIX));
    assert!(
        a.oauth
            .token(exchange(&code_value, VERIFIER))
            .await
            .is_err()
    );

    // The replayed code ended the grant: the refresh token is dead.
    let refresh_req = |rt: &str| TokenRequest::RefreshToken {
        refresh_token: rt.into(),
        client_id: client.client_id.clone(),
        resource: None,
    };
    assert_eq!(
        a.oauth
            .token(refresh_req(&refresh))
            .await
            .unwrap_err()
            .error,
        "invalid_grant"
    );

    // A clean flow: refresh rotates, and reuse of an old refresh token ends the grant.
    let redirect = a
        .oauth
        .consent(&member, approve(Some(agent.id), None))
        .await
        .unwrap();
    let code_value = query_param(&redirect, "code").unwrap();
    let first = a
        .oauth
        .token(exchange(&code_value, VERIFIER))
        .await
        .unwrap();
    let r1 = first.refresh_token.unwrap();
    let second = a.oauth.token(refresh_req(&r1)).await.unwrap();
    let r2 = second.refresh_token.unwrap();
    assert_ne!(r1, r2);
    let third = a.oauth.token(refresh_req(&r2)).await.unwrap();
    let r3 = third.refresh_token.unwrap();
    assert_eq!(
        a.oauth.token(refresh_req(&r2)).await.unwrap_err().error,
        "invalid_grant"
    );
    assert_eq!(
        a.oauth.token(refresh_req(&r3)).await.unwrap_err().error,
        "invalid_grant"
    );
    // Decision 0003-4: every issue is audited in the agent's tenant, with its grant type.
    let grants: Vec<String> = crate::identity::tests::audit_actions(&a, t.tenant.id)
        .await
        .into_iter()
        .filter(|e| e.action == "agent.token_issued")
        .map(|e| e.data["grant"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        grants,
        vec![
            "authorization_code",
            "authorization_code",
            "refresh_token",
            "refresh_token"
        ]
    );

    // Disabling the agent ends its grants.
    let redirect = a
        .oauth
        .consent(&member, approve(Some(agent.id), None))
        .await
        .unwrap();
    let code_value = query_param(&redirect, "code").unwrap();
    let r = a
        .oauth
        .token(exchange(&code_value, VERIFIER))
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    a.agents
        .set_disabled(&ctx(t.tenant.id, t.member.id), agent.id, true)
        .await
        .unwrap();
    assert!(a.oauth.token(refresh_req(&r)).await.is_err());
    assert_eq!(a.oauth.end_grants(t.tenant.id, agent.id).await.unwrap(), 0);
    // Agents cannot consent.
    let ac = as_agent(t.tenant.id, &agent);
    assert_eq!(
        code(
            a.oauth
                .consent(&ac.actor, approve(Some(agent.id), None))
                .await
        ),
        ErrorCode::UserRequired
    );
}

/// The member approves `client` for `agent`; the one-time code.
async fn approved_code(a: &Area, t: &Team, client: &OAuthClient, agent: AgentId) -> String {
    let sealed = a
        .oauth
        .start_authorization(request(client, a))
        .await
        .unwrap();
    let redirect = a
        .oauth
        .consent(&Actor::user(t.member.id), approval(t, sealed, agent))
        .await
        .unwrap();
    query_param(&redirect, "code").unwrap()
}

fn approval(t: &Team, sealed: String, agent: AgentId) -> Consent {
    Consent {
        request: sealed,
        approve: true,
        tenant_id: Some(t.tenant.id),
        agent_id: Some(agent),
        new_agent: None,
    }
}

fn code_request(client: &OAuthClient, code: &str) -> TokenRequest {
    TokenRequest::AuthorizationCode {
        code: code.into(),
        code_verifier: VERIFIER.into(),
        client_id: client.client_id.clone(),
        redirect_uri: REDIRECT.into(),
        resource: None,
    }
}

fn refresh_request(client: &OAuthClient, token: &str) -> TokenRequest {
    TokenRequest::RefreshToken {
        refresh_token: token.into(),
        client_id: client.client_id.clone(),
        resource: None,
    }
}

/// Card IDEMP-1 (AUTH-2): a thief who refreshed more than once is found too. The first token of
/// the chain comes back three rotations later: the grant ends, and one audit entry says so.
async fn reuse_of_any_old_refresh_token_ends_the_grant(a: Area) {
    let t = team(&a).await;
    let client = register_client(&a).await;
    let agent = a
        .agents
        .register(&ctx(t.tenant.id, t.member.id), new_agent("mcp", None))
        .await
        .unwrap();
    let code_value = approved_code(&a, &t, &client, agent.id).await;
    let mut chain = vec![
        a.oauth
            .token(code_request(&client, &code_value))
            .await
            .unwrap()
            .refresh_token
            .unwrap(),
    ];
    for _ in 0..3 {
        let last = refresh_request(&client, chain.last().unwrap());
        chain.push(a.oauth.token(last).await.unwrap().refresh_token.unwrap());
    }
    // A token that was never issued ends nothing.
    let unknown = format!("{REFRESH_PREFIX}{}", "x".repeat(43));
    assert!(
        a.oauth
            .token(refresh_request(&client, &unknown))
            .await
            .is_err()
    );
    let next = a
        .oauth
        .token(refresh_request(&client, &chain[3]))
        .await
        .expect("the grant lives");
    chain.push(next.refresh_token.unwrap());
    // The victim's token, then the thief's current one, then the victim's again.
    for token in [&chain[0], &chain[4], &chain[0]] {
        assert_eq!(
            a.oauth
                .token(refresh_request(&client, token))
                .await
                .unwrap_err()
                .error,
            "invalid_grant"
        );
    }
    let found: Vec<_> = crate::identity::tests::audit_actions(&a, t.tenant.id)
        .await
        .into_iter()
        .filter(|e| e.action == "agent.oauth_reuse_detected")
        .collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].data["client_id"], client.client_id.as_str());
}

/// Card IDEMP-1 (AUTH-2): the rotations of a server of the previous release, which does not know
/// the table of the spent tokens, count too (the trigger of migration 0077).
#[sqlx::test(migrations = "../../migrations")]
async fn reuse_after_rotations_of_the_previous_release_ends_the_grant(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let client = register_client(&a).await;
    let agent = a
        .agents
        .register(&ctx(t.tenant.id, t.member.id), new_agent("mcp", None))
        .await
        .unwrap();
    let code_value = approved_code(&a, &t, &client, agent.id).await;
    let first = a
        .oauth
        .token(code_request(&client, &code_value))
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    let mut last = String::new();
    for _ in 0..2 {
        last = crate::identity::secret::random_secret(REFRESH_PREFIX);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        // The statement of the previous release.
        sqlx::query(
            "update agent_oauth_grants set previous_refresh_hash = refresh_token_hash, \
             refresh_token_hash = $2 where agent_id = $1",
        )
        .bind(agent.id)
        .bind(&crate::identity::secret::sha256(&last)[..])
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    for token in [&first, &last] {
        let e = a.oauth.token(refresh_request(&client, token)).await;
        assert_eq!(e.unwrap_err().error, "invalid_grant");
    }
}

/// Card IDEMP-1 (Kimi review): the database itself forgets spent tokens, also when only a server of
/// the previous release runs, whose sweeper does not know the table: the old ones at a rotation,
/// all of them at the end of the grant.
#[sqlx::test(migrations = "../../migrations")]
async fn the_database_forgets_spent_refresh_tokens(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let client = register_client(&a).await;
    let agent = a
        .agents
        .register(&ctx(t.tenant.id, t.member.id), new_agent("mcp", None))
        .await
        .unwrap();
    let code_value = approved_code(&a, &t, &client, agent.id).await;
    let first = a
        .oauth
        .token(code_request(&client, &code_value))
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    let run = async |sql: &'static str| {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let n = sqlx::query(sql)
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected();
        tx.commit().await.unwrap();
        n
    };
    let second = a
        .oauth
        .token(refresh_request(&client, &first))
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    let aged =
        run("update agent_oauth_spent_tokens set spent_at = now() - interval '31 days'").await;
    assert_eq!(aged, 1);
    a.oauth
        .token(refresh_request(&client, &second))
        .await
        .unwrap();
    // The rotation deleted the aged one and kept its own.
    let kept = run("update agent_oauth_spent_tokens set spent_at = spent_at").await;
    assert_eq!(kept, 1);
    // The statement of the previous release.
    run("update agent_oauth_grants set ended_at = now() where ended_at is null").await;
    let left = run("update agent_oauth_spent_tokens set spent_at = spent_at").await;
    assert_eq!(left, 0);
}

/// The same in the memory store, for each way to end a grant by itself: a replayed code, a reused
/// refresh token, a paused agent.
#[tokio::test]
async fn an_ended_grant_in_memory_forgets_its_spent_tokens() {
    for way in ["code", "reuse", "pause"] {
        let (a, area) = crate::identity::tests::memory_with_area();
        let t = team(&a).await;
        let client = register_client(&a).await;
        let c = ctx(t.tenant.id, t.member.id);
        let agent = a.agents.register(&c, new_agent("mcp", None)).await.unwrap();
        let code_value = approved_code(&a, &t, &client, agent.id).await;
        let refresh = async |r: TokenRequest| a.oauth.token(r).await.map(|t| t.refresh_token);
        let first = refresh(code_request(&client, &code_value)).await;
        let first = first.unwrap().unwrap();
        refresh(refresh_request(&client, &first)).await.unwrap();
        let spent = || -> Vec<(bool, usize)> {
            let st = area.lock();
            let of = |g: &crate::identity::memory::OAuthGrantRow| {
                (g.ended_at.is_some(), g.spent_refresh.len())
            };
            st.oauth_grants.values().map(of).collect()
        };
        assert_eq!(spent(), [(false, 1)], "{way}");
        match way {
            "code" => {
                let r = refresh(code_request(&client, &code_value)).await;
                assert!(r.is_err());
            }
            "reuse" => {
                let r = refresh(refresh_request(&client, &first)).await;
                assert!(r.is_err());
            }
            _ => {
                a.oauth.end_grants(t.tenant.id, agent.id).await.unwrap();
            }
        }
        assert_eq!(spent(), [(true, 0)], "{way}");
    }
}

/// Waits until a statement of this test's database waits for a lock.
async fn wait_for_a_lock_wait(pool: &sqlx::PgPool) {
    for _ in 0..1000 {
        let waits: bool = sqlx::query_scalar(
            "select exists (select 1 from pg_stat_activity where datname = current_database() \
             and wait_event_type = 'Lock')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nothing waits for the lock");
}

/// The first statement of a disable (`set_disabled`, `remove_member`): the agent row is locked
/// and changed, its grants not yet.
async fn half_a_disable(
    pool: &sqlx::PgPool,
    agent: AgentId,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "update agents set disabled_at = now(), disabled_reason = 'by_owner' where id = $1",
    )
    .bind(agent)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx
}

/// The second statement of the disable, then the commit. It fails when another transaction
/// holds a grant of the agent (in production a deadlock, and the disable can be the loser).
async fn finish_the_disable(mut tx: sqlx::Transaction<'static, sqlx::Postgres>, agent: AgentId) {
    sqlx::query("set local lock_timeout = '500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "update agent_oauth_grants set ended_at = now() where agent_id = $1 and ended_at is null",
    )
    .bind(agent)
    .execute(&mut *tx)
    .await
    .expect("nobody holds a grant while it waits for the agent");
    tx.commit().await.unwrap();
}

/// Card IDEMP-1 (AUTH-7): one lock order, the agent before its grants. A refresh, a code
/// exchange and a consent that meet a disable wait for the agent without a lock on a grant, so
/// the disable always ends, and they are refused after it.
#[sqlx::test(migrations = "../../migrations")]
async fn a_disable_never_deadlocks_with_a_token_request(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let client = register_client(&a).await;
    let mc = ctx(t.tenant.id, t.member.id);
    let agent = a
        .agents
        .register(&mc, new_agent("mcp", None))
        .await
        .unwrap()
        .id;
    for with_code in [false, true] {
        let code_value = approved_code(&a, &t, &client, agent).await;
        let mut req = code_request(&client, &code_value);
        if !with_code {
            let token = a.oauth.token(req).await.unwrap().refresh_token.unwrap();
            req = refresh_request(&client, &token);
        }
        let disable = half_a_disable(&pool, agent).await;
        let oauth = a.oauth.clone();
        let asked = tokio::spawn(async move { oauth.token(req).await });
        wait_for_a_lock_wait(&pool).await;
        finish_the_disable(disable, agent).await;
        assert_eq!(asked.await.unwrap().unwrap_err().error, "invalid_grant");
        a.agents.set_disabled(&mc, agent, false).await.unwrap();
    }
    // A consent for the agent: no live grant is left on an agent that was just disabled.
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    let consent = approval(&t, sealed, agent);
    let member = Actor::user(t.member.id);
    let disable = half_a_disable(&pool, agent).await;
    let oauth = a.oauth.clone();
    let asked = tokio::spawn(async move { oauth.consent(&member, consent).await });
    wait_for_a_lock_wait(&pool).await;
    finish_the_disable(disable, agent).await;
    assert_eq!(code(asked.await.unwrap()), ErrorCode::AgentDisabled);
    assert_eq!(a.oauth.end_grants(t.tenant.id, agent).await.unwrap(), 0);
}

/// An agent whose scope has expired (`scope.expires_at`) is refused everywhere: per request
/// (`authenticate`), at the key exchange, and at the OAuth code and refresh grants. Before the
/// expiry all of them work.
async fn an_expired_scope_ends_the_agent(a: Area) {
    let t = team(&a).await;
    let mc = ctx(t.tenant.id, t.member.id);
    let member = Actor::user(t.member.id);
    let mut req = new_agent("short-lived", None);
    req.scope.expires_at = Some(crate::now() + time::Duration::seconds(2));
    let agent = a.agents.register(&mc, req).await.unwrap();
    let (_key, secret) = a
        .agents
        .create_key(&mc, agent.id, None, None)
        .await
        .unwrap();
    assert!(a.agents.exchange_key(&secret).await.is_ok());
    assert!(a.agents.authenticate(t.tenant.id, agent.id).await.is_ok());
    let client = register_client(&a).await;
    let consent = |sealed: String| Consent {
        request: sealed,
        approve: true,
        tenant_id: Some(t.tenant.id),
        agent_id: Some(agent.id),
        new_agent: None,
    };
    let exchange = |code: &str| TokenRequest::AuthorizationCode {
        code: code.into(),
        code_verifier: VERIFIER.into(),
        client_id: client.client_id.clone(),
        redirect_uri: REDIRECT.into(),
        resource: None,
    };
    // A refresh token from before the expiry; it rotates while the scope is live.
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    let redirect = a.oauth.consent(&member, consent(sealed)).await.unwrap();
    let first = a
        .oauth
        .token(exchange(&query_param(&redirect, "code").unwrap()))
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    let refresh_req = |rt: String| TokenRequest::RefreshToken {
        refresh_token: rt,
        client_id: client.client_id.clone(),
        resource: None,
    };
    let refresh = a
        .oauth
        .token(refresh_req(first))
        .await
        .unwrap()
        .refresh_token
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    assert_eq!(
        code(a.agents.authenticate(t.tenant.id, agent.id).await),
        ErrorCode::AgentDisabled
    );
    assert_eq!(
        code(a.agents.exchange_key(&secret).await),
        ErrorCode::AgentDisabled
    );
    assert!(a.oauth.token(refresh_req(refresh)).await.is_err());
    // A new code for the expired agent gives no token (the consent itself may refuse it).
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    if let Ok(redirect) = a.oauth.consent(&member, consent(sealed)).await {
        let code_value = query_param(&redirect, "code").unwrap();
        assert!(a.oauth.token(exchange(&code_value)).await.is_err());
    }
}

/// Agent names are unique per owner and tenant, ignoring case (decision 0003-5): a clash gets
/// " (2)", " (3)", ...; another owner may use the same name; a rename follows the same rule;
/// a long name is cut so that the suffix fits.
async fn agent_names_are_unique_per_owner(a: Area) {
    let t = team(&a).await;
    let (oc, mc) = (ctx(t.tenant.id, t.owner.id), ctx(t.tenant.id, t.member.id));
    let first = a
        .agents
        .register(&oc, new_agent("Kadri Kask", None))
        .await
        .unwrap();
    assert_eq!(first.name, "Kadri Kask");
    let second = a
        .agents
        .register(&oc, new_agent("kadri kask", None))
        .await
        .unwrap();
    assert_eq!(second.name, "kadri kask (2)");
    let third = a
        .agents
        .register(&oc, new_agent("Kadri Kask", None))
        .await
        .unwrap();
    assert_eq!(third.name, "Kadri Kask (3)");
    // Another owner's agent may have the same name; the owner's name tells them apart.
    let other = a
        .agents
        .register(&mc, new_agent("Kadri Kask", None))
        .await
        .unwrap();
    assert_eq!(other.name, "Kadri Kask");
    // A rename to a taken name is numbered too; a rename to its own name keeps it.
    let renamed = a
        .agents
        .update(
            &oc,
            third.id,
            AgentUpdate {
                name: Some("KADRI KASK".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "KADRI KASK (3)");
    let same = a
        .agents
        .update(
            &oc,
            first.id,
            AgentUpdate {
                name: Some("Kadri Kask".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(same.name, "Kadri Kask");
    // The longest name still fits with its suffix.
    let long = "x".repeat(AGENT_NAME_MAX);
    a.agents
        .register(&oc, new_agent(&long, None))
        .await
        .unwrap();
    let cut = a
        .agents
        .register(&oc, new_agent(&long, None))
        .await
        .unwrap();
    assert_eq!(cut.name.chars().count(), AGENT_NAME_MAX);
    assert!(cut.name.ends_with(" (2)"));
}

/// Card FILES-SAFE, AUTHZ-6: the root of an agent scope is a node of the tenant. No foreign key says
/// so any more. A node of another tenant gives the same answer as an unknown ID, at each place that
/// sets a scope.
async fn a_scope_root_must_be_a_node_of_the_tenant(a: Area) {
    let t = team(&a).await;
    let foreign = team(&a).await.tenant.root_node_id;
    let (tid, root) = (t.tenant.id, t.tenant.root_node_id);
    let mc = ctx(tid, t.member.id);
    let agent = a
        .agents
        .register(&mc, new_agent("ok", Some(root)))
        .await
        .unwrap();
    let client = register_client(&a).await;
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    let mut answers = Vec::new();
    for node in [foreign, NodeId::new()] {
        let new = new_agent("escape", Some(node));
        let registered = a.agents.register(&mc, new.clone()).await.map(|_| ());
        let change = AgentUpdate {
            scope: Some(scope(Some(node), Role::View)),
            ..AgentUpdate::default()
        };
        let updated = a.agents.update(&mc, agent.id, change).await.map(|_| ());
        let consent = Consent {
            request: sealed.clone(),
            approve: true,
            tenant_id: Some(tid),
            agent_id: None,
            new_agent: Some(new),
        };
        let consented = a.oauth.consent(&Actor::user(t.member.id), consent).await;
        for answer in [registered, updated, consented.map(|_| ())] {
            let e = answer.unwrap_err().to_api();
            assert_eq!(e.code, ErrorCode::NotFound);
            answers.push(e.message);
        }
    }
    answers.dedup();
    assert_eq!(answers.len(), 1, "{answers:?}");
}

/// OAuth consent verifies tenant membership before checking any scope subtree, so a caller
/// outside the tenant gets the same `tenant not found` answer for existing and unknown node IDs.
async fn oauth_consent_checks_tenant_membership_before_scope_root(a: Area) {
    let t = team(&a).await;
    let outsider = user(&a, "outsider").await;
    let client = register_client(&a).await;
    let sealed = a
        .oauth
        .start_authorization(request(&client, &a))
        .await
        .unwrap();
    let expected = Error::not_found("tenant").to_api().message;
    for node in [t.tenant.root_node_id, NodeId::new()] {
        let consent = Consent {
            request: sealed.clone(),
            approve: true,
            tenant_id: Some(t.tenant.id),
            agent_id: None,
            new_agent: Some(new_agent("bot", Some(node))),
        };
        let err = a
            .oauth
            .consent(&Actor::user(outsider.id), consent)
            .await
            .unwrap_err()
            .to_api();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert_eq!(err.message, expected);
    }
}

crate::conformance!(
    agent_names_are_unique_per_owner,
    agents_belong_to_their_owner,
    a_scope_root_must_be_a_node_of_the_tenant,
    oauth_consent_checks_tenant_membership_before_scope_root,
    a_scope_subtree_stays_in_the_tenant,
    the_agent_limit_holds,
    reenabling_counts_against_the_agent_limit,
    counted_agent_writes_wait_for_the_limit_lock,
    registrations_and_a_smaller_plan_never_end_over_the_limit,
    a_smaller_plan_sees_each_guests_agents,
    a_member_with_too_many_agents_does_not_become_a_guest,
    registrations_and_a_change_to_guest_never_end_over_the_limit,
    guest_registrations_and_a_smaller_plan_never_end_over_the_limit,
    guests_cannot_use_up_the_tenant_agent_limit,
    guests_register_no_agents_while_guests_are_off,
    keys_exchange_for_short_tokens,
    oauth_code_flow_with_pkce_and_rotation,
    reuse_of_any_old_refresh_token_ends_the_grant,
    an_expired_scope_ends_the_agent,
);

#[test]
fn every_event_has_an_inverse_or_is_irreversible() {
    use crate::journal::EventType::*;
    for e in [
        NodeCreated,
        NodeRenamed,
        NodeMoved,
        NodeCopied,
        NodeTrashed,
        NodeRestored,
        VersionCreated,
        VersionRestored,
        VersionLabeled,
        TagAttached,
        TagDetached,
        GrantAdded,
        GrantUpdated,
        GrantRemoved,
        ShareLinkCreated,
        NodeSharingUpdated,
    ] {
        assert!(undo_action(e).is_some(), "{e:?}");
    }
    assert!(undo_action(NodePurged).is_none());
    assert!(undo_action(ShareLinkRevoked).is_none());
}

#[test]
fn redirect_uris_follow_the_contract() {
    assert!(redirect_uri_allowed(
        "https://claude.ai/api/mcp/auth_callback"
    ));
    assert!(redirect_uri_allowed("http://127.0.0.1:33418/callback"));
    assert!(redirect_uri_allowed("http://localhost:8976/cb"));
    assert!(!redirect_uri_allowed("http://example.com/cb"));
    assert!(!redirect_uri_allowed("https://example.com/cb#frag"));
    assert!(!redirect_uri_allowed("custom:/cb"));
    assert_eq!(
        resource_audience(Some("https://ruum.localhost/mcp"), "https://ruum.localhost").unwrap(),
        "https://ruum.localhost/mcp"
    );
    assert!(resource_audience(Some("https://evil.example"), "https://ruum.localhost").is_err());
}

#[test]
fn unique_agent_names_skip_taken_suffixes() {
    assert_eq!(unique_agent_name("Bot", []), "Bot");
    assert_eq!(unique_agent_name("Bot", ["bot"]), "Bot (2)");
    assert_eq!(unique_agent_name("Bot", ["BOT", "bot (2)"]), "Bot (3)");
    let long = "y".repeat(AGENT_NAME_MAX);
    let n = unique_agent_name(&long, [long.as_str()]);
    assert_eq!(n.chars().count(), AGENT_NAME_MAX);
    assert!(n.ends_with(" (2)"));
}

/// Backlog P-57: the activity of an agent reads a type that a newer release wrote (rolling
/// deploy) in the generic shape instead of failing.
#[sqlx::test(migrations = "../../migrations")]
async fn activity_reads_a_type_of_a_newer_release(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let mc = ctx(t.tenant.id, t.member.id);
    let agent = a
        .agents
        .register(&mc, new_agent("bot", None))
        .await
        .unwrap();
    let ac = as_agent(t.tenant.id, &agent);
    let node = NodeId::new();
    let mut tx = crate::journal::postgres::begin_tenant(&pool, t.tenant.id)
        .await
        .unwrap();
    let seq = crate::journal::postgres::append_as_newer_release(
        &mut tx,
        &ac,
        Some(node),
        "app.from_a_newer_release",
        serde_json::json!({ "secret_name": "DB_PASSWORD" }),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let page = a
        .agents
        .activity(&mc, agent.id, None, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let e = &page.items[0];
    assert_eq!(e.seq, seq);
    assert_eq!(e.node_id, Some(node));
    assert_eq!(e.event.as_str(), "app.from_a_newer_release");
    assert!(!e.event.is_known());
    assert_eq!(e.data, serde_json::json!({}));
}

/// Migration 0003 renames the duplicate agent names that exist before the unique index: the
/// oldest keeps its name, the others are numbered by age, skipping names that are taken.
#[sqlx::test(migrations = "../../migrations")]
async fn the_migration_numbers_duplicate_agent_names(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let oc = ctx(t.tenant.id, t.owner.id);
    let mut ids = Vec::new();
    for n in ["a", "b", "c", "d"] {
        ids.push(a.agents.register(&oc, new_agent(n, None)).await.unwrap().id);
    }
    let other = a
        .agents
        .register(&ctx(t.tenant.id, t.member.id), new_agent("m", None))
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("drop index agents_owner_name_key")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Three agents named "Bot" (different case), one already named "Bot (2)", and the
    // member's agent also named "Bot".
    for (id, name) in [
        (ids[0], "Bot"),
        (ids[1], "bot"),
        (ids[2], "Bot (2)"),
        (ids[3], "BOT"),
    ] {
        sqlx::query("update agents set name = $2 where id = $1")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("update agents set name = 'Bot' where id = $1")
        .bind(other.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../migrations/0003_agent_names_unique.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    let mut names = Vec::new();
    for id in ids.iter().chain([&other.id]) {
        let n: String = sqlx::query_scalar("select name from agents where id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        names.push(n);
    }
    assert_eq!(names, ["Bot", "bot (3)", "Bot (2)", "BOT (4)", "Bot"]);
    tx.commit().await.unwrap();
}
