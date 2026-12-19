//! The platform admin check and the approval change (card ADMIN-1), on the in-memory services.
//! The Postgres store's transaction of change and audit entry is a case of the app store
//! conformance suite (`apps::store::conformance::approval_changes_carry_their_audit_entry`); the
//! HTTP faces are tested in `ruum-api` (`routes/admin.rs`).

use super::*;
use crate::audit::AuditQuery;
use crate::audit::events::ClientInfo;
use crate::identity::VerifiedLogin;
use crate::identity::auth::authenticate_session;
use uuid::Uuid;

const ISSUER: &str = "https://id.ruum.localhost";

pub(super) fn login(subject: &str, email: &str) -> VerifiedLogin {
    VerifiedLogin {
        issuer: ISSUER.into(),
        subject: subject.into(),
        email: Some(email.into()),
        email_verified: true,
        name: Some("Neeme".into()),
        id_token: None,
    }
}

pub(super) fn unique(name: &str) -> String {
    format!("{name}-{}", Uuid::now_v7().simple())
}

/// A person signed in with `login`: the request of their web session.
pub(super) async fn signed_in(s: &Services, login: &VerifiedLogin) -> Authenticated {
    let user = s.identity.upsert_from_login(login).await.unwrap();
    let (_, secret) = s
        .identity
        .create_session_signed_in(user.id, None, &login.issuer, &login.subject)
        .await
        .unwrap();
    authenticate_session(s, &secret).await.unwrap()
}

pub(super) fn admins(subject: &str) -> PlatformAdmins {
    PlatformAdmins::parse(Some(&format!("{ISSUER}#{subject}"))).unwrap()
}

#[test]
fn the_setting_lists_issuer_and_subject() {
    let a = PlatformAdmins::parse(Some(
        " https://id.ruum.space#3021 ,http://id.ruum.localhost#abc\nhttps://id.ruum.space#3021",
    ))
    .unwrap();
    assert_eq!(a.len(), 2, "duplicates count once");
    assert!(a.contains("https://id.ruum.space", "3021"));
    assert!(a.contains("http://id.ruum.localhost", "abc"));
    assert!(!a.contains("https://id.ruum.space", "abc"));
    assert!(
        !a.contains("https://ID.ruum.space", "3021"),
        "exact comparison"
    );
    assert!(PlatformAdmins::parse(None).unwrap().is_empty());
    assert!(PlatformAdmins::parse(Some("  ")).unwrap().is_empty());
    // An issuer URL with a fragment: the subject is after the last `#`, and the issuer must not
    // have one, so the entry is refused.
    for bad in [
        "neeme@praks.net",
        "https://id.ruum.space",
        "https://id.ruum.space#",
        "#3021",
        "http://id.ruum.space#3021",
        "https://id.ruum.space/#3021",
        "https://id.ruum.space?x=1#3021",
        "https://u:p@id.ruum.space#3021",
        "https://id.ruum.space#a#3021",
        "ftp://id.ruum.space#3021",
    ] {
        let e = PlatformAdmins::parse(Some(&format!("https://ok.ruum.space#1 {bad}"))).unwrap_err();
        assert!(e.contains("entry 2"), "{bad}: {e}");
        assert!(
            !e.contains("3021") && !e.contains("praks"),
            "no value in {e}"
        );
    }
}

#[tokio::test]
async fn only_the_session_of_a_listed_sign_in_is_an_admin() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let email = format!("{sub}@example.test");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &email)).await;
    let ok = require_platform_admin(&s, &a, &neeme).await.unwrap();
    assert_eq!(ok.user, neeme.user().unwrap());
    assert_eq!(ok.identity.label(), format!("{ISSUER}#{sub}"));
    let seen = access(&s, &a, &neeme).await.unwrap();
    assert!(seen.platform_admin);
    assert_eq!(seen.sign_in_identity, Some(format!("{ISSUER}#{sub}")));

    // A second identity with the same verified email links to the same account (design 4.2),
    // but its sessions are not admin sessions: the listed identity did not sign in.
    let other = signed_in(&s, &login(&unique("microsoft"), &email)).await;
    assert_eq!(
        other.user(),
        neeme.user(),
        "the identities share one account"
    );
    let e = require_platform_admin(&s, &a, &other).await.unwrap_err();
    assert_eq!(e.http_status(), 403);
    assert!(!access(&s, &a, &other).await.unwrap().platform_admin);

    // A session made without a sign-in identity (the previous release) is not one either.
    let (_, secret) = s
        .identity
        .create_session(neeme.user().unwrap(), None)
        .await
        .unwrap();
    let plain = authenticate_session(&s, &secret).await.unwrap();
    assert!(require_platform_admin(&s, &a, &plain).await.is_err());
    assert_eq!(access(&s, &a, &plain).await.unwrap().sign_in_identity, None);

    // An ended session is not.
    s.identity
        .end_session(neeme.user().unwrap(), neeme.session_id.unwrap())
        .await
        .unwrap();
    assert!(require_platform_admin(&s, &a, &neeme).await.is_err());

    // Without a listed identity nobody is.
    let fresh = signed_in(&s, &login(&sub, &email)).await;
    assert!(require_platform_admin(&s, &a, &fresh).await.is_ok());
    assert!(
        require_platform_admin(&s, &PlatformAdmins::none(), &fresh)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn credentials_that_are_not_a_person_s_session_are_never_admins() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let user = neeme.user().unwrap();
    // The same user and session, but as an agent of the user, with a scope, or bound to a
    // tenant (an app password): refused.
    let mut agent = neeme.clone();
    agent.actor = crate::audit::events::agent_actor(crate::ids::AgentId::new(), user);
    let mut scoped = neeme.clone();
    scoped.scope = Some(crate::authz::Scope {
        subtree: None,
        max_role: crate::authz::Role::Manage,
        expires_at: None,
    });
    let mut bound = neeme.clone();
    bound.bound_tenant = Some(TenantId::new());
    let mut bearer = neeme.clone();
    bearer.session_id = None;
    for who in [agent, scoped, bound, bearer] {
        let e = require_platform_admin(&s, &a, &who).await.unwrap_err();
        assert_eq!(e.http_status(), 403);
        match e {
            Error::Api(api) => assert_eq!(api.hint.as_deref(), Some("platform_admin_required")),
            other => panic!("{other:?}"),
        }
        assert!(!access(&s, &a, &who).await.unwrap().platform_admin);
    }
}

#[tokio::test]
async fn an_approval_change_is_audited_in_the_tenant() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let admin = require_platform_admin(&s, &a, &neeme).await.unwrap();
    let owner = s
        .identity
        .upsert_from_login(&login(
            &unique("mari"),
            &format!("{}@example.test", unique("mari")),
        ))
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Garden Club".into())
        .await
        .unwrap();

    let (all, _) = list_tenants(&s, &admin, None, None).await.unwrap();
    let row = all.iter().find(|t| t.id == team.id).expect("listed");
    assert_eq!(row.app_approval, Approval::default());

    let client = ClientInfo {
        ip: Some("192.0.2.7".into()),
        user_agent: Some("test".into()),
    };
    let t = set_app_approval(
        &s,
        &admin,
        team.id,
        ApprovalRequest {
            public_apps: Some(true),
            custom_domains: None,
            reason: "  Known customer, abuse check done  ".into(),
        },
        &client,
    )
    .await
    .unwrap();
    assert!(t.app_approval.public_apps && !t.app_approval.custom_domains);
    assert!(t.app_slug.is_some());
    let row = get_tenant(&s, &admin, team.id).await.unwrap();
    assert_eq!(row.app_approval, t.app_approval);

    // The tenant's audit log has the entry, with the admin as the actor.
    let page = s
        .audit
        .list(
            &Context {
                tenant: team.id,
                actor: Actor::user(owner.id),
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
    assert_eq!(page.items.len(), 1);
    let e = &page.items[0];
    assert_eq!(e.action, APPROVAL_CHANGED);
    assert_eq!(e.actor, Actor::user(admin.user));
    assert_eq!(e.target_type.as_deref(), Some("tenant"));
    assert_eq!(e.target_id, Some(team.id.to_string()));
    // The admin's client IP and user agent were given, but the tenant's entry does not hold them.
    assert_eq!(e.ip, None);
    assert_eq!(e.user_agent, None);
    assert_eq!(e.data["public_apps"], true);
    assert!(e.data["custom_domains"].is_null());
    assert_eq!(e.data["before"]["public_apps"], false);
    assert_eq!(e.data["after"]["public_apps"], true);
    assert_eq!(e.data["after"]["custom_domains"], false);
    assert_eq!(e.data["reason"], "Known customer, abuse check done");
    // Nor the admin's sign-in identity: the actor says who.
    assert!(e.data.get("by").is_none(), "{:?}", e.data);
    assert!(!e.data.to_string().contains(&sub), "{:?}", e.data);
    assert!(e.data["admin_role_in_tenant"].is_null());

    // Revoke: the state goes back, a second entry.
    let t = set_app_approval(
        &s,
        &admin,
        team.id,
        ApprovalRequest {
            public_apps: Some(false),
            custom_domains: None,
            reason: "abuse report".into(),
        },
        &ClientInfo::default(),
    )
    .await
    .unwrap();
    assert!(!t.app_approval.public_apps);
}

#[tokio::test]
async fn bad_changes_change_nothing() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let admin = require_platform_admin(&s, &a, &neeme).await.unwrap();
    let home = s
        .identity
        .get_user(admin.user)
        .await
        .unwrap()
        .home_tenant_id;
    let cases = [
        (None, None, "a reason", 422),
        (Some(true), None, "   ", 422),
        (Some(true), None, "line\nbreak", 422),
        (Some(true), None, &"x".repeat(REASON_MAX + 1)[..], 422),
    ];
    for (p, d, reason, status) in cases {
        let e = set_app_approval(
            &s,
            &admin,
            home,
            ApprovalRequest {
                public_apps: p,
                custom_domains: d,
                reason: reason.into(),
            },
            &ClientInfo::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.http_status(), status, "{reason:?}");
    }
    let e = set_app_approval(
        &s,
        &admin,
        TenantId::new(),
        ApprovalRequest {
            public_apps: Some(true),
            custom_domains: None,
            reason: "x".into(),
        },
        &ClientInfo::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.http_status(), 404);
    assert_eq!(
        get_tenant(&s, &admin, home).await.unwrap().app_approval,
        Approval::default()
    );
    // The admin's own space: allowed, and the entry says that the admin is its owner.
    set_app_approval(
        &s,
        &admin,
        home,
        ApprovalRequest {
            public_apps: None,
            custom_domains: Some(true),
            reason: "staging".into(),
        },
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
                action: Some(APPROVAL_CHANGED.into()),
                ..AuditQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].data["admin_role_in_tenant"], "owner");
}

#[tokio::test]
async fn tenants_page_in_id_order() {
    let s = Services::in_memory();
    let sub = unique("neeme");
    let a = admins(&sub);
    let neeme = signed_in(&s, &login(&sub, &format!("{sub}@example.test"))).await;
    let admin = require_platform_admin(&s, &a, &neeme).await.unwrap();
    for n in 0..4 {
        s.tenants
            .create_team(&Actor::user(admin.user), format!("Team {n}"))
            .await
            .unwrap();
    }
    let (first, next) = list_tenants(&s, &admin, None, Some(2)).await.unwrap();
    assert_eq!(first.len(), 2);
    let next = next.expect("more");
    let (second, _) = list_tenants(&s, &admin, Some(next), Some(200))
        .await
        .unwrap();
    assert_eq!(second.len(), 3, "the personal space and four teams");
    assert!(first[1].id < second[0].id);
    let (all, end) = list_tenants(&s, &admin, None, Some(500)).await.unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(end, None);
}

#[tokio::test]
async fn a_change_needs_a_recent_sign_in() {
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
    admin.signed_in_at = crate::now() - time::Duration::minutes(WRITE_SIGN_IN_MINUTES + 1);
    let req = || ApprovalRequest {
        public_apps: Some(true),
        custom_domains: None,
        reason: "checked".into(),
    };
    let e = set_app_approval(&s, &admin, home, req(), &ClientInfo::default())
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 403);
    match e {
        Error::Api(api) => assert_eq!(api.hint.as_deref(), Some("platform_admin_sign_in_again")),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        get_tenant(&s, &admin, home).await.unwrap().app_approval,
        Approval::default()
    );
    // Reads still work with an old sign-in.
    assert!(list_tenants(&s, &admin, None, None).await.is_ok());
    admin.signed_in_at = crate::now() - time::Duration::minutes(WRITE_SIGN_IN_MINUTES - 1);
    assert!(
        set_app_approval(&s, &admin, home, req(), &ClientInfo::default())
            .await
            .is_ok()
    );
}
