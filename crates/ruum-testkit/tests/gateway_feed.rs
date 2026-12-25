//! Every write that makes an answer of the app gateways wrong is in the feed of changes (card
//! GW-FEED, rule 3), and the writes that cannot are not. On both backends, through the REST
//! operations where there is one.

mod common;

use axum::http::Method;
use common::api::add_grant;
use common::apps::{app_path, remove_role_grant, run_group, update_settings, write_file};
use common::{Ctx, Fail};
use ruum_core::apps::domains::{CheckUpdate, DomainState};
use ruum_core::gateway_invalidations::InvalidationItem;
use ruum_core::identity::app_sign_in::{AppBinding, NewAppCode};
use ruum_testkit::backend::Kind;
use ruum_testkit::client::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;

/// Reads the feed as a gateway does.
struct Reader<'a> {
    cx: &'a Ctx,
    cursor: String,
    postgres: bool,
}

impl<'a> Reader<'a> {
    async fn new(cx: &'a Ctx, postgres: bool) -> Self {
        let page = cx.state.services.gateway_feed.latest().await.unwrap();
        Self {
            cx,
            cursor: page.cursor,
            postgres,
        }
    }

    /// What is new about tenant A.
    async fn news(&mut self) -> Vec<InvalidationItem> {
        let feed = &self.cx.state.services.gateway_feed;
        let page = feed.wait_after(&self.cursor, Duration::ZERO).await.unwrap();
        assert!(!page.resync);
        self.cursor = page.cursor;
        let mut items = page.items;
        items.retain(|i| i.tenant_id == self.cx.a().id);
        items
    }

    /// The step `what` made exactly these kinds of rows. The store in memory does not know the
    /// kind of a node and has no outbox, so there `exact` is only what must be among them.
    async fn made(
        &mut self,
        what: &str,
        kinds: &[&str],
        after_outbox: bool,
    ) -> Vec<InvalidationItem> {
        let items = self.news().await;
        let got: BTreeSet<&str> = items.iter().map(|i| i.kind.as_str()).collect();
        let mut wanted: BTreeSet<&str> = kinds.iter().copied().collect();
        if self.postgres {
            if after_outbox {
                wanted.insert("tenant_access_changed");
            }
            assert_eq!(got, wanted, "{what}");
        } else {
            assert!(got.is_superset(&wanted), "{what}: {got:?}, not {wanted:?}");
        }
        items
    }
}

fn delete(cx: &Ctx, path: String) -> RequestSpec {
    RequestSpec::new(Method::DELETE, path).tenant(cx.a().id)
}

fn post(cx: &Ctx, path: String) -> RequestSpec {
    RequestSpec::post(path).tenant(cx.a().id)
}

#[tokio::test]
async fn the_writes_that_a_gateway_must_hear_of() {
    let case = case!(
        "the_writes_that_a_gateway_must_hear_of",
        [
            "createNode",
            "putContent",
            "addGrant",
            "removeGrant",
            "trashNode",
            "restoreNode",
            "updateAppSettings",
            "removeAppRoleGrant",
            "revokeAppApiKey",
            "removeAppDomain",
            "disableAgent",
            "removeMember"
        ],
        "each write that makes an answer of the app gateways wrong adds its rows to the feed of \
         changes (card GW-FEED); a new file, its share and its trash add none",
        |cx| { steps(&cx, Kind::from_env() == Kind::Postgres).await }
    );
    run_group("the feed of the gateways", vec![case]).await;
}

async fn steps(cx: &Ctx, postgres: bool) -> Result<(), Fail> {
    let a = cx.a();
    let s = &cx.state.services;
    let app = a.app;
    let mut feed = Reader::new(cx, postgres).await;

    // Not about apps.
    let (file, _) = write_file(cx, Who::Member, a.projects, "note.txt", b"one").await?;
    feed.made("a new file", &[], false).await;
    add_grant(cx, &file, Who::Guest, "view").await?;
    feed.made("a share of a file", &[], false).await;
    let trash = post(cx, format!("/v1/nodes/{file}/trash"));
    cx.ok(Who::Member, trash, &[200]).await?;
    feed.made("the trash of a file", &[], false).await;

    // Rights above the app. Once with the change, and once when the checks see it.
    add_grant(cx, a.projects, Who::Guest, "view").await?;
    feed.made("a share of a folder", &["tenant_access_changed"], true)
        .await;
    let remove = delete(cx, format!("/v1/nodes/{}/grants/{}", a.projects, a.grant));
    cx.ok(Who::Owner, remove, &[200, 204]).await?;
    let items = feed
        .made("the end of a share", &["tenant_access_changed"], true)
        .await;
    if postgres {
        assert_eq!(
            items.len(),
            2,
            "at the commit and when it is applied: {items:?}"
        );
    }

    // The app.
    let settings = update_settings(cx, app, json!({ "access": "platform" }));
    cx.ok(Who::Member, settings, &[200]).await?;
    let items = feed.news().await;
    assert!(
        items
            .iter()
            .any(|i| i.kind == "app_changed" && i.app_id == Some(app)),
        "{items:?}"
    );
    if postgres {
        assert!(items.iter().all(|i| i.tenant_slug.is_some()), "{items:?}");
    }
    let role = remove_role_grant(cx, app, a.app_role_grant);
    cx.ok(Who::Member, role, &[200, 204]).await?;
    feed.made("the end of a role", &["app_roles_changed"], true)
        .await;
    let key = delete(cx, app_path(app, &format!("/api-keys/{}", a.app_api_key)));
    cx.ok(Who::Member, key, &[200, 204]).await?;
    let items = feed
        .made("the revocation of a key", &["partner_key_revoked"], false)
        .await;
    assert_eq!(items[0].target_id, Some(a.app_api_key));
    let state = ruum_core::apps::store::DeploymentState::Failed;
    let deployment = a.app_deployment;
    let store = s.apps.store();
    assert!(
        store
            .set_deployment_state(a.id, deployment, state)
            .await
            .unwrap()
    );
    feed.made("the state of a deployment", &["app_changed"], false)
        .await;

    // The domain: no journal event says that it began or stopped to work.
    let domains = s.apps.domains();
    let row = domains.get(a.id, app, a.app_domain).await.unwrap().unwrap();
    let mut now = ruum_core::now();
    let mut next = || {
        now += Duration::from_secs(1);
        now
    };
    if row.state != DomainState::Active {
        let now = next();
        let verified = CheckUpdate::PendingVerified { now };
        domains.record_check(a.id, row.id, verified).await.unwrap();
        feed.made("a domain can be activated", &["domain_changed"], false)
            .await;
        let now = next();
        let still = CheckUpdate::CertificateStillVerified { now };
        domains.record_check(a.id, row.id, still).await.unwrap();
        feed.made(
            "a domain can be activated again",
            &["domain_changed"],
            false,
        )
        .await;
        let active = domains.activate_pending(&row.host, next()).await.unwrap();
        assert!(active.is_some());
        let items = feed
            .made("a domain begins to work", &["domain_changed"], false)
            .await;
        assert_eq!(items[0].host.as_deref(), Some(row.host.as_str()));
    }
    // An app that comes back: a gateway knows "no such domain" only by the host.
    for (step, back) in [("trash", false), ("restore", true)] {
        let req = post(cx, format!("/v1/nodes/{app}/{step}")).json(json!({}));
        cx.ok(Who::Owner, req, &[200]).await?;
        let items = feed.news().await;
        assert!(items.iter().any(|i| i.kind == "tenant_apps_changed"));
        if postgres {
            let host = |i: &InvalidationItem| i.host.as_deref() == Some(row.host.as_str());
            assert_eq!(items.iter().any(host), back, "{step}: {items:?}");
        }
    }
    let now = next();
    let lost = CheckUpdate::ActiveCnameLost {
        now,
        pending_expires_at: now + Duration::from_secs(3 * 86_400),
    };
    domains.record_check(a.id, row.id, lost).await.unwrap();
    feed.made("a domain stops to work", &["domain_changed"], false)
        .await;
    let remove = delete(cx, app_path(app, &format!("/domains/{}", a.app_domain)));
    cx.ok(Who::Owner, remove, &[200, 204]).await?;
    let items = feed
        .made("a domain is removed", &["domain_changed"], false)
        .await;
    assert_eq!(items[0].host.as_deref(), Some(row.host.as_str()));

    // Sign-ins: each by its ID, so the other visitors of the app keep theirs.
    let user = a.user_id(Who::Member);
    let (platform, _) = s.identity.create_session(user, None).await.unwrap();
    let binding = AppBinding::live(a.id, app);
    let mut sessions = Vec::new();
    for _ in 0..3 {
        let code = NewAppCode {
            binding,
            user,
            platform_session: platform.id,
            state: "state".into(),
        };
        let code = s.identity.create_app_code(code).await.unwrap();
        let session = s.identity.redeem_app_code(&binding, &code, "state").await;
        sessions.push(session.unwrap().unwrap());
    }
    feed.made("sign-ins", &[], false).await;
    let ended = |items: &[InvalidationItem]| -> BTreeSet<_> {
        items.iter().filter_map(|i| i.target_id).collect()
    };
    let (first, secret) = &sessions[0];
    s.identity.end_app_session(a.id, secret).await.unwrap();
    let items = feed
        .made("a sign-out of the app", &["app_session_ended"], false)
        .await;
    assert_eq!(ended(&items), [first.id].into());
    s.identity.end_session(user, platform.id).await.unwrap();
    let items = feed
        .made("a sign-out of Ruum", &["app_session_ended"], false)
        .await;
    assert_eq!(ended(&items), [sessions[1].0.id, sessions[2].0.id].into());

    // People and agents.
    let agent = post(cx, format!("/v1/agents/{}/disable", cx.p(Who::Agent).id));
    cx.ok(Who::Member, agent, &[200]).await?;
    feed.made("an agent is disabled", &["tenant_access_changed"], false)
        .await;
    let guest = cx.p(Who::GuestView).id;
    let member = delete(cx, format!("/v1/tenants/{}/members/{guest}", a.id));
    cx.ok(Who::Owner, member, &[200, 204]).await?;
    let items = feed.news().await;
    assert!(items.iter().any(|i| i.kind == "tenant_access_changed"));

    // The tree above the app.
    let trash = post(cx, format!("/v1/nodes/{}/trash", a.projects));
    cx.ok(Who::Owner, trash, &[200]).await?;
    let items = feed.news().await;
    assert!(items.iter().any(|i| i.kind == "tenant_apps_changed"));
    let restore = post(cx, format!("/v1/nodes/{}/restore", a.projects)).json(json!({}));
    cx.ok(Who::Owner, restore, &[200]).await?;
    let items = feed.news().await;
    assert!(items.iter().any(|i| i.kind == "tenant_apps_changed"));
    Ok(())
}
