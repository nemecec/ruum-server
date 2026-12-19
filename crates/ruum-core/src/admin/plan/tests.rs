//! The plan change (card PLAN-ADMIN) on the in-memory services, and the pure checks of lower
//! and exceeded limits. The Postgres transaction of change and audit entry is tested in
//! `tenants::tests` (`a_plan_change_carries_its_audit_entry`); the HTTP faces in `ruum-api`.

use super::*;
use crate::admin::tests::{admins, login, signed_in, unique};
use crate::admin::{get_tenant, require_platform_admin};
use crate::agents::{AgentScope, NewAgent};
use crate::audit::AuditQuery;
use crate::audit::events::ClientInfo;
use crate::authz::Role;
use crate::tenants::EngineDatabaseUsage;

fn agent(name: &str) -> NewAgent {
    NewAgent {
        name: name.into(),
        description: None,
        scope: AgentScope {
            subtree: None,
            max_role: Role::Manage,
            expires_at: None,
            budget: Default::default(),
        },
    }
}

fn req(plan: Plan, reason: &str, confirm: bool) -> PlanRequest {
    PlanRequest {
        plan,
        reason: reason.into(),
        confirm_lower_limits: confirm,
    }
}

fn hint(e: &Error) -> Option<&str> {
    match e {
        Error::Api(api) => api.hint.as_deref(),
        _ => None,
    }
}

fn details(e: &Error) -> Value {
    match e {
        Error::Api(api) => api.details.as_deref().cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn names(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["limit"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_larger_plan_lowers_only_what_it_caps() {
    for members in [1, 4] {
        assert_eq!(lower_limits(Plan::Personal, Plan::Team, members), vec![]);
        assert_eq!(lower_limits(Plan::Team, Plan::Team, members), vec![]);
        // Free keeps versions for 30 days without a count; the larger plans keep them longer
        // but at most 100 or 500 per file: a file with more versions loses some at its next
        // save, so the count is a lower limit (design 4.3).
        assert_eq!(
            lower_limits(Plan::Free, Plan::Personal, members),
            vec![LowerLimit {
                limit: "version_count",
                from: Value::Null,
                to: json!(100)
            }]
        );
        assert_eq!(
            names(
                &json!({ "l": lower_limits(Plan::Free, Plan::Team, members) }),
                "l"
            ),
            ["version_count"]
        );
    }
}

#[test]
fn a_smaller_plan_names_each_lower_limit() {
    let lower = lower_limits(Plan::Team, Plan::Free, 3);
    let by = |n: &str| lower.iter().find(|l| l.limit == n).cloned();
    let apps = by("apps").expect("apps");
    assert_eq!((apps.from, apps.to), (json!(50), json!(3)));
    let members = by("members").expect("members");
    assert_eq!(
        (members.from, members.to),
        (Value::Null, json!(1)),
        "no limit, then 1"
    );
    assert_eq!(by("app_always_on").unwrap().to, json!(false));
    // Team values grow per member: 3 members have 30 agents.
    assert_eq!(by("agents").unwrap().from, json!(30));
    assert!(by("version_days").is_some() && by("app_memory_mb").is_some());
    // The trash keeps 30 days on both: not lower.
    assert!(by("trash_days").is_none());
    // Personal to free: no member limit change (1 and 1), and no always-on.
    let lower = lower_limits(Plan::Personal, Plan::Free, 1);
    assert!(
        lower
            .iter()
            .all(|l| l.limit != "members" && l.limit != "app_always_on")
    );
    assert!(lower.iter().any(|l| l.limit == "apps"));
}

#[test]
fn only_counts_over_a_lower_limit_refuse() {
    let c = Counts {
        apps: 12,
        usage_members: 2,
        agents: 4,
        storage_bytes: 1,
        databases: DatabaseUsage {
            postgres: EngineDatabaseUsage {
                count: 11,
                size_bytes: 0,
            },
            sqlite: EngineDatabaseUsage::default(),
            branches: 0,
        },
    };
    let over = over_limits(Plan::Team, Plan::Personal, &c);
    let names: Vec<&str> = over.iter().map(|o| o.limit).collect();
    assert_eq!(names, ["members", "databases.postgres.count", "apps"]);
    assert_eq!(
        over.iter().find(|o| o.limit == "apps"),
        Some(&OverLimit {
            limit: "apps",
            used: 12,
            max: 10
        })
    );
    // At the limit is not over.
    let at = Counts {
        apps: 10,
        usage_members: 1,
        agents: 10,
        databases: DatabaseUsage::default(),
        ..c
    };
    assert_eq!(over_limits(Plan::Team, Plan::Personal, &at), vec![]);
    // A space already over a limit that does not get lower: an upgrade goes through.
    assert_eq!(
        over_limits(Plan::Free, Plan::Personal, &Counts { apps: 50, ..at }),
        vec![]
    );
}

/// Card PLAN-ADMIN: an upgrade applies at once, a downgrade over a limit is refused, a
/// downgrade with lower limits needs the confirmation, and each change has its audit entry.
#[tokio::test]
async fn plan_changes_apply_at_once_and_are_audited() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let admin = require_platform_admin(&s, &a, &neeme).await.unwrap();
    let mari = s
        .identity
        .upsert_from_login(&login(
            &unique("mari"),
            &format!("{}@example.test", unique("mari")),
        ))
        .await
        .unwrap();
    let home = mari.home_tenant_id;
    let other = s
        .identity
        .get_user(admin.user)
        .await
        .unwrap()
        .home_tenant_id;
    let ctx = Context {
        tenant: home,
        actor: Actor::user(mari.id),
        scope: None,
        idempotency_key: None,
    };
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);

    // The free plan allows two agents.
    let one = s.agents.register(&ctx, agent("one")).await.unwrap();
    s.agents.register(&ctx, agent("two")).await.unwrap();
    let e = s.agents.register(&ctx, agent("three")).await.unwrap_err();
    assert_eq!(e.http_status(), 403, "{e:?}");

    // Upgrade: only the version count gets lower (Free has none), so it needs the
    // confirmation; then the agent limit applies at once.
    let client = ClientInfo {
        ip: Some("192.0.2.7".into()),
        user_agent: Some("test".into()),
    };
    let e = set_plan(&s, &admin, home, req(Plan::Personal, "x", false), &client)
        .await
        .unwrap_err();
    assert_eq!(hint(&e), Some("plan_lower_limits"));
    assert_eq!(names(&details(&e), "lower"), ["version_count"]);
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "  paying customer  ", true),
        &client,
    )
    .await
    .unwrap();
    assert_eq!(t.plan, Plan::Personal);
    assert_eq!(
        get_tenant(&s, &admin, home).await.unwrap().plan,
        Plan::Personal
    );
    s.agents.register(&ctx, agent("three")).await.unwrap();
    // The other space did not change.
    assert_eq!(s.tenants.find(other).await.unwrap().plan, Plan::Free);

    // The same plan again: nothing changes, no second entry.
    set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "retry", false),
        &client,
    )
    .await
    .unwrap();

    // Back to free: three agents are over the limit of two, so the change is refused,
    // confirmed or not.
    for confirm in [false, true] {
        let e = set_plan(&s, &admin, home, req(Plan::Free, "ended", confirm), &client)
            .await
            .unwrap_err();
        assert_eq!(e.http_status(), 409);
        assert_eq!(hint(&e), Some("plan_over_limits"));
        let d = details(&e);
        assert_eq!(
            d["over"],
            json!([{ "limit": "agents", "used": 3, "max": 2 }])
        );
    }
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Personal);

    // With two agents: the lower limits need the confirmation.
    s.agents.set_disabled(&ctx, one.id, true).await.unwrap();
    let e = set_plan(&s, &admin, home, req(Plan::Free, "ended", false), &client)
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e), Some("plan_lower_limits"));
    let lower = names(&details(&e), "lower");
    assert!(lower.contains(&"apps".to_string()), "{lower:?}");
    assert!(lower.contains(&"version_days".to_string()), "{lower:?}");
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Personal);
    let t = set_plan(&s, &admin, home, req(Plan::Free, "ended", true), &client)
        .await
        .unwrap();
    assert_eq!(t.plan, Plan::Free);

    // Mari's audit log: two entries, newest first, with the admin as the actor and no personal
    // data of the admin.
    let page = s
        .audit
        .list(
            &ctx,
            AuditQuery {
                action: Some(PLAN_CHANGED.into()),
                ..AuditQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2, "{:?}", page.items);
    let (down, up) = (&page.items[0], &page.items[1]);
    assert_eq!(up.actor, Actor::user(admin.user));
    assert_eq!(up.target_type.as_deref(), Some("tenant"));
    assert_eq!(up.target_id, Some(home.to_string()));
    assert_eq!(up.data["before"], "free");
    assert_eq!(up.data["after"], "personal");
    assert_eq!(up.data["plan"], "personal");
    assert_eq!(up.data["reason"], "paying customer");
    assert_eq!(
        up.data["lower_limits"],
        json!([{ "limit": "version_count", "from": null, "to": 100 }])
    );
    assert!(up.data["admin_role_in_tenant"].is_null());
    assert_eq!((up.ip.as_deref(), up.user_agent.as_deref()), (None, None));
    assert!(!up.data.to_string().contains(&sub));
    assert_eq!(down.data["before"], "personal");
    assert_eq!(down.data["after"], "free");
    assert!(
        names(&down.data, "lower_limits").contains(&"apps".to_string()),
        "{:?}",
        down.data
    );
    // The other space's log has no entry.
    let theirs = s
        .audit
        .list(
            &Context {
                tenant: other,
                actor: Actor::user(admin.user),
                scope: None,
                idempotency_key: None,
            },
            AuditQuery {
                action: Some("platform.".into()),
                ..AuditQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(theirs.items.is_empty(), "{:?}", theirs.items);
}

#[tokio::test]
async fn bad_plan_changes_change_nothing() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let mut admin = require_platform_admin(&s, &a, &neeme).await.unwrap();
    let home = s
        .identity
        .get_user(admin.user)
        .await
        .unwrap()
        .home_tenant_id;
    for reason in ["   ", "line\nbreak", &"x".repeat(REASON_MAX + 1)[..]] {
        let e = set_plan(
            &s,
            &admin,
            home,
            req(Plan::Team, reason, false),
            &ClientInfo::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.http_status(), 422, "{reason:?}");
    }
    let e = set_plan(
        &s,
        &admin,
        TenantId::new(),
        req(Plan::Team, "x", false),
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.http_status(), 404);
    // An old sign-in reads but does not change.
    admin.signed_in_at = crate::now() - time::Duration::minutes(WRITE_SIGN_IN_MINUTES + 1);
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Team, "x", false),
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(hint(&e), Some("platform_admin_sign_in_again"));
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
    // The admin's own space, with a recent sign-in: allowed, and the entry names the role.
    admin.signed_in_at = crate::now();
    set_plan(
        &s,
        &admin,
        home,
        req(Plan::Team, "staging", true),
        &ClientInfo::default(),
    )
    .await
    .unwrap();
    let page = s
        .audit
        .list(
            &Context {
                tenant: home,
                actor: Actor::user(admin.user),
                scope: None,
                idempotency_key: None,
            },
            AuditQuery {
                action: Some(PLAN_CHANGED.into()),
                ..AuditQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].data["admin_role_in_tenant"], "owner");
}

/// The store refuses a write whose plan changed since the check (`409`, hint `plan_changed`),
/// and writes nothing.
#[tokio::test]
async fn a_stale_plan_is_a_conflict() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let user = neeme.user().unwrap();
    let home = s.identity.get_user(user).await.unwrap().home_tenant_id;
    let ctx = Context {
        tenant: home,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    };
    let e = s
        .tenants
        .set_plan_audited(
            &ctx,
            Plan::Personal,
            Plan::Team,
            NewAuditEntry::new(PLAN_CHANGED).data(json!({})),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e), Some("plan_changed"));
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
}
