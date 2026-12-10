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

    // Kimi review 2 of W-5, finding 6: `_ruum-challenge.<host>` must fit 253 characters.
    let long = |last: usize| {
        format!(
            "{}.{}.{}.{}.ee",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(last)
        )
    };
    assert_eq!(long(42).len(), MAX_CUSTOM_HOST_LEN);
    assert!(normalize_host(&long(42)).is_ok());
    let err = normalize_host(&long(43)).unwrap_err().to_api();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
    assert_eq!(err.hint.as_deref(), Some("host"));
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

fn records_of(d: &AppDomain) -> (DnsRecord, DnsRecord) {
    let txt = d
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Txt)
        .unwrap()
        .clone();
    let cname = d
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Cname)
        .unwrap()
        .clone();
    (txt, cname)
}

/// Review of W-5, change 1: the re-check of an active domain looks at the TXT and the CNAME. A
/// missing TXT keeps the domain served but makes it no sign-in target at once; a CNAME that no
/// longer points at the edge (a new DNS owner who re-publishes the old public TXT) moves it back
/// to `pending_dns` at the next re-check. Activating it again charges no new certificate.
#[tokio::test]
async fn active_recheck_looks_at_both_records() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);
    let host = "both.example.ee";
    let added =
        w.s.apps
            .add_app_domain(&owner, w.app, AddAppDomain { host: host.into() })
            .await
            .unwrap();
    let (txt, cname) = records_of(&added);
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    let day = time::Duration::days(1) + time::Duration::minutes(1);
    let t0 = crate::now();
    let verify = |at: OffsetDateTime| {
        let apps = w.s.apps.clone();
        async move {
            apps.verify_domains_at(at, time::Duration::ZERO, time::Duration::hours(24))
                .await
                .unwrap()
        }
    };
    verify(t0).await;
    assert!(
        w.s.apps
            .activate_custom_domain(host)
            .await
            .unwrap()
            .is_some()
    );
    let sign_in_target = || w.s.apps.is_active_custom_domain(w.tenant, w.app, host);
    assert!(sign_in_target().await.unwrap());

    // TXT missing: still served, no sign-in target.
    w.resolver.clear_txt(&txt.name);
    verify(t0 + day).await;
    let domains = w.s.apps.domains();
    assert!(domains.lookup_active(host).await.unwrap().is_some());
    assert!(!sign_in_target().await.unwrap());

    // TXT back: a sign-in target again.
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    verify(t0 + day * 2).await;
    assert!(sign_in_target().await.unwrap());

    // The CNAME points elsewhere while the TXT is still there: back to pending_dns at once.
    w.resolver
        .set_cname(&cname.name, vec!["attacker.example.net".into()]);
    let stats = verify(t0 + day * 3).await;
    assert_eq!(stats.revoked, 1);
    let row = domains
        .get(w.tenant, w.app, added.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, DomainState::PendingDns);
    assert_eq!(row.error.as_deref(), Some(CNAME_LOST_ERROR));
    assert!(domains.lookup_active(host).await.unwrap().is_none());
    assert!(!sign_in_target().await.unwrap());

    // The records are back: verified and activated again, with no second certificate charge.
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    let stats = verify(t0 + day * 3 + time::Duration::minutes(1)).await;
    assert_eq!(stats.verified, 1);
    assert!(
        w.s.apps
            .activate_custom_domain(host)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        w.usage
            .total(w.tenant, w.app, Charged::App, Meter::DomainCertificates),
        1
    );
}

/// Second review of W-5 (T-196): a new DNS owner who makes Ruum's queries fail (a lame `NS`
/// delegation of `_ruum-challenge.<host>`, no token needed) cannot keep a moved domain active or
/// a sign-in target. A CNAME away from the edge revokes even when the TXT query fails; with no
/// answer at all the row loses sign-in at once and the host after 3 days without an answered
/// check; an answer that sees both records in between ends the grace.
#[tokio::test]
async fn a_dns_error_cannot_keep_a_moved_domain_active() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);
    let host = "moved.example.ee";
    let added =
        w.s.apps
            .add_app_domain(&owner, w.app, AddAppDomain { host: host.into() })
            .await
            .unwrap();
    let (txt, cname) = records_of(&added);
    let records_ok = || {
        w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
        w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    };
    records_ok();
    let domains = w.s.apps.domains().clone();
    let verify = |at: OffsetDateTime| {
        let apps = w.s.apps.clone();
        async move {
            apps.verify_domains_at(
                at,
                time::Duration::seconds(PENDING_RECHECK_SECONDS),
                time::Duration::hours(ACTIVE_RECHECK_HOURS),
            )
            .await
            .unwrap()
        }
    };
    let row = || async {
        domains
            .get(w.tenant, w.app, added.id)
            .await
            .unwrap()
            .unwrap()
    };
    let sign_in = |at: OffsetDateTime| {
        let domains = domains.clone();
        async move {
            domains
                .is_active_for_app(w.tenant, w.app, host, at)
                .await
                .unwrap()
        }
    };
    let activate = |at: OffsetDateTime| {
        let apps = w.s.apps.clone();
        async move {
            assert_eq!(
                apps.verify_domains_at(at, time::Duration::ZERO, time::Duration::ZERO)
                    .await
                    .unwrap()
                    .verified,
                1
            );
            assert!(apps.activate_custom_domain(host).await.unwrap().is_some());
        }
    };
    let day = time::Duration::days(1) + time::Duration::minutes(1);
    let t0 = crate::now();
    activate(t0).await;
    assert!(sign_in(t0).await);

    // (c) The TXT query fails (lame delegation) and the CNAME points elsewhere: revoked at once.
    w.resolver.set_error(&txt.name, "SERVFAIL");
    w.resolver
        .set_cname(&cname.name, vec!["attacker.example.net".into()]);
    assert_eq!(verify(t0 + day).await.revoked, 1);
    assert_eq!(row().await.state, DomainState::PendingDns);
    assert_eq!(row().await.error.as_deref(), Some(CNAME_LOST_ERROR));
    assert!(domains.lookup_active(host).await.unwrap().is_none());

    // (a) and (b): both queries fail. The row stays served but is no sign-in target; it is
    // retried within the hour; after 3 days without an answered check it is pending again.
    records_ok();
    let t1 = t0 + day + time::Duration::minutes(1);
    activate(t1).await;
    let proof = row().await.last_checked_at.unwrap();
    w.resolver.set_error(&txt.name, "SERVFAIL");
    w.resolver.set_error(&cname.name, "timeout");
    let a1 = t1 + day;
    let stats = verify(a1).await;
    assert_eq!((stats.checked, stats.revoked), (0, 0));
    let r = row().await;
    assert_eq!(r.state, DomainState::Active);
    assert_eq!(r.last_checked_at, Some(proof), "no answer is no proof");
    assert_eq!(r.error.as_deref(), Some(NO_ANSWER_WARNING));
    assert!(domains.lookup_active(host).await.unwrap().is_some());
    assert!(!sign_in(a1).await);
    assert!(
        !w.s.apps
            .is_active_custom_domain(w.tenant, w.app, host)
            .await
            .unwrap()
    );
    let retry = time::Duration::minutes(UNANSWERED_RETRY_MINUTES);
    verify(a1 + retry - time::Duration::minutes(1)).await;
    assert_eq!(
        row().await.last_attempt_at,
        Some(a1),
        "not due before the retry"
    );
    verify(a1 + retry).await;
    assert_eq!(row().await.last_attempt_at, Some(a1 + retry));

    // An answer that sees both records ends the grace and restores sign-in.
    records_ok();
    let a2 = a1 + retry * 2;
    let stats = verify(a2).await;
    assert_eq!(stats.checked, 1);
    assert_eq!(row().await.last_checked_at, Some(a2));
    assert!(sign_in(a2).await);

    // Silent again: 3 days from the last answer (a2), not from the activation, end the host.
    w.resolver.set_error(&txt.name, "SERVFAIL");
    w.resolver.set_error(&cname.name, "SERVFAIL");
    let grace = time::Duration::days(TXT_MISSING_GRACE_DAYS);
    let mut at = a2 + day;
    while at < a2 + grace {
        assert_eq!(verify(at).await.revoked, 0);
        assert_eq!(row().await.state, DomainState::Active);
        at += retry * 12;
    }
    let stats = verify(a2 + grace).await;
    assert_eq!(stats.revoked, 1);
    let r = row().await;
    assert_eq!(r.state, DomainState::PendingDns);
    assert_eq!(r.error.as_deref(), Some(NO_ANSWER_REVOKED_ERROR));
    assert_eq!(r.last_checked_at, Some(a2));
    assert!(domains.lookup_active(host).await.unwrap().is_none());
    assert!(!sign_in(a2 + grace).await);
}

/// Kimi review of the T-196 fix: a CNAME answer with more than one target never proves edge
/// routing, also when one target is the edge: a pending row is not verified, and an active row
/// is revoked at once, also when the TXT query fails.
#[tokio::test]
async fn a_mixed_cname_answer_is_no_proof() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);
    let host = "mixed.example.ee";
    let added =
        w.s.apps
            .add_app_domain(&owner, w.app, AddAppDomain { host: host.into() })
            .await
            .unwrap();
    let (txt, cname) = records_of(&added);
    let mixed = vec![cname.value.clone(), "attacker.example.net".into()];
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    w.resolver.set_cname(&cname.name, mixed.clone());
    let verify = |at: OffsetDateTime| {
        let apps = w.s.apps.clone();
        async move {
            apps.verify_domains_at(at, time::Duration::ZERO, time::Duration::hours(24))
                .await
                .unwrap()
        }
    };
    let domains = w.s.apps.domains().clone();
    let row = || async {
        domains
            .get(w.tenant, w.app, added.id)
            .await
            .unwrap()
            .unwrap()
    };
    let t0 = crate::now();
    assert_eq!(verify(t0).await.verified, 0);
    assert_eq!(row().await.state, DomainState::PendingDns);

    // One edge target: verified and activated.
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    assert_eq!(verify(t0 + time::Duration::minutes(1)).await.verified, 1);
    assert!(
        w.s.apps
            .activate_custom_domain(host)
            .await
            .unwrap()
            .is_some()
    );

    // The moved zone answers the edge and its own target, and fails the TXT query.
    w.resolver.set_cname(&cname.name, mixed);
    w.resolver.set_error(&txt.name, "SERVFAIL");
    let day = time::Duration::days(1) + time::Duration::minutes(2);
    assert_eq!(verify(t0 + day).await.revoked, 1);
    let r = row().await;
    assert_eq!(r.state, DomainState::PendingDns);
    assert_eq!(r.error.as_deref(), Some(CNAME_LOST_ERROR));
    assert!(domains.lookup_active(host).await.unwrap().is_none());
}

/// Kimi review 2 of W-5, finding 2: more than one batch of rows whose DNS never answers cannot
/// keep a healthy row from its re-check (no answer records only an attempt).
#[tokio::test]
async fn unanswered_rows_cannot_starve_the_queue() {
    let w = setup().await;
    let owner = w.user_ctx(w.tenant, w.owner);
    let domains = w.s.apps.domains().clone();
    let t0 = crate::now() + time::Duration::hours(1);
    for i in 0..=VERIFY_BATCH {
        let host = format!("silent{i}.example.ee");
        let (txt_token, txt_token_hash) = generate_txt_token();
        let InsertOutcome::Inserted(r) = domains
            .insert(
                &owner,
                NewDomain {
                    id: Uuid::now_v7(),
                    app_node_id: NodeId::new(),
                    host: host.clone(),
                    txt_token_hash,
                    txt_token,
                    pending_expires_at: t0 + time::Duration::days(PENDING_EXPIRY_DAYS),
                    created_at: t0,
                },
            )
            .await
            .unwrap()
        else {
            panic!("insert {host}");
        };
        domains
            .record_check(
                w.tenant,
                r.id,
                CheckUpdate::PendingVerified {
                    now: t0 - time::Duration::minutes(1),
                },
            )
            .await
            .unwrap();
        w.resolver.set_error(&host, "timeout");
    }
    let healthy =
        w.s.apps
            .add_app_domain(
                &owner,
                w.app,
                AddAppDomain {
                    host: "healthy.example.ee".into(),
                },
            )
            .await
            .unwrap();
    let (txt, cname) = records_of(&healthy);
    w.resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    w.resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    domains
        .record_check(
            w.tenant,
            healthy.id,
            CheckUpdate::PendingVerified { now: t0 },
        )
        .await
        .unwrap();

    let round1 = t0 + time::Duration::minutes(1);
    let round2 = t0 + time::Duration::minutes(2);
    for round in [round1, round2] {
        w.s.apps
            .verify_domains_at(round, time::Duration::ZERO, time::Duration::hours(24))
            .await
            .unwrap();
    }
    let row = domains
        .get(w.tenant, w.app, healthy.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, DomainState::PendingCertificate);
    assert_eq!(
        row.last_checked_at,
        Some(round2),
        "the healthy row got its turn in the second round"
    );
}
