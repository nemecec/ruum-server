//! Unit and service tests for custom domains (card W-5).

use super::resolver::MemoryDomainResolver;
use super::*;
use crate::Services;
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::apps::CreateApp;
use crate::apps::store::ApprovalChange;
use crate::authz::{Role, Scope};
use crate::ids::{AgentId, PrincipalId, UserId};
use crate::nodes::OnConflict;
use crate::tenants::MemberRole;
use crate::usage::{Charged, MemoryUsageSink, Meter};

struct World {
    s: Services,
    usage: Arc<MemoryUsageSink>,
    resolver: Arc<MemoryDomainResolver>,
    tenant: TenantId,
    owner: UserId,
    admin: UserId,
    member: UserId,
    app: NodeId,
    personal_tenant: TenantId,
    personal_app: NodeId,
}

async fn setup() -> World {
    let mut s = Services::in_memory();
    let usage = Arc::new(MemoryUsageSink::new());
    let mut parts = crate::apps::AppParts::memory(None);
    parts.usage = usage.clone();
    parts.config.custom_domains.enabled = true;
    crate::apps::install(&mut s, parts).unwrap();
    let resolver = Arc::new(MemoryDomainResolver::new());
    s.apps.set_domain_resolver(resolver.clone());

    let mk_user = |s: &Services, email: &str| {
        let id = s.identity.clone();
        let email = email.to_string();
        async move {
            id.upsert_from_login(&crate::identity::VerifiedLogin {
                issuer: "https://issuer.example".into(),
                subject: email.clone(),
                email: Some(email),
                email_verified: true,
                name: None,
                id_token: None,
            })
            .await
            .unwrap()
        }
    };
    let owner_u = mk_user(&s, "owner@domains.test").await;
    let admin_u = mk_user(&s, "admin@domains.test").await;
    let member_u = mk_user(&s, "member@domains.test").await;

    let team = s
        .tenants
        .create_team(&Actor::user(owner_u.id), "botanical".into())
        .await
        .unwrap();
    let owner_ctx = Context {
        tenant: team.id,
        actor: Actor::user(owner_u.id),
        scope: None,
        idempotency_key: None,
    };
    for (who, role) in [
        (&admin_u, MemberRole::Admin),
        (&member_u, MemberRole::Member),
    ] {
        let (_, token) = s
            .tenants
            .invite(&owner_ctx, who.email.clone(), role, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(who.id), &token)
            .await
            .unwrap();
    }
    let app = s
        .apps
        .create(
            &owner_ctx,
            CreateApp {
                parent_id: team.root_node_id,
                name: "plants".into(),
                settings: None,
                on_conflict: OnConflict::Fail,
                reuse_retired_address: false,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;

    let personal = s.tenants.find(owner_u.home_tenant_id).await.unwrap();
    let personal_ctx = Context {
        tenant: personal.id,
        actor: Actor::user(owner_u.id),
        scope: None,
        idempotency_key: None,
    };
    let personal_app = s
        .apps
        .create(
            &personal_ctx,
            CreateApp {
                parent_id: personal.root_node_id,
                name: "notes".into(),
                settings: None,
                on_conflict: OnConflict::Fail,
                reuse_retired_address: false,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;

    // Approve custom domains on both tenants.
    for tid in [team.id, personal.id] {
        s.apps
            .set_tenant_approval(
                tid,
                ApprovalChange {
                    public_apps: None,
                    custom_domains: Some(true),
                    by: "admin@ruum.test".into(),
                },
            )
            .await
            .unwrap();
    }

    World {
        s,
        usage,
        resolver,
        tenant: team.id,
        owner: owner_u.id,
        admin: admin_u.id,
        member: member_u.id,
        app,
        personal_tenant: personal.id,
        personal_app,
    }
}

impl World {
    fn user_ctx(&self, tenant: TenantId, user: UserId) -> Context {
        Context {
            tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        }
    }

    fn agent_ctx(&self, tenant: TenantId, user: UserId) -> Context {
        Context {
            tenant,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: PrincipalId(AgentId::new().0),
                },
                on_behalf_of: Some(user),
            },
            scope: Some(Scope {
                subtree: None,
                max_role: Role::Manage,
                expires_at: None,
            }),
            idempotency_key: None,
        }
    }
}

#[test]
fn host_validation_idna_and_forbidden_domains() {
    assert_eq!(
        normalize_host("Plants.Example.EE").unwrap(),
        "plants.example.ee"
    );
    assert_eq!(
        normalize_host("bücher.example.ee").unwrap(),
        "xn--bcher-kva.example.ee"
    );
    for bad in [
        "",
        "localhost",
        "*.example.ee",
        "https://plants.example.ee",
        "plants.example.ee:443",
        "plants.example.ee/path",
        ".plants.example.ee",
        "plants.example.ee.",
        "plants..example.ee",
        "-plants.example.ee",
        "plants-.example.ee",
        "127.0.0.1",
        "a.b",
        "plants.example.123",
    ] {
        assert!(normalize_host(bad).is_err(), "{bad} should fail");
    }

    let cfg = CustomDomainsConfig::from_lookup("apps.staging.ruumapps.net", |k| match k {
        "RUUM_APPS_FORBIDDEN_DOMAINS" => Some("internal.custom.example".into()),
        _ => None,
    });
    assert!(!cfg.enabled, "server switch defaults off");
    assert_eq!(cfg.cname_target, "edge.apps.staging.ruumapps.net");
    for forbidden in [
        "ruum.space",
        "staging.ruum.space",
        "foo.staging.ruum.space",
        "ruumapps.net",
        "apps.staging.ruumapps.net",
        "x.apps.staging.ruumapps.net",
        "ruum.localhost",
        "sub.ruumapps.localhost",
        "internal.custom.example",
        "sub.internal.custom.example",
    ] {
        assert!(
            cfg.is_forbidden_host(forbidden),
            "{forbidden} must be forbidden"
        );
    }
    for ok in ["notruum.space", "myruumapps.net", "plants.example.ee"] {
        assert!(!cfg.is_forbidden_host(ok), "{ok} should be allowed");
    }
}

#[tokio::test]
async fn approvals_switch_roles_and_agent_rules() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);
    let admin = w.user_ctx(w.tenant, w.admin);
    let member = w.user_ctx(w.tenant, w.member);
    let agent = w.agent_ctx(w.tenant, w.owner);

    // Team member (with manage on app, not owner/admin) gets 403 tenant_admin_required.
    let err =
        w.s.apps
            .add_app_domain(
                &member,
                w.app,
                AddAppDomain {
                    host: "member.example.ee".into(),
                },
            )
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.hint.as_deref(), Some("tenant_admin_required"));

    // Agent cannot add (403 user_required).
    let err =
        w.s.apps
            .add_app_domain(
                &agent,
                w.app,
                AddAppDomain {
                    host: "agent.example.ee".into(),
                },
            )
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(err.code, ErrorCode::UserRequired);

    // Server switch off -> 403 custom_domains_not_allowed even with tenant approval.
    w.s.apps.set_custom_domains_enabled(false);
    let err =
        w.s.apps
            .add_app_domain(
                &owner,
                w.app,
                AddAppDomain {
                    host: "off.example.ee".into(),
                },
            )
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.hint.as_deref(), Some("custom_domains_not_allowed"));
    w.s.apps.set_custom_domains_enabled(true);

    // Tenant approval off -> 403 custom_domains_not_allowed even with server switch on.
    w.s.apps
        .set_tenant_approval(
            w.tenant,
            ApprovalChange {
                public_apps: None,
                custom_domains: Some(false),
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    let err =
        w.s.apps
            .add_app_domain(
                &owner,
                w.app,
                AddAppDomain {
                    host: "unapproved.example.ee".into(),
                },
            )
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.hint.as_deref(), Some("custom_domains_not_allowed"));

    // Re-approve; admin can add, and agent CAN remove.
    w.s.apps
        .set_tenant_approval(
            w.tenant,
            ApprovalChange {
                public_apps: None,
                custom_domains: Some(true),
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    let added =
        w.s.apps
            .add_app_domain(
                &admin,
                w.app,
                AddAppDomain {
                    host: "shop.example.ee".into(),
                },
            )
            .await
            .unwrap();
    assert_eq!(added.state, DomainState::PendingDns);
    assert_eq!(added.dns_records.len(), 2);
    assert_eq!(added.dns_records[0].kind, DnsRecordKind::Cname);
    assert_eq!(added.dns_records[1].kind, DnsRecordKind::Txt);
    assert_eq!(added.dns_records[1].name, "_ruum-challenge.shop.example.ee");

    // Agent can list and remove.
    let list = w.s.apps.list_app_domains(&agent, w.app).await.unwrap();
    assert_eq!(list.items.len(), 1);
    w.s.apps
        .remove_app_domain(&agent, w.app, added.id)
        .await
        .unwrap();
    assert!(
        w.s.apps
            .list_app_domains(&owner, w.app)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn ruum_domains_and_active_other_tenant_conflict_without_naming_tenant() {
    let w = setup().await;
    let team_owner = w.user_ctx(w.tenant, w.owner);
    let personal_owner = w.user_ctx(w.personal_tenant, w.owner);

    // Ruum domains -> 409 conflict.
    for forbidden in ["foo.ruum.space", "bar.ruumapps.net", "staging.ruum.space"] {
        let err =
            w.s.apps
                .add_app_domain(
                    &team_owner,
                    w.app,
                    AddAppDomain {
                        host: forbidden.into(),
                    },
                )
                .await
                .unwrap_err()
                .to_api();
        assert_eq!(err.code, ErrorCode::Conflict, "{forbidden}");
    }

    // Team tenant adds pending host -> personal tenant is NOT blocked while pending.
    let team_dom =
        w.s.apps
            .add_app_domain(
                &team_owner,
                w.app,
                AddAppDomain {
                    host: "race.example.ee".into(),
                },
            )
            .await
            .unwrap();
    let personal_dom =
        w.s.apps
            .add_app_domain(
                &personal_owner,
                w.personal_app,
                AddAppDomain {
                    host: "race.example.ee".into(),
                },
            )
            .await
            .unwrap();

    // Team tenant verifies DNS and activates -> active.
    let txt = team_dom
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Txt)
        .unwrap();
    let cname = team_dom
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Cname)
        .unwrap();
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    let now = crate::now();
    let stats =
        w.s.apps
            .verify_domains_at(now, time::Duration::ZERO, time::Duration::hours(24))
            .await
            .unwrap();
    assert_eq!(stats.verified, 1);
    assert_eq!(
        w.s.apps
            .activate_custom_domain("race.example.ee")
            .await
            .unwrap(),
        Some((w.tenant, w.app))
    );
    assert_eq!(
        w.usage
            .total(w.tenant, w.app, Charged::App, Meter::DomainCertificates),
        1
    );

    // Personal tenant removes its pending row and tries again -> 409 conflict, naming NO tenant!
    w.s.apps
        .remove_app_domain(&personal_owner, w.personal_app, personal_dom.id)
        .await
        .unwrap();
    let err =
        w.s.apps
            .add_app_domain(
                &personal_owner,
                w.personal_app,
                AddAppDomain {
                    host: "race.example.ee".into(),
                },
            )
            .await
            .unwrap_err()
            .to_api();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(!err.message.contains("botanical"));
    assert!(!err.message.contains(&w.tenant.to_string()));
}

#[tokio::test]
async fn verification_seven_day_expiry_and_daily_active_recheck() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);

    // 1. Pending domain expires after 7 days.
    let exp =
        w.s.apps
            .add_app_domain(
                &owner,
                w.app,
                AddAppDomain {
                    host: "expiring.example.ee".into(),
                },
            )
            .await
            .unwrap();
    let t0 = crate::now();
    // Before 7 days: stays pending_dns with helpful error.
    w.s.apps
        .verify_domains_at(
            t0 + time::Duration::days(1),
            time::Duration::ZERO,
            time::Duration::hours(24),
        )
        .await
        .unwrap();
    let row =
        w.s.apps
            .domains()
            .get(w.tenant, w.app, exp.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, DomainState::PendingDns);
    assert!(row.error.is_some());
    // Past 7 days: fails.
    w.s.apps
        .verify_domains_at(
            t0 + time::Duration::days(8),
            time::Duration::ZERO,
            time::Duration::hours(24),
        )
        .await
        .unwrap();
    let row =
        w.s.apps
            .domains()
            .get(w.tenant, w.app, exp.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, DomainState::Failed);

    // 2. Verified & activated domain gets re-checked daily; missing TXT for 3 days reverts to pending_dns.
    let live =
        w.s.apps
            .add_app_domain(
                &owner,
                w.app,
                AddAppDomain {
                    host: "live.example.ee".into(),
                },
            )
            .await
            .unwrap();
    let txt = live
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Txt)
        .unwrap();
    let cname = live
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Cname)
        .unwrap();
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    w.s.apps
        .verify_domains_at(t0, time::Duration::ZERO, time::Duration::hours(24))
        .await
        .unwrap();
    assert_eq!(
        w.s.apps
            .activate_custom_domain("live.example.ee")
            .await
            .unwrap(),
        Some((w.tenant, w.app))
    );

    // Day 1: TXT removed -> still active, txt_missing_since recorded.
    w.resolver.clear_txt(&txt.name);
    let day1 = t0 + time::Duration::days(1) + time::Duration::minutes(1);
    w.s.apps
        .verify_domains_at(day1, time::Duration::ZERO, time::Duration::hours(24))
        .await
        .unwrap();
    let row =
        w.s.apps
            .domains()
            .get(w.tenant, w.app, live.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, DomainState::Active);
    assert_eq!(row.txt_missing_since, Some(day1));

    // Day 3 (only 2 days since first missing): still active.
    let day3 = day1 + time::Duration::days(2);
    w.s.apps
        .verify_domains_at(day3, time::Duration::ZERO, time::Duration::hours(24))
        .await
        .unwrap();
    let row =
        w.s.apps
            .domains()
            .get(w.tenant, w.app, live.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, DomainState::Active);

    // Day 4 (3 full days since first missing): reverted to pending_dns; gateway lookup returns None.
    let day4 = day1 + time::Duration::days(3);
    let stats =
        w.s.apps
            .verify_domains_at(day4, time::Duration::ZERO, time::Duration::hours(24))
            .await
            .unwrap();
    assert_eq!(stats.revoked, 1);
    let row =
        w.s.apps
            .domains()
            .get(w.tenant, w.app, live.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, DomainState::PendingDns);
    assert!(row.pending_expires_at.is_some());
    assert!(
        w.s.apps
            .domains()
            .lookup_active("live.example.ee")
            .await
            .unwrap()
            .is_none()
    );
}
