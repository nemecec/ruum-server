//! The conformance suite of `TenantStore` (in memory and Postgres).

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, DisabledReason, NewAgent};
use crate::authz::Role;
use crate::error::ErrorCode;
use crate::identity::tests::{Area, code, ctx, system, user};
use crate::ids::PrincipalId;
use uuid::Uuid;

/// A team tenant of a new owner, with a member and a guest who joined through invitations.
struct Team {
    tenant: Tenant,
    owner: crate::identity::User,
    member: crate::identity::User,
    guest: crate::identity::User,
}

async fn team(a: &Area) -> Team {
    let owner = user(a, "owner").await;
    let tenant = a
        .tenants
        .create_team(&Actor::user(owner.id), "Acme".into())
        .await
        .unwrap();
    let member = user(a, "member").await;
    let guest = user(a, "guest").await;
    let oc = ctx(tenant.id, owner.id);
    for (u, role) in [(&member, MemberRole::Member), (&guest, MemberRole::Guest)] {
        let (_inv, token) = a
            .tenants
            .invite(&oc, u.email.clone(), role, None)
            .await
            .unwrap();
        let m = a
            .tenants
            .accept_invitation(&Actor::user(u.id), &token)
            .await
            .unwrap();
        assert_eq!(m.role, role);
    }
    Team {
        tenant,
        owner,
        member,
        guest,
    }
}

/// The invitation token of an invitation mail's accept link.
fn mailed_token(body: &str) -> String {
    let at = body.find("token=").expect("an accept link") + "token=".len();
    body[at..]
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn agent_actor(owner: UserId) -> Actor {
    Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: Some(owner),
    }
}

async fn a_team_tenant_has_its_owner_and_root(a: Area) {
    let t = team(&a).await;
    assert_eq!(t.tenant.kind, TenantKind::Team);
    assert_eq!(t.tenant.plan, Plan::Team);
    assert_eq!(t.tenant.policy, TenantPolicy::default());
    let oc = ctx(t.tenant.id, t.owner.id);
    assert_eq!(a.tenants.get(&oc).await.unwrap().id, t.tenant.id);
    assert_eq!(a.tenants.find(t.tenant.id).await.unwrap().name, "Acme");
    assert_eq!(
        a.tenants.role_of(t.tenant.id, t.owner.id).await.unwrap(),
        Some(MemberRole::Owner)
    );
    // The guest sees the tenant; a stranger does not.
    assert!(a.tenants.get(&ctx(t.tenant.id, t.guest.id)).await.is_ok());
    let stranger = user(&a, "stranger").await;
    assert_eq!(
        code(a.tenants.get(&ctx(t.tenant.id, stranger.id)).await),
        ErrorCode::NotFound
    );
    let list = a.tenants.list_for_user(t.member.id).await.unwrap();
    assert_eq!(list.len(), 2, "the personal tenant and the team");
    // Agents cannot make tenants.
    assert_eq!(
        code(
            a.tenants
                .create_team(&agent_actor(t.owner.id), "x".into())
                .await
        ),
        ErrorCode::UserRequired
    );
    assert_eq!(
        code(
            a.tenants
                .create_team(&Actor::user(t.owner.id), " ".into())
                .await
        ),
        ErrorCode::ValidationFailed
    );
    if let Some(pool) = &a.pool {
        let mut c = system(pool).await;
        let (root_name, counter): (String, i64) = sqlx::query_as(
            "select n.name, j.last_seq from nodes n join journal_counters j \
             on j.tenant_id = n.tenant_id where n.id = $1",
        )
        .bind(t.tenant.root_node_id)
        .fetch_one(&mut *c)
        .await
        .unwrap();
        assert_eq!(root_name, crate::identity::postgres::ROOT_NAME);
        assert_eq!(counter, 0);
        let updates: Vec<serde_json::Value> =
            sqlx::query_scalar("select updates from authz_outbox where tenant_id = $1 order by id")
                .bind(t.tenant.id)
                .fetch_all(&mut *c)
                .await
                .unwrap();
        let all = serde_json::to_string(&updates).unwrap();
        assert!(all.contains("\"team\""), "{all}");
        assert!(all.contains("administer"), "{all}");
        assert!(all.contains("members_can_share"), "{all}");
        assert!(all.contains("\"guest\""), "{all}");
    }
}

async fn members_and_roles_follow_the_rules(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let mc = ctx(tid, t.member.id);
    let gc = ctx(tid, t.guest.id);
    let page = a
        .tenants
        .list_members(&oc, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert_eq!(page.items[0].user_id, t.owner.id);
    let first = a
        .tenants
        .list_members(
            &oc,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let rest = a
        .tenants
        .list_members(
            &oc,
            PageRequest {
                cursor: first.next_cursor,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert!(rest.next_cursor.is_none());
    // Guests do not list members.
    assert_eq!(
        code(a.tenants.list_members(&gc, PageRequest::default()).await),
        ErrorCode::PermissionDenied
    );
    // Members do not change roles.
    assert_eq!(
        code(
            a.tenants
                .set_member_role(&mc, t.guest.id, MemberRole::Member)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    // The owner makes the member an admin; an admin cannot make owners.
    let m = a
        .tenants
        .set_member_role(&oc, t.member.id, MemberRole::Admin)
        .await
        .unwrap();
    assert_eq!(m.role, MemberRole::Admin);
    assert_eq!(
        code(
            a.tenants
                .set_member_role(&mc, t.guest.id, MemberRole::Owner)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        a.tenants
            .set_member_role(&mc, t.guest.id, MemberRole::Member)
            .await
            .unwrap()
            .role,
        MemberRole::Member
    );
    // The last owner stays.
    assert_eq!(
        code(
            a.tenants
                .set_member_role(&oc, t.owner.id, MemberRole::Admin)
                .await
        ),
        ErrorCode::Conflict
    );
    assert_eq!(
        code(a.tenants.remove_member(&oc, t.owner.id).await),
        ErrorCode::Conflict
    );
    assert_eq!(
        code(
            a.tenants
                .set_member_role(&oc, UserId::new(), MemberRole::Admin)
                .await
        ),
        ErrorCode::NotFound
    );
    // Agents cannot administer.
    let mut agent = oc.clone();
    agent.actor = agent_actor(t.owner.id);
    assert_eq!(
        code(
            a.tenants
                .set_member_role(&agent, t.guest.id, MemberRole::Guest)
                .await
        ),
        ErrorCode::UserRequired
    );
}

async fn removing_a_member_cleans_up(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let mc = ctx(tid, t.member.id);
    // The member has an agent with a key and an app password.
    let agent = a
        .agents
        .register(
            &mc,
            NewAgent {
                name: "helper".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Edit,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap();
    let (_key, secret) = a
        .agents
        .create_key(&mc, agent.id, None, None)
        .await
        .unwrap();
    let (_pw, pw_secret) = a
        .identity
        .create_app_password(&mc, "dav".into(), None)
        .await
        .unwrap();
    // A guest may leave; a member may not remove others.
    assert_eq!(
        code(a.tenants.remove_member(&mc, t.guest.id).await),
        ErrorCode::PermissionDenied
    );
    a.tenants
        .remove_member(&ctx(tid, t.guest.id), t.guest.id)
        .await
        .unwrap();
    assert_eq!(a.tenants.role_of(tid, t.guest.id).await.unwrap(), None);
    // The owner removes the member.
    a.tenants.remove_member(&oc, t.member.id).await.unwrap();
    assert_eq!(a.tenants.role_of(tid, t.member.id).await.unwrap(), None);
    let a2 = a.agents.authenticate(tid, agent.id).await;
    assert_eq!(code(a2), ErrorCode::AgentDisabled);
    let row = a.agents.get(&oc, agent.id).await.unwrap();
    assert_eq!(row.disabled_reason, Some(DisabledReason::OwnerLeft));
    assert_eq!(
        code(a.agents.exchange_key(&secret).await),
        ErrorCode::AgentDisabled
    );
    assert_eq!(
        code(
            a.identity
                .authenticate_app_password(&t.member.email, &pw_secret)
                .await
        ),
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        code(a.tenants.remove_member(&oc, t.member.id).await),
        ErrorCode::NotFound
    );
}

async fn invitations_bind_by_token(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let (inv, token) = a
        .tenants
        .invite(
            &oc,
            "new@example.test".into(),
            MemberRole::Member,
            Some("Welcome".into()),
        )
        .await
        .unwrap();
    assert!(token.starts_with(INVITATION_PREFIX));
    assert_eq!(inv.invited_by, Actor::user(t.owner.id));
    a.deliver().await;
    let mails = a.mailer.sent();
    let mail = mails.last().unwrap();
    assert_eq!(mail.to, "new@example.test");
    assert!(mail.body.contains("Welcome"));
    // The mail names the role and the end date (decision 0003-3).
    assert!(mail.body.contains("as a member"), "{}", mail.body);
    assert!(
        mail.body
            .contains(&crate::tenants::mail::date_words(inv.expires_at))
    );
    // The mail's token: the in-memory store mails the returned token; the Postgres worker
    // mints its own at the send, and both work until the invitation is accepted.
    let mailed = mailed_token(&mail.body);
    if a.pool.is_none() {
        assert_eq!(mailed, token);
    } else {
        assert_ne!(mailed, token);
    }
    assert_eq!(
        code(
            a.tenants
                .invite(&oc, "NEW@example.test".into(), MemberRole::Guest, None)
                .await
        ),
        ErrorCode::Conflict
    );
    assert_eq!(
        code(
            a.tenants
                .invite(&oc, "x@example.test".into(), MemberRole::Owner, None)
                .await
        ),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(
            a.tenants
                .invite(&oc, "not-an-email".into(), MemberRole::Member, None)
                .await
        ),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(
            a.tenants
                .invite(
                    &ctx(tid, t.member.id),
                    "y@example.test".into(),
                    MemberRole::Member,
                    None
                )
                .await
        ),
        ErrorCode::PermissionDenied
    );
    let open = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(open.items.len(), 1);
    // The token binds the invitation to whoever presents it.
    let newcomer = user(&a, "newcomer").await;
    let m = a
        .tenants
        .accept_invitation(&Actor::user(newcomer.id), &token)
        .await
        .unwrap();
    assert_eq!(m.role, MemberRole::Member);
    // Accepting again is the same membership; another user gets a conflict.
    assert!(
        a.tenants
            .accept_invitation(&Actor::user(newcomer.id), &token)
            .await
            .is_ok()
    );
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(t.guest.id), &token)
                .await
        ),
        ErrorCode::Conflict
    );
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(t.guest.id), "nope")
                .await
        ),
        ErrorCode::NotFound
    );
    // The accept ended every token of the invitation, also the mailed one.
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(t.guest.id), &mailed)
                .await
        ),
        ErrorCode::Conflict
    );
    assert!(
        a.tenants
            .list_invitations(&oc, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // Revoke.
    let (inv2, token2) = a
        .tenants
        .invite(&oc, "later@example.test".into(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants.revoke_invitation(&oc, inv2.id).await.unwrap();
    assert_eq!(
        code(a.tenants.revoke_invitation(&oc, inv2.id).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(newcomer.id), &token2)
                .await
        ),
        ErrorCode::NotFound
    );
    // A member who accepts a guest invitation keeps the higher role.
    let (_i, token3) = a
        .tenants
        .invite(&oc, t.member.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    let m = a
        .tenants
        .accept_invitation(&Actor::user(t.member.id), &token3)
        .await
        .unwrap();
    assert_eq!(m.role, MemberRole::Member);
}

async fn guests_follow_the_policy(a: Area) {
    let t = team(&a).await;
    let oc = ctx(t.tenant.id, t.owner.id);
    // A guest invitation sent while guests were allowed.
    let late = user(&a, "late-guest").await;
    let (_inv, late_token) = a
        .tenants
        .invite(&oc, late.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    let updated = a
        .tenants
        .update(
            &oc,
            Some("Acme Ltd".into()),
            Some(TenantPolicyChange {
                allow_guests: Some(false),
                members_can_share: Some(false),
                share_link_max_days: Some(Some(7)),
                ..TenantPolicyChange::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(updated.name, "Acme Ltd");
    assert!(!updated.policy.allow_guests);
    assert!(!updated.policy.members_can_share);
    assert_eq!(updated.policy.share_link_max_days, Some(7));
    assert_eq!(
        a.tenants.find(t.tenant.id).await.unwrap().policy,
        updated.policy
    );
    assert_eq!(
        code(
            a.tenants
                .invite(&oc, "g@example.test".into(), MemberRole::Guest, None)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    // ... is refused on accept once the policy says no guests.
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(late.id), &late_token)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    assert_eq!(a.tenants.role_of(t.tenant.id, late.id).await.unwrap(), None);
    assert_eq!(
        code(
            a.tenants
                .update(&ctx(t.tenant.id, t.member.id), Some("x".into()), None)
                .await
        ),
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        code(
            a.tenants
                .update(
                    &oc,
                    None,
                    Some(TenantPolicyChange {
                        share_link_max_days: Some(Some(0)),
                        ..TenantPolicyChange::default()
                    })
                )
                .await
        ),
        ErrorCode::ValidationFailed
    );
    if let Some(pool) = &a.pool {
        let last: serde_json::Value = sqlx::query_scalar(
            "select updates from authz_outbox where tenant_id = $1 order by id desc limit 1",
        )
        .bind(t.tenant.id)
        .fetch_one(&mut *system(pool).await)
        .await
        .unwrap();
        assert!(last.to_string().contains("Delete"), "{last}");
        assert!(last.to_string().contains("members_can_share"), "{last}");
    }
}

async fn usage_and_limits(a: Area) {
    let t = team(&a).await;
    let u = a
        .tenants
        .usage(&ctx(t.tenant.id, t.member.id))
        .await
        .unwrap();
    assert_eq!(u.members, 2, "owner and member; guests do not count");
    assert_eq!(u.agents, 0);
    assert_eq!(
        code(a.tenants.usage(&ctx(t.tenant.id, t.guest.id)).await),
        ErrorCode::PermissionDenied
    );
    let l = tenant_limits(Plan::Team, u.members);
    assert_eq!(l.agents, 20);
    // A personal tenant holds one member: a second member is over the limit.
    let solo = user(&a, "solo").await;
    let sc = ctx(solo.home_tenant_id, solo.id);
    assert_eq!(
        code(
            a.tenants
                .invite(&sc, "friend@example.test".into(), MemberRole::Member, None)
                .await
        ),
        ErrorCode::PlanLimitReached
    );
    assert!(
        a.tenants
            .invite(&sc, "friend@example.test".into(), MemberRole::Guest, None)
            .await
            .is_ok()
    );
}

/// `member_since` dates the membership for the changes feed (decision 0002-6): from the join
/// or the last role change; `None` for guests and strangers.
async fn member_since_dates_the_membership(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    let ms = |u: UserId| {
        let a = &a;
        async move { a.tenants.member_since(tid, u).await.unwrap() }
    };
    let owner = ms(t.owner.id).await.expect("the owner is a member");
    let member = ms(t.member.id).await.expect("a member");
    assert!(owner <= member, "the owner joined first");
    assert_eq!(ms(t.guest.id).await, None);
    assert_eq!(ms(UserId::new()).await, None);
    // A guest who becomes a member is one from then on. Postgres dates with its own clock.
    let before = crate::now() - time::Duration::seconds(5);
    a.tenants
        .set_member_role(&ctx(tid, t.owner.id), t.guest.id, MemberRole::Member)
        .await
        .unwrap();
    let promoted = ms(t.guest.id).await.expect("now a member");
    assert!(
        promoted >= before && promoted > member,
        "{promoted} vs {member}"
    );
    // A change of the content role alone moves the date too (decision 0003-1), and only a
    // member with `manage` manages the team tree (`manager_since`).
    let oc = ctx(tid, t.owner.id);
    assert_eq!(
        a.tenants.manager_since(tid, t.member.id).await.unwrap(),
        Some(member)
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    a.tenants
        .update_member(&oc, t.member.id, MemberRole::Member, Some(Role::View))
        .await
        .unwrap();
    let viewer = ms(t.member.id).await.expect("still a member");
    assert!(viewer > member, "{viewer} vs {member}");
    assert_eq!(
        a.tenants.manager_since(tid, t.member.id).await.unwrap(),
        None
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    a.tenants
        .update_member(&oc, t.member.id, MemberRole::Member, Some(Role::Manage))
        .await
        .unwrap();
    let manager = a
        .tenants
        .manager_since(tid, t.member.id)
        .await
        .unwrap()
        .expect("manages again");
    assert!(manager > viewer, "{manager} vs {viewer}");
    assert_eq!(ms(t.member.id).await, Some(manager));
    // Owners and admins manage; guests and strangers do not.
    assert!(
        a.tenants
            .manager_since(tid, t.owner.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        a.tenants.manager_since(tid, UserId::new()).await.unwrap(),
        None
    );
}

/// The members of `tenant` with their content roles, as `(user, role, content_role)`.
async fn content_roles(a: &Area, oc: &Context) -> Vec<(UserId, MemberRole, Option<Role>)> {
    a.tenants
        .list_members(oc, PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| (m.user_id, m.role, m.content_role))
        .collect()
}

/// The `tenant#...@user:<u>` relations of one user, sorted.
async fn user_tuples(a: &Area, tenant: TenantId, u: UserId) -> Vec<String> {
    let suffix = format!("@user:{u}");
    a.tenant_tuples(tenant)
        .await
        .into_iter()
        .filter(|t| t.ends_with(&suffix))
        .map(|t| t.trim_end_matches(&suffix).to_string())
        .collect()
}

/// Decision 0003-1, the storage invariant: `content_role` is set if and only if the role is
/// `member`, and the tuples follow the rebuild mapping of `schema.zed` after every transition
/// (member(view), admin, member (default), guest, member(edit), removed).
async fn content_roles_keep_the_invariant(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    let oc = ctx(tid, t.owner.id);
    let u = t.member.id;
    // The member who joined without a content role has the default.
    let m = content_roles(&a, &oc).await;
    assert!(
        m.contains(&(u, MemberRole::Member, Some(Role::Manage))),
        "{m:?}"
    );
    assert!(m.contains(&(t.owner.id, MemberRole::Owner, None)), "{m:?}");
    assert!(m.contains(&(t.guest.id, MemberRole::Guest, None)), "{m:?}");
    assert_eq!(user_tuples(&a, tid, u).await, vec!["member"]);

    // (new role, requested content role, content role after, the user's tuples after)
    type Step = (
        MemberRole,
        Option<Role>,
        Option<Role>,
        &'static [&'static str],
    );
    let steps: [Step; 5] = [
        (
            MemberRole::Member,
            Some(Role::View),
            Some(Role::View),
            &["content_viewer", "member"],
        ),
        (MemberRole::Admin, None, None, &["admin", "member"]),
        (MemberRole::Member, None, Some(Role::Manage), &["member"]),
        (MemberRole::Guest, None, None, &["guest"]),
        (
            MemberRole::Member,
            Some(Role::Edit),
            Some(Role::Edit),
            &["content_editor", "member"],
        ),
    ];
    for (role, requested, want, tuples) in steps {
        let m = a
            .tenants
            .update_member(&oc, u, role, requested)
            .await
            .unwrap();
        assert_eq!(
            (m.role, m.content_role),
            (role, want),
            "{role:?} {requested:?}"
        );
        assert_eq!(
            user_tuples(&a, tid, u).await,
            tuples.to_vec(),
            "{role:?} {requested:?}"
        );
        assert_eq!(
            a.tenants.access_of(tid, u).await.unwrap(),
            Some((role, want))
        );
    }
    // A member who stays a member keeps the content role when none is given.
    let m = a
        .tenants
        .set_member_role(&oc, u, MemberRole::Member)
        .await
        .unwrap();
    assert_eq!(m.content_role, Some(Role::Edit));
    // A content role for another role is refused, and nothing changes.
    for role in [MemberRole::Admin, MemberRole::Guest] {
        assert_eq!(
            code(
                a.tenants
                    .update_member(&oc, u, role, Some(Role::View))
                    .await
            ),
            ErrorCode::ValidationFailed
        );
    }
    assert_eq!(
        a.tenants.access_of(tid, u).await.unwrap(),
        Some((MemberRole::Member, Some(Role::Edit)))
    );
    // Removal deletes the membership and the content tuple.
    a.tenants.remove_member(&oc, u).await.unwrap();
    assert!(user_tuples(&a, tid, u).await.is_empty());
    assert_eq!(a.tenants.access_of(tid, u).await.unwrap(), None);

    // Invitations carry the content role of members only.
    assert_eq!(
        code(
            a.tenants
                .invite_as(
                    &oc,
                    "admin@example.test".into(),
                    MemberRole::Admin,
                    Some(Role::View),
                    None,
                )
                .await
        ),
        ErrorCode::ValidationFailed
    );
    let (inv, _) = a
        .tenants
        .invite_as(
            &oc,
            "viewer@example.test".into(),
            MemberRole::Member,
            Some(Role::Comment),
            None,
        )
        .await
        .unwrap();
    assert_eq!(inv.content_role, Some(Role::Comment));
    let (inv, _) = a
        .tenants
        .invite(&oc, "plain@example.test".into(), MemberRole::Member, None)
        .await
        .unwrap();
    assert_eq!(inv.content_role, Some(Role::Manage));
    let (inv, _) = a
        .tenants
        .invite(&oc, "guest2@example.test".into(), MemberRole::Guest, None)
        .await
        .unwrap();
    assert_eq!(inv.content_role, None);
    let listed = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap();
    assert!(
        listed
            .items
            .iter()
            .any(|i| i.email == "viewer@example.test" && i.content_role == Some(Role::Comment))
    );

    // The database checks the invariant itself.
    if let Some(pool) = &a.pool {
        let mut c = system(pool).await;
        let bad = sqlx::query(
            "update memberships set content_role = 'manage' where tenant_id = $1 and user_id = $2",
        )
        .bind(tid)
        .bind(t.guest.id)
        .execute(&mut *c)
        .await;
        assert!(bad.is_err(), "a guest with a content role");
        let bad = sqlx::query(
            "update memberships set content_role = null where tenant_id = $1 and role = 'owner'",
        )
        .bind(tid)
        .execute(&mut *c)
        .await;
        assert!(bad.is_ok(), "owners have none already");
        let stranger = user(&a, "stranger").await;
        let bad = sqlx::query(
            "insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
             values ($1, $2, 'member', 'user', $2)",
        )
        .bind(tid)
        .bind(stranger.id)
        .execute(&mut *c)
        .await;
        assert!(bad.is_err(), "a member without a content role");
        let bad = sqlx::query(
            "update invitations set content_role = 'view' where tenant_id = $1 and role = 'guest'",
        )
        .bind(tid)
        .execute(&mut *c)
        .await;
        assert!(bad.is_err(), "a guest invitation with a content role");
    }
}

/// Decision 0003-1, review 1 #2: accepting an invitation writes the content role and its tuple.
/// A new person, or a guest who becomes a member, gets the invitation's content role; a member
/// keeps the higher of the two; an admin stays at none.
async fn accepting_an_invitation_sets_the_content_role(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    let oc = ctx(tid, t.owner.id);
    let accept = |email: String, role: MemberRole, content: Option<Role>, who: UserId| {
        let (a, oc) = (&a, oc.clone());
        async move {
            let (_inv, token) = a
                .tenants
                .invite_as(&oc, email, role, content, None)
                .await
                .unwrap();
            a.tenants
                .accept_invitation(&Actor::user(who), &token)
                .await
                .unwrap()
        }
    };
    // A new person gets the invitation's content role and its tuple.
    let newcomer = user(&a, "newcomer").await;
    let m = accept(
        newcomer.email.clone(),
        MemberRole::Member,
        Some(Role::View),
        newcomer.id,
    )
    .await;
    assert_eq!(
        (m.role, m.content_role),
        (MemberRole::Member, Some(Role::View))
    );
    assert_eq!(
        user_tuples(&a, tid, newcomer.id).await,
        vec!["content_viewer", "member"]
    );
    // A guest who becomes a member gets it too.
    let m = accept(
        t.guest.email.clone(),
        MemberRole::Member,
        Some(Role::Edit),
        t.guest.id,
    )
    .await;
    assert_eq!(
        (m.role, m.content_role),
        (MemberRole::Member, Some(Role::Edit))
    );
    assert_eq!(
        user_tuples(&a, tid, t.guest.id).await,
        vec!["content_editor", "member"]
    );
    // A member keeps the higher of the two: never lowered, raised by a higher invitation.
    let m = accept(
        t.member.email.clone(),
        MemberRole::Member,
        Some(Role::View),
        t.member.id,
    )
    .await;
    assert_eq!(
        (m.role, m.content_role),
        (MemberRole::Member, Some(Role::Manage))
    );
    assert_eq!(user_tuples(&a, tid, t.member.id).await, vec!["member"]);
    let m = accept(
        newcomer.email.clone(),
        MemberRole::Member,
        Some(Role::Comment),
        newcomer.id,
    )
    .await;
    assert_eq!(m.content_role, Some(Role::Comment));
    assert_eq!(
        user_tuples(&a, tid, newcomer.id).await,
        vec!["content_commenter", "member"]
    );
    // A member who accepts a guest invitation keeps the content role.
    let m = accept(newcomer.email.clone(), MemberRole::Guest, None, newcomer.id).await;
    assert_eq!(
        (m.role, m.content_role),
        (MemberRole::Member, Some(Role::Comment))
    );
    // An admin stays an admin without a content role.
    a.tenants
        .update_member(&oc, t.member.id, MemberRole::Admin, None)
        .await
        .unwrap();
    let m = accept(
        t.member.email.clone(),
        MemberRole::Member,
        Some(Role::View),
        t.member.id,
    )
    .await;
    assert_eq!((m.role, m.content_role), (MemberRole::Admin, None));
    assert_eq!(
        user_tuples(&a, tid, t.member.id).await,
        vec!["admin", "member"]
    );
}

/// Names for answers (C-7, decision 0003-5): members, guests and agents of the tenant by their
/// current name; a person who left by the name the tenant kept; nobody of another tenant.
async fn principal_names_follow_the_tenant(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    let mc = ctx(tid, t.member.id);
    let agent = a
        .agents
        .register(
            &mc,
            NewAgent {
                name: "Helper".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Edit,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap();
    // Carol has her own tenant with an agent; neither is named in Acme.
    let carol = user(&a, "carol").await;
    let carol_tenant = a.tenants.list_for_user(carol.id).await.unwrap()[0].0.id;
    let carol_agent = a
        .agents
        .register(
            &ctx(carol_tenant, carol.id),
            NewAgent {
                name: "Carol bot".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::View,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap();
    let unknown = Uuid::now_v7();
    let ids = [
        t.owner.id.0,
        t.member.id.0,
        t.guest.id.0,
        agent.id.0,
        carol.id.0,
        carol_agent.id.0,
        unknown,
    ];
    let names = a.tenants.principal_names(tid, &ids).await.unwrap();
    assert_eq!(names.len(), 4, "{names:?}");
    let m = &names[&t.member.id.0];
    assert_eq!(m.display_name, t.member.display_name);
    assert_eq!(m.email.as_deref(), Some(t.member.email.as_str()));
    assert_eq!(names[&t.guest.id.0].display_name, t.guest.display_name);
    let ag = &names[&agent.id.0];
    assert_eq!(ag.display_name, "Helper");
    assert_eq!(ag.owner, Some(t.member.id));
    assert_eq!(ag.email, None);
    assert!(!names.contains_key(&carol.id.0));
    assert!(!names.contains_key(&carol_agent.id.0));
    // The guest leaves: the name stays for Acme, without the email.
    a.tenants
        .remove_member(&ctx(tid, t.guest.id), t.guest.id)
        .await
        .unwrap();
    let names = a
        .tenants
        .principal_names(tid, &[t.guest.id.0])
        .await
        .unwrap();
    let g = &names[&t.guest.id.0];
    assert_eq!(g.display_name, t.guest.display_name);
    assert_eq!(g.email, None);
    // The member is removed; the agent keeps its name (agents stay in the tenant).
    a.tenants
        .remove_member(&ctx(tid, t.owner.id), t.member.id)
        .await
        .unwrap();
    let names = a
        .tenants
        .principal_names(tid, &[t.member.id.0, agent.id.0])
        .await
        .unwrap();
    assert_eq!(names[&t.member.id.0].display_name, t.member.display_name);
    assert_eq!(names[&agent.id.0].display_name, "Helper");
    // The snapshot is per tenant: Carol's tenant never learns the names of Acme.
    let names = a
        .tenants
        .principal_names(carol_tenant, &[t.member.id.0, t.guest.id.0, agent.id.0])
        .await
        .unwrap();
    assert!(names.is_empty(), "{names:?}");
}

/// C-9 (decision 0003-6): `previewInvitation` shows what a pending invitation is for, with a
/// masked email and never the email in clear; accepted and revoked invitations show only their
/// state; unknown tokens are `not_found`; nothing changes.
async fn previewing_an_invitation_shows_what_it_is_for(a: Area) {
    let t = team(&a).await;
    let oc = ctx(t.tenant.id, t.owner.id);
    let email = "preview.person@example.test";
    let (inv, token) = a
        .tenants
        .invite_as(
            &oc,
            email.into(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    let p = a.tenants.preview_invitation(&token).await.unwrap();
    assert_eq!(p.state, InvitationState::Pending);
    let d = p
        .details
        .clone()
        .expect("a pending invitation shows its details");
    assert_eq!(d.tenant_name, "Acme");
    assert_eq!(d.tenant_kind, TenantKind::Team);
    assert_eq!(
        d.inviter_display_name.as_deref(),
        Some(t.owner.display_name.as_str())
    );
    assert_eq!(d.role, MemberRole::Member);
    assert_eq!(d.content_role, Some(Role::Edit));
    assert_eq!(d.expires_at, inv.expires_at);
    assert_eq!(d.email_masked, "p***@e***.test");
    let json = serde_json::to_value(&p).unwrap();
    assert!(!json.to_string().contains(email), "{json}");
    assert!(!json.to_string().contains("preview.person"), "{json}");
    assert_eq!(json["state"], "pending");
    assert_eq!(json["content_role"], "edit");
    // The mailed token (Postgres: minted by the worker) shows the same.
    a.deliver().await;
    let mailed = mailed_token(&a.mailer.sent().last().unwrap().body);
    assert_eq!(
        a.tenants.preview_invitation(&mailed).await.unwrap().state,
        InvitationState::Pending
    );
    // Previews change nothing: the invitation is still open.
    assert_eq!(
        a.tenants
            .list_invitations(&oc, PageRequest::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        code(a.tenants.preview_invitation("ruum_inv_unknown").await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(a.tenants.preview_invitation("").await),
        ErrorCode::NotFound
    );
    // Accepted: only the state, also through the other token.
    let newcomer = user(&a, "previewed").await;
    a.tenants
        .accept_invitation(&Actor::user(newcomer.id), &token)
        .await
        .unwrap();
    for tok in [&token, &mailed] {
        let p = a.tenants.preview_invitation(tok).await.unwrap();
        assert_eq!(p.state, InvitationState::Accepted);
        assert!(p.details.is_none());
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({ "state": "accepted" })
        );
    }
    // Revoked: only the state.
    let (inv2, token2) = a
        .tenants
        .invite(&oc, "revoked@example.test".into(), MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants.revoke_invitation(&oc, inv2.id).await.unwrap();
    let p = a.tenants.preview_invitation(&token2).await.unwrap();
    assert_eq!(p.state, InvitationState::Revoked);
    assert_eq!(
        serde_json::to_value(&p).unwrap(),
        serde_json::json!({ "state": "revoked" })
    );
    // Expired, and ended more than 7 days ago (Postgres: the times are set in SQL).
    if let Some(pool) = &a.pool {
        let (inv3, token3) = a
            .tenants
            .invite(&oc, "late@example.test".into(), MemberRole::Guest, None)
            .await
            .unwrap();
        let set = |days: i32| async move {
            let mut c = system(pool).await;
            let n = sqlx::query(
                "update invitations set expires_at = now() - make_interval(days => $2) \
                 where id = $1",
            )
            .bind(inv3.id)
            .bind(days)
            .execute(&mut *c)
            .await
            .unwrap()
            .rows_affected();
            assert_eq!(n, 1);
        };
        set(1).await;
        let p = a.tenants.preview_invitation(&token3).await.unwrap();
        assert_eq!(p.state, InvitationState::Expired);
        let d = p.details.expect("an expired invitation shows its details");
        assert_eq!(d.role, MemberRole::Guest);
        assert_eq!(d.content_role, None);
        assert_eq!(d.email_masked, "l***@e***.test");
        set(8).await;
        assert_eq!(
            code(a.tenants.preview_invitation(&token3).await),
            ErrorCode::NotFound
        );
    }
}

/// Card ADMIN-2: the owners of each tenant for the platform admin console, with the primary
/// email only when it is verified; the earliest owners first, at most `limit`.
async fn owners_of_shows_owners_with_verified_emails_only(a: Area) {
    let t = team(&a).await;
    let unverified = a
        .identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            email_verified: false,
            ..crate::identity::tests::login(&format!(
                "unverified-{}@example.test",
                Uuid::now_v7().simple()
            ))
        })
        .await
        .unwrap();
    assert!(!unverified.email_verified);
    let oc = ctx(t.tenant.id, t.owner.id);
    a.tenants
        .set_member_role(&oc, t.member.id, MemberRole::Owner)
        .await
        .unwrap();
    let unknown = TenantId(Uuid::now_v7());
    let ids = [
        t.tenant.id,
        t.owner.home_tenant_id,
        unverified.home_tenant_id,
        unknown,
    ];
    let all = a.tenants.owners_of(&ids, 3).await.unwrap();
    let team_owners = &all[&t.tenant.id];
    assert_eq!(team_owners.count, 2);
    assert_eq!(
        team_owners
            .first
            .iter()
            .map(|o| o.user_id)
            .collect::<Vec<_>>(),
        [t.owner.id, t.member.id],
        "the earliest owner first"
    );
    assert_eq!(
        team_owners.first[0].verified_email.as_deref(),
        Some(t.owner.email.as_str())
    );
    assert_eq!(team_owners.first[0].display_name, t.owner.display_name);
    let personal = &all[&t.owner.home_tenant_id];
    assert_eq!(personal.count, 1);
    assert_eq!(personal.first[0].user_id, t.owner.id);
    // An unverified email never leaves the store.
    let other = &all[&unverified.home_tenant_id];
    assert_eq!(other.count, 1);
    assert_eq!(other.first[0].user_id, unverified.id);
    assert_eq!(other.first[0].verified_email, None);
    // The guest is no owner, and an unknown tenant is missing.
    assert!(
        all.values()
            .flat_map(|o| &o.first)
            .all(|o| o.user_id != t.guest.id)
    );
    assert!(!all.contains_key(&unknown));
    // The limit cuts the list, not the count.
    let one = a.tenants.owners_of(&[t.tenant.id], 1).await.unwrap();
    assert_eq!(one[&t.tenant.id].count, 2);
    assert_eq!(one[&t.tenant.id].first.len(), 1);
    assert!(a.tenants.owners_of(&[], 3).await.unwrap().is_empty());
    // A deleted user is neither listed nor counted (Postgres: no code path deletes users yet, so
    // the flag is set in SQL).
    if let Some(pool) = &a.pool {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let n = sqlx::query("update users set deleted_at = now() where id = $1")
            .bind(t.member.id)
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(n, 1);
        tx.commit().await.unwrap();
        let after = a.tenants.owners_of(&[t.tenant.id], 3).await.unwrap();
        assert_eq!(after[&t.tenant.id].count, 1);
        assert_eq!(
            after[&t.tenant.id]
                .first
                .iter()
                .map(|o| o.user_id)
                .collect::<Vec<_>>(),
            [t.owner.id]
        );
    }
}

/// Card PLAN-ADMIN: the plan change of the platform admin console. The store writes the plan
/// and its audit entry together, in that tenant only; a plan that changed since the caller's
/// check is `409 plan_changed` and writes nothing. `usage_of` is the system read of the counts.
async fn a_plan_change_carries_its_audit_entry(a: Area) {
    use crate::audit::{AuditQuery, NewAuditEntry};
    let t = team(&a).await;
    let solo = user(&a, "solo").await;
    // The platform admin is no member of the team.
    let admin = user(&a, "admin").await;
    let actx = ctx(t.tenant.id, admin.id);
    let u = a.tenants.usage_of(t.tenant.id).await.unwrap();
    assert_eq!((u.members, u.agents), (2, 0), "guests do not count");
    assert_eq!(
        code(a.tenants.usage_of(TenantId::new()).await),
        ErrorCode::NotFound
    );
    let entry = || {
        NewAuditEntry::new("platform.plan_changed")
            .target("tenant", t.tenant.id)
            .data(serde_json::json!({ "plan": "personal", "reason": "checked" }))
    };
    let hold = a.tenants.hold_limits(t.tenant.id).await.unwrap();
    assert_eq!(hold.plan, Plan::Team);
    let e = a
        .tenants
        .set_plan_audited(
            &actx,
            hold.with_plan(Plan::Personal),
            Plan::Free,
            None,
            entry(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(e.to_api().hint.as_deref(), Some("plan_changed"));
    assert_eq!(a.tenants.find(t.tenant.id).await.unwrap().plan, Plan::Team);
    assert_eq!(a.tenants.version_grace(t.tenant.id).await.unwrap(), None);
    // A lower version limit: the grace is written with the change (card PLAN-2, T-316).
    let now = crate::now();
    let grace = crate::tenants::VersionGrace::after_change(
        &tenant_limits(Plan::Team, 2),
        &tenant_limits(Plan::Personal, 2),
        None,
        now,
    );
    assert!(grace.is_some());
    let hold = a.tenants.hold_limits(t.tenant.id).await.unwrap();
    let after = a
        .tenants
        .set_plan_audited(&actx, hold, Plan::Personal, grace, entry())
        .await
        .unwrap();
    let stored = a.tenants.version_grace(t.tenant.id).await.unwrap().unwrap();
    let g = grace.unwrap();
    // Postgres keeps microseconds.
    assert!((stored.until - g.until).abs() < time::Duration::milliseconds(1));
    assert_eq!((stored.days, stored.count), (g.days, g.count));
    assert_eq!(
        a.tenants.version_grace(solo.home_tenant_id).await.unwrap(),
        None,
        "another tenant has none"
    );
    assert_eq!(after.plan, Plan::Personal);
    assert_eq!(after.id, t.tenant.id);
    assert_eq!(
        a.tenants.find(t.tenant.id).await.unwrap().plan,
        Plan::Personal
    );
    assert_eq!(
        a.tenants.find(solo.home_tenant_id).await.unwrap().plan,
        Plan::Free,
        "another tenant does not change"
    );
    let q = || AuditQuery {
        action: Some("platform.".into()),
        ..AuditQuery::default()
    };
    let page = a
        .audit
        .list(&ctx(t.tenant.id, t.owner.id), q())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1, "{:?}", page.items);
    let e = &page.items[0];
    assert_eq!(e.action, "platform.plan_changed");
    assert_eq!(e.actor, Actor::user(admin.id));
    assert_eq!(e.data["before"], "team");
    assert_eq!(e.data["after"], "personal");
    assert_eq!(e.data["reason"], "checked");
    let theirs = a
        .audit
        .list(&ctx(solo.home_tenant_id, solo.id), q())
        .await
        .unwrap();
    assert!(theirs.items.is_empty(), "{:?}", theirs.items);
    assert_eq!(
        code(a.tenants.hold_limits(TenantId::new()).await),
        ErrorCode::NotFound
    );
    // A hold of one tenant never changes another.
    let hold = a.tenants.hold_limits(solo.home_tenant_id).await.unwrap();
    assert_eq!(
        a.tenants
            .set_plan_audited(&actx, hold, Plan::Team, None, entry())
            .await
            .unwrap_err()
            .http_status(),
        500
    );
    assert_eq!(
        a.tenants.find(solo.home_tenant_id).await.unwrap().plan,
        Plan::Free
    );
}

/// Card PLAN-2, T-314: while the limit lock of a tenant is held (here by a plan change to a
/// plan with one member), accepting an invitation as a member and making a guest a member
/// wait, and then check the plan written under the lock.
async fn new_members_wait_for_the_limit_lock(a: Area) {
    use std::time::Duration;
    let t = team(&a).await;
    let oc = ctx(t.tenant.id, t.owner.id);
    let newcomer = user(&a, "newcomer").await;
    let (_inv, token) = a
        .tenants
        .invite(&oc, newcomer.email.clone(), MemberRole::Member, None)
        .await
        .unwrap();
    let hold = a.tenants.hold_limits(t.tenant.id).await.unwrap();
    assert_eq!(hold.plan, Plan::Team);
    let (tenants, who) = (a.tenants.clone(), Actor::user(newcomer.id));
    let accept = tokio::spawn(async move { tenants.accept_invitation(&who, &token).await });
    let (tenants, c, guest) = (a.tenants.clone(), oc.clone(), t.guest.id);
    let promote = tokio::spawn(async move {
        tenants
            .update_member(&c, guest, MemberRole::Member, None)
            .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!accept.is_finished(), "an accept waits for the lock");
    assert!(!promote.is_finished(), "a promotion waits for the lock");
    let entry = crate::audit::NewAuditEntry::new("platform.plan_changed")
        .target("tenant", t.tenant.id)
        .data(serde_json::json!({}));
    a.tenants
        .set_plan_audited(&oc, hold, Plan::Personal, None, entry)
        .await
        .unwrap();
    let accepted = tokio::time::timeout(Duration::from_secs(10), accept)
        .await
        .expect("the accept goes on")
        .unwrap();
    let promoted = tokio::time::timeout(Duration::from_secs(10), promote)
        .await
        .expect("the promotion goes on")
        .unwrap();
    assert_eq!(code(accepted), ErrorCode::PlanLimitReached);
    assert_eq!(code(promoted), ErrorCode::PlanLimitReached);
    assert_eq!(a.tenants.usage_of(t.tenant.id).await.unwrap().members, 2);
}

/// Card PLAN-2, T-314, with real concurrency: three people accept invitations of a team while
/// a move to Personal (one member) runs. Either the move is refused because the team has more
/// than one member, or nobody joined and the space ends with its owner alone.
async fn accepts_and_a_smaller_plan_never_end_over_the_limit(a: Area) {
    for round in 0..4 {
        let owner = user(&a, &format!("owner{round}")).await;
        let tenant = a
            .tenants
            .create_team(&Actor::user(owner.id), "Race".into())
            .await
            .unwrap();
        let oc = ctx(tenant.id, owner.id);
        let mut tokens = Vec::new();
        for i in 0..3 {
            let u = user(&a, &format!("joiner{round}-{i}")).await;
            let (_inv, token) = a
                .tenants
                .invite(&oc, u.email.clone(), MemberRole::Member, None)
                .await
                .unwrap();
            tokens.push((u.id, token));
        }
        let mut tasks = Vec::new();
        for (u, token) in tokens {
            let tenants = a.tenants.clone();
            tasks.push(tokio::spawn(async move {
                tenants.accept_invitation(&Actor::user(u), &token).await
            }));
        }
        let (tenants, c) = (a.tenants.clone(), oc.clone());
        let change = tokio::spawn(async move {
            let hold = tenants.hold_limits(c.tenant).await?;
            if tenants.usage_of(c.tenant).await?.members > 1 {
                return Ok(false);
            }
            tenants
                .set_plan_audited(
                    &c,
                    hold,
                    Plan::Personal,
                    None,
                    crate::audit::NewAuditEntry::new("platform.plan_changed")
                        .target("tenant", c.tenant)
                        .data(serde_json::json!({})),
                )
                .await
                .map(|_| true)
        });
        let mut joined = 0;
        for t in tasks {
            if t.await.unwrap().is_ok() {
                joined += 1;
            }
        }
        let changed: crate::error::Result<bool> = change.await.unwrap();
        let members = a.tenants.usage_of(tenant.id).await.unwrap().members;
        assert_eq!(members, 1 + joined);
        if changed.unwrap() {
            assert_eq!(members, 1, "round {round}: {members} members on Personal");
        }
    }
}

/// The relations that `user` has on the tenant.
async fn relations_of(a: &Area, tenant: TenantId, user: UserId) -> Vec<String> {
    let me = format!("@user:{user}");
    a.tenant_tuples(tenant)
        .await
        .into_iter()
        .filter_map(|t| t.strip_suffix(&me).map(str::to_string))
        .collect()
}

/// Card TREE-1, AUTHZ-3 scenario 1: a removal reads the role under the limit lock, so a role
/// change at the same moment leaves nothing in the graph; and it takes every relation of the
/// person, also one that an earlier fault left there.
async fn a_removed_person_keeps_no_role_in_the_graph(a: Area) {
    use std::time::Duration;
    let t = team(&a).await;
    let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
    // The old damage: the row says "member", the graph also says "admin".
    let stale = vec![crate::authz::RelationshipUpdate::Touch(
        crate::authz::tuples::tenant_role(tid, "admin", who),
    )];
    match &a.pool {
        Some(pool) => {
            let mut c = system(pool).await;
            crate::authz::outbox::enqueue(&mut c, tid, &stale)
                .await
                .unwrap();
        }
        None => {
            let authz = a.authz.clone().expect("the memory area has an engine");
            crate::authz::Authz::write(&*authz, stale).await.unwrap();
        }
    }
    assert_eq!(relations_of(&a, tid, who).await, ["admin", "member"]);
    let hold = a.tenants.hold_limits(tid).await.unwrap();
    let (tenants, c) = (a.tenants.clone(), oc.clone());
    let promote = tokio::spawn(async move {
        tenants
            .update_member(&c, who, MemberRole::Admin, None)
            .await
    });
    let (tenants, c) = (a.tenants.clone(), oc.clone());
    let remove = tokio::spawn(async move { tenants.remove_member(&c, who).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!promote.is_finished(), "a role change waits for the lock");
    assert!(!remove.is_finished(), "a removal waits for the lock");
    drop(hold);
    let promoted = tokio::time::timeout(Duration::from_secs(10), promote)
        .await
        .expect("the role change goes on")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), remove)
        .await
        .expect("the removal goes on")
        .unwrap()
        .unwrap();
    if promoted.is_err() {
        assert_eq!(code(promoted), ErrorCode::NotFound);
    }
    assert_eq!(a.tenants.role_of(tid, who).await.unwrap(), None);
    assert!(relations_of(&a, tid, who).await.is_empty());
}

/// Card TREE-1, AUTHZ-3 scenario 2: of two owners who leave at once, one stays.
async fn two_owners_who_leave_at_once_leave_one(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    a.tenants
        .update_member(&ctx(tid, t.owner.id), t.member.id, MemberRole::Owner, None)
        .await
        .unwrap();
    let hold = a.tenants.hold_limits(tid).await.unwrap();
    let tasks = [t.owner.id, t.member.id].map(|who| {
        let tenants = a.tenants.clone();
        tokio::spawn(async move { tenants.remove_member(&ctx(tid, who), who).await })
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    drop(hold);
    let mut left = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(()) => left += 1,
            refused => assert_eq!(code(refused), ErrorCode::Conflict),
        }
    }
    assert_eq!(left, 1);
}

/// Card TREE-1, AUTH-4: an agent that a person registers while an admin removes them is not
/// there, or it is disabled with the others.
async fn a_removed_person_gets_no_live_agent(a: Area) {
    let t = team(&a).await;
    let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
    let hold = a.tenants.hold_limits(tid).await.unwrap();
    let tenants = a.tenants.clone();
    let remove = tokio::spawn(async move { tenants.remove_member(&oc, who).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let agents = a.agents.clone();
    let register = tokio::spawn(async move {
        let agent = NewAgent {
            name: "late".into(),
            description: None,
            scope: AgentScope {
                subtree: None,
                max_role: Role::Edit,
                expires_at: None,
                budget: Budget::default(),
            },
        };
        agents.register(&ctx(tid, who), agent).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(hold);
    remove.await.unwrap().unwrap();
    match register.await.unwrap() {
        Ok(agent) => assert_eq!(
            code(a.agents.authenticate(tid, agent.id).await),
            ErrorCode::AgentDisabled
        ),
        refused => assert_eq!(code(refused), ErrorCode::NotFound),
    }
    // After the removal it is always refused, whatever the caller checked before.
    let agent = NewAgent {
        name: "later".into(),
        description: None,
        scope: AgentScope {
            subtree: None,
            max_role: Role::Edit,
            expires_at: None,
            budget: Budget::default(),
        },
    };
    assert_eq!(
        code(a.agents.register(&ctx(tid, who), agent).await),
        ErrorCode::NotFound
    );
}

/// Card TREE-1, AUTH-4: a person resumes a paused agent while an admin removes them. The agent
/// stays off, also when the resume read it before the removal.
async fn a_paused_agent_of_a_removed_person_stays_off(a: Area) {
    let t = team(&a).await;
    let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
    let agent = NewAgent {
        name: "paused".into(),
        description: None,
        scope: AgentScope {
            subtree: None,
            max_role: Role::Edit,
            expires_at: None,
            budget: Budget::default(),
        },
    };
    let mc = ctx(tid, who);
    let id = a.agents.register(&mc, agent).await.unwrap().id;
    a.agents.set_disabled(&mc, id, true).await.unwrap();
    let hold = a.tenants.hold_limits(tid).await.unwrap();
    let tenants = a.tenants.clone();
    let remove = tokio::spawn(async move { tenants.remove_member(&oc, who).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let agents = a.agents.clone();
    let enable = tokio::spawn(async move { agents.set_disabled(&mc, id, false).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(hold);
    remove.await.unwrap().unwrap();
    // Refused after the removal, or done before it and then ended by it.
    let _ = enable.await.unwrap();
    assert_eq!(
        code(a.agents.authenticate(tid, id).await),
        ErrorCode::AgentDisabled
    );
}

/// Card MAIL-1, AUTH-3: the open invitations of an admin end when the admin is removed, leaves or
/// is demoted, so nobody comes back through an invitation of their own. The invitations of others
/// stay, and so do those of an owner who becomes an admin (they may still invite).
async fn a_removed_or_demoted_admin_leaves_no_open_invitation(a: Area) {
    #[derive(Debug, Clone, Copy)]
    enum End {
        Removed,
        Left,
        Demoted,
    }
    for end in [End::Removed, End::Left, End::Demoted] {
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let eve = t.member.id;
        a.tenants
            .update_member(&oc, eve, MemberRole::Admin, None)
            .await
            .unwrap();
        let ec = ctx(tid, eve);
        let second = user(&a, "eve-private").await;
        let (_, own) = a
            .tenants
            .invite(&ec, second.email.clone(), MemberRole::Admin, None)
            .await
            .unwrap();
        let colleague = user(&a, "colleague").await;
        let (kept, of_owner) = a
            .tenants
            .invite(&oc, colleague.email.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        match end {
            End::Removed => a.tenants.remove_member(&oc, eve).await.unwrap(),
            End::Left => a.tenants.remove_member(&ec, eve).await.unwrap(),
            End::Demoted => {
                a.tenants
                    .update_member(&oc, eve, MemberRole::Member, None)
                    .await
                    .unwrap();
            }
        }
        // The list shows the owner's invitation only, and Eve's does not work.
        let open = a
            .tenants
            .list_invitations(&oc, PageRequest::default())
            .await
            .unwrap()
            .items;
        assert_eq!(
            open.iter().map(|i| i.id).collect::<Vec<_>>(),
            vec![kept.id],
            "{end:?}"
        );
        assert_eq!(
            code(
                a.tenants
                    .accept_invitation(&Actor::user(second.id), &own)
                    .await
            ),
            ErrorCode::NotFound,
            "{end:?}"
        );
        assert_eq!(a.tenants.role_of(tid, second.id).await.unwrap(), None);
        a.tenants
            .accept_invitation(&Actor::user(colleague.id), &of_owner)
            .await
            .unwrap();
        // The audit entry says how many ended.
        let action = match end {
            End::Demoted => "member.role_changed",
            _ => "member.removed",
        };
        let entry = crate::identity::tests::audit_actions(&a, tid)
            .await
            .into_iter()
            .rfind(|e| e.action == action)
            .unwrap();
        assert_eq!(entry.data["invitations_revoked"], 1, "{end:?}");
    }
}

/// Card PEOPLE: an open invitation lets nobody in again who was removed or left after it was made.
/// Those to their address end, those to another address work for others only, and a new one works.
async fn an_open_invitation_does_not_bring_a_removed_person_back(a: Area) {
    for leaves in [false, true] {
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let who = &t.member;
        let other = user(&a, "other-address").await;
        let mut tokens = Vec::new();
        for to in [who.email.to_ascii_uppercase(), other.email.clone()] {
            let invited = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
            tokens.push(invited.unwrap());
        }
        let caller = if leaves { ctx(tid, who.id) } else { oc.clone() };
        a.tenants.remove_member(&caller, who.id).await.unwrap();

        let open = a
            .tenants
            .list_invitations(&oc, PageRequest::default())
            .await
            .unwrap()
            .items;
        assert_eq!(
            open.iter().map(|i| i.id).collect::<Vec<_>>(),
            vec![tokens[1].0.id]
        );
        let entry = crate::identity::tests::audit_actions(&a, tid)
            .await
            .into_iter()
            .rfind(|e| e.action == "member.removed")
            .unwrap();
        assert_eq!(entry.data["waiting_invitations_ended"], 1);
        assert_eq!(entry.data["invitations_revoked"], 0);

        let me = Actor::user(who.id);
        for (_, token) in &tokens {
            let back = a.tenants.accept_invitation(&me, token).await;
            assert_eq!(code(back), ErrorCode::NotFound);
        }
        assert_eq!(a.tenants.role_of(tid, who.id).await.unwrap(), None);
        let theirs = a
            .tenants
            .accept_invitation(&Actor::user(other.id), &tokens[1].1)
            .await;
        assert_eq!(theirs.unwrap().role, MemberRole::Admin);
        let (_, new) = a
            .tenants
            .invite(&oc, who.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
        let back = a.tenants.accept_invitation(&me, &new).await.unwrap();
        assert_eq!(back.role, MemberRole::Guest);
    }
}

/// Card INV-ROLE: lowering a member's role or content role ends open invitations to their verified
/// address that would give more than the new role, and `acceptInvitation` refuses invitations made
/// at or before that change when they would raise the role or content role. Invitations that do
/// not raise the role stay open, and invitations sent after the change work as usual.
async fn a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones(a: Area) {
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let who = &t.member;
    let me = Actor::user(who.id);

    // 1. Role lowered (Admin -> Member): higher-role invitations to the member's verified email
    //    end, older higher-role invitations to other addresses are refused for the member, the
    //    other person can still accept theirs, and a new invitation sent after the change works.
    a.tenants
        .update_member(&oc, who.id, MemberRole::Admin, None)
        .await
        .unwrap();
    let other = user(&a, "other-role").await;
    let (_, own_admin) = a
        .tenants
        .invite(&oc, who.email.to_ascii_uppercase(), MemberRole::Admin, None)
        .await
        .unwrap();
    let (other_inv, other_admin) = a
        .tenants
        .invite(&oc, other.email.clone(), MemberRole::Admin, None)
        .await
        .unwrap();

    a.tenants
        .update_member(&oc, who.id, MemberRole::Member, None)
        .await
        .unwrap();

    let open = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(
        open.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![other_inv.id]
    );
    let entry = crate::identity::tests::audit_actions(&a, tid)
        .await
        .into_iter()
        .rfind(|e| e.action == "member.role_changed")
        .unwrap();
    assert_eq!(entry.data["waiting_invitations_ended"], 1);
    assert_eq!(entry.data["invitations_revoked"], 0);

    for token in [&own_admin, &other_admin] {
        assert_eq!(
            code(a.tenants.accept_invitation(&me, token).await),
            ErrorCode::NotFound
        );
    }
    assert_eq!(
        a.tenants.role_of(tid, who.id).await.unwrap(),
        Some(MemberRole::Member)
    );
    assert_eq!(
        a.tenants
            .accept_invitation(&Actor::user(other.id), &other_admin)
            .await
            .unwrap()
            .role,
        MemberRole::Admin
    );
    let (_, fresh_admin) = a
        .tenants
        .invite(&oc, who.email.clone(), MemberRole::Admin, None)
        .await
        .unwrap();
    assert_eq!(
        a.tenants
            .accept_invitation(&me, &fresh_admin)
            .await
            .unwrap()
            .role,
        MemberRole::Admin
    );

    // 2. An open invitation that does not give more than the new role stays open and still works
    //    without raising the member's role.
    let (kept_inv, kept_token) = a
        .tenants
        .invite_as(
            &oc,
            who.email.clone(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    a.tenants
        .update_member(&oc, who.id, MemberRole::Member, Some(Role::Manage))
        .await
        .unwrap();
    let open = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(
        open.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![kept_inv.id]
    );
    let entry = crate::identity::tests::audit_actions(&a, tid)
        .await
        .into_iter()
        .rfind(|e| e.action == "member.role_changed")
        .unwrap();
    assert_eq!(entry.data["waiting_invitations_ended"], 0);
    let accepted = a.tenants.accept_invitation(&me, &kept_token).await.unwrap();
    assert_eq!(accepted.role, MemberRole::Member);
    assert_eq!(accepted.content_role, Some(Role::Manage));

    // 3. Content role lowered (Member(Manage) -> Member(View)): invitations for a higher content
    //    role end or are refused; a new invitation after the change works.
    let third = user(&a, "other-content").await;
    let (_, own_edit) = a
        .tenants
        .invite_as(
            &oc,
            who.email.clone(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    let (third_inv, third_edit) = a
        .tenants
        .invite_as(
            &oc,
            third.email.clone(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    a.tenants
        .update_member(&oc, who.id, MemberRole::Member, Some(Role::View))
        .await
        .unwrap();
    let open = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(
        open.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![third_inv.id]
    );
    let entry = crate::identity::tests::audit_actions(&a, tid)
        .await
        .into_iter()
        .rfind(|e| e.action == "member.role_changed")
        .unwrap();
    assert_eq!(entry.data["waiting_invitations_ended"], 1);
    for token in [&own_edit, &third_edit] {
        assert_eq!(
            code(a.tenants.accept_invitation(&me, token).await),
            ErrorCode::NotFound
        );
    }
    assert_eq!(
        a.tenants.access_of(tid, who.id).await.unwrap(),
        Some((MemberRole::Member, Some(Role::View)))
    );
    a.tenants
        .revoke_invitation(&oc, third_inv.id)
        .await
        .unwrap();
    let (_, fresh_edit) = a
        .tenants
        .invite_as(
            &oc,
            who.email.clone(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    let raised = a.tenants.accept_invitation(&me, &fresh_edit).await.unwrap();
    assert_eq!(raised.role, MemberRole::Member);
    assert_eq!(raised.content_role, Some(Role::Edit));

    // 4. Raising a member's role does not end open invitations and does not block older ones.
    let (guest_inv, guest_admin) = a
        .tenants
        .invite(&oc, t.guest.email.clone(), MemberRole::Admin, None)
        .await
        .unwrap();
    a.tenants
        .update_member(&oc, t.guest.id, MemberRole::Member, Some(Role::Manage))
        .await
        .unwrap();
    let open = a
        .tenants
        .list_invitations(&oc, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(
        open.iter().map(|i| i.id).collect::<Vec<_>>(),
        vec![guest_inv.id]
    );
    let entry = crate::identity::tests::audit_actions(&a, tid)
        .await
        .into_iter()
        .rfind(|e| e.action == "member.role_changed")
        .unwrap();
    assert_eq!(entry.data["waiting_invitations_ended"], 0);
    assert_eq!(
        a.tenants
            .accept_invitation(&Actor::user(t.guest.id), &guest_admin)
            .await
            .unwrap()
            .role,
        MemberRole::Admin
    );

    // 5. A later promotion does not clear an earlier downward change: an invitation from before
    //    the downward change still cannot raise the role.
    let fifth = user(&a, "after-promote").await;
    let (_, pre_demotion_admin) = a
        .tenants
        .invite(&oc, fifth.email.clone(), MemberRole::Admin, None)
        .await
        .unwrap();
    a.tenants
        .update_member(&oc, t.guest.id, MemberRole::Guest, None)
        .await
        .unwrap();
    a.tenants
        .update_member(&oc, t.guest.id, MemberRole::Member, Some(Role::Manage))
        .await
        .unwrap();
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(t.guest.id), &pre_demotion_admin)
                .await
        ),
        ErrorCode::NotFound
    );
    assert_eq!(
        a.tenants.role_of(tid, t.guest.id).await.unwrap(),
        Some(MemberRole::Member)
    );
}

/// Whether an invitation that was sent just now ends [`INVITATION_DAYS`] from now.
fn ends_after_the_usual_days(inv: &Invitation) {
    let end = crate::now() + time::Duration::days(INVITATION_DAYS);
    let off = (inv.expires_at - end).abs();
    assert!(off < time::Duration::minutes(5), "{off}");
}

/// Card INV-ROLE, the in-memory store as Postgres: a change to a lower role covers every open
/// invitation, also one with a later date, and an invitation that is sent after it is a new one
/// that ends after the usual days.
#[tokio::test]
async fn memory_a_role_lowering_covers_an_invitation_dated_later() {
    let (a, state) = crate::identity::tests::memory_with_area();
    let t = team(&a).await;
    let (oc, me) = (ctx(t.tenant.id, t.owner.id), Actor::user(t.member.id));
    let to = "second@example.test".to_string();
    let sent = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
    let (inv, older) = sent.unwrap();
    let later = crate::now() + time::Duration::days(400);
    state
        .lock()
        .invitations
        .get_mut(&inv.id)
        .unwrap()
        .inv
        .created_at = later;
    a.tenants
        .update_member(&oc, t.member.id, MemberRole::Guest, None)
        .await
        .unwrap();
    let refused = a.tenants.accept_invitation(&me, &older).await;
    assert_eq!(code(refused), ErrorCode::NotFound);
    let to = t.member.email.clone();
    let sent = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
    let (inv, new) = sent.unwrap();
    assert!(inv.created_at > later);
    ends_after_the_usual_days(&inv);
    let raised = a.tenants.accept_invitation(&me, &new).await.unwrap();
    assert_eq!(raised.role, MemberRole::Admin);
}

/// Backlog T-594: a removal covers every open invitation, also one with a later date, and an
/// invitation that is sent after it is a new one: it works at once and ends after the usual days.
/// Another tenant's invitations keep the time of the clock.
async fn removal_with_clock_ahead_invitation_allows_new_invitation<F, Fut>(
    a: &Area,
    set_created_at: F,
) where
    F: FnOnce(InvitationId, time::OffsetDateTime) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let t = team(a).await;
    let (oc, me) = (ctx(t.tenant.id, t.owner.id), Actor::user(t.member.id));
    let (inv, older) = a
        .tenants
        .invite(&oc, "second@example.test".into(), MemberRole::Admin, None)
        .await
        .unwrap();
    let later = time::OffsetDateTime::from_unix_timestamp(crate::now().unix_timestamp()).unwrap()
        + time::Duration::days(400);
    set_created_at(inv.id, later).await;
    a.tenants.remove_member(&oc, t.member.id).await.unwrap();
    assert_eq!(
        code(a.tenants.accept_invitation(&me, &older).await),
        ErrorCode::NotFound
    );
    let (sent, new) = a
        .tenants
        .invite(&oc, t.member.email.clone(), MemberRole::Admin, None)
        .await
        .unwrap();
    assert!(
        sent.created_at > later,
        "new invitation must postdate left_at"
    );
    ends_after_the_usual_days(&sent);
    let rejoined = a.tenants.accept_invitation(&me, &new).await.unwrap();
    assert_eq!(rejoined.role, MemberRole::Admin);

    // Another tenant's removal timestamps do not affect this tenant's new invitations.
    let other = team(a).await;
    let other_ctx = ctx(other.tenant.id, other.owner.id);
    let (other_inv, _) = a
        .tenants
        .invite(
            &other_ctx,
            "other-space@example.test".into(),
            MemberRole::Member,
            None,
        )
        .await
        .unwrap();
    let skew = (other_inv.created_at - crate::now()).abs();
    assert!(skew < time::Duration::minutes(5), "{skew}");
}

#[tokio::test]
async fn memory_a_removal_covers_an_invitation_dated_later_and_allows_a_new_one() {
    let (a, state) = crate::identity::tests::memory_with_area();
    removal_with_clock_ahead_invitation_allows_new_invitation(&a, |id, later| {
        let state = state.clone();
        async move {
            state
                .lock()
                .invitations
                .get_mut(&id)
                .unwrap()
                .inv
                .created_at = later;
        }
    })
    .await;
}

/// Card INV-ROLE: whichever way a person comes to a lower role, an invitation of before that does
/// not raise it, also after they came back or rose a step since; one that is sent at once after it
/// works.
async fn every_way_to_a_lower_role_refuses_an_older_invitation(a: Area) {
    #[derive(Debug, Clone, Copy)]
    enum Way {
        OwnerBecomesMember,
        AdminStepsDown,
        MemberBecomesGuest,
        RemovedAndInvitedAgain,
        LeftAndInvitedAgain,
        LoweredThenRemovedAndInvitedAgain,
        GuestBecomesMemberAgain,
    }
    use MemberRole::{Admin, Guest, Member, Owner};
    for way in [
        Way::OwnerBecomesMember,
        Way::AdminStepsDown,
        Way::MemberBecomesGuest,
        Way::RemovedAndInvitedAgain,
        Way::LeftAndInvitedAgain,
        Way::LoweredThenRemovedAndInvitedAgain,
        Way::GuestBecomesMemberAgain,
    ] {
        let t = team(&a).await;
        let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
        let (wc, me) = (ctx(tid, who), Actor::user(who));
        let other = user(&a, "older-invitation").await;
        let (_, older) = a
            .tenants
            .invite(&oc, other.email.clone(), Admin, None)
            .await
            .unwrap();
        let set = async |c: &Context, role| {
            a.tenants.update_member(c, who, role, None).await.unwrap();
        };
        let join = async |role| {
            let (_, token) = a
                .tenants
                .invite(&oc, t.member.email.clone(), role, None)
                .await
                .unwrap();
            let joined = a.tenants.accept_invitation(&me, &token).await.unwrap();
            assert_eq!(joined.role, role, "{way:?}");
        };
        let now = match way {
            Way::OwnerBecomesMember => {
                set(&oc, Owner).await;
                set(&oc, Member).await;
                Member
            }
            Way::AdminStepsDown => {
                set(&oc, Admin).await;
                set(&wc, Member).await;
                Member
            }
            Way::MemberBecomesGuest => {
                set(&oc, Guest).await;
                Guest
            }
            Way::RemovedAndInvitedAgain => {
                a.tenants.remove_member(&oc, who).await.unwrap();
                join(Guest).await;
                Guest
            }
            Way::LeftAndInvitedAgain => {
                a.tenants.remove_member(&wc, who).await.unwrap();
                join(Member).await;
                Member
            }
            Way::LoweredThenRemovedAndInvitedAgain => {
                set(&oc, Guest).await;
                a.tenants.remove_member(&oc, who).await.unwrap();
                join(Member).await;
                Member
            }
            Way::GuestBecomesMemberAgain => {
                set(&oc, Guest).await;
                join(Member).await;
                Member
            }
        };
        let refused = a.tenants.accept_invitation(&me, &older).await;
        assert_eq!(code(refused), ErrorCode::NotFound, "{way:?}");
        assert_eq!(
            a.tenants.role_of(tid, who).await.unwrap(),
            Some(now),
            "{way:?}"
        );
        join(Admin).await;
    }
}

/// Card INV-ROLE: a downward role change and an invitation acceptance running at the same time
/// serialize on the limit lock and always leave the member at the lowered role.
async fn a_role_change_downwards_and_an_accept_at_once_keep_the_lower_role(a: Area) {
    use std::time::Duration;
    for to_own_address in [true, false] {
        let t = team(&a).await;
        let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
        a.tenants
            .update_member(&oc, who, MemberRole::Admin, None)
            .await
            .unwrap();
        let target_email = if to_own_address {
            t.member.email.clone()
        } else {
            user(&a, "concurrent-other").await.email
        };
        let (_, token) = a
            .tenants
            .invite(&oc, target_email, MemberRole::Admin, None)
            .await
            .unwrap();

        let hold = a.tenants.hold_limits(tid).await.unwrap();
        let (tenants, c) = (a.tenants.clone(), oc.clone());
        let lower = tokio::spawn(async move {
            tenants
                .update_member(&c, who, MemberRole::Member, None)
                .await
        });
        let (tenants, tok) = (a.tenants.clone(), token.clone());
        let accept =
            tokio::spawn(async move { tenants.accept_invitation(&Actor::user(who), &tok).await });
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(!lower.is_finished(), "role change waits for limit lock");
        assert!(!accept.is_finished(), "accept waits for limit lock");
        drop(hold);

        let lowered = tokio::time::timeout(Duration::from_secs(10), lower)
            .await
            .expect("role change finishes")
            .unwrap()
            .unwrap();
        assert_eq!(lowered.role, MemberRole::Member);

        let accepted = tokio::time::timeout(Duration::from_secs(10), accept)
            .await
            .expect("accept finishes")
            .unwrap();
        match accepted {
            Ok(m) => {
                // Accept ran before the downward change; the downward change then ran after it.
                assert_eq!(m.role, MemberRole::Admin);
            }
            refused => assert_eq!(code(refused), ErrorCode::NotFound),
        }

        assert_eq!(
            a.tenants.role_of(tid, who).await.unwrap(),
            Some(MemberRole::Member)
        );
        assert!(
            !relations_of(&a, tid, who)
                .await
                .iter()
                .any(|r| r == "admin")
        );
        // A later call with the same token never raises the role above member.
        match a.tenants.accept_invitation(&Actor::user(who), &token).await {
            Ok(m) => assert_eq!(m.role, MemberRole::Member),
            refused => assert_eq!(code(refused), ErrorCode::NotFound),
        }
    }
}

/// Card MAIL-1, AUTH-3, the second guard: an invitation that is still open although its inviter
/// may no longer invite (committed during the removal, or left by the previous release) does not
/// work.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_invitation_needs_an_inviter_who_may_invite(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    a.tenants
        .update_member(&oc, t.member.id, MemberRole::Admin, None)
        .await
        .unwrap();
    let guest = user(&a, "second").await;
    let (inv, token) = a
        .tenants
        .invite(
            &ctx(tid, t.member.id),
            guest.email.clone(),
            MemberRole::Admin,
            None,
        )
        .await
        .unwrap();
    a.tenants.remove_member(&oc, t.member.id).await.unwrap();
    // As if the invitation had been committed right after the removal.
    let mut c = system(&pool).await;
    sqlx::query("update invitations set revoked_at = null where id = $1")
        .bind(inv.id)
        .execute(&mut *c)
        .await
        .unwrap();
    drop(c);
    assert_eq!(
        code(
            a.tenants
                .accept_invitation(&Actor::user(guest.id), &token)
                .await
        ),
        ErrorCode::NotFound
    );
    assert_eq!(a.tenants.role_of(tid, guest.id).await.unwrap(), None);
}

/// Card MAIL-1, AUTH-3: an accept takes the limit lock before the invitation row, as a demotion
/// does (`update_member`), so the two never wait for each other in a circle.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_accept_holds_no_invitation_while_it_waits(pool: sqlx::PgPool) {
    use std::time::Duration;
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
    let guest = user(&a, "waiting").await;
    let (inv, token) = a
        .tenants
        .invite(&oc, guest.email.clone(), MemberRole::Member, None)
        .await
        .unwrap();
    // The steps of a demotion: the limit lock, and then the invitations.
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "set local lock_timeout = '2s'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    hold::lock_for_count(&mut tx, tid).await.unwrap();
    let (tenants, who) = (a.tenants.clone(), Actor::user(guest.id));
    let accept = tokio::spawn(async move { tenants.accept_invitation(&who, &token).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!accept.is_finished(), "the accept waits for the limit lock");
    sqlx::query("update invitations set revoked_at = now() where id = $1")
        .bind(inv.id)
        .execute(&mut *tx)
        .await
        .expect("the waiting accept does not hold the invitation");
    tx.commit().await.unwrap();
    let accepted = tokio::time::timeout(Duration::from_secs(10), accept)
        .await
        .expect("the accept goes on")
        .unwrap();
    assert_eq!(code(accepted), ErrorCode::NotFound);
    assert_eq!(a.tenants.role_of(tid, guest.id).await.unwrap(), None);
}

/// Kimi review of MAIL-1, finding 5: a server of the previous release accepts an invitation (it
/// locks the invitation, then the limit lock) while this one demotes or removes the person who
/// made it. Postgres ends one of the two; the change here runs again and is stored.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_accept_of_the_previous_release_does_not_fail_a_removal(pool: sqlx::PgPool) {
    use std::time::Duration;
    let a = crate::identity::tests::postgres(pool.clone());
    for remove in [false, true] {
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let eve = t.member.id;
        a.tenants
            .update_member(&oc, eve, MemberRole::Admin, None)
            .await
            .unwrap();
        let guest = user(&a, "crossing").await;
        let (inv, _) = a
            .tenants
            .invite(&ctx(tid, eve), guest.email, MemberRole::Member, None)
            .await
            .unwrap();
        // The first lock of the old accept.
        let mut old = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *old)
            .await
            .unwrap();
        sqlx::query("select id from invitations where id = $1 for update")
            .bind(inv.id)
            .execute(&mut *old)
            .await
            .unwrap();
        let tenants = a.tenants.clone();
        let change = tokio::spawn(async move {
            if remove {
                tenants.remove_member(&oc, eve).await
            } else {
                let to = MemberRole::Member;
                tenants.update_member(&oc, eve, to, None).await.map(|_| ())
            }
        });
        // The change must wait in Postgres before the circle closes. On a busy machine it came there
        // after the old accept, and then Postgres ended the other one of the two.
        email_grants::waits_for_a_lock(&pool, 1).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!change.is_finished(), "the change waits for the invitation");
        // Its second lock closes the circle. The change waits longer, so its check for a deadlock
        // (after 1 s) comes first and it is the one that Postgres ends.
        hold::lock_for_count(&mut old, tid)
            .await
            .expect("the old accept goes on");
        old.commit().await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), change)
            .await
            .expect("the change goes on")
            .unwrap()
            .expect("the change runs again after the deadlock");
        let role = (!remove).then_some(MemberRole::Member);
        assert_eq!(a.tenants.role_of(tid, eve).await.unwrap(), role);
    }
}

/// Card PEOPLE, AUTHZ-3 / AUTH-4: an OAuth consent (both for a new agent and for an existing
/// agent) that races `removeMember` leaves no live agent and no usable authorization code.
async fn a_removed_member_gets_no_oauth_grant_during_removal(a: Area) {
    use crate::agents::oauth::{AuthorizationRequest, ClientRegistration, Consent, TokenRequest};
    use crate::identity::secret::pkce_challenge;

    const REDIRECT: &str = "http://127.0.0.1:41234/callback";
    const VERIFIER: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

    let t = team(&a).await;
    let (tid, oc, who) = (t.tenant.id, ctx(t.tenant.id, t.owner.id), t.member.id);
    let client = a
        .oauth
        .register_client(ClientRegistration {
            client_name: "RaceClient".into(),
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
        .unwrap();
    let existing = a
        .agents
        .register(
            &ctx(tid, who),
            NewAgent {
                name: "existing".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Edit,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap();
    let req_for = || AuthorizationRequest {
        client_id: client.client_id.clone(),
        redirect_uri: REDIRECT.into(),
        code_challenge: pkce_challenge(VERIFIER),
        state: Some("s".into()),
        resource: a.tokens.audience().to_string(),
        expires_at: crate::now() + time::Duration::minutes(10),
    };
    let req_existing = a.oauth.start_authorization(req_for()).await.unwrap();
    let req_new = a.oauth.start_authorization(req_for()).await.unwrap();

    let hold = a.tenants.hold_limits(tid).await.unwrap();
    let tenants = a.tenants.clone();
    let remove = tokio::spawn(async move { tenants.remove_member(&oc, who).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let oauth1 = a.oauth.clone();
    let consent_existing = tokio::spawn(async move {
        oauth1
            .consent(
                &Actor::user(who),
                Consent {
                    request: req_existing,
                    approve: true,
                    tenant_id: Some(tid),
                    agent_id: Some(existing.id),
                    new_agent: None,
                },
            )
            .await
    });
    let oauth2 = a.oauth.clone();
    let consent_new = tokio::spawn(async move {
        oauth2
            .consent(
                &Actor::user(who),
                Consent {
                    request: req_new,
                    approve: true,
                    tenant_id: Some(tid),
                    agent_id: None,
                    new_agent: Some(NewAgent {
                        name: "via-oauth".into(),
                        description: None,
                        scope: AgentScope {
                            subtree: None,
                            max_role: Role::Edit,
                            expires_at: None,
                            budget: Budget::default(),
                        },
                    }),
                },
            )
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(hold);
    remove.await.unwrap().unwrap();

    for redirect in [consent_existing.await.unwrap(), consent_new.await.unwrap()]
        .into_iter()
        .flatten()
    {
        let auth_code = url::Url::parse(&redirect)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let exchanged = a
            .oauth
            .token(TokenRequest::AuthorizationCode {
                code: auth_code,
                code_verifier: VERIFIER.into(),
                client_id: client.client_id.clone(),
                redirect_uri: REDIRECT.into(),
                resource: None,
            })
            .await;
        assert_eq!(
            exchanged.unwrap_err().error,
            "invalid_grant",
            "a code from a racing consent never exchanges after removal"
        );
    }
    assert_eq!(
        code(a.agents.authenticate(tid, existing.id).await),
        ErrorCode::AgentDisabled
    );
    // After the removal, consenting to the removed person's existing agent is always refused
    // and leaves no live OAuth grant row.
    let req_after = a.oauth.start_authorization(req_for()).await.unwrap();
    let after = a
        .oauth
        .consent(
            &Actor::user(who),
            Consent {
                request: req_after,
                approve: true,
                tenant_id: Some(tid),
                agent_id: Some(existing.id),
                new_agent: None,
            },
        )
        .await;
    assert_eq!(code(after), ErrorCode::NotFound);
    if let Some(pool) = &a.pool {
        let mut tx = system(pool).await;
        let live_grants: i64 = sqlx::query_scalar(
            "select count(*) from agent_oauth_grants where tenant_id = $1 \
             and agent_id = $2 and ended_at is null",
        )
        .bind(tid)
        .bind(existing.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(live_grants, 0, "no live OAuth grant after removal");
    }
}

crate::conformance!(
    a_paused_agent_of_a_removed_person_stays_off,
    a_removed_person_keeps_no_role_in_the_graph,
    two_owners_who_leave_at_once_leave_one,
    a_removed_person_gets_no_live_agent,
    a_removed_member_gets_no_oauth_grant_during_removal,
    a_removed_or_demoted_admin_leaves_no_open_invitation,
    an_open_invitation_does_not_bring_a_removed_person_back,
    a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones,
    a_role_change_downwards_and_an_accept_at_once_keep_the_lower_role,
    every_way_to_a_lower_role_refuses_an_older_invitation,
    new_members_wait_for_the_limit_lock,
    accepts_and_a_smaller_plan_never_end_over_the_limit,
    a_plan_change_carries_its_audit_entry,
    owners_of_shows_owners_with_verified_emails_only,
    previewing_an_invitation_shows_what_it_is_for,
    principal_names_follow_the_tenant,
    a_team_tenant_has_its_owner_and_root,
    members_and_roles_follow_the_rules,
    removing_a_member_cleans_up,
    invitations_bind_by_token,
    guests_follow_the_policy,
    usage_and_limits,
    member_since_dates_the_membership,
    content_roles_keep_the_invariant,
    accepting_an_invitation_sets_the_content_role,
);

/// Email grants that bind (decision 0003-2) and invitation mails through the outbox (decision
/// 0003-3), on the Postgres stores. The in-memory flow runs through the API tests
/// (`ruum-api`, `routes::auth::tests`).
mod email_grants {
    use super::*;
    use crate::identity::tests::{login, postgres};

    async fn system(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// An email grant on the team root, as `addGrant` stores it for an outsider.
    async fn email_grant(pool: &sqlx::PgPool, t: &Team, email: &str, role: &str) -> Uuid {
        let id = Uuid::now_v7();
        let mut tx = system(pool).await;
        sqlx::query(
            "insert into grants (id, tenant_id, node_id, grantee_kind, grantee_email, role, \
             created_kind, created_by) values ($1, $2, $3, 'email', $4, $5::grant_role, 'user', $6)",
        )
        .bind(id)
        .bind(t.tenant.id)
        .bind(t.tenant.root_node_id)
        .bind(email)
        .bind(role)
        .bind(t.owner.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn grantee_kind(pool: &sqlx::PgPool, grant: Uuid) -> Option<String> {
        let mut tx = system(pool).await;
        sqlx::query_scalar("select grantee_kind::text from grants where id = $1")
            .bind(grant)
            .fetch_optional(&mut *tx)
            .await
            .unwrap()
    }

    /// Card A-34: a way to sign in that a person adds brings its address, but not the rights that
    /// wait for that address; the address of the account stays too.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_added_identity_binds_no_rights_of_its_address(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let who = user(&a, "adds").await;
        let (session, _) = a.identity.create_session(who.id, None).await.unwrap();
        let added = login("added@example.test");
        let grant = email_grant(&pool, &t, "added@example.test", "view").await;
        a.identity
            .link_identity(who.id, session.id, &added, &Default::default())
            .await
            .unwrap();
        // Neither the link, nor a check of the session, nor a sign-in with the new identity.
        let bound = a.identity.bind_email_grants(who.id, session.id, true).await;
        assert_eq!(bound.unwrap(), 0);
        let again = a.identity.upsert_from_login(&added).await.unwrap();
        assert_eq!((again.id, &again.email), (who.id, &who.email));
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        assert_eq!(a.tenants.role_of(t.tenant.id, who.id).await.unwrap(), None);
    }

    /// A web session binds the email grants of the user's verified email and makes the user a
    /// guest (`member.added` with `via: email_grant`); the check runs at most once a minute
    /// unless forced; another user's session binds nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_web_session_binds_email_grants_and_makes_a_guest(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let stranger = user(&a, "stranger").await;
        let grant = email_grant(&pool, &t, &stranger.email.to_uppercase(), "view").await;
        let (session, _) = a.identity.create_session(stranger.id, None).await.unwrap();
        // Another user's session, or no session of this user, binds nothing.
        let (other, _) = a.identity.create_session(t.member.id, None).await.unwrap();
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, other.id, true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, session.id, false)
                .await
                .unwrap(),
            1
        );
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("user"));
        assert_eq!(
            a.tenants.role_of(t.tenant.id, stranger.id).await.unwrap(),
            Some(MemberRole::Guest)
        );
        let mut tx = system(&pool).await;
        let data: serde_json::Value = sqlx::query_scalar(
            "select data from audit where tenant_id = $1 and action = 'member.added' \
             and target_id = $2",
        )
        .bind(t.tenant.id)
        .bind(stranger.id.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        drop(tx);
        assert_eq!(data["via"], "email_grant");
        assert_eq!(data["role"], "guest");
        assert_eq!(data["grant_ids"][0], grant.to_string());
        assert_eq!(data["granted_by"][0]["id"], t.owner.id.to_string());

        // Within the minute a new grant waits, unless the check is forced.
        let second = email_grant(&pool, &t, &stranger.email, "edit").await;
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, session.id, false)
                .await
                .unwrap(),
            0
        );
        assert_eq!(grantee_kind(&pool, second).await.as_deref(), Some("email"));
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, session.id, true)
                .await
                .unwrap(),
            1
        );
        // The user already had a grant on the node: it is raised to edit, the email grant goes.
        assert_eq!(grantee_kind(&pool, second).await, None);
        // An ended session binds nothing.
        a.identity
            .end_session(stranger.id, session.id)
            .await
            .unwrap();
        email_grant(&pool, &t, &stranger.email, "manage").await;
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, session.id, true)
                .await
                .unwrap(),
            0
        );
    }

    /// An unverified email never binds; a tenant that does not allow guests keeps its email
    /// grants and makes no guest (rule (c)).
    #[sqlx::test(migrations = "../../migrations")]
    async fn unverified_emails_and_closed_tenants_bind_nothing(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let mut l = login(&format!(
            "unverified-{}@example.test",
            Uuid::now_v7().simple()
        ));
        l.email_verified = false;
        let unverified = a.identity.upsert_from_login(&l).await.unwrap();
        assert!(!unverified.email_verified);
        let grant = email_grant(&pool, &t, &unverified.email, "view").await;
        let (session, _) = a
            .identity
            .create_session(unverified.id, None)
            .await
            .unwrap();
        assert_eq!(
            a.identity
                .bind_email_grants(unverified.id, session.id, true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));

        let stranger = user(&a, "closed").await;
        let grant = email_grant(&pool, &t, &stranger.email, "view").await;
        a.tenants
            .update(
                &ctx(t.tenant.id, t.owner.id),
                None,
                Some(TenantPolicyChange {
                    allow_guests: Some(false),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
        let (session, _) = a.identity.create_session(stranger.id, None).await.unwrap();
        assert_eq!(
            a.identity
                .bind_email_grants(stranger.id, session.id, true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        assert_eq!(
            a.tenants.role_of(t.tenant.id, stranger.id).await.unwrap(),
            None
        );
    }

    /// Kimi's TREE1-RC-3: a grant on a node in the trash does not bind, so no tuple comes to a
    /// node that a purge works on. It binds when the node is back.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_email_grant_in_the_trash_does_not_bind(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let stranger = user(&a, "stranger").await;
        let grant = email_grant(&pool, &t, &stranger.email, "view").await;
        let node = Uuid::now_v7();
        let mut tx = system(&pool).await;
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, trashed_at, \
             trash_root, created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, $3, 'old', 'folder', $4, now(), $1, 'user', $4, 'user', $4)",
        )
        .bind(node)
        .bind(t.tenant.id)
        .bind(t.tenant.root_node_id)
        .bind(t.owner.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("update grants set node_id = $2 where id = $1")
            .bind(grant)
            .bind(node)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (session, _) = a.identity.create_session(stranger.id, None).await.unwrap();
        let bind = || a.identity.bind_email_grants(stranger.id, session.id, true);
        assert_eq!(bind().await.unwrap(), 0);
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        let mut tx = system(&pool).await;
        sqlx::query("update nodes set trashed_at = null, trash_root = null where id = $1")
            .bind(node)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(bind().await.unwrap(), 1);
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("user"));
    }

    /// The outbox row of an invitation holds no token; a revoke before the send means no mail
    /// and no new token (reviewer 1 #3 (b)).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_revoked_invitation_sends_no_mail_and_mints_no_token(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let oc = ctx(t.tenant.id, t.owner.id);
        a.deliver().await;
        let before = a.mailer.sent().len();
        let (inv, token) = a
            .tenants
            .invite(&oc, "late@example.test".into(), MemberRole::Member, None)
            .await
            .unwrap();
        let mut tx = system(&pool).await;
        let payload: serde_json::Value =
            sqlx::query_scalar("select payload from mail_outbox where invitation_id = $1")
                .bind(inv.id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        drop(tx);
        assert!(!payload.to_string().contains(INVITATION_PREFIX));
        assert!(!payload.to_string().contains(&token));
        a.tenants.revoke_invitation(&oc, inv.id).await.unwrap();
        let round = a.deliver().await;
        assert_eq!(round.dropped, 1);
        assert_eq!(round.sent, 0);
        assert_eq!(a.mailer.sent().len(), before);
        let mut tx = system(&pool).await;
        let tokens: i64 =
            sqlx::query_scalar("select count(*) from invitation_tokens where invitation_id = $1")
                .bind(inv.id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(tokens, 1, "only the token of the invitation itself");
    }

    /// The tokens of invitations that ended more than 7 days ago are deleted; the invitation
    /// row keeps its state, and the tokens of a pending invitation stay.
    #[sqlx::test(migrations = "../../migrations")]
    async fn tokens_of_ended_invitations_are_cleaned(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let oc = ctx(t.tenant.id, t.owner.id);
        let (pending, _) = a
            .tenants
            .invite(&oc, "pending@example.test".into(), MemberRole::Member, None)
            .await
            .unwrap();
        let mut tx = system(&pool).await;
        sqlx::query(
            "update invitations set accepted_at = accepted_at - interval '8 days' \
             where tenant_id = $1 and accepted_at is not null",
        )
        .bind(t.tenant.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let cleaned = crate::mailing::outbox::clean(&pool).await.unwrap();
        assert_eq!(cleaned.invitation_tokens, 2, "the member's and the guest's");
        let mut tx = system(&pool).await;
        let left: Vec<Uuid> = sqlx::query_scalar("select invitation_id from invitation_tokens")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(left, vec![pending.id.0]);
        let accepted: i64 = sqlx::query_scalar(
            "select count(*) from invitations where tenant_id = $1 and accepted_at is not null",
        )
        .bind(t.tenant.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(accepted, 2);
    }

    /// Backlog S-44 (Postgres): an app role given to an email address binds at the person's
    /// first verified sign-in (with no other share), at a web-session bind check, and at
    /// `acceptInvitation`; never for an unverified email, never while `allow_guests` is off,
    /// and never while the app node is in the trash.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_email_app_role_grant_binds_at_sign_in_and_respects_policy(
        pool: sqlx::PgPool,
    ) {
        use crate::apps::roles::{
            NewRoleGrant, RoleStore as _, active_role_tuple, active_tuple, postgres::PgRoleStore,
        };
        use crate::authz::{Authz as _, ObjectRef, RelationshipUpdate, SubjectRef};
        use crate::sharing::Grantee;

        let a = postgres(pool.clone());
        let t = team(&a).await;
        let app =
            crate::apps::roles::conformance::tests::pg_app(&pool, t.tenant.id, t.owner.id).await;
        let roles = PgRoleStore::new(pool.clone());
        let authz = crate::authz::memory::MemoryAuthz::default();
        authz
            .write(vec![
                RelationshipUpdate::Touch(active_tuple(app, "approver")),
                RelationshipUpdate::Touch(active_role_tuple(app, "approver")),
            ])
            .await
            .unwrap();
        let oc = ctx(t.tenant.id, t.owner.id);

        let add_email_role = |email: &str| {
            let roles = &roles;
            let authz = &authz;
            let oc = &oc;
            let email = email.to_string();
            async move {
                roles
                    .add(
                        oc,
                        authz,
                        NewRoleGrant {
                            id: Uuid::now_v7(),
                            app_id: app,
                            role: "approver".into(),
                            grantee: Grantee::Email { email },
                        },
                    )
                    .await
                    .unwrap()
                    .value
                    .id
            }
        };

        // 1. Unverified first sign-in binds nothing.
        let unv_email = format!("unv-role-{}@example.test", Uuid::now_v7().simple());
        let unv_grant = add_email_role(&unv_email).await;
        let mut unv_login = login(&unv_email);
        unv_login.email_verified = false;
        let unv = a.identity.upsert_from_login(&unv_login).await.unwrap();
        assert_eq!(a.tenants.role_of(t.tenant.id, unv.id).await.unwrap(), None);
        assert!(matches!(
            roles
                .get(t.tenant.id, app, unv_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::Email { .. }
        ));

        // 2. Verified first sign-in binds with no node share at all.
        let first_email = format!("first-role-{}@example.test", Uuid::now_v7().simple());
        let first_grant = add_email_role(&first_email.to_uppercase()).await;
        let first = a
            .identity
            .upsert_from_login(&login(&first_email))
            .await
            .unwrap();
        crate::authz::outbox::apply_pending(&pool, &authz, 1000)
            .await
            .unwrap();
        assert_eq!(
            a.tenants.role_of(t.tenant.id, first.id).await.unwrap(),
            Some(MemberRole::Guest)
        );
        assert_eq!(
            roles
                .get(t.tenant.id, app, first_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::User { id: first.id }
        );
        assert!(
            authz
                .check(
                    &SubjectRef::user(first.id),
                    "use",
                    &ObjectRef::node(app),
                    None
                )
                .await
                .unwrap(),
            "the bound app role gives use on the app"
        );
        let mut tx = system(&pool).await;
        let added_data: serde_json::Value = sqlx::query_scalar(
            "select data from audit where tenant_id = $1 and action = 'member.added' \
             and target_id = $2",
        )
        .bind(t.tenant.id)
        .bind(first.id.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let bound_data: serde_json::Value = sqlx::query_scalar(
            "select data from audit where tenant_id = $1 and action = 'email_grants.bound' \
             and target_id = $2",
        )
        .bind(t.tenant.id)
        .bind(first.id.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        drop(tx);
        assert_eq!(added_data["via"], "email_grant");
        assert_eq!(added_data["app_role_grant_ids"][0], first_grant.to_string());
        assert_eq!(bound_data["app_role_grants_bound"], 1);

        // 3. Existing verified user binds via `bind_email_grants` with only an app role grant.
        let existing = user(&a, "session-role").await;
        let (session, _) = a.identity.create_session(existing.id, None).await.unwrap();
        let sess_grant = add_email_role(&existing.email).await;
        assert_eq!(
            a.identity
                .bind_email_grants(existing.id, session.id, true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            roles
                .get(t.tenant.id, app, sess_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::User { id: existing.id }
        );
        assert_eq!(
            a.tenants.role_of(t.tenant.id, existing.id).await.unwrap(),
            Some(MemberRole::Guest)
        );

        // 4. Trashed app node does not bind until restored.
        let trashed_user = user(&a, "trashed-role").await;
        let (trashed_sess, _) = a
            .identity
            .create_session(trashed_user.id, None)
            .await
            .unwrap();
        let trashed_grant = add_email_role(&trashed_user.email).await;
        let mut tx = system(&pool).await;
        sqlx::query("update nodes set trashed_at = now(), trash_root = $1 where id = $1")
            .bind(app)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            a.identity
                .bind_email_grants(trashed_user.id, trashed_sess.id, true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            a.tenants
                .role_of(t.tenant.id, trashed_user.id)
                .await
                .unwrap(),
            None
        );
        let mut tx = system(&pool).await;
        sqlx::query("update nodes set trashed_at = null, trash_root = null where id = $1")
            .bind(app)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            a.identity
                .bind_email_grants(trashed_user.id, trashed_sess.id, true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            roles
                .get(t.tenant.id, app, trashed_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::User {
                id: trashed_user.id
            }
        );

        // 5. `accept_invitation` binds pending email app role grants for the invited address.
        let inv_user = user(&a, "inv-role").await;
        let inv_grant = add_email_role(&inv_user.email).await;
        let (_, inv_token) = a
            .tenants
            .invite(&oc, inv_user.email.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        a.tenants
            .accept_invitation(&Actor::user(inv_user.id), &inv_token)
            .await
            .unwrap();
        assert_eq!(
            roles
                .get(t.tenant.id, app, inv_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::User { id: inv_user.id }
        );

        // 6. Closed tenant (`allow_guests: false`) binds nothing and makes no guest.
        let closed_email = format!("closed-role-{}@example.test", Uuid::now_v7().simple());
        let closed_grant = add_email_role(&closed_email).await;
        a.tenants
            .update(
                &oc,
                None,
                Some(TenantPolicyChange {
                    allow_guests: Some(false),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
        let closed = a
            .identity
            .upsert_from_login(&login(&closed_email))
            .await
            .unwrap();
        assert_eq!(
            a.tenants.role_of(t.tenant.id, closed.id).await.unwrap(),
            None
        );
        assert!(matches!(
            roles
                .get(t.tenant.id, app, closed_grant)
                .await
                .unwrap()
                .unwrap()
                .grantee,
            Grantee::Email { .. }
        ));
    }

    /// An email app role grant, as `addAppRoleGrant` stores it for an outsider.
    async fn email_role(pool: &sqlx::PgPool, t: &Team, app: crate::ids::NodeId, to: &str) -> Uuid {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        let grant = NewRoleGrant {
            id: Uuid::now_v7(),
            app_id: app,
            role: "approver".into(),
            grantee: crate::sharing::Grantee::Email { email: to.into() },
        };
        let authz = crate::authz::memory::MemoryAuthz::default();
        let c = ctx(t.tenant.id, t.owner.id);
        let done = PgRoleStore::new(pool.clone()).add(&c, &authz, grant).await;
        done.unwrap().value.id
    }

    async fn role_grantee_kind(pool: &sqlx::PgPool, grant: Uuid) -> Option<String> {
        let mut tx = system(pool).await;
        sqlx::query_scalar("select grantee_kind from app_role_grants where id = $1")
            .bind(grant)
            .fetch_optional(&mut *tx)
            .await
            .unwrap()
    }

    async fn in_trash(pool: &sqlx::PgPool, node: crate::ids::NodeId, trashed: bool) {
        let mut tx = system(pool).await;
        sqlx::query(
            "update nodes set trashed_at = case when $2 then now() end, \
             trash_root = case when $2 then id end where id = $1",
        )
        .bind(node)
        .bind(trashed)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The `member.removed` audit data of `who`, the newest.
    async fn removal_entry(pool: &sqlx::PgPool, t: &Team, who: UserId) -> serde_json::Value {
        let mut tx = system(pool).await;
        sqlx::query_scalar(
            "select data from audit where tenant_id = $1 and action = 'member.removed' \
             and target_id = $2 order by at desc limit 1",
        )
        .bind(t.tenant.id)
        .bind(who.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    }

    /// Card PEOPLE, rule 1: what waits for the verified address of a removed person ends with
    /// the removal, also on an app in the trash. A restore does not let the person in again; a
    /// grant made after the removal does. What waits for another address stays.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removal_ends_what_waits_for_the_address(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let tid = t.tenant.id;
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let gone = &t.member;
        let node_grant = email_grant(&pool, &t, &gone.email.to_ascii_uppercase(), "view").await;
        let role_grant = email_role(&pool, &t, app, &gone.email).await;
        let other = email_grant(&pool, &t, "somebody-else@example.test", "view").await;
        let other_role = email_role(&pool, &t, app, "somebody-else@example.test").await;
        in_trash(&pool, app, true).await;

        a.tenants
            .remove_member(&ctx(tid, t.owner.id), gone.id)
            .await
            .unwrap();
        assert_eq!(grantee_kind(&pool, node_grant).await, None);
        assert_eq!(role_grantee_kind(&pool, role_grant).await, None);
        assert_eq!(grantee_kind(&pool, other).await.as_deref(), Some("email"));
        assert_eq!(
            role_grantee_kind(&pool, other_role).await.as_deref(),
            Some("email")
        );
        let entry = removal_entry(&pool, &t, gone.id).await;
        assert_eq!(entry["waiting_grants_ended"], 1);
        assert_eq!(entry["waiting_app_role_grants_ended"], 1);
        assert_eq!(entry["grants_removed"], 0);
        assert_eq!(entry["app_role_grants_removed"], 0);
        let mut tx = system(&pool).await;
        let journal: Vec<(String, serde_json::Value)> = sqlx::query_as(
            "select type, data from journal where tenant_id = $1 \
             and type in ('grant.removed', 'app.role_revoked') order by seq desc limit 2",
        )
        .bind(tid)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        drop(tx);
        assert_eq!(journal.len(), 2);
        // The entries name the grants that ended, and never the address (card ERASE-1).
        for (event, data) in &journal {
            let (key, id) = match event.as_str() {
                "grant.removed" => ("grant_id", node_grant),
                _ => ("role_grant_id", role_grant),
            };
            assert_eq!(data[key], id.to_string(), "{event}");
            assert_eq!(data["grantee"]["type"], "email");
            assert_eq!(data["grantee"].get("email"), None, "{event}");
        }

        in_trash(&pool, app, false).await;
        let (session, _) = a.identity.create_session(gone.id, None).await.unwrap();
        let bind = || a.identity.bind_email_grants(gone.id, session.id, true);
        assert_eq!(bind().await.unwrap(), 0);
        assert_eq!(a.tenants.role_of(tid, gone.id).await.unwrap(), None);
        email_role(&pool, &t, app, &gone.email).await;
        assert_eq!(bind().await.unwrap(), 1, "a new grant counts");
        assert_eq!(
            a.tenants.role_of(tid, gone.id).await.unwrap(),
            Some(MemberRole::Guest)
        );
    }

    /// The other side of rule 1: an address that nobody verified for the removed account belongs
    /// to somebody else, and what waits for that person stays.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removal_leaves_what_waits_for_an_unverified_address(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let oc = ctx(t.tenant.id, t.owner.id);
        let address = format!("victim-{}@example.test", Uuid::now_v7().simple());
        let mut claim = login(&address);
        claim.email_verified = false;
        let claimer = a.identity.upsert_from_login(&claim).await.unwrap();
        let (_, token) = a
            .tenants
            .invite(&oc, "claimer@example.test".into(), MemberRole::Member, None)
            .await
            .unwrap();
        a.tenants
            .accept_invitation(&Actor::user(claimer.id), &token)
            .await
            .unwrap();
        let grant = email_grant(&pool, &t, &address, "view").await;
        a.tenants.remove_member(&oc, claimer.id).await.unwrap();
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        let entry = removal_entry(&pool, &t, claimer.id).await;
        assert_eq!(entry["waiting_grants_ended"], 0);
    }

    /// Card PEOPLE, rule 5: one normal form (the case of A to Z, no Unicode look-alikes), and
    /// only an address that the provider of the person calls verified now.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_only_the_same_verified_address_binds(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let tid = t.tenant.id;
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let kate = format!("kate-{}@example.test", Uuid::now_v7().simple());
        let kates = email_grant(&pool, &t, &kate, "view").await;
        let kates_role = email_role(&pool, &t, app, &kate).await;
        let waits = |grant: Uuid, role: Uuid| {
            let pool = pool.clone();
            async move {
                assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
                assert_eq!(
                    role_grantee_kind(&pool, role).await.as_deref(),
                    Some("email")
                );
            }
        };

        // The Kelvin sign: `lower` makes a `k` of it.
        let folds: bool = sqlx::query_scalar("select lower(U&'\\212A') = 'k'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(folds, "the database folds it, so the rule is needed");
        let alike = login(&kate.replacen('k', "\u{212a}", 1));
        let alike = a.identity.upsert_from_login(&alike).await.unwrap();
        let (session, _) = a.identity.create_session(alike.id, None).await.unwrap();
        let bound = a
            .identity
            .bind_email_grants(alike.id, session.id, true)
            .await;
        assert_eq!(bound.unwrap(), 0);
        assert_eq!(a.tenants.role_of(tid, alike.id).await.unwrap(), None);
        waits(kates, kates_role).await;

        // A blank before or after it (Kimi's PEOPLE-R3-2): not a verified address.
        for odd in [format!(" {kate}"), format!("{kate}\u{a0}")] {
            let odd = a.identity.upsert_from_login(&login(&odd)).await.unwrap();
            assert!(!odd.email_verified);
            assert_eq!(a.tenants.role_of(tid, odd.id).await.unwrap(), None);
        }
        waits(kates, kates_role).await;

        // A person whose address at the provider changed to hers: her rights stay hers, and
        // what waits for the address that the person had before binds to them no more.
        let mary = format!("mary-{}@example.test", Uuid::now_v7().simple());
        let grant = email_grant(&pool, &t, &mary, "view").await;
        let role = email_role(&pool, &t, app, &mary).await;
        let before = format!("mover-{}@example.test", Uuid::now_v7().simple());
        let mut moves = login(&before);
        let mover = a.identity.upsert_from_login(&moves).await.unwrap();
        moves.email = Some(mary.clone());
        assert_eq!(
            a.identity.upsert_from_login(&moves).await.unwrap().id,
            mover.id
        );
        let old = email_grant(&pool, &t, &before, "view").await;
        let (session, _) = a.identity.create_session(mover.id, None).await.unwrap();
        let bound = a
            .identity
            .bind_email_grants(mover.id, session.id, true)
            .await;
        assert_eq!(bound.unwrap(), 0);
        assert_eq!(a.tenants.role_of(tid, mover.id).await.unwrap(), None);
        assert_eq!(grantee_kind(&pool, old).await.as_deref(), Some("email"));
        waits(grant, role).await;

        // She herself, in upper case.
        let herself = login(&mary.to_ascii_uppercase());
        let herself = a.identity.upsert_from_login(&herself).await.unwrap();
        assert_eq!(
            a.tenants.role_of(tid, herself.id).await.unwrap(),
            Some(MemberRole::Guest)
        );
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("user"));
        assert_eq!(
            role_grantee_kind(&pool, role).await.as_deref(),
            Some("user")
        );
    }

    /// The last lock of a transaction that holds a row which `other` waits for: the journal
    /// counter. `other` must not have it yet (`tenants::hold`, "The lock order of people and
    /// rights"); then the transaction ends and `other` goes on.
    async fn takes_the_counter<T>(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        t: TenantId,
        other: &tokio::task::JoinHandle<T>,
        what: &str,
    ) {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(!other.is_finished(), "{what}: the other one waits");
        sqlx::query("set local lock_timeout = '500ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("select 1 from journal_counters where tenant_id = $1 for update")
            .bind(t)
            .execute(&mut *tx)
            .await
            .unwrap_or_else(|e| panic!("{what}: the other one has the journal counter: {e}"));
        tx.commit().await.unwrap();
    }

    /// Card PEOPLE, rule 3: a bind locks the nodes and the rows of both kinds before its first
    /// journal entry, so a trash of the app and a change of a grant go on.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_bind_takes_the_journal_counter_last(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let tid = t.tenant.id;
        for held in ["nodes", "app_role_grants", "grants"] {
            let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
            let person = user(&a, "binds").await;
            email_grant(&pool, &t, &person.email, "view").await;
            // Two app roles: the second one must not wait for the entries of the first.
            let role = email_role(&pool, &t, app, &person.email).await;
            let row = match held {
                "nodes" => app.0,
                "app_role_grants" => role,
                // The person's own grant on the node of the email grant.
                _ => {
                    let mut tx = system(&pool).await;
                    let id: Uuid = sqlx::query_scalar(
                        "insert into grants (id, tenant_id, node_id, grantee_kind, \
                         grantee_user_id, role, created_kind, created_by) \
                         values ($1, $2, $3, 'user', $4, 'view', 'user', $4) returning id",
                    )
                    .bind(Uuid::now_v7())
                    .bind(tid)
                    .bind(t.tenant.root_node_id)
                    .bind(person.id)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                    id
                }
            };
            let (session, _) = a.identity.create_session(person.id, None).await.unwrap();
            let mut tx = system(&pool).await;
            sqlx::query(crate::sql!("select 1 from {held} where id = $1 for update"))
                .bind(row)
                .execute(&mut *tx)
                .await
                .unwrap();
            let identity = a.identity.clone();
            let bind = tokio::spawn(async move {
                identity
                    .bind_email_grants(person.id, session.id, true)
                    .await
            });
            takes_the_counter(tx, tid, &bind, held).await;
            assert_eq!(bind.await.unwrap().unwrap(), 2, "{held}");
        }
    }

    /// Card PEOPLE, rule 3: a removal ends every row before its first journal entry, so a change
    /// of an app role grant, of a grant or of an agent goes on.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removal_takes_the_journal_counter_last(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        for held in ["app_role_grants", "grants", "agents"] {
            let person = user(&a, "leaves").await;
            let grant = email_grant(&pool, &t, &person.email, "view").await;
            let role = email_role(&pool, &t, app, &person.email).await;
            let (session, _) = a.identity.create_session(person.id, None).await.unwrap();
            let bound = a
                .identity
                .bind_email_grants(person.id, session.id, true)
                .await;
            assert_eq!(bound.unwrap(), 2);
            let agent = NewAgent {
                name: "theirs".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::View,
                    expires_at: None,
                    budget: Budget::default(),
                },
            };
            let agent = a
                .agents
                .register(&ctx(tid, person.id), agent)
                .await
                .unwrap();
            let row = match held {
                "app_role_grants" => role,
                "grants" => grant,
                _ => agent.id.0,
            };
            let mut tx = system(&pool).await;
            sqlx::query(crate::sql!("select 1 from {held} where id = $1 for update"))
                .bind(row)
                .execute(&mut *tx)
                .await
                .unwrap();
            let (tenants, oc) = (a.tenants.clone(), oc.clone());
            let remove = tokio::spawn(async move { tenants.remove_member(&oc, person.id).await });
            takes_the_counter(tx, tid, &remove, held).await;
            remove.await.unwrap().unwrap();
            assert_eq!(a.tenants.role_of(tid, person.id).await.unwrap(), None);
            assert_eq!(grantee_kind(&pool, grant).await, None);
            assert_eq!(role_grantee_kind(&pool, role).await, None);
        }
    }

    /// Card PEOPLE, rule 3: everything that locks nodes, memberships, the tenant and grants, at
    /// the same time on the same few rows, with the real stores: Postgres finds no deadlock.
    /// (The changes of members run again after one, so their results alone would not show it.)
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_people_and_rights_do_not_deadlock(pool: sqlx::PgPool) {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        use crate::nodes::{NewNode, NodeKind, NodeStore, OnConflict, RestoreRequest};
        use crate::sharing::{Grantee, NewGrant, SharingStore as _, postgres::PgSharingStore};
        use std::sync::Arc;

        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let authz = Arc::new(crate::authz::memory::MemoryAuthz::default());
        crate::authz::outbox::apply_pending(&pool, authz.as_ref(), 1000)
            .await
            .unwrap();
        let nodes: Arc<dyn NodeStore> = Arc::new(crate::nodes::postgres::PgNodeStore::new(
            pool.clone(),
            authz.clone(),
        ));
        let sharing = Arc::new(PgSharingStore::new(
            pool.clone(),
            authz.clone(),
            nodes.clone(),
        ));
        let roles = Arc::new(PgRoleStore::new(pool.clone()));
        for round in 0..8 {
            let person = user(&a, "busy").await;
            let folder = NewNode {
                parent_id: t.tenant.root_node_id,
                name: format!("shared {round}"),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            };
            let folder = nodes.create(&oc, folder).await.unwrap().value.id;
            let to = Grantee::Email {
                email: person.email.clone(),
            };
            let new = |grantee: Grantee| NewGrant {
                grantee,
                role: Role::View,
                notify: false,
                message: None,
            };
            sharing.share(&oc, folder, new(to.clone())).await.unwrap();
            email_role(&pool, &t, app, &person.email).await;
            let (_, token) = a
                .tenants
                .invite(&oc, person.email.clone(), MemberRole::Member, None)
                .await
                .unwrap();
            let (session, _) = a.identity.create_session(person.id, None).await.unwrap();

            let mut tasks = tokio::task::JoinSet::new();
            let who = person.id;
            for turn in 0..2u64 {
                let pause = move |n: u64| {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        (n * 7 + round * 3) % 20 + turn * 25,
                    ))
                };
                let identity = a.identity.clone();
                tasks.spawn(async move {
                    pause(1).await;
                    let _ = identity.bind_email_grants(who, session.id, true).await;
                });
                let (tenants, token) = (a.tenants.clone(), token.clone());
                tasks.spawn(async move {
                    pause(2).await;
                    let _ = tenants.accept_invitation(&Actor::user(who), &token).await;
                });
                let (tenants, c) = (a.tenants.clone(), oc.clone());
                tasks.spawn(async move {
                    pause(3).await;
                    let _ = tenants.remove_member(&c, who).await;
                });
                let (sharing, c) = (sharing.clone(), oc.clone());
                let again = new(Grantee::User { id: who });
                tasks.spawn(async move {
                    pause(4).await;
                    let _ = sharing.share(&c, folder, again).await;
                    let page = crate::paging::PageRequest::default();
                    if let Ok(p) = sharing.list_grants(&c, folder, page).await {
                        for g in p.items {
                            let _ = sharing.update_grant(&c, folder, g.id, Role::Edit).await;
                        }
                    }
                });
                let (roles, authz2, c) = (roles.clone(), authz.clone(), oc.clone());
                tasks.spawn(async move {
                    pause(5).await;
                    let grant = NewRoleGrant {
                        id: Uuid::now_v7(),
                        app_id: app,
                        role: "approver".into(),
                        grantee: Grantee::User { id: who },
                    };
                    if let Ok(g) = roles.add_checked(&c, authz2.as_ref(), grant).await {
                        let _ = roles.remove(&c, authz2.as_ref(), app, g.value.id).await;
                    }
                });
                let (nodes, c) = (nodes.clone(), oc.clone());
                tasks.spawn(async move {
                    pause(6).await;
                    let _ = nodes.trash(&c, app, None).await;
                    let _ = nodes.restore(&c, app, RestoreRequest::default()).await;
                    let _ = nodes.trash(&c, folder, None).await;
                    if turn == 1 {
                        let _ = nodes.purge(&c, folder).await;
                    } else {
                        let _ = nodes.restore(&c, folder, RestoreRequest::default()).await;
                    }
                });
            }
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                while let Some(r) = tasks.join_next().await {
                    r.unwrap();
                }
            })
            .await
            .expect("everything ends");
            // Whatever the order was: a last removal leaves nothing.
            let _ = a.tenants.remove_member(&oc, who).await;
            let mut tx = system(&pool).await;
            let left: i64 = sqlx::query_scalar(
                "select (select count(*) from grants where grantee_user_id = $1 \
                 or lower(grantee_email) = lower($2)) \
                 + (select count(*) from app_role_grants where grantee_id = $1 \
                 or lower(grantee_email) = lower($2))",
            )
            .bind(who)
            .bind(&person.email)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(left, 0, "round {round}");
        }
        // The counters of the other connections come at most a second after their work.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let deadlocks: i64 = sqlx::query_scalar(
            "select deadlocks from pg_stat_database where datname = current_database()",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(deadlocks, 0);
    }

    /// The stores of `pool` with a graph of their own that knows `app` under the root.
    async fn stores(
        pool: &sqlx::PgPool,
        t: &Team,
        app: crate::ids::NodeId,
    ) -> (
        std::sync::Arc<crate::authz::memory::MemoryAuthz>,
        std::sync::Arc<crate::sharing::postgres::PgSharingStore>,
    ) {
        use crate::authz::{Authz as _, RelationshipUpdate};
        let authz = std::sync::Arc::new(crate::authz::memory::MemoryAuthz::default());
        crate::authz::outbox::apply_pending(pool, authz.as_ref(), 1000)
            .await
            .unwrap();
        authz
            .write(vec![RelationshipUpdate::Touch(
                crate::authz::tuples::node_parent(app, t.tenant.root_node_id),
            )])
            .await
            .unwrap();
        let nodes = std::sync::Arc::new(crate::nodes::postgres::PgNodeStore::new(
            pool.clone(),
            authz.clone(),
        ));
        let sharing =
            crate::sharing::postgres::PgSharingStore::new(pool.clone(), authz.clone(), nodes);
        (authz, std::sync::Arc::new(sharing))
    }

    /// Returns when `n` sessions of the test's database wait for a lock. A fixed sleep is no proof
    /// of the order: on a busy server the first request may not have its locks yet.
    pub(super) async fn waits_for_a_lock(pool: &sqlx::PgPool, n: i64) {
        for _ in 0..600 {
            let waiting: i64 = sqlx::query_scalar(
                "select count(*) from pg_stat_activity \
                 where datname = current_database() and wait_event_type = 'Lock'",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting >= n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("fewer than {n} sessions wait for a lock");
    }

    fn view_for(grantee: crate::sharing::Grantee) -> crate::sharing::NewGrant {
        crate::sharing::NewGrant {
            grantee,
            role: Role::View,
            notify: false,
            message: None,
        }
    }

    /// Kimi's PEOPLE-1 and PEOPLE-4: what a request makes while the person is removed. The
    /// journal counter (for the password: the audit table) stops each request after its insert
    /// and before its commit; the removal waits for it and ends the row.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_nothing_made_during_a_removal_survives_it(pool: sqlx::PgPool) {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        use crate::sharing::{Grantee, NewShareLink, ShareLinkRole, SharingStore as _};
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        // A guest who may share the app: their grants to an address stay email grants.
        let gc = ctx(tid, t.guest.id);
        let (authz, sharing) = stores(&pool, &t, app).await;
        let manage = |id: UserId| {
            let mut grant = view_for(Grantee::User { id });
            grant.role = Role::Manage;
            grant
        };
        sharing.share(&oc, app, manage(t.guest.id)).await.unwrap();
        for what in ["grant", "role", "link", "link by role", "password"] {
            let person = user(&a, "leaves").await;
            let (_, token) = a
                .tenants
                .invite(&oc, person.email.clone(), MemberRole::Admin, None)
                .await
                .unwrap();
            a.tenants
                .accept_invitation(&Actor::user(person.id), &token)
                .await
                .unwrap();
            if what == "link by role" {
                // The right comes from the person's role alone: no grant of theirs is there for
                // the removal to wait for, only the membership.
                use crate::authz::{Authz as _, RelationshipUpdate, SubjectRef, tuples};
                let right = tuples::grant(app, Role::Manage, SubjectRef::user(person.id));
                let right = vec![RelationshipUpdate::Touch(right)];
                authz.write(right).await.unwrap();
            } else {
                sharing.share(&oc, app, manage(person.id)).await.unwrap();
            }
            let (authz, sharing) = (authz.clone(), sharing.clone());
            let mut held = system(&pool).await;
            let hold = match what {
                "password" => "lock table audit in share row exclusive mode",
                _ => "select 1 from journal_counters for update",
            };
            sqlx::query(hold).execute(&mut *held).await.unwrap();

            let (pc, gc, pool2) = (ctx(tid, person.id), gc.clone(), pool.clone());
            let (identity, email) = (a.identity.clone(), person.email.clone());
            let request = tokio::spawn(async move {
                match what {
                    "grant" => {
                        let to = view_for(Grantee::Email { email });
                        sharing.share(&gc, app, to).await.map(|_| ())
                    }
                    "role" => {
                        let grant = NewRoleGrant {
                            id: Uuid::now_v7(),
                            app_id: app,
                            role: "approver".into(),
                            grantee: Grantee::Email { email },
                        };
                        let roles = PgRoleStore::new(pool2);
                        let done = roles.add_checked(&gc, authz.as_ref(), grant).await;
                        done.map(|_| ())
                    }
                    "link" | "link by role" => {
                        let link = NewShareLink {
                            role: ShareLinkRole::View,
                            expires_at: None,
                            password: None,
                        };
                        let done = sharing.create_share_link(&pc, app, link).await;
                        done.map(|_| ())
                    }
                    _ => {
                        let done = identity.create_app_password(&pc, "dav".into(), None);
                        done.await.map(|_| ())
                    }
                }
            });
            waits_for_a_lock(&pool, 1).await;
            assert!(!request.is_finished(), "{what}: stopped before its commit");
            let (tenants, oc) = (a.tenants.clone(), oc.clone());
            let remove = tokio::spawn(async move { tenants.remove_member(&oc, person.id).await });
            waits_for_a_lock(&pool, 2).await;
            assert!(!remove.is_finished(), "{what}: the removal waits");
            held.commit().await.unwrap();
            request.await.unwrap().unwrap();
            remove.await.unwrap().unwrap();

            let mut tx = system(&pool).await;
            let left: i64 = sqlx::query_scalar(
                "select (select count(*) from grants where lower(grantee_email) = lower($2)) \
                 + (select count(*) from app_role_grants \
                    where lower(grantee_email) = lower($2)) \
                 + (select count(*) from share_links \
                    where created_by = $1 and revoked_at is null) \
                 + (select count(*) from app_passwords \
                    where user_id = $1 and revoked_at is null)",
            )
            .bind(person.id)
            .bind(&person.email)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(left, 0, "{what} survived the removal");
        }
    }

    /// Kimi's PEOPLE-R2-1: a person starts a grant to their own address, and the removal comes
    /// before its insert. A removed person gives nothing. The limit lock holds both: the removal
    /// asks for it first.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removed_person_gives_themselves_nothing(pool: sqlx::PgPool) {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        use crate::sharing::{Grantee, SharingStore as _};
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let (authz, sharing) = stores(&pool, &t, app).await;
        let to = Grantee::Email {
            email: "colleague@example.test".into(),
        };
        let shared = sharing.share(&oc, app, view_for(to)).await.unwrap();
        let colleague = shared.written.value.id;
        for what in ["grant", "role", "raise"] {
            let person = user(&a, "leaves").await;
            let (_, token) = a
                .tenants
                .invite(&oc, person.email.clone(), MemberRole::Member, None)
                .await
                .unwrap();
            a.tenants
                .accept_invitation(&Actor::user(person.id), &token)
                .await
                .unwrap();
            let mut manage = view_for(Grantee::User { id: person.id });
            manage.role = Role::Manage;
            sharing.share(&oc, app, manage).await.unwrap();

            let mut held = system(&pool).await;
            if what == "raise" {
                // A change takes no limit lock: the removal stops later, at the journal counter,
                // when the membership is gone, and the change waits for the membership.
                sqlx::query("select 1 from journal_counters where tenant_id = $1 for update")
                    .bind(tid)
                    .execute(&mut *held)
                    .await
                    .unwrap();
            } else {
                hold::lock_for_count(&mut held, tid).await.unwrap();
            }
            let (tenants, oc2) = (a.tenants.clone(), oc.clone());
            let remove = tokio::spawn(async move { tenants.remove_member(&oc2, person.id).await });
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let (sharing, authz, pool2) = (sharing.clone(), authz.clone(), pool.clone());
            let (pc, email) = (ctx(tid, person.id), person.email.clone());
            let request = tokio::spawn(async move {
                if what == "raise" {
                    let raised = sharing.update_grant(&pc, app, colleague, Role::Edit).await;
                    return raised.map(|_| ());
                }
                let to = Grantee::Email { email };
                if what == "grant" {
                    return sharing.share(&pc, app, view_for(to)).await.map(|_| ());
                }
                let grant = NewRoleGrant {
                    id: Uuid::now_v7(),
                    app_id: app,
                    role: "approver".into(),
                    grantee: to,
                };
                let roles = PgRoleStore::new(pool2);
                let done = roles.add_checked(&pc, authz.as_ref(), grant).await;
                done.map(|_| ())
            });
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            assert!(!remove.is_finished() && !request.is_finished(), "{what}");
            held.commit().await.unwrap();
            remove.await.unwrap().unwrap();
            assert_eq!(code(request.await.unwrap()), ErrorCode::NotFound, "{what}");
            let (session, _) = a.identity.create_session(person.id, None).await.unwrap();
            let bound = a
                .identity
                .bind_email_grants(person.id, session.id, true)
                .await;
            assert_eq!(bound.unwrap(), 0, "{what}");
        }
    }

    /// The time of a removal covers an open invitation that a server of the previous release, with
    /// a clock ahead, dated after it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removal_covers_an_invitation_dated_later(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let oc = ctx(t.tenant.id, t.owner.id);
        let (inv, token) = a
            .tenants
            .invite(&oc, "second@example.test".into(), MemberRole::Admin, None)
            .await
            .unwrap();
        let mut tx = system(&pool).await;
        sqlx::query(
            "update invitations set created_at = now() + interval '1 minute' where id = $1",
        )
        .bind(inv.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        a.tenants.remove_member(&oc, t.member.id).await.unwrap();
        let me = Actor::user(t.member.id);
        let back = a.tenants.accept_invitation(&me, &token).await;
        assert_eq!(code(back), ErrorCode::NotFound);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_removal_covers_an_invitation_dated_later_and_allows_a_new_one(
        pool: sqlx::PgPool,
    ) {
        let a = postgres(pool.clone());
        removal_with_clock_ahead_invitation_allows_new_invitation(&a, |id, later| async move {
            let mut tx = system(&pool).await;
            sqlx::query("update invitations set created_at = $2 where id = $1")
                .bind(id)
                .bind(later)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        })
        .await;
    }

    /// Card INV-ROLE: `role_lowered_at` covers an open invitation dated ahead of the database
    /// clock, so accepting that invitation does not raise the lowered member's role.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_role_lowering_covers_an_invitation_dated_later(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        a.tenants
            .update_member(&oc, t.member.id, MemberRole::Admin, None)
            .await
            .unwrap();
        let (inv, token) = a
            .tenants
            .invite(&oc, "second@example.test".into(), MemberRole::Admin, None)
            .await
            .unwrap();
        let mut tx = system(&pool).await;
        sqlx::query(
            "update invitations set created_at = now() + interval '400 days' where id = $1",
        )
        .bind(inv.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        a.tenants
            .update_member(&oc, t.member.id, MemberRole::Member, None)
            .await
            .unwrap();
        let me = Actor::user(t.member.id);
        let accepted = a.tenants.accept_invitation(&me, &token).await;
        assert_eq!(code(accepted), ErrorCode::NotFound);
        assert_eq!(
            a.tenants.role_of(tid, t.member.id).await.unwrap(),
            Some(MemberRole::Member)
        );
        // The time of the change is ahead of the clock now. An invitation that an admin sends at
        // once is still a new one, and it ends after the usual days.
        let (sent, new) = a
            .tenants
            .invite(&oc, t.member.email.clone(), MemberRole::Admin, None)
            .await
            .unwrap();
        ends_after_the_usual_days(&sent);
        let raised = a.tenants.accept_invitation(&me, &new).await.unwrap();
        assert_eq!(raised.role, MemberRole::Admin);
    }

    /// Card INV-ROLE: an invitation waits for a role change that is not stored yet, so it is stored
    /// before the change, which covers it, or it is dated after it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_an_invitation_waits_for_a_role_change(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let mut change = system(&pool).await;
        hold::lock_for_count(&mut change, tid).await.unwrap();
        let (tenants, c) = (a.tenants.clone(), oc.clone());
        let invite = tokio::spawn(async move {
            tenants
                .invite(&c, "second@example.test".into(), MemberRole::Admin, None)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(!invite.is_finished(), "the invitation waits");
        let changed: time::OffsetDateTime = sqlx::query_scalar(
            "update memberships set role_lowered_at = clock_timestamp() \
             where tenant_id = $1 and user_id = $2 returning role_lowered_at",
        )
        .bind(tid)
        .bind(t.member.id)
        .fetch_one(&mut *change)
        .await
        .unwrap();
        change.commit().await.unwrap();
        let (inv, _) = invite.await.unwrap().unwrap();
        assert!(inv.created_at > changed);
    }

    /// Card INV-ROLE: the roles have the same order in the database as in Rust, and the statement
    /// that ends invitations agrees with `rules::raises_role` for every pair, also where one side
    /// or both have no content role.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_orders_roles_as_the_rules_do(pool: sqlx::PgPool) {
        use MemberRole::{Admin, Guest, Member, Owner};
        let mut roles = [Owner, Guest, Admin, Member];
        roles.sort();
        let mut contents = [Role::Manage, Role::View, Role::Edit, Role::Comment];
        contents.sort();
        let in_db: Vec<MemberRole> =
            sqlx::query_scalar("select unnest(enum_range(null::member_role))")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(in_db, roles);
        let in_db: Vec<Role> = sqlx::query_scalar("select unnest(enum_range(null::grant_role))")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(in_db, contents);

        let t = team(&postgres(pool.clone())).await;
        let tid = t.tenant.id;
        let mut all = Vec::new();
        for role in roles {
            match role {
                Member => all.extend(contents.map(|c| (role, Some(c)))),
                _ => all.push((role, None)),
            }
        }
        for new in &all {
            for invited in all.iter().filter(|i| i.0 != Owner) {
                let mut tx = system(&pool).await;
                sqlx::query(
                    "insert into invitations (id, tenant_id, email, role, content_role, \
                     created_kind, created_by, expires_at) \
                     values ($1, $2, 'order@example.test', $3, $4, 'user', $5, \
                     now() + interval '1 day')",
                )
                .bind(Uuid::now_v7())
                .bind(tid)
                .bind(invited.0)
                .bind(invited.1)
                .bind(t.owner.id)
                .execute(&mut *tx)
                .await
                .unwrap();
                let ended = crate::tenants::postgres::revoke_invitations_to_above(
                    &mut tx,
                    tid,
                    "order@example.test",
                    *new,
                )
                .await
                .unwrap();
                assert_eq!(
                    ended == 1,
                    crate::tenants::rules::raises_role(*new, *invited),
                    "{new:?} {invited:?}"
                );
                tx.rollback().await.unwrap();
            }
        }
    }

    /// Card INV-ROLE: the migration gives the role changes of the previous release their time, from
    /// the audit: only those to a lower role or content role, and past each open invitation of
    /// before the change, whatever its own date says and however long ago the change was. A newer
    /// invitation still counts.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_covers_role_changes_of_the_previous_release(
        pool: sqlx::PgPool,
    ) {
        const MIGRATION: &str = include_str!("../../../../migrations/0096_role_lowered_times.sql");
        /// When the change was, and for each invitation when the audit entry says it was made,
        /// its own date, and whether it may raise the role.
        type Case = (&'static str, &'static [(&'static str, &'static str, bool)]);
        const CASES: [Case; 4] = [
            // A newer invitation works; the older one is dated by a clock four minutes ahead.
            (
                "1 hour",
                &[
                    ("61 minutes", "57 minutes", false),
                    ("50 minutes", "50 minutes", true),
                ],
            ),
            // The clock of the server was a day ahead.
            ("1 hour", &[("2 hours", "-22 hours", false)]),
            // The change was long ago, and the invitation is still open.
            ("40 days", &[("41 days", "-30 days", false)]),
            // An invitation that the audit does not know counts as an older one.
            ("1 hour", &[("", "10 minutes", false)]),
        ];
        let a = postgres(pool.clone());
        for (changed, invitations) in CASES {
            let t = team(&a).await;
            let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
            let (lowered, content, raised) = (
                t.member.id,
                joined(&a, &oc, "content").await,
                joined(&a, &oc, "raised").await,
            );
            let mut sent = Vec::new();
            for n in 0..invitations.len() {
                let to = format!("open-{n}@example.test");
                let invited = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
                sent.push(invited.unwrap());
            }
            for (who, role, content_role) in [
                (lowered, MemberRole::Admin, None),
                (lowered, MemberRole::Member, None),
                (content, MemberRole::Member, Some(Role::View)),
                (raised, MemberRole::Admin, None),
            ] {
                a.tenants
                    .update_member(&oc, who, role, content_role)
                    .await
                    .unwrap();
            }
            // As the previous release left it: no time at the membership.
            let mut tx = system(&pool).await;
            sqlx::query("update memberships set role_lowered_at = null where tenant_id = $1")
                .bind(tid)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "update audit set at = now() - $2::interval \
                 where tenant_id = $1 and action = 'member.role_changed'",
            )
            .bind(tid)
            .bind(changed)
            .execute(&mut *tx)
            .await
            .unwrap();
            for ((inv, _), (made, dated, _)) in sent.iter().zip(invitations) {
                sqlx::query(
                    "update invitations set created_at = now() - $2::interval where id = $1",
                )
                .bind(inv.id)
                .bind(dated)
                .execute(&mut *tx)
                .await
                .unwrap();
                let known = "update audit set at = now() - $2::interval where target_id = $1";
                let q = match *made {
                    "" => sqlx::query("delete from audit where target_id = $1")
                        .bind(inv.id.to_string()),
                    made => sqlx::query(known).bind(inv.id.to_string()).bind(made),
                };
                assert_eq!(q.execute(&mut *tx).await.unwrap().rows_affected(), 1);
            }
            tx.commit().await.unwrap();
            let mut tx = pool.begin().await.unwrap();
            sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();

            let mut tx = system(&pool).await;
            let mut dated: Vec<UserId> = sqlx::query_scalar(
                "select user_id from memberships \
                 where tenant_id = $1 and role_lowered_at is not null",
            )
            .bind(tid)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            drop(tx);
            dated.sort();
            let mut expected = vec![lowered, content];
            expected.sort();
            assert_eq!(dated, expected, "{changed} {invitations:?}");

            let me = Actor::user(lowered);
            for ((_, token), (_, _, works)) in sent.iter().zip(invitations) {
                let accepted = a.tenants.accept_invitation(&me, token).await;
                if *works {
                    assert_eq!(accepted.unwrap().role, MemberRole::Admin);
                } else {
                    assert_eq!(
                        code(accepted),
                        ErrorCode::NotFound,
                        "{changed} {invitations:?}"
                    );
                }
            }
        }
    }

    async fn apply_migration(pool: &sqlx::PgPool, sql: &'static str) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// The members of a tenant with the time of their last change to a lower role.
    async fn lowered_times(
        pool: &sqlx::PgPool,
        t: TenantId,
    ) -> std::collections::HashMap<UserId, Option<time::OffsetDateTime>> {
        let mut tx = system(pool).await;
        sqlx::query_as("select user_id, role_lowered_at from memberships where tenant_id = $1")
            .bind(t)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    /// Dates the role changes of `who` as a server without `role_lowered_at` wrote them.
    async fn as_an_older_server(pool: &sqlx::PgPool, t: TenantId, who: UserId, ago: &str) {
        let mut tx = system(pool).await;
        sqlx::query(
            "update memberships set role_lowered_at = null where tenant_id = $1 and user_id = $2",
        )
        .bind(t)
        .bind(who)
        .execute(&mut *tx)
        .await
        .unwrap();
        let n = sqlx::query(
            "update audit set at = now() - $3::interval, data = data - 'waiting_invitations_ended' \
             where tenant_id = $1 and action = 'member.role_changed' and target_id = $2",
        )
        .bind(t)
        .bind(who.to_string())
        .bind(ago)
        .execute(&mut *tx)
        .await
        .unwrap()
        .rows_affected();
        assert!(n > 0);
        tx.commit().await.unwrap();
    }

    /// Dates an invitation and its audit entry.
    async fn invited_ago(pool: &sqlx::PgPool, inv: Uuid, ago: &str) {
        let mut tx = system(pool).await;
        for q in [
            "update invitations set created_at = now() - $2::interval where id::text = $1",
            "update audit set at = now() - $2::interval where target_id = $1",
        ] {
            let q = sqlx::query(q).bind(inv.to_string()).bind(ago);
            assert_eq!(q.execute(&mut *tx).await.unwrap().rows_affected(), 1);
        }
        tx.commit().await.unwrap();
    }

    /// Backlog T-619: for the role changes of a server without `role_lowered_at`, an open invitation
    /// counts as new only when its audit entry is more than a day later. The changes of this release
    /// keep their exact time, unless an older server changed the same member that day. Nobody loses
    /// a role, and a second run changes nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_gives_older_role_changes_a_day(pool: sqlx::PgPool) {
        const BEFORE: &str = include_str!("../../../../migrations/0096_role_lowered_times.sql");
        const MIGRATION: &str =
            include_str!("../../../../migrations/0101_role_lowered_audit_times.sql");
        /// The change was 72 hours ago. For each invitation when it was made, and whether it may
        /// raise the role.
        const CASES: [&[(&str, bool)]; 5] = [
            &[("4314 minutes", false)], // 6 minutes after the change
            &[("49 hours", false)],
            &[("47 hours", true)],
            &[("49 hours", false), ("47 hours", true)],
            &[("73 hours", false)], // before the change
        ];
        let a = postgres(pool.clone());
        for invitations in CASES {
            let t = team(&a).await;
            let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
            let prior = t.member.id;
            let rollout = joined(&a, &oc, "rollout").await;
            let regained = joined(&a, &oc, "regained").await;
            let raised = joined(&a, &oc, "raised").await;
            let current = joined(&a, &oc, "current").await;
            let both = joined(&a, &oc, "both").await;
            let change = async |who, roles: &[MemberRole]| {
                for role in roles {
                    let done = a.tenants.update_member(&oc, who, *role, None).await;
                    assert_eq!(done.unwrap().role, *role);
                }
            };
            let invite = async |to: String| {
                let sent = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
                sent.unwrap()
            };
            use MemberRole::{Admin, Member};
            let mut sent = Vec::new();
            for (n, (made, _)) in invitations.iter().enumerate() {
                let (inv, token) = invite(format!("open-day-{n}@example.test")).await;
                invited_ago(&pool, inv.id.into(), made).await;
                sent.push(token);
            }
            change(prior, &[Admin, Member]).await;
            change(regained, &[Admin, Member, Admin]).await;
            change(raised, &[Admin]).await;
            for who in [prior, regained, raised] {
                as_an_older_server(&pool, tid, who, "72 hours").await;
            }
            change(both, &[Admin, Member]).await;
            as_an_older_server(&pool, tid, both, "20 hours").await;
            apply_migration(&pool, BEFORE).await;
            // After that migration: an older server during the rolling update, and one of now, whose
            // change is followed by an invitation a minute later. `both` had a change of each.
            change(rollout, &[Admin, Member]).await;
            as_an_older_server(&pool, tid, rollout, "72 hours").await;
            let mut exact = Vec::new();
            for who in [current, both] {
                change(who, &[Admin, Member]).await;
                let mut tx = system(&pool).await;
                for q in [
                    "update memberships set role_lowered_at = now() - interval '2 hours' \
                     where tenant_id = $1 and user_id::text = $2",
                    "update audit set at = now() - interval '2 hours' \
                     where tenant_id = $1 and target_id = $2 and action = 'member.role_changed' \
                     and data ? 'waiting_invitations_ended'",
                ] {
                    let q = sqlx::query(q).bind(tid).bind(who.to_string());
                    assert!(q.execute(&mut *tx).await.unwrap().rows_affected() > 0);
                }
                tx.commit().await.unwrap();
            }
            for who in [current, both] {
                let (after, token) = invite(format!("after-{who}@example.test")).await;
                invited_ago(&pool, after.id.into(), "119 minutes").await;
                exact.push((who, token));
            }
            let before = lowered_times(&pool, tid).await;
            assert!(before[&rollout].is_none());

            apply_migration(&pool, MIGRATION).await;
            let first = lowered_times(&pool, tid).await;
            // Only a change that an open invitation can be older than needs a time.
            let needed = invitations.iter().any(|(_, works)| !works);
            for who in [prior, rollout, regained] {
                assert_eq!(first[&who].is_some(), needed, "{invitations:?}");
                assert!(first[&who] >= before[&who]);
            }
            assert_eq!(first[&current], before[&current]);
            // The audit cannot tell which of its two changes was the last one.
            assert!(first[&both] > before[&both]);
            assert_eq!(first[&raised], None);
            apply_migration(&pool, MIGRATION).await;
            assert_eq!(lowered_times(&pool, tid).await, first);
            let role = async |who| a.tenants.role_of(tid, who).await.unwrap();
            assert_eq!(role(regained).await, Some(Admin));
            assert_eq!(role(raised).await, Some(Admin));

            // `rollout` tries those that `prior` may not use; an accepted one is gone.
            for (token, (made, works)) in sent.iter().zip(invitations) {
                if !works {
                    let other = a
                        .tenants
                        .accept_invitation(&Actor::user(rollout), token)
                        .await;
                    assert_eq!(code(other), ErrorCode::NotFound, "{made} {invitations:?}");
                }
                let accepted = a
                    .tenants
                    .accept_invitation(&Actor::user(prior), token)
                    .await;
                if *works {
                    assert_eq!(accepted.unwrap().role, Admin, "{made} {invitations:?}");
                } else {
                    assert_eq!(
                        code(accepted),
                        ErrorCode::NotFound,
                        "{made} {invitations:?}"
                    );
                }
            }
            let (_, again) = invite(format!("again-{both}@example.test")).await;
            assert_eq!(exact[1].0, both);
            let me = Actor::user(both);
            let refused = a.tenants.accept_invitation(&me, &exact[1].1).await;
            assert_eq!(code(refused), ErrorCode::NotFound);
            for (who, token) in [(current, &exact[0].1), (both, &again)] {
                let accepted = a.tenants.accept_invitation(&Actor::user(who), token).await;
                assert_eq!(accepted.unwrap().role, Admin);
            }
        }
    }

    /// Card INV-ROLE: the migration reads a long audit log once. 40 000 open invitations of one
    /// person and the changes of 40 000 members take a few seconds; a step that looks through one
    /// of them for each row of the other runs into the timeout.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_of_the_role_changes_is_quick(pool: sqlx::PgPool) {
        const MIGRATION: &str = include_str!("../../../../migrations/0096_role_lowered_times.sql");
        const NEXT: &str = include_str!("../../../../migrations/0101_role_lowered_audit_times.sql");
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let mut tx = system(&pool).await;
        for q in [
            "insert into invitations (id, tenant_id, email, role, created_kind, created_by, \
             expires_at) select gen_random_uuid(), $1, 'n' || n || '@example.test', 'admin', \
             'user', $2, now() + interval '1 day' from generate_series(1, 40000) n",
            "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, target_id, \
             at) select gen_random_uuid(), $1, 'invitation.created', 'user', $2, 'invitation', \
             id::text, now() - interval '2 hours' from invitations where tenant_id = $1 \
             and created_by = $2 and accepted_at is null",
            "with u as (insert into users (id, tenant_id, email, display_name) \
             select gen_random_uuid(), $1, 'n' || n || '@example.test', 'n' || n \
             from generate_series(1, 40000) n returning id) \
             insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
             select $1, id, 'guest', 'user', $2 from u",
            "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, target_id, \
             data, at) select gen_random_uuid(), $1, 'member.role_changed', 'user', $2, 'member', \
             user_id::text, '{\"old_role\": \"admin\", \"new_role\": \"guest\"}', \
             now() - interval '1 hour' from memberships where tenant_id = $1 and role = 'guest'",
        ] {
            sqlx::query(q)
                .bind(t.tenant.id)
                .bind(t.owner.id)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local statement_timeout = '20s'")
            .execute(&mut *tx)
            .await
            .unwrap();
        for migration in [MIGRATION, NEXT] {
            sqlx::query("update memberships set role_lowered_at = null where tenant_id = $1")
                .bind(t.tenant.id)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
            let dated: i64 = sqlx::query_scalar(
                "select count(*) from memberships \
                 where tenant_id = $1 and role_lowered_at is not null",
            )
            .bind(t.tenant.id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert!(dated >= 40_000, "{dated}");
        }
    }

    /// A new member of the tenant, with the content role `manage`.
    async fn joined(a: &Area, oc: &Context, name: &str) -> UserId {
        let person = user(a, name).await;
        let (_, token) = a
            .tenants
            .invite(oc, person.email.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        let me = Actor::user(person.id);
        a.tenants.accept_invitation(&me, &token).await.unwrap();
        person.id
    }

    /// Card INV-ROLE: a downward role change ends open invitations only for the verified address
    /// the member holds now, while `acceptInvitation` still refuses an older higher-role
    /// invitation to a former address.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_role_lowering_uses_the_verified_address_held_now(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let old = format!("past-{}@example.test", Uuid::now_v7().simple());
        let mut moves = login(&old);
        let person = a.identity.upsert_from_login(&moves).await.unwrap();
        let (_, join_token) = a
            .tenants
            .invite(&oc, old.clone(), MemberRole::Admin, None)
            .await
            .unwrap();
        a.tenants
            .accept_invitation(&Actor::user(person.id), &join_token)
            .await
            .unwrap();

        // Provider moves the person's address away; a later open Admin invitation to the old
        // address does not belong to them now.
        moves.email = Some(format!("now-{}@example.test", Uuid::now_v7().simple()));
        a.identity.upsert_from_login(&moves).await.unwrap();
        let (inv, token) = a
            .tenants
            .invite(&oc, old.clone(), MemberRole::Admin, None)
            .await
            .unwrap();

        a.tenants
            .update_member(&oc, person.id, MemberRole::Member, None)
            .await
            .unwrap();
        // The invitation to the former address stays open for its real owner.
        let open = a
            .tenants
            .list_invitations(&oc, PageRequest::default())
            .await
            .unwrap()
            .items;
        assert_eq!(open.iter().map(|i| i.id).collect::<Vec<_>>(), vec![inv.id]);
        let entry = crate::identity::tests::audit_actions(&a, tid)
            .await
            .into_iter()
            .rfind(|e| e.action == "member.role_changed")
            .unwrap();
        assert_eq!(entry.data["waiting_invitations_ended"], 0);
        // The lowered member still cannot use it to raise their role.
        assert_eq!(
            code(
                a.tenants
                    .accept_invitation(&Actor::user(person.id), &token)
                    .await
            ),
            ErrorCode::NotFound
        );
        assert_eq!(
            a.tenants.role_of(tid, person.id).await.unwrap(),
            Some(MemberRole::Member)
        );
    }

    /// Card INV-ROLE: concurrent downward role changes, invitation accepts, creates and revokes
    /// on Postgres keep the lock order and produce no deadlocks.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_role_lowering_and_concurrent_changes_do_not_deadlock(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        for round in 0..8 {
            let person = user(&a, &format!("race-role-{round}")).await;
            let (_, join_token) = a
                .tenants
                .invite(&oc, person.email.clone(), MemberRole::Admin, None)
                .await
                .unwrap();
            a.tenants
                .accept_invitation(&Actor::user(person.id), &join_token)
                .await
                .unwrap();
            let (own_inv, own_token) = a
                .tenants
                .invite(&oc, person.email.clone(), MemberRole::Admin, None)
                .await
                .unwrap();
            let other = user(&a, &format!("race-other-{round}")).await;
            let (_, other_token) = a
                .tenants
                .invite(&oc, other.email.clone(), MemberRole::Admin, None)
                .await
                .unwrap();

            let mut tasks = tokio::task::JoinSet::new();
            let who = person.id;
            let pause = move |n: u64| {
                tokio::time::sleep(std::time::Duration::from_millis((n * 5 + round * 3) % 15))
            };
            {
                let (tenants, c) = (a.tenants.clone(), oc.clone());
                tasks.spawn(async move {
                    pause(1).await;
                    let _ = tenants
                        .update_member(&c, who, MemberRole::Member, Some(Role::View))
                        .await;
                });
            }
            {
                let (tenants, c) = (a.tenants.clone(), oc.clone());
                tasks.spawn(async move {
                    pause(2).await;
                    let _ = tenants
                        .update_member(&c, who, MemberRole::Guest, None)
                        .await;
                });
            }
            {
                let (tenants, tok) = (a.tenants.clone(), own_token.clone());
                tasks.spawn(async move {
                    pause(3).await;
                    let _ = tenants.accept_invitation(&Actor::user(who), &tok).await;
                });
            }
            {
                let (tenants, tok) = (a.tenants.clone(), other_token.clone());
                tasks.spawn(async move {
                    pause(4).await;
                    let _ = tenants.accept_invitation(&Actor::user(who), &tok).await;
                });
            }
            {
                let (tenants, c, email) = (a.tenants.clone(), oc.clone(), person.email.clone());
                tasks.spawn(async move {
                    pause(5).await;
                    let _ = tenants.revoke_invitation(&c, own_inv.id).await;
                    let _ = tenants.invite(&c, email, MemberRole::Member, None).await;
                });
            }
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while let Some(r) = tasks.join_next().await {
                    r.unwrap();
                }
            })
            .await
            .expect("all concurrent changes finish");
            // After all concurrent tasks end, neither older Admin token can raise the member back
            // to Admin.
            let final_role = a.tenants.role_of(tid, who).await.unwrap();
            assert!(
                matches!(final_role, Some(MemberRole::Guest | MemberRole::Member)),
                "round {round}: {final_role:?}"
            );
            for tok in [&own_token, &other_token] {
                match a.tenants.accept_invitation(&Actor::user(who), tok).await {
                    Ok(m) => assert_ne!(m.role, MemberRole::Admin, "round {round}"),
                    Err(e) => assert_eq!(e.to_api().code, ErrorCode::NotFound, "round {round}"),
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let deadlocks: i64 = sqlx::query_scalar(
            "select deadlocks from pg_stat_database where datname = current_database()",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(deadlocks, 0);
    }

    /// The database dates an invitation, not the clock of the server: an accept compares the date
    /// with the time of a removal, which the database gives too. Here the clock of the database is
    /// an hour behind.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_database_dates_an_invitation(pool: sqlx::PgPool) {
        for q in [
            "create schema behind",
            "create function behind.clock_timestamp() returns timestamptz language sql volatile \
             as $$ select pg_catalog.clock_timestamp() - interval '1 hour' $$",
        ] {
            sqlx::query(q).execute(&pool).await.unwrap();
        }
        let t = team(&postgres(pool.clone())).await;
        let path = [("search_path", "behind,public,pg_catalog")];
        let slow = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with((*pool.connect_options()).clone().options(path))
            .await
            .unwrap();
        let (inv, _) = postgres(slow.clone())
            .tenants
            .invite(
                &ctx(t.tenant.id, t.owner.id),
                "second@example.test".into(),
                MemberRole::Member,
                None,
            )
            .await
            .unwrap();
        slow.close().await;
        let behind = crate::now() - inv.created_at;
        assert!(behind > time::Duration::minutes(50), "{behind}");
        assert_eq!(
            inv.expires_at - inv.created_at,
            time::Duration::days(crate::tenants::INVITATION_DAYS)
        );
    }

    /// Kimi's PEOPLE-R6-2: migration 0090 moves a removal of the previous release past the grants
    /// that a server with a clock ahead dated after it, and not past the new ones.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_covers_removals_of_the_previous_release(pool: sqlx::PgPool) {
        const MIGRATION: &str = include_str!("../../../../migrations/0090_removal_times.sql");
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let (who, address) = (t.member.id, t.member.email.clone());
        a.tenants.remove_member(&oc, who).await.unwrap();
        let old = email_grant(&pool, &t, &address, "view").await;
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let new = email_role(&pool, &t, app, &address).await;
        // An invitation to another address, dated a little later than the grant.
        let (_, invitation) = a
            .tenants
            .invite(&oc, "second@example.test".into(), MemberRole::Admin, None)
            .await
            .unwrap();
        let mut tx = system(&pool).await;
        for q in [
            "update principal_names set updated_at = now() - interval '1 hour'",
            "update grants set created_at = now() - interval '56 minutes' \
             where grantee_kind = 'email'",
            "update invitations set created_at = now() - interval '55.5 minutes' \
             where accepted_at is null",
        ] {
            sqlx::query(q).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let (session, _) = a.identity.create_session(who, None).await.unwrap();
        let bound = a.identity.bind_email_grants(who, session.id, true).await;
        assert_eq!(bound.unwrap(), 1, "only the new one");
        assert_eq!(grantee_kind(&pool, old).await.as_deref(), Some("email"));
        assert_eq!(role_grantee_kind(&pool, new).await.as_deref(), Some("user"));
        let me = Actor::user(who);
        let accepted = a.tenants.accept_invitation(&me, &invitation).await;
        assert_eq!(code(accepted), ErrorCode::NotFound);
    }

    /// Backlog T-592: the migration covers each open invitation that the audit has before a removal
    /// of an older release, whatever its own date says and however long ago the removal was. A
    /// newer invitation still works, and a second run changes nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_follows_the_audit_for_removals(pool: sqlx::PgPool) {
        const MIGRATION: &str = include_str!("../../../../migrations/0100_removal_audit_times.sql");
        /// When the removal was, and for each invitation when the audit entry says it was made,
        /// its own date, and whether the removed user may accept it.
        type Case = (&'static str, &'static [(&'static str, &'static str, bool)]);
        const CASES: [Case; 6] = [
            // A newer invitation works; the older one is dated by a clock four minutes ahead.
            (
                "72 hours",
                &[
                    ("4321 minutes", "4317 minutes", false),
                    ("47 hours", "47 hours", true),
                ],
            ),
            // The removal ran for more than six minutes, and the invitation was stored before it
            // was: the entry of each has the time when its transaction began. So the audit cannot
            // say which one was first, and the invitation counts as an older one.
            ("1 hour", &[("54 minutes", "54 minutes", false)]),
            // The same at the end of the day for which this holds.
            ("72 hours", &[("49 hours", "49 hours", false)]),
            // The clock of the server was two days ahead (past 0090's five-minute window).
            ("1 hour", &[("2 hours", "-46 hours", false)]),
            // The removal was long ago, and the invitation is still open.
            ("40 days", &[("41 days", "-30 days", false)]),
            // An invitation that the audit does not know counts as an older one.
            ("1 hour", &[("", "10 minutes", false)]),
        ];
        let a = postgres(pool.clone());
        for (removed, invitations) in CASES {
            let t = team(&a).await;
            let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
            let who = t.member.id;
            let mut sent = Vec::new();
            for n in 0..invitations.len() {
                let to = format!("open-rem-{n}@example.test");
                let invited = a.tenants.invite(&oc, to, MemberRole::Admin, None).await;
                sent.push(invited.unwrap());
            }
            a.tenants.remove_member(&oc, who).await.unwrap();
            let mut tx = system(&pool).await;
            sqlx::query(
                "update principal_names set updated_at = now() - $2::interval \
                 where tenant_id = $1 and principal_id = $3",
            )
            .bind(tid)
            .bind(removed)
            .bind(who)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "update audit set at = now() - $2::interval \
                 where tenant_id = $1 and action = 'member.removed'",
            )
            .bind(tid)
            .bind(removed)
            .execute(&mut *tx)
            .await
            .unwrap();
            for ((inv, _), (made, dated, _)) in sent.iter().zip(invitations) {
                sqlx::query(
                    "update invitations set created_at = now() - $2::interval where id = $1",
                )
                .bind(inv.id)
                .bind(dated)
                .execute(&mut *tx)
                .await
                .unwrap();
                let known = "update audit set at = now() - $2::interval where target_id = $1";
                let q = match *made {
                    "" => sqlx::query("delete from audit where target_id = $1")
                        .bind(inv.id.to_string()),
                    made => sqlx::query(known).bind(inv.id.to_string()).bind(made),
                };
                assert_eq!(q.execute(&mut *tx).await.unwrap().rows_affected(), 1);
            }
            tx.commit().await.unwrap();

            run_migration(&pool, MIGRATION).await;
            let first = invitations_until(&pool, tid, who).await;
            assert!(first.is_some());
            run_migration(&pool, MIGRATION).await;
            assert_eq!(invitations_until(&pool, tid, who).await, first);

            let me = Actor::user(who);
            for ((_, token), (_, _, works)) in sent.iter().zip(invitations) {
                let accepted = a.tenants.accept_invitation(&me, token).await;
                if *works {
                    assert_eq!(accepted.unwrap().role, MemberRole::Admin);
                } else {
                    assert_eq!(
                        code(accepted),
                        ErrorCode::NotFound,
                        "{removed} {invitations:?}"
                    );
                }
            }
        }
    }

    async fn run_migration(pool: &sqlx::PgPool, sql: &'static str) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn invitations_until(
        pool: &sqlx::PgPool,
        tenant: TenantId,
        user: UserId,
    ) -> Option<time::OffsetDateTime> {
        let mut tx = system(pool).await;
        sqlx::query_scalar(
            "select invitations_until from principal_names \
             where tenant_id = $1 and principal_id = $2",
        )
        .bind(tenant)
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    }

    /// Backlog T-592: the time that the migration finds counts for invitations only. A grant on a
    /// node and an app role that an admin gave to the address after the removal still bind, and a
    /// new invitation works at once (T-594).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_of_removals_keeps_newer_rights(pool: sqlx::PgPool) {
        const MIGRATION: &str = include_str!("../../../../migrations/0100_removal_audit_times.sql");
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let (who, address) = (t.member.id, t.member.email.clone());
        let (inv, older) = a
            .tenants
            .invite(&oc, "second@example.test".into(), MemberRole::Admin, None)
            .await
            .unwrap();
        a.tenants.remove_member(&oc, who).await.unwrap();
        let grant = email_grant(&pool, &t, &address, "view").await;
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let role = email_role(&pool, &t, app, &address).await;
        // As an older release left it: the clock of its server was a day ahead.
        let later: time::OffsetDateTime = {
            let mut tx = system(&pool).await;
            let later = sqlx::query_scalar(
                "update invitations set created_at = now() + interval '1 day' where id = $1 \
                 returning created_at",
            )
            .bind(inv.id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            later
        };
        run_migration(&pool, MIGRATION).await;
        assert_eq!(invitations_until(&pool, tid, who).await, Some(later));

        let (session, _) = a.identity.create_session(who, None).await.unwrap();
        let bound = a.identity.bind_email_grants(who, session.id, true).await;
        assert_eq!(bound.unwrap(), 2);
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("user"));
        assert_eq!(
            role_grantee_kind(&pool, role).await.as_deref(),
            Some("user")
        );

        let me = Actor::user(who);
        let refused = a.tenants.accept_invitation(&me, &older).await;
        assert_eq!(code(refused), ErrorCode::NotFound);
        let sent = a
            .tenants
            .invite(&oc, address, MemberRole::Admin, None)
            .await;
        let (sent, new) = sent.unwrap();
        assert!(sent.created_at > later);
        ends_after_the_usual_days(&sent);
        let joined = a.tenants.accept_invitation(&me, &new).await.unwrap();
        assert_eq!(joined.role, MemberRole::Admin);
    }

    /// Backlog T-592, as `postgres_the_migration_of_the_role_changes_is_quick`: 40 000 open
    /// invitations of one person and 40 000 removals take a few seconds.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_migration_of_the_removals_is_quick(pool: sqlx::PgPool) {
        const MIGRATION: &str = include_str!("../../../../migrations/0100_removal_audit_times.sql");
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let mut tx = system(&pool).await;
        for q in [
            "insert into invitations (id, tenant_id, email, role, created_kind, created_by, \
             expires_at) select gen_random_uuid(), $1, 'n' || n || '@example.test', 'admin', \
             'user', $2, now() + interval '1 day' from generate_series(1, 40000) n",
            "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, target_id, \
             at) select gen_random_uuid(), $1, 'invitation.created', 'user', $2, 'invitation', \
             id::text, now() - interval '2 hours' from invitations where tenant_id = $1 \
             and created_by = $2 and accepted_at is null",
            "insert into principal_names (tenant_id, principal_id, principal_kind, display_name, \
             updated_at) select $1, gen_random_uuid(), 'user', 'n' || n, \
             now() - interval '1 hour' from generate_series(1, 40000) n where $2 is not null",
            "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, target_id, \
             at) select gen_random_uuid(), $1, 'member.removed', 'user', $2, 'member', \
             principal_id::text, now() - interval '1 hour' from principal_names \
             where tenant_id = $1",
        ] {
            sqlx::query(q)
                .bind(t.tenant.id)
                .bind(t.owner.id)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local statement_timeout = '20s'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
        let dated: i64 = sqlx::query_scalar(
            "select count(*) from principal_names \
             where tenant_id = $1 and invitations_until is not null",
        )
        .bind(t.tenant.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert!(dated >= 40_000, "{dated}");
    }

    /// Kimi's PEOPLE-R5-1 and R5-2: the address changes at the provider while a bind or a removal
    /// waits for the limit lock. What waits then for the address is not the person's.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_an_address_that_changes_meanwhile_decides_nothing(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        for what in ["bind", "removal"] {
            let address = format!("{what}-{}@example.test", Uuid::now_v7().simple());
            let mut moves = login(&address);
            let person = a.identity.upsert_from_login(&moves).await.unwrap().id;
            let (_, token) = a
                .tenants
                .invite(&oc, "other@example.test".into(), MemberRole::Member, None)
                .await
                .unwrap();
            a.tenants
                .accept_invitation(&Actor::user(person), &token)
                .await
                .unwrap();
            let grant = email_grant(&pool, &t, &address, "view").await;
            let (session, _) = a.identity.create_session(person, None).await.unwrap();

            let mut held = system(&pool).await;
            hold::lock_for_count(&mut held, tid).await.unwrap();
            let (identity, tenants, c) = (a.identity.clone(), a.tenants.clone(), oc.clone());
            let waits = tokio::spawn(async move {
                if what == "removal" {
                    return tenants.remove_member(&c, person).await.map(|_| 0);
                }
                identity.bind_email_grants(person, session.id, true).await
            });
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            assert!(!waits.is_finished(), "{what}");
            moves.email = Some(format!("new-{address}"));
            a.identity.upsert_from_login(&moves).await.unwrap();
            held.commit().await.unwrap();
            assert_eq!(waits.await.unwrap().unwrap(), 0, "{what}");
            assert_eq!(
                grantee_kind(&pool, grant).await.as_deref(),
                Some("email"),
                "{what}"
            );
        }
    }

    /// Kimi's PEOPLE-R4-2: grants to an address whose transactions begin before a removal and
    /// insert after it are new ones, so they count.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_grant_after_a_removal_counts_whenever_it_began(pool: sqlx::PgPool) {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        use crate::sharing::{Grantee, SharingStore as _};
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let (authz, sharing) = stores(&pool, &t, app).await;
        let to = Grantee::Email {
            email: t.member.email.clone(),
        };
        let mut held = system(&pool).await;
        hold::lock_for_count(&mut held, tid).await.unwrap();
        let (tenants, c, who) = (a.tenants.clone(), oc.clone(), t.member.id);
        let remove = tokio::spawn(async move { tenants.remove_member(&c, who).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (c, req) = (oc.clone(), view_for(to.clone()));
        let grant = tokio::spawn(async move { sharing.share(&c, app, req).await.map(|_| ()) });
        let (roles, c) = (PgRoleStore::new(pool.clone()), oc.clone());
        let req = NewRoleGrant {
            id: Uuid::now_v7(),
            app_id: app,
            role: "approver".into(),
            grantee: to,
        };
        let role = tokio::spawn(async move { roles.add_checked(&c, authz.as_ref(), req).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!remove.is_finished() && !grant.is_finished() && !role.is_finished());
        held.commit().await.unwrap();
        remove.await.unwrap().unwrap();
        grant.await.unwrap().unwrap();
        role.await.unwrap().unwrap();
        let (session, _) = a.identity.create_session(who, None).await.unwrap();
        let bound = a.identity.bind_email_grants(who, session.id, true).await;
        assert_eq!(bound.unwrap(), 2);
    }

    /// Kimi's PEOPLE-2 and PEOPLE-3: after a change at the provider, the old address is no more
    /// the person's. A grant to it waits, also from a member, and a removal leaves it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_an_address_of_the_past_decides_nothing(pool: sqlx::PgPool) {
        use crate::sharing::{Grantee, SharingStore as _};
        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, oc) = (t.tenant.id, ctx(t.tenant.id, t.owner.id));
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        let (_, sharing) = stores(&pool, &t, app).await;
        let old = format!("old-{}@example.test", Uuid::now_v7().simple());
        let mut moves = login(&old);
        let person = a.identity.upsert_from_login(&moves).await.unwrap();
        let (_, token) = a
            .tenants
            .invite(&oc, old.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        a.tenants
            .accept_invitation(&Actor::user(person.id), &token)
            .await
            .unwrap();
        let person_at = |email: String| {
            let tenants = a.tenants.clone();
            async move {
                (
                    tenants.verified_person(tid, &email).await.unwrap(),
                    tenants.is_verified_member_email(tid, &email).await.unwrap(),
                )
            }
        };
        assert_eq!(person_at(old.clone()).await, (Some(person.id), true));

        moves.email = Some(format!("new-{}@example.test", Uuid::now_v7().simple()));
        a.identity.upsert_from_login(&moves).await.unwrap();
        assert_eq!(person_at(old.clone()).await, (None, false));
        let to = Grantee::Email { email: old.clone() };
        let added = sharing.share(&oc, app, view_for(to.clone())).await.unwrap();
        assert_eq!(added.written.value.grantee, to);
        let grant = added.written.value.id.0;
        let role = email_role(&pool, &t, app, &old).await;
        // Kimi's PEOPLE-R4-1 and R4-2: a server of the previous release whose clock is ahead made
        // one of the two, and a request that began before the removal gives a role after it.
        let mut tx = system(&pool).await;
        sqlx::query("update grants set created_at = now() + interval '2 seconds' where id = $1")
            .bind(grant)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        a.tenants
            .remove_member(&ctx(tid, person.id), person.id)
            .await
            .unwrap();
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        assert_eq!(
            role_grantee_kind(&pool, role).await.as_deref(),
            Some("email")
        );

        // The address comes back (Kimi's PEOPLE-R3-1): what waited before the removal does not
        // bind to them, what is given now does.
        moves.email = Some(old.clone());
        a.identity.upsert_from_login(&moves).await.unwrap();
        let (session, _) = a.identity.create_session(person.id, None).await.unwrap();
        let bind = || a.identity.bind_email_grants(person.id, session.id, true);
        assert_eq!(bind().await.unwrap(), 0);
        assert_eq!(a.tenants.role_of(tid, person.id).await.unwrap(), None);
        let second = crate::apps::roles::conformance::tests::pg_app(&pool, tid, t.owner.id).await;
        tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
        email_role(&pool, &t, second, &old).await;
        assert_eq!(bind().await.unwrap(), 1, "only the new one");
        assert_eq!(grantee_kind(&pool, grant).await.as_deref(), Some("email"));
        assert_eq!(
            role_grantee_kind(&pool, role).await.as_deref(),
            Some("email")
        );
    }

    /// Backlog S-53 (Postgres): a node grant (`addGrant`) that races `removeMember` never
    /// leaves the removed person with a row or tuple. Holding `journal_counters` pauses `share`
    /// after its membership check and insert (before commit); with `for share` on `memberships`,
    /// `removeMember` waits until `share` commits and then deletes the grant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_node_grant_racing_remove_member_leaves_nothing(pool: sqlx::PgPool) {
        use crate::authz::{Authz as _, ObjectRef, RelationshipUpdate, SubjectRef};
        use crate::sharing::{Grantee, NewGrant, SharingStore as _, postgres::PgSharingStore};

        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, owner, target) = (t.tenant.id, t.owner.id, t.member.id);
        let oc = ctx(tid, owner);
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, owner).await;
        let authz = std::sync::Arc::new(crate::authz::memory::MemoryAuthz::default());
        crate::authz::outbox::apply_pending(&pool, authz.as_ref(), 1000)
            .await
            .unwrap();
        authz
            .write(vec![RelationshipUpdate::Touch(
                crate::authz::tuples::node_parent(app, t.tenant.root_node_id),
            )])
            .await
            .unwrap();

        let nodes: std::sync::Arc<dyn crate::nodes::NodeStore> = std::sync::Arc::new(
            crate::nodes::postgres::PgNodeStore::new(pool.clone(), authz.clone()),
        );
        let sharing = std::sync::Arc::new(PgSharingStore::new(pool.clone(), authz.clone(), nodes));

        let mut locker = system(&pool).await;
        sqlx::query("select 1 from journal_counters where tenant_id = $1 for update")
            .bind(tid)
            .execute(&mut *locker)
            .await
            .unwrap();

        let sharing_c = sharing.clone();
        let node_share = tokio::spawn(async move {
            sharing_c
                .share(
                    &ctx(tid, owner),
                    app,
                    NewGrant {
                        grantee: Grantee::User { id: target },
                        role: Role::View,
                        notify: false,
                        message: None,
                    },
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;

        let tenants = a.tenants.clone();
        let remove = tokio::spawn(async move { tenants.remove_member(&oc, target).await });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        locker.commit().await.unwrap();

        remove.await.unwrap().unwrap();
        let _ = node_share.await.unwrap();
        crate::authz::outbox::apply_pending(&pool, authz.as_ref(), 1000)
            .await
            .unwrap();

        let mut tx = system(&pool).await;
        let grants_left: i64 = sqlx::query_scalar(
            "select count(*) from grants where tenant_id = $1 and grantee_kind = 'user' \
             and grantee_user_id = $2",
        )
        .bind(tid)
        .bind(target)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        drop(tx);
        assert_eq!(grants_left, 0, "no node grant outlives removeMember");
        assert!(
            !authz
                .check(
                    &SubjectRef::user(target),
                    "view",
                    &ObjectRef::node(app),
                    None
                )
                .await
                .unwrap(),
            "removed member has no view on the app"
        );
    }

    /// Backlog S-53 (Postgres): an app role grant (`addAppRoleGrant`) that races `removeMember`
    /// never leaves the removed person with a row or tuple. Holding `journal_counters` pauses
    /// `add_checked` after its membership check and insert (before commit); with `for share` on
    /// `memberships`, `removeMember` waits until `add_checked` commits and then deletes the grant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_app_role_grant_racing_remove_member_leaves_nothing(pool: sqlx::PgPool) {
        use crate::apps::roles::{
            NewRoleGrant, RoleStore as _, active_role_tuple, active_tuple, postgres::PgRoleStore,
        };
        use crate::authz::{Authz as _, ObjectRef, RelationshipUpdate, SubjectRef};
        use crate::sharing::Grantee;

        let a = postgres(pool.clone());
        let t = team(&a).await;
        let (tid, owner, target) = (t.tenant.id, t.owner.id, t.member.id);
        let oc = ctx(tid, owner);
        let app = crate::apps::roles::conformance::tests::pg_app(&pool, tid, owner).await;
        let authz = std::sync::Arc::new(crate::authz::memory::MemoryAuthz::default());
        crate::authz::outbox::apply_pending(&pool, authz.as_ref(), 1000)
            .await
            .unwrap();
        authz
            .write(vec![
                RelationshipUpdate::Touch(active_tuple(app, "approver")),
                RelationshipUpdate::Touch(active_role_tuple(app, "approver")),
            ])
            .await
            .unwrap();
        let roles = std::sync::Arc::new(PgRoleStore::new(pool.clone()));

        let mut locker = system(&pool).await;
        sqlx::query("select 1 from journal_counters where tenant_id = $1 for update")
            .bind(tid)
            .execute(&mut *locker)
            .await
            .unwrap();

        let roles_c = roles.clone();
        let authz_c = authz.clone();
        let role_share = tokio::spawn(async move {
            roles_c
                .add_checked(
                    &ctx(tid, owner),
                    authz_c.as_ref(),
                    NewRoleGrant {
                        id: Uuid::now_v7(),
                        app_id: app,
                        role: "approver".into(),
                        grantee: Grantee::User { id: target },
                    },
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;

        let tenants = a.tenants.clone();
        let remove = tokio::spawn(async move { tenants.remove_member(&oc, target).await });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        locker.commit().await.unwrap();

        remove.await.unwrap().unwrap();
        let _ = role_share.await.unwrap();
        crate::authz::outbox::apply_pending(&pool, authz.as_ref(), 1000)
            .await
            .unwrap();

        let mut tx = system(&pool).await;
        let roles_left: i64 = sqlx::query_scalar(
            "select count(*) from app_role_grants where tenant_id = $1 \
             and grantee_kind = 'user' and grantee_id = $2",
        )
        .bind(tid)
        .bind(target)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        drop(tx);
        assert_eq!(roles_left, 0, "no app role grant outlives removeMember");
        assert!(
            !authz
                .check(
                    &SubjectRef::user(target),
                    "use",
                    &ObjectRef::node(app),
                    None
                )
                .await
                .unwrap(),
            "removed member has no use on the app"
        );
    }

    /// The store checks the guest policy again in the transaction of the grant: a policy that
    /// closed after the check of the service still counts (integration of run 48).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_app_role_grant_reads_the_guest_policy_again(pool: sqlx::PgPool) {
        use crate::apps::roles::{NewRoleGrant, RoleStore as _, postgres::PgRoleStore};
        use crate::sharing::Grantee;

        let a = postgres(pool.clone());
        let t = team(&a).await;
        let oc = ctx(t.tenant.id, t.owner.id);
        let app =
            crate::apps::roles::conformance::tests::pg_app(&pool, t.tenant.id, t.owner.id).await;
        let authz = crate::authz::memory::MemoryAuthz::default();
        let roles = PgRoleStore::new(pool.clone());
        let give = |role: &str| NewRoleGrant {
            id: Uuid::now_v7(),
            app_id: app,
            role: role.into(),
            grantee: Grantee::User { id: t.guest.id },
        };
        roles
            .add_checked(&oc, &authz, give("member"))
            .await
            .expect("guests are allowed");
        let closed = TenantPolicyChange {
            allow_guests: Some(false),
            ..TenantPolicyChange::default()
        };
        a.tenants.update(&oc, None, Some(closed)).await.unwrap();
        let refused = roles.add_checked(&oc, &authz, give("approver")).await;
        assert_eq!(refused.unwrap_err().http_status(), 403);
    }
}

/// Card ADMIN-2, backlog P-152: migration `0021_personal_space_names.sql` renames, once, the
/// personal tenants whose name is still the generated `"<display name>'s space"`; a name the
/// person changed stays, and so do team tenants. (Postgres only: the in-memory stores keep no
/// data from an older release.)
mod personal_space_names {
    use super::*;
    use crate::identity::memory::{
        generated_personal_tenant_name_before_p152, personal_tenant_name,
    };
    use crate::identity::tests::{login, postgres};

    const MIGRATION: &str = include_str!("../../../../migrations/0021_personal_space_names.sql");

    async fn set_name(pool: &sqlx::PgPool, tenant: TenantId, name: &str) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("update tenants set name = $2 where id = $1")
            .bind(tenant)
            .bind(name)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn name_of(a: &Area, tenant: TenantId) -> String {
        a.tenants.find(tenant).await.unwrap().name
    }

    async fn person(a: &Area, name: &str) -> crate::identity::User {
        let mut l = login(&format!("p-{}@example.test", Uuid::now_v7().simple()));
        l.name = Some(name.into());
        a.identity.upsert_from_login(&l).await.unwrap()
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn old_generated_names_are_renamed_once_and_custom_names_stay(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        // Two people with the same name, both with the old generated name.
        let neeme1 = person(&a, "Neeme Praks").await;
        let neeme2 = person(&a, "Neeme Praks").await;
        // A long name: the old form took its first 80 characters.
        let long = "Maria-Magdalena ".repeat(7);
        let long = long.trim();
        let longp = person(&a, long).await;
        // A person who renamed their space, also to something that looks generated.
        let custom = person(&a, "Mari Tamm").await;
        let custom2 = person(&a, "Jaan Kask").await;
        for u in [&neeme1, &neeme2, &longp] {
            set_name(
                &pool,
                u.home_tenant_id,
                &generated_personal_tenant_name_before_p152(&u.display_name),
            )
            .await;
        }
        set_name(&pool, custom.home_tenant_id, "Mari's garden").await;
        set_name(&pool, custom2.home_tenant_id, "Someone's space").await;
        // A person who renamed the space away and back to the old form by hand keeps it.
        let back = person(&a, "Liis Kuusk").await;
        let bc = ctx(back.home_tenant_id, back.id);
        a.tenants
            .update(&bc, Some("Notes".into()), None)
            .await
            .unwrap();
        a.tenants
            .update(&bc, Some("Liis Kuusk's space".into()), None)
            .await
            .unwrap();
        // A policy change alone (the audit entry holds the current name) does not count.
        let policy = person(&a, "Peeter Puu").await;
        set_name(
            &pool,
            policy.home_tenant_id,
            &generated_personal_tenant_name_before_p152(&policy.display_name),
        )
        .await;
        a.tenants
            .update(
                &ctx(policy.home_tenant_id, policy.id),
                None,
                Some(crate::tenants::TenantPolicyChange {
                    allow_guests: Some(false),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        // An entry without a name (the choice of the app slug) does not count either.
        let slug = person(&a, "Kati Karu").await;
        set_name(
            &pool,
            slug.home_tenant_id,
            &generated_personal_tenant_name_before_p152(&slug.display_name),
        )
        .await;
        {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("select set_config('ruum.system', 'on', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, \
                 target_id, data) values ($1, $2, 'tenant.updated', 'user', $3, 'tenant', \
                 $2::text, '{\"app_slug\": \"ws-abc123\"}'::jsonb)",
            )
            .bind(Uuid::now_v7())
            .bind(slug.home_tenant_id)
            .bind(slug.id)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        // A team space named like a generated name is not a personal space.
        let team = a
            .tenants
            .create_team(&Actor::user(custom.id), "Mari Tamm's space".into())
            .await
            .unwrap();

        sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();

        assert_eq!(name_of(&a, neeme1.home_tenant_id).await, "Neeme Praks");
        assert_eq!(name_of(&a, neeme2.home_tenant_id).await, "Neeme Praks");
        assert_eq!(
            name_of(&a, longp.home_tenant_id).await,
            personal_tenant_name(long)
        );
        assert_eq!(name_of(&a, custom.home_tenant_id).await, "Mari's garden");
        assert_eq!(name_of(&a, custom2.home_tenant_id).await, "Someone's space");
        assert_eq!(name_of(&a, team.id).await, "Mari Tamm's space");
        assert_eq!(name_of(&a, back.home_tenant_id).await, "Liis Kuusk's space");
        assert_eq!(name_of(&a, policy.home_tenant_id).await, "Peeter Puu");
        assert_eq!(name_of(&a, slug.home_tenant_id).await, "Kati Karu");

        // Once: a person who then names the space like the old form keeps it, because the
        // migration runs once; and running the SQL again changes nothing else.
        set_name(&pool, neeme1.home_tenant_id, "Neeme's archive").await;
        sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();
        assert_eq!(name_of(&a, neeme1.home_tenant_id).await, "Neeme's archive");
        assert_eq!(name_of(&a, neeme2.home_tenant_id).await, "Neeme Praks");
    }
}

/// Card PLAN-2 (Kimi review, finding 1): a limit lock takes no connection of the core pool, so
/// a plan change, which holds it while it counts on the core pool, works with a core pool of
/// one connection.
#[sqlx::test(migrations = "../../migrations")]
async fn a_limit_lock_needs_no_core_connection(
    opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    use std::time::Duration;
    let pool = crate::identity::tests::test_pool(opts.max_connections(1), connect).await;
    let a = crate::identity::tests::postgres(pool.clone());
    let solo = user(&a, "solo").await;
    let tenant = solo.home_tenant_id;
    let c = ctx(tenant, solo.id);
    let hold = a.tenants.hold_limits(tenant).await.unwrap();
    // Counting on the core pool while the lock is held.
    let usage = tokio::time::timeout(Duration::from_secs(10), a.tenants.usage_of(tenant))
        .await
        .expect("the core pool has its connection")
        .unwrap();
    assert_eq!(usage.members, 1);
    let entry = crate::audit::NewAuditEntry::new("platform.plan_changed")
        .target("tenant", tenant)
        .data(serde_json::json!({}));
    tokio::time::timeout(
        Duration::from_secs(10),
        a.tenants
            .set_plan_audited(&c, hold, Plan::Personal, None, entry),
    )
    .await
    .expect("the change ends")
    .unwrap();
    assert_eq!(a.tenants.find(tenant).await.unwrap().plan, Plan::Personal);
    crate::identity::tests::close_test_pool(pool).await;
}

/// The limit lock on Postgres with real concurrency (review of PLAN-2, required changes 1 and
/// 4; Kimi review of PLAN-2, finding 2): a wait that ends is a retryable `409`, a hold waits for
/// a hold and reads the plan written under it, holders that count and write never end over the
/// limit of a smaller plan, and the waiters of one tenant leave room for the holds of another.
mod limit_locks {
    use super::*;
    use crate::identity::tests::postgres;
    use crate::tenants::hold;
    use std::time::Duration;

    fn plan_entry(tenant: TenantId) -> crate::audit::NewAuditEntry {
        crate::audit::NewAuditEntry::new("platform.plan_changed")
            .target("tenant", tenant)
            .data(serde_json::json!({}))
    }

    /// A transaction of the system with a short `lock_timeout`, as the one-transaction lockers
    /// (agents, members, file commits) run them, but with a wait that ends soon.
    async fn short_wait(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("set local lock_timeout = '200ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_lock_wait_that_ends_is_a_retryable_conflict(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let solo = user(&a, "solo").await;
        let tenant = solo.home_tenant_id;
        let held = a.tenants.hold_limits(tenant).await.unwrap();
        for storage in [false, true] {
            let mut tx = short_wait(&pool).await;
            let e = if storage {
                hold::lock_for_storage(&mut tx, tenant).await.unwrap_err()
            } else {
                hold::lock_for_count(&mut tx, tenant)
                    .await
                    .map(|_| ())
                    .unwrap_err()
            };
            assert_eq!(e.http_status(), 409, "storage {storage}: {e:?}");
            let api = e.to_api();
            assert_eq!(api.retry_after, Some(5), "storage {storage}");
            tx.rollback().await.unwrap();
        }
        drop(held);
        // Free again: the same locks are taken at once.
        let mut tx = short_wait(&pool).await;
        assert_eq!(
            hold::lock_for_count(&mut tx, tenant).await.unwrap(),
            Plan::Free
        );
        tx.rollback().await.unwrap();
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_hold_waits_for_a_hold_and_reads_the_plan_under_it(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let owner = user(&a, "owner").await;
        let team = a
            .tenants
            .create_team(&Actor::user(owner.id), "Holds".into())
            .await
            .unwrap();
        let first = a.tenants.hold_limits(team.id).await.unwrap();
        assert_eq!(first.plan, Plan::Team);
        let (tenants, t) = (a.tenants.clone(), team.id);
        let second = tokio::spawn(async move { tenants.hold_limits(t).await.map(|h| h.plan) });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!second.is_finished(), "a second hold waits for the first");
        a.tenants
            .set_plan_audited(
                &ctx(team.id, owner.id),
                first,
                Plan::Personal,
                None,
                plan_entry(team.id),
            )
            .await
            .unwrap();
        let plan = tokio::time::timeout(Duration::from_secs(10), second)
            .await
            .expect("the second hold goes on")
            .unwrap()
            .unwrap();
        assert_eq!(
            plan,
            Plan::Personal,
            "the plan written under the first hold"
        );
    }

    /// A counted item of the test (a table of its own), with a limit by plan: holders count and
    /// insert under a [`LimitHold`] as apps, databases and branches do, while a move to a smaller
    /// plan counts and writes under its own.
    fn item_limit(plan: Plan) -> i64 {
        if plan == Plan::Personal { 2 } else { 6 }
    }

    async fn items(pool: &sqlx::PgPool, tenant: TenantId) -> i64 {
        sqlx::query_scalar("select count(*) from plan2_items where tenant_id = $1")
            .bind(tenant)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn holders_that_count_and_a_smaller_plan_never_end_over_the_limit(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        sqlx::query("create table plan2_items (tenant_id uuid not null, id uuid not null)")
            .execute(&pool)
            .await
            .unwrap();
        for round in 0..6u64 {
            let owner = user(&a, &format!("owner{round}")).await;
            let team = a
                .tenants
                .create_team(&Actor::user(owner.id), "Race".into())
                .await
                .unwrap();
            let mut tasks: Vec<tokio::task::JoinHandle<crate::error::Result<bool>>> = Vec::new();
            for _ in 0..5 {
                let (tenants, pool, t) = (a.tenants.clone(), pool.clone(), team.id);
                tasks.push(tokio::spawn(async move {
                    let hold = tenants.hold_limits(t).await?;
                    if items(&pool, t).await >= item_limit(hold.plan) {
                        return Ok(false);
                    }
                    // Room for the other side to run between the count and the write.
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    sqlx::query("insert into plan2_items (tenant_id, id) values ($1, $2)")
                        .bind(t)
                        .bind(Uuid::now_v7())
                        .execute(&pool)
                        .await?;
                    drop(hold);
                    Ok(true)
                }));
            }
            let (tenants, pool2, c) = (a.tenants.clone(), pool.clone(), ctx(team.id, owner.id));
            let change = tokio::spawn(async move {
                // Started with the holders, after a few of them.
                tokio::time::sleep(Duration::from_millis(5 * round)).await;
                let hold = tenants.hold_limits(c.tenant).await?;
                if items(&pool2, c.tenant).await > item_limit(Plan::Personal) {
                    return Ok(false);
                }
                tenants
                    .set_plan_audited(&c, hold, Plan::Personal, None, plan_entry(c.tenant))
                    .await
                    .map(|_| true)
            });
            for t in tasks {
                t.await.unwrap().unwrap();
            }
            let changed = change.await.unwrap().unwrap();
            let plan = a.tenants.find(team.id).await.unwrap().plan;
            assert_eq!(plan == Plan::Personal, changed);
            let n = items(&pool, team.id).await;
            assert!(
                n <= item_limit(plan),
                "round {round}: {n} items on {plan:?}"
            );
        }
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_waiters_of_one_tenant_leave_room_for_another(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let busy = user(&a, "busy").await.home_tenant_id;
        let other = user(&a, "other").await.home_tenant_id;
        let held = a.tenants.hold_limits(busy).await.unwrap();
        // More waiters than the store has places for limit locks.
        let waiters: Vec<_> = (0..crate::tenants::postgres::LIMIT_LOCK_CONNECTIONS + 4)
            .map(|_| {
                let tenants = a.tenants.clone();
                tokio::spawn(async move { tenants.hold_limits(busy).await.map(|h| h.plan) })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let theirs = tokio::time::timeout(Duration::from_secs(3), a.tenants.hold_limits(other))
            .await
            .expect("another tenant gets its hold at once")
            .unwrap();
        assert_eq!(theirs.plan, Plan::Free);
        drop(theirs);
        assert!(waiters.iter().all(|w| !w.is_finished()), "they wait");
        drop(held);
        for w in waiters {
            let plan = tokio::time::timeout(Duration::from_secs(15), w)
                .await
                .expect("each waiter gets its turn")
                .unwrap()
                .unwrap();
            assert_eq!(plan, Plan::Free);
        }
    }

    /// Card CORE-3, backlog T-332 (design 12.7): migration 0054 dropped the plan gate of
    /// migration 0044. The previous release (3ab39b5a, run 39) still sets `ruum.plan_change` in
    /// its plan change; that transaction works as before, and so does this release's, which no
    /// longer sets it. The gate that stays is the one in the code (`admin::plan`).
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_plan_change_of_both_releases_works_without_the_plan_gate(pool: sqlx::PgPool) {
        let a = postgres(pool.clone());
        let owner = user(&a, "owner").await;
        let team = a
            .tenants
            .create_team(&Actor::user(owner.id), "Two releases".into())
            .await
            .unwrap();
        assert_eq!(team.plan, Plan::Team);
        let left: i64 = sqlx::query_scalar(
            "select (select count(*) from pg_trigger where tgname = 'tenants_plan_gate') \
             + (select count(*) from pg_proc where proname = 'ruum_tenant_plan_gate')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "the trigger and its function are gone");
        // The statements of 3ab39b5a's `set_plan_audited`, in the tenant's transaction.
        let mut tx = pool.begin().await.unwrap();
        for sql in [
            "select set_config('ruum.tenant_id', $1::text, true)",
            "select 1 from tenants where id = $1::uuid for no key update",
            "select set_config('ruum.plan_change', 'gated', true) where $1::text is not null",
            "update tenants set plan = 'personal', updated_at = now() where id = $1::uuid",
        ] {
            sqlx::query(sql)
                .bind(team.id.to_string())
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        tx.commit().await.unwrap();
        assert_eq!(a.tenants.find(team.id).await.unwrap().plan, Plan::Personal);
        // This release.
        let hold = a.tenants.hold_limits(team.id).await.unwrap();
        a.tenants
            .set_plan_audited(
                &ctx(team.id, owner.id),
                hold,
                Plan::Free,
                None,
                plan_entry(team.id),
            )
            .await
            .unwrap();
        assert_eq!(a.tenants.find(team.id).await.unwrap().plan, Plan::Free);
    }
}

/// Kimi's TREE1-AUTH-1: a resume reads the agent, then the owner is removed and comes back by an
/// invitation, and only then the resume gets the limit lock. The agent stays off for good.
#[sqlx::test(migrations = "../../migrations")]
async fn a_resume_after_a_return_stays_refused(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let (tid, mc) = (t.tenant.id, ctx(t.tenant.id, t.member.id));
    let agent = NewAgent {
        name: "paused".into(),
        description: None,
        scope: AgentScope {
            subtree: None,
            max_role: Role::Edit,
            expires_at: None,
            budget: Budget::default(),
        },
    };
    let id = a.agents.register(&mc, agent).await.unwrap().id;
    a.agents.set_disabled(&mc, id, true).await.unwrap();
    // The removal and the return in one transaction: the membership is there after both.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    hold::lock_for_count(&mut tx, tid).await.unwrap();
    let agents = a.agents.clone();
    let resume = tokio::spawn(async move { agents.set_disabled(&mc, id, false).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!resume.is_finished(), "the resume waits for the lock");
    sqlx::query(
        "update agents set disabled_reason = 'owner_left' where tenant_id = $1 and id = $2",
    )
    .bind(tid)
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(code(resume.await.unwrap()), ErrorCode::PermissionDenied);
    assert_eq!(
        code(a.agents.authenticate(tid, id).await),
        ErrorCode::AgentDisabled
    );
}

/// Concurrent tenant updates serialize on the tenant row so name changes, policy changes, and
/// `members_can_share` relationship updates stay consistent.
async fn concurrent_tenant_updates_keep_policy_and_tuples(a: Area) {
    let t = team(&a).await;
    let tid = t.tenant.id;
    let oc = ctx(tid, t.owner.id);
    let policy_task = {
        let tenants = a.tenants.clone();
        let oc = oc.clone();
        tokio::spawn(async move {
            tenants
                .update(
                    &oc,
                    None,
                    Some(TenantPolicyChange {
                        allow_guests: Some(false),
                        members_can_share: Some(false),
                        ..TenantPolicyChange::default()
                    }),
                )
                .await
        })
    };
    let rename_task = {
        let tenants = a.tenants.clone();
        let oc = oc.clone();
        tokio::spawn(async move { tenants.update(&oc, Some("Renamed".into()), None).await })
    };
    policy_task.await.unwrap().unwrap();
    rename_task.await.unwrap().unwrap();
    let after = a.tenants.find(tid).await.unwrap();
    assert_eq!(after.name, "Renamed");
    assert!(!after.policy.allow_guests);
    assert!(!after.policy.members_can_share);
    let tuples = a.tenant_tuples(tid).await;
    assert!(
        !tuples.iter().any(|x| x.starts_with("members_can_share@")),
        "{tuples:?}"
    );
}

#[tokio::test]
async fn memory_concurrent_tenant_updates_keep_policy_and_tuples() {
    concurrent_tenant_updates_keep_policy_and_tuples(crate::identity::tests::memory()).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_concurrent_tenant_updates_keep_policy_and_tuples(pool: sqlx::PgPool) {
    concurrent_tenant_updates_keep_policy_and_tuples(crate::identity::tests::postgres(pool)).await;
}

/// `PgTenantStore::update` locks the tenant row (`for no key update`) before reading `settings`,
/// so an update that begins while another transaction changes the policy reads the committed
/// policy and preserves both Postgres and SpiceDB state.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_update_locks_the_tenant_row(pool: sqlx::PgPool) {
    let a = crate::identity::tests::postgres(pool.clone());
    let t = team(&a).await;
    let tid = t.tenant.id;
    let oc = ctx(tid, t.owner.id);

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    hold::lock_for_count(&mut tx, tid).await.unwrap();

    let tenants = a.tenants.clone();
    let oc2 = oc.clone();
    let rename =
        tokio::spawn(async move { tenants.update(&oc2, Some("Renamed".into()), None).await });
    email_grants::waits_for_a_lock(&pool, 1).await;
    assert!(!rename.is_finished(), "update waits for the tenant lock");

    let mut closed = t.tenant.policy.clone();
    closed.allow_guests = false;
    closed.members_can_share = false;
    sqlx::query("update tenants set settings = $2, updated_at = now() where id = $1")
        .bind(tid)
        .bind(serde_json::to_value(&closed).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let ups = relations::members_can_share(tid, false);
    crate::identity::postgres::enqueue(&mut tx, tid, &ups)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let updated = rename.await.unwrap().unwrap();
    assert_eq!(updated.name, "Renamed");
    assert!(!updated.policy.allow_guests);
    assert!(!updated.policy.members_can_share);
    let stored = a.tenants.find(tid).await.unwrap();
    assert_eq!(stored.name, "Renamed");
    assert!(!stored.policy.allow_guests);
    assert!(!stored.policy.members_can_share);
    let tuples = a.tenant_tuples(tid).await;
    assert!(
        !tuples.iter().any(|x| x.starts_with("members_can_share@")),
        "{tuples:?}"
    );
}

/// `PgTenantStore::update` works on a pool of one connection: it takes no second one while its
/// transaction is open.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_update_works_on_one_connection(pool: sqlx::PgPool) {
    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let a = crate::identity::tests::postgres(one.clone());
    let t = team(&a).await;
    let change = TenantPolicyChange {
        members_can_share: Some(false),
        ..TenantPolicyChange::default()
    };
    let updated = a
        .tenants
        .update(
            &ctx(t.tenant.id, t.owner.id),
            Some("One".into()),
            Some(change),
        )
        .await
        .unwrap();
    assert_eq!(updated.name, "One");
    assert!(!updated.policy.members_can_share);
    drop(a);
    one.close().await;
}
