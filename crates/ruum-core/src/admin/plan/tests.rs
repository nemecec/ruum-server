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

fn req(plan: Plan, reason: &str, confirmation: Option<&str>) -> PlanRequest {
    PlanRequest {
        plan,
        reason: reason.into(),
        confirmation: confirmation.map(Into::into),
    }
}

/// `details.confirmation` of a refusal `plan_lower_limits`.
fn confirmation(e: &Error) -> String {
    assert_eq!(hint(e), Some("plan_lower_limits"), "{e:?}");
    details(e)["confirmation"].as_str().unwrap().to_string()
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
        guest_agents: 0,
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
    let e = set_plan(&s, &admin, home, req(Plan::Personal, "x", None), &client)
        .await
        .unwrap_err();
    assert_eq!(hint(&e), Some("plan_lower_limits"));
    assert_eq!(names(&details(&e), "lower"), ["version_count"]);
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
    let c = confirmation(&e);
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "  paying customer  ", Some(&c)),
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
        req(Plan::Personal, "retry", None),
        &client,
    )
    .await
    .unwrap();

    // Back to free: three agents are over the limit of two, so the change is refused,
    // confirmed or not.
    for confirm in [None, Some("anything")] {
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
    let e = set_plan(&s, &admin, home, req(Plan::Free, "ended", None), &client)
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e), Some("plan_lower_limits"));
    let lower = names(&details(&e), "lower");
    assert!(lower.contains(&"apps".to_string()), "{lower:?}");
    assert!(lower.contains(&"version_days".to_string()), "{lower:?}");
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Personal);
    let c = confirmation(&e);
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Free, "ended", Some(&c)),
        &client,
    )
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
            req(Plan::Team, reason, None),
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
        req(Plan::Team, "x", None),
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
        req(Plan::Team, "x", None),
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
        req(
            Plan::Team,
            "staging",
            Some(&confirmation_of(
                Plan::Free,
                Plan::Team,
                &lower_limits(Plan::Free, Plan::Team, 1),
            )),
        ),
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
    let hold = s.tenants.hold_limits(home).await.unwrap();
    let e = s
        .tenants
        .set_plan_audited(
            &ctx,
            hold.with_plan(Plan::Personal),
            Plan::Team,
            None,
            NewAuditEntry::new(PLAN_CHANGED).data(json!({})),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e), Some("plan_changed"));
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
}

#[test]
fn a_confirmation_names_the_plans_and_the_list() {
    let free_personal = lower_limits(Plan::Free, Plan::Personal, 1);
    let c = confirmation_of(Plan::Free, Plan::Personal, &free_personal);
    assert_eq!(c.len(), 64);
    assert_eq!(
        c,
        confirmation_of(Plan::Free, Plan::Personal, &free_personal),
        "the same change has the same value"
    );
    // Another plan before the change, another plan, or another list: another value.
    assert_ne!(
        c,
        confirmation_of(Plan::Team, Plan::Personal, &free_personal)
    );
    assert_ne!(c, confirmation_of(Plan::Free, Plan::Team, &free_personal));
    assert_ne!(
        confirmation_of(
            Plan::Team,
            Plan::Free,
            &lower_limits(Plan::Team, Plan::Free, 1)
        ),
        confirmation_of(
            Plan::Team,
            Plan::Free,
            &lower_limits(Plan::Team, Plan::Free, 3)
        ),
        "team limits grow per member, so the list and its value do"
    );
}

/// Independent Kimi review of PLAN-ADMIN, finding 2: a confirmation is bound to the list the
/// admin saw. When another admin changes the plan between the refusal and the confirmed
/// retry, the old confirmation is refused with the new list, and nothing changes.
#[tokio::test]
async fn a_stale_confirmation_shows_the_new_list() {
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
    let client = ClientInfo::default();
    // Admin 1 asks for Personal and is shown only the version count.
    let e = set_plan(&s, &admin, home, req(Plan::Personal, "pays", None), &client)
        .await
        .unwrap_err();
    assert_eq!(names(&details(&e), "lower"), ["version_count"]);
    let seen = confirmation(&e);
    // Admin 2 moves the space to Team first.
    let e = set_plan(&s, &admin, home, req(Plan::Team, "team", None), &client)
        .await
        .unwrap_err();
    let c = confirmation(&e);
    set_plan(&s, &admin, home, req(Plan::Team, "team", Some(&c)), &client)
        .await
        .unwrap();
    // Admin 1's confirmation of Free to Personal does not confirm Team to Personal.
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "pays", Some(&seen)),
        &client,
    )
    .await
    .unwrap_err();
    assert_eq!(e.http_status(), 409);
    let lower = names(&details(&e), "lower");
    for l in ["storage_bytes", "apps", "version_days", "version_count"] {
        assert!(lower.contains(&l.to_string()), "{l}: {lower:?}");
    }
    let fresh = confirmation(&e);
    assert_ne!(fresh, seen);
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Team);
    // A made-up value is refused the same way.
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "pays", Some("yes")),
        &client,
    )
    .await
    .unwrap_err();
    assert_eq!(confirmation(&e), fresh);
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Team);
    // The value of the list now shown confirms it.
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "pays", Some(&fresh)),
        &client,
    )
    .await
    .unwrap();
    assert_eq!(t.plan, Plan::Personal);
}

/// The static-site object store of [`with_sites`]: the in-memory store whose listings add
/// `extra` bytes to each object, or fail, and are counted.
#[derive(Debug)]
struct Sites {
    inner: std::sync::Arc<dyn object_store::ObjectStore>,
    extra: std::sync::atomic::AtomicU64,
    fail: std::sync::atomic::AtomicBool,
    lists: std::sync::atomic::AtomicUsize,
}

impl std::fmt::Display for Sites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sites({})", self.inner)
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for Sites {
    async fn put_opts(
        &self,
        location: &object_store::path::Path,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &object_store::path::Path,
        opts: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &object_store::path::Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: futures::stream::BoxStream<
            'static,
            object_store::Result<object_store::path::Path>,
        >,
    ) -> futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
        use futures::StreamExt;
        use std::sync::atomic::Ordering;
        self.lists.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return futures::stream::iter([Err(object_store::Error::Generic {
                store: "test",
                source: "the object store does not answer".into(),
            })])
            .boxed();
        }
        let extra = self.extra.load(Ordering::SeqCst);
        self.inner
            .list(prefix)
            .map(move |m| {
                m.map(|mut m| {
                    m.size = m.size.saturating_add(extra);
                    m
                })
            })
            .boxed()
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// In-memory services whose static sites are in a [`Sites`] store.
fn with_sites() -> (Services, std::sync::Arc<Sites>) {
    let mut s = Services::in_memory();
    let store = std::sync::Arc::new(Sites {
        inner: s.apps.sites().object_store(),
        extra: Default::default(),
        fail: Default::default(),
        lists: Default::default(),
    });
    let mut deps = s.apps.deps().clone();
    deps.sites = crate::apps::static_site::StaticSites::new(store.clone());
    s.apps = std::sync::Arc::new(crate::apps::AppService::new(deps));
    (s, store)
}

/// A platform admin and a space (Mari's), on `s`.
async fn admin_and_space(s: &Services) -> (PlatformAdmin, TenantId, Context) {
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(s, &login(&sub, &format!("{sub}@example.test"))).await;
    let admin = require_platform_admin(s, &a, &neeme).await.unwrap();
    let mari = s
        .identity
        .upsert_from_login(&login(
            &unique("mari"),
            &format!("{}@example.test", unique("mari")),
        ))
        .await
        .unwrap();
    let ctx = Context {
        tenant: mari.home_tenant_id,
        actor: Actor::user(mari.id),
        scope: None,
        idempotency_key: None,
    };
    (admin, mari.home_tenant_id, ctx)
}

/// Review of PLAN-ADMIN, required change 2 (a): the objects of static sites count against the
/// storage limit of a smaller plan, as they do against the quota (`static_free_bytes`). The
/// files of the space hold no bytes here: the sites alone are over the limit.
#[tokio::test]
async fn static_sites_alone_can_be_over_a_smaller_plan() {
    use std::sync::atomic::Ordering;
    let (s, sites) = with_sites();
    let (admin, home, ctx) = admin_and_space(&s).await;
    let hold = s.tenants.hold_limits(home).await.unwrap();
    s.tenants
        .set_plan_audited(
            &ctx,
            hold,
            Plan::Personal,
            None,
            NewAuditEntry::new(PLAN_CHANGED).data(json!({})),
        )
        .await
        .unwrap();
    let files = [(
        "index.html".to_string(),
        bytes::Bytes::from_static(b"<p>hi</p>"),
    )];
    s.apps
        .sites()
        .write_site(home, uuid::Uuid::now_v7(), &files, None)
        .await
        .unwrap();
    let free = tenant_limits(Plan::Free, 1).storage_bytes;
    assert_eq!(s.tenants.usage_of(home).await.unwrap().storage_bytes, 0);
    // The site's two objects (a file and the index) list as more than the Free storage.
    sites.extra.store(free as u64, Ordering::SeqCst);
    for confirm in [None, Some("anything")] {
        let e = set_plan(
            &s,
            &admin,
            home,
            req(Plan::Free, "ended", confirm),
            &ClientInfo::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.http_status(), 409);
        assert_eq!(hint(&e), Some("plan_over_limits"));
        let over = details(&e)["over"].clone();
        assert_eq!(names(&json!({ "o": over }), "o"), ["storage_bytes"]);
        assert_eq!(over[0]["max"], json!(free));
        assert!(over[0]["used"].as_i64().unwrap() > 2 * free, "{over}");
    }
    assert!(sites.lists.load(Ordering::SeqCst) >= 2);
    // A store that does not answer refuses the smaller plan too (closed, not open).
    sites.fail.store(true, Ordering::SeqCst);
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Free, "ended", None),
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    assert!(e.http_status() >= 500, "{e:?}");
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Personal);
    // With the sites within the limit, the smaller plan needs only the confirmation.
    sites.fail.store(false, Ordering::SeqCst);
    sites.extra.store(0, Ordering::SeqCst);
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Free, "ended", None),
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    let c = confirmation(&e);
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Free, "ended", Some(&c)),
        &ClientInfo::default(),
    )
    .await
    .unwrap();
    assert_eq!(t.plan, Plan::Free);
}

/// Review of PLAN-ADMIN, required change 2 (b), and Kimi round 2: a move from Free lowers only
/// the version count, so it never lists the objects of static sites. A store that does not
/// answer, or holds more than the Free storage, does not block it.
#[tokio::test]
async fn a_larger_plan_never_lists_static_sites() {
    use std::sync::atomic::Ordering;
    let (s, sites) = with_sites();
    let (admin, home, _) = admin_and_space(&s).await;
    let files = [(
        "index.html".to_string(),
        bytes::Bytes::from_static(b"<p>hi</p>"),
    )];
    s.apps
        .sites()
        .write_site(home, uuid::Uuid::now_v7(), &files, None)
        .await
        .unwrap();
    sites.extra.store(
        tenant_limits(Plan::Free, 1).storage_bytes as u64,
        Ordering::SeqCst,
    );
    sites.fail.store(true, Ordering::SeqCst);
    let e = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "pays", None),
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    let c = confirmation(&e);
    let t = set_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "pays", Some(&c)),
        &ClientInfo::default(),
    )
    .await
    .unwrap();
    assert_eq!(t.plan, Plan::Personal);
    assert_eq!(sites.lists.load(Ordering::SeqCst), 0, "no listing");
}

/// Card PLAN-2, T-316: a change that lowers a version limit keeps the version history of the
/// plan before for 30 days. The refusal says so, the audit entry names the date, and a second
/// smaller plan within the grace keeps the first plan's history too.
#[tokio::test]
async fn a_lower_version_limit_keeps_the_history_until_a_stated_date() {
    let s = Services::in_memory();
    let (admin, home, ctx) = admin_and_space(&s).await;
    let client = ClientInfo {
        ip: None,
        user_agent: None,
    };
    let change = |plan: Plan| {
        let (s, admin, client) = (&s, &admin, &client);
        async move {
            let e = set_plan(s, admin, home, req(plan, "test", None), client)
                .await
                .unwrap_err();
            assert_eq!(hint(&e), Some("plan_lower_limits"));
            let d = details(&e);
            let c = confirmation(&e);
            set_plan(s, admin, home, req(plan, "test", Some(&c)), client)
                .await
                .unwrap();
            d
        }
    };
    assert_eq!(s.tenants.version_grace(home).await.unwrap(), None);
    // Free to Personal lowers the version count (none to 100).
    let before = crate::now();
    let d = change(Plan::Personal).await;
    assert_eq!(d["versions_kept_days"], 30);
    let g = s.tenants.version_grace(home).await.unwrap().unwrap();
    assert!(g.until >= before + time::Duration::days(30));
    assert!(g.until <= crate::now() + time::Duration::days(30));
    assert_eq!((g.days, g.count), (Some(30), None), "Free's history");
    let entry = |n: usize| {
        let s = &s;
        let ctx = ctx.clone();
        async move {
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
            assert_eq!(page.items.len(), n, "{:?}", page.items);
            page.items[0].data.clone()
        }
    };
    let data = entry(1).await;
    let until = time::OffsetDateTime::parse(
        data["versions_kept_until"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert!((until - g.until).abs() < time::Duration::seconds(1));
    // Personal to Team lowers nothing: no confirmation, the grace stays.
    set_plan(&s, &admin, home, req(Plan::Team, "test", None), &client)
        .await
        .unwrap();
    assert_eq!(s.tenants.version_grace(home).await.unwrap(), Some(g));
    assert!(entry(2).await.get("versions_kept_until").is_none());
    // Team to Personal within the grace: Team's days, and Free's count (no limit).
    change(Plan::Personal).await;
    let g2 = s.tenants.version_grace(home).await.unwrap().unwrap();
    assert!(g2.until >= g.until);
    assert_eq!((g2.days, g2.count), (Some(365), None));
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Personal);
}

/// Kimi re-check of PLAN-2 on the run 38 main, finding 1: each guest has an agent limit of
/// their own, apart from the tenant's, and a smaller plan checks it too.
#[test]
fn a_guest_over_their_own_agent_limit_refuses() {
    let c = Counts {
        usage_members: 1,
        agents: 0,
        guest_agents: 3,
        ..Counts::default()
    };
    let max = i64::from(guest_agent_limit(Plan::Free));
    assert_eq!(
        over_limits(Plan::Personal, Plan::Free, &c),
        vec![OverLimit {
            limit: "guest_agents",
            used: 3,
            max
        }]
    );
    // At the limit is not over.
    let at = Counts {
        guest_agents: guest_agent_limit(Plan::Free),
        ..c
    };
    assert_eq!(over_limits(Plan::Personal, Plan::Free, &at), vec![]);
    // The guest limit is the allowance of one member, not per member on Team: Team to Personal
    // does not lower it.
    assert!(
        lower_limits(Plan::Team, Plan::Personal, 4)
            .iter()
            .all(|l| l.limit != "guest_agents")
    );
    let lower = lower_limits(Plan::Personal, Plan::Free, 1);
    let g = lower.iter().find(|l| l.limit == "guest_agents").unwrap();
    assert_eq!((g.from.clone(), g.to.clone()), (json!(10), json!(2)));
}

/// A team of an owner and one guest, on Personal; the guest's context.
async fn team_with_guest(s: &Services) -> (PlatformAdmin, TenantId, Context) {
    let (admin, _home, owner_ctx) = admin_and_space(s).await;
    let owner = owner_ctx.actor.effective_user().unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner), "Guests Inc".into())
        .await
        .unwrap();
    let octx = Context {
        tenant: team.id,
        ..owner_ctx
    };
    let guest = s
        .identity
        .upsert_from_login(&login(
            &unique("guest"),
            &format!("{}@example.test", unique("guest")),
        ))
        .await
        .unwrap();
    let (_i, token) = s
        .tenants
        .invite(&octx, guest.email.clone(), MemberRole::Guest, None)
        .await
        .unwrap();
    s.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    let hold = s.tenants.hold_limits(team.id).await.unwrap();
    s.tenants
        .set_plan_audited(
            &octx,
            hold,
            Plan::Personal,
            None,
            NewAuditEntry::new(PLAN_CHANGED).data(json!({})),
        )
        .await
        .unwrap();
    let gctx = Context {
        tenant: team.id,
        actor: Actor::user(guest.id),
        scope: None,
        idempotency_key: None,
    };
    (admin, team.id, gctx)
}

/// Kimi re-check of PLAN-2 on the run 38 main, finding 1, through `set_plan`: a guest with more
/// live agents than the new plan gives one guest blocks the change (no override); at the limit
/// the change goes through with the confirmation.
#[tokio::test]
async fn a_smaller_plan_checks_each_guests_agents() {
    let s = Services::in_memory();
    let (admin, team, gctx) = team_with_guest(&s).await;
    let client = ClientInfo::default();
    let mut ids = Vec::new();
    for i in 0..3 {
        ids.push(
            s.agents
                .register(&gctx, agent(&format!("guest {i}")))
                .await
                .unwrap()
                .id,
        );
    }
    // The tenant's own agents: none (the guest's do not count there).
    assert_eq!(s.tenants.usage_of(team).await.unwrap().agents, 0);
    assert_eq!(s.tenants.most_guest_agents(team).await.unwrap(), 3);
    for confirm in [None, Some("anything")] {
        let e = set_plan(&s, &admin, team, req(Plan::Free, "ended", confirm), &client)
            .await
            .unwrap_err();
        assert_eq!(hint(&e), Some("plan_over_limits"), "{e:?}");
        assert_eq!(
            details(&e)["over"],
            json!([{ "limit": "guest_agents", "used": 3, "max": 2 }])
        );
    }
    assert_eq!(s.tenants.find(team).await.unwrap().plan, Plan::Personal);
    // At the limit: the lower limits need the confirmation, then the change goes through.
    s.agents.set_disabled(&gctx, ids[0], true).await.unwrap();
    let e = set_plan(&s, &admin, team, req(Plan::Free, "ended", None), &client)
        .await
        .unwrap_err();
    assert!(names(&details(&e), "lower").contains(&"guest_agents".to_string()));
    let c = confirmation(&e);
    set_plan(
        &s,
        &admin,
        team,
        req(Plan::Free, "ended", Some(&c)),
        &client,
    )
    .await
    .unwrap();
    assert_eq!(s.tenants.find(team).await.unwrap().plan, Plan::Free);
    // And the guest's limit is the new one at once.
    let e = s
        .agents
        .register(&gctx, agent("one more"))
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 403, "{e:?}");
}

/// Kimi re-check of PLAN-2 on the run 38 main, finding 2: while the gate
/// (`RUUM_PLAN_DOWNGRADES`) is paused, every change with a lower limit is refused before any
/// lock, with nothing written; a change with no lower limit goes through.
#[tokio::test]
async fn a_paused_gate_refuses_every_lower_limit() {
    let s = Services::in_memory();
    let (admin, home, _ctx) = admin_and_space(&s).await;
    let client = ClientInfo::default();
    // From Free: only the version count gets lower, and that is refused too.
    let e = change_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "x", None),
        &client,
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e), Some("plan_downgrades_paused"), "{e:?}");
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Free);
    // Open: the same change asks for its confirmation, then goes through.
    let e = change_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "x", None),
        &client,
        true,
    )
    .await
    .unwrap_err();
    let c = confirmation(&e);
    change_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "x", Some(&c)),
        &client,
        true,
    )
    .await
    .unwrap();
    // Paused: Personal to Team lowers nothing and goes through; back to Personal is refused,
    // also with a confirmation of the open gate.
    change_plan(&s, &admin, home, req(Plan::Team, "x", None), &client, false)
        .await
        .unwrap();
    let e = change_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "x", None),
        &client,
        true,
    )
    .await
    .unwrap_err();
    let c = confirmation(&e);
    let e = change_plan(
        &s,
        &admin,
        home,
        req(Plan::Personal, "x", Some(&c)),
        &client,
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(hint(&e), Some("plan_downgrades_paused"), "{e:?}");
    assert_eq!(s.tenants.find(home).await.unwrap().plan, Plan::Team);
}

#[test]
fn the_gate_setting_is_on_or_paused() {
    assert!(!downgrades_setting(None).unwrap(), "unset: paused");
    assert!(!downgrades_setting(Some("")).unwrap());
    assert!(!downgrades_setting(Some("paused")).unwrap());
    assert!(downgrades_setting(Some(" on ")).unwrap());
    assert!(downgrades_setting(Some("yes")).is_err());
    assert!(downgrades_setting(Some("off")).is_err());
}
