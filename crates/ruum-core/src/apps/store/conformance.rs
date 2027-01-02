//! The conformance suite of [`AppStore`]: the memory store and the Postgres store pass the same
//! cases (`tests` below runs both; the Postgres run needs `DATABASE_URL`).

use super::*;
use crate::actor::Context;
use crate::error::ErrorCode;
use crate::ids::UserId;

/// What a case needs from a backend.
#[async_trait]
pub(crate) trait Harness: Send + Sync {
    fn store(&self) -> &dyn AppStore;
    /// A new tenant and a user of it.
    async fn tenant(&self) -> (TenantId, UserId);
    /// A new web app node in the tenant (the typed node rows that `apps` refers to).
    async fn app_node(&self, tenant: TenantId, user: UserId) -> NodeId;
    /// Sets a workspace's own limits on running sandboxes and builds (card LIM-1).
    async fn set_workspace_limits(
        &self,
        tenant: TenantId,
        sandboxes: Option<u32>,
        builds: Option<u32>,
    );
    /// Makes `id` a preview of the release before leases (card PUBLISH-2).
    async fn drop_preview_lease(&self, tenant: TenantId, id: Uuid);
    /// Puts `app` in the trash, or takes it out.
    async fn set_trashed(&self, tenant: TenantId, app: NodeId, on: bool);
    /// Moves the workspace to a plan without always-on apps.
    async fn smaller_plan(&self, tenant: TenantId);
}

pub(crate) fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

pub(crate) fn app(node: NodeId, slug: &str) -> NewApp {
    NewApp {
        node_id: node,
        slug: slug.into(),
        settings: AppSettings::default(),
    }
}

pub(crate) fn deployment(app: NodeId, env: Environment, state: DeploymentState) -> NewDeployment {
    NewDeployment {
        image_digest: None,
        id: Uuid::now_v7(),
        app_node_id: app,
        environment: env,
        state,
        short_id: super::super::slugs::short_id(),
        label: Some("plant list".into()),
        draft: None,
        source: DeploymentSource {
            kind: "file".into(),
            node_id: Some(NodeId::new()),
            version_id: Some(VersionId::new()),
            files: None,
        },
        archive: Archive {
            content_hash: [7; 32],
            size: 10,
            chunks: vec![1, 2, 3],
        },
        manifest: Some(serde_json::json!({ "runtime": "static" })),
        stages: serde_json::json!([]),
        migrations: serde_json::json!([]),
        published_from: None,
        new_chunks: Vec::new(),
        expires_at: None,
    }
}

/// A unique slug per run (the Postgres runs of one database share the global indexes).
fn unique(base: &str) -> String {
    format!("{base}-{}", &Uuid::now_v7().simple().to_string()[20..])
}

/// Tenant slugs are unique across tenants and made once; approvals start off.
pub(crate) async fn tenant_slugs_span_tenants(h: &dyn Harness) {
    let s = h.store();
    let (a, _) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let garden = unique("garden");
    let other = unique("garden");
    assert!(s.tenant_settings(a).await.unwrap().is_none());
    let ta = s
        .ensure_tenant_settings(a, std::slice::from_ref(&garden))
        .await
        .unwrap();
    assert_eq!(ta.slug, garden);
    assert!(!ta.public_apps_approved && !ta.custom_domains_approved);
    // B cannot take A's slug; it gets the next candidate.
    let tb = s
        .ensure_tenant_settings(b, &[garden.clone(), other.clone()])
        .await
        .unwrap();
    assert_eq!(tb.slug, other);
    // Made once: a second call keeps the slug.
    let again = s.ensure_tenant_settings(a, &[unique("x")]).await.unwrap();
    assert_eq!(again.slug, garden);
    // Every candidate taken: conflict, nothing made.
    let (c, _) = h.tenant().await;
    let e = s
        .ensure_tenant_settings(c, &[garden.clone(), other.clone()])
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert!(s.tenant_settings(c).await.unwrap().is_none());
    // Approvals: per tenant.
    let t = s
        .set_approval(
            a,
            &[],
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: Some(true),
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    assert!(t.public_apps_approved && t.custom_domains_approved);
    assert!(
        !s.tenant_settings(b)
            .await
            .unwrap()
            .unwrap()
            .public_apps_approved
    );
    let t = s
        .set_approval(
            a,
            &[],
            ApprovalChange {
                public_apps: Some(false),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    assert!(!t.public_apps_approved && t.custom_domains_approved);
    // Several tenants at once (backlog T-565): what `tenant_settings` says for each one that is
    // named and has settings, and never a tenant that is not named.
    let both = s.settings_of_tenants(&[a, b, c]).await.unwrap();
    assert_eq!(both.len(), 2);
    for tenant in [a, b] {
        let one = s.tenant_settings(tenant).await.unwrap().unwrap();
        let of = &both[&tenant];
        assert_eq!(of.tenant_id, tenant);
        assert_eq!(of.slug, one.slug);
        assert_eq!(of.public_apps_approved, one.public_apps_approved);
        assert_eq!(of.custom_domains_approved, one.custom_domains_approved);
    }
    let only_b = s.settings_of_tenants(&[b]).await.unwrap();
    assert_eq!(only_b.keys().collect::<Vec<_>>(), [&b]);
    assert!(s.settings_of_tenants(&[]).await.unwrap().is_empty());
}

/// App rows belong to their tenant: another tenant never reads, changes or removes them, and has
/// its own slug space.
pub(crate) async fn apps_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let na = h.app_node(a, ua).await;
    let nb = h.app_node(b, ub).await;
    let row = s
        .insert_app(&ctx(a, ua), app(na, "planner"))
        .await
        .unwrap()
        .expect("the slug is free");
    assert_eq!(
        (row.tenant_id, row.node_id, row.slug.as_str()),
        (a, na, "planner")
    );
    assert_eq!(row.settings, AppSettings::default());
    assert!(row.live_deployment_id.is_none() && row.slug_fixed_at.is_none());
    assert_eq!(s.get_app(a, na).await.unwrap().unwrap(), row);
    assert!(s.get_app(b, na).await.unwrap().is_none());
    // The app slug space is per tenant: B has its own `planner`.
    assert_eq!(
        s.slug_state(b, "planner", nb).await.unwrap(),
        SlugState::Free
    );
    assert!(
        s.insert_app(&ctx(b, ub), app(nb, "planner"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(s.count_apps(a).await.unwrap(), 1);
    assert_eq!(s.count_apps(b).await.unwrap(), 1);
    // B cannot change A's settings.
    let changed = AppSettings {
        raw_copy_days: 7,
        ..AppSettings::default()
    };
    let data = settings_changed_data(&["raw_copy_days"], &changed);
    let e = s
        .update_settings(
            &ctx(b, ub),
            na,
            &AppSettings::default(),
            &changed,
            data.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 404);
    assert_eq!(
        s.get_app(a, na)
            .await
            .unwrap()
            .unwrap()
            .settings
            .raw_copy_days,
        0
    );
    let (after, change) = s
        .update_settings(
            &ctx(a, ua),
            na,
            &AppSettings::default(),
            &changed,
            data.clone(),
        )
        .await
        .unwrap()
        .expect("the stored settings are the expected ones");
    assert_eq!(after.settings.raw_copy_days, 7);
    assert!(change.seq.is_some(), "the change has a journal entry");
    assert_eq!(change.actor, Actor::user(ua));
    // A write based on an old copy (the defaults) does not overwrite the newer settings.
    let stale = AppSettings {
        telemetry_mode: crate::apps::settings::TelemetryMode::Full,
        ..AppSettings::default()
    };
    assert!(
        s.update_settings(&ctx(a, ua), na, &AppSettings::default(), &stale, data)
            .await
            .unwrap()
            .is_none(),
        "a compare-and-swap with an old copy writes nothing"
    );
    assert_eq!(s.get_app(a, na).await.unwrap().unwrap().settings, changed);
    // B's removal of A's node changes nothing.
    s.remove_app(b, na).await.unwrap();
    assert!(s.get_app(a, na).await.unwrap().is_some());
    // A deployment of A is not reachable from B.
    let d = s
        .insert_deployment(
            &ctx(a, ua),
            deployment(na, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    assert!(s.get_deployment(b, na, d.id).await.unwrap().is_none());
    assert!(s.get_deployment(b, nb, d.id).await.unwrap().is_none());
    assert!(
        s.list_deployments(b, na, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        !s.set_deployment_state(b, d.id, DeploymentState::Failed)
            .await
            .unwrap()
    );
    assert_eq!(
        s.get_deployment(a, na, d.id).await.unwrap().unwrap().state,
        DeploymentState::Ready
    );
    // B cannot deploy to A's app.
    let e = s
        .insert_deployment(
            &ctx(b, ub),
            deployment(na, Environment::Preview, DeploymentState::Pending),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 404);
}

/// A slug given once is never given to another app of the tenant, also after that app is gone;
/// the same app node gets it back.
pub(crate) async fn used_slugs_are_never_given_again(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let x = h.app_node(a, ua).await;
    let y = h.app_node(a, ua).await;
    s.insert_app(&ctx(a, ua), app(x, "planner"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s.slug_state(a, "planner", y).await.unwrap(),
        SlugState::InUse(x)
    );
    assert_eq!(
        s.slug_state(a, "planner", x).await.unwrap(),
        SlugState::Free
    );
    // Taken now: nothing is written.
    assert!(
        s.insert_app(&ctx(a, ua), app(y, "planner"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(s.get_app(a, y).await.unwrap().is_none());
    // X is purged: its slug stays used.
    s.insert_deployment(
        &ctx(a, ua),
        deployment(x, Environment::Live, DeploymentState::Live),
    )
    .await
    .unwrap();
    s.remove_app(a, x).await.unwrap();
    assert!(s.get_app(a, x).await.unwrap().is_none());
    assert!(
        s.list_deployments(a, x, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        s.slug_state(a, "planner", y).await.unwrap(),
        SlugState::Retired
    );
    assert!(
        s.insert_app(&ctx(a, ua), app(y, "planner"))
            .await
            .unwrap()
            .is_none()
    );
    // The same node may have it again (a restore).
    assert_eq!(
        s.slug_state(a, "planner", x).await.unwrap(),
        SlugState::Free
    );
    // Another slug is fine.
    assert!(
        s.insert_app(&ctx(a, ua), app(y, "planner-2"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(s.count_apps(a).await.unwrap(), 1);
}

/// Deployments: newest first, the environment filter, paging, and a release that becomes the
/// live deployment with a version and fixes the slug.
pub(crate) async fn deployments_list_and_releases(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, "planner")).await.unwrap().unwrap();
    let p1 = s
        .insert_deployment(
            &c,
            deployment(n, Environment::Preview, DeploymentState::Pending),
        )
        .await
        .unwrap();
    assert!(p1.version_id.is_none() && p1.published_at.is_none());
    assert_eq!(p1.created_by, Actor::user(ua));
    let l1 = s
        .insert_deployment(&c, deployment(n, Environment::Live, DeploymentState::Live))
        .await
        .unwrap();
    assert!(l1.version_id.is_some() && l1.published_at.is_some());
    let row = s.get_app(a, n).await.unwrap().unwrap();
    assert_eq!(row.live_deployment_id, Some(l1.id));
    assert!(row.slug_fixed_at.is_some());
    let l2 = s
        .insert_deployment(&c, deployment(n, Environment::Live, DeploymentState::Live))
        .await
        .unwrap();
    assert_ne!(l1.version_id, l2.version_id);
    assert_eq!(
        s.get_app(a, n).await.unwrap().unwrap().live_deployment_id,
        Some(l2.id)
    );
    assert_eq!(
        s.get_deployment(a, n, l1.id).await.unwrap().unwrap().state,
        DeploymentState::Superseded
    );
    let all = s
        .list_deployments(a, n, None, PageRequest::default())
        .await
        .unwrap();
    let ids: Vec<Uuid> = all.items.iter().map(|d| d.id).collect();
    assert_eq!(ids, [l2.id, l1.id, p1.id]);
    assert!(all.next_cursor.is_none());
    let live = s
        .list_deployments(a, n, Some(Environment::Live), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(live.items.len(), 2);
    let first = s
        .list_deployments(
            a,
            n,
            None,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let rest = s
        .list_deployments(
            a,
            n,
            None,
            PageRequest {
                cursor: first.next_cursor.clone(),
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items.iter().map(|d| d.id).collect::<Vec<_>>(), [p1.id]);
    assert!(rest.next_cursor.is_none());
    // A deployment is read under its own app only.
    let other = h.app_node(a, ua).await;
    assert!(s.get_deployment(a, other, p1.id).await.unwrap().is_none());
    // The state changes.
    assert!(
        s.set_deployment_state(a, p1.id, DeploymentState::Running)
            .await
            .unwrap()
    );
    let got = s.get_deployment(a, n, p1.id).await.unwrap().unwrap();
    assert_eq!(got.state, DeploymentState::Running);
    assert_eq!(got.source, p1.source);
    assert_eq!(got.archive, p1.archive);
    assert_eq!(got.manifest, p1.manifest);
    // A bad cursor is a bad request.
    let e = s
        .list_deployments(
            a,
            n,
            None,
            PageRequest {
                cursor: Some(Cursor("nope".into())),
                limit: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 400);
}

/// Open previews (card SEC-2, backlog P-158): only previews that are `pending`, `running` or
/// `ready` and not expired are listed, newest first; the filter is in the query, so an old
/// open preview behind many newer ended ones is on the first page; paging reads them all; no
/// other app's or tenant's previews.
pub(crate) async fn open_previews_are_filtered_in_the_query(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, &unique("previews")))
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let mut open = Vec::new();
    for state in [
        DeploymentState::Pending,
        DeploymentState::Running,
        DeploymentState::Ready,
    ] {
        open.push(
            s.insert_deployment(&c, deployment(n, Environment::Preview, state))
                .await
                .unwrap()
                .id,
        );
    }
    let mut later = deployment(n, Environment::Preview, DeploymentState::Ready);
    later.expires_at = Some(now + time::Duration::hours(1));
    open.push(s.insert_deployment(&c, later).await.unwrap().id);
    // More than one page of newer ended previews, and a live deployment.
    for i in 0..105 {
        let mut d = match i % 5 {
            0 => deployment(n, Environment::Preview, DeploymentState::Failed),
            1 => deployment(n, Environment::Preview, DeploymentState::Superseded),
            2 => deployment(n, Environment::Preview, DeploymentState::Expired),
            3 => deployment(n, Environment::Preview, DeploymentState::RolledBack),
            _ => deployment(n, Environment::Preview, DeploymentState::Ready),
        };
        if i % 5 == 4 {
            d.expires_at = Some(now - time::Duration::seconds(1));
        }
        s.insert_deployment(&c, d).await.unwrap();
    }
    s.insert_deployment(&c, deployment(n, Environment::Live, DeploymentState::Live))
        .await
        .unwrap();
    // Another app of the tenant and another tenant have open previews too.
    let other = h.app_node(a, ua).await;
    s.insert_app(&c, app(other, &unique("other")))
        .await
        .unwrap()
        .unwrap();
    s.insert_deployment(
        &c,
        deployment(other, Environment::Preview, DeploymentState::Ready),
    )
    .await
    .unwrap();
    let (b, ub) = h.tenant().await;
    let nb = h.app_node(b, ub).await;
    let cb = ctx(b, ub);
    s.insert_app(&cb, app(nb, &unique("theirs")))
        .await
        .unwrap()
        .unwrap();
    s.insert_deployment(
        &cb,
        deployment(nb, Environment::Preview, DeploymentState::Ready),
    )
    .await
    .unwrap();
    open.reverse();
    let all = s
        .list_open_previews(a, n, now, false, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(all.items.iter().map(|d| d.id).collect::<Vec<_>>(), open);
    assert!(all.next_cursor.is_none());
    // Only the ready ones (the newest two), also with a page of one.
    let ready = s
        .list_open_previews(a, n, now, true, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(
        ready.items.iter().map(|d| d.id).collect::<Vec<_>>(),
        open[..2]
    );
    let first = s
        .list_open_previews(
            a,
            n,
            now,
            true,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    let second = s
        .list_open_previews(
            a,
            n,
            now,
            true,
            PageRequest {
                cursor: first.next_cursor.clone(),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items[0].id, open[0]);
    assert_eq!(second.items[0].id, open[1]);
    assert!(second.next_cursor.is_none());
    // Paging reads every open preview once.
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = s
            .list_open_previews(
                a,
                n,
                now,
                false,
                PageRequest {
                    cursor,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        seen.extend(page.items.iter().map(|d| d.id));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, open);
    // Past the expiry of the later preview it is not open any more.
    let past = s
        .list_open_previews(
            a,
            n,
            now + time::Duration::hours(2),
            false,
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(past.items.len(), 3);
    // Another tenant reads none of this app's previews.
    assert!(
        s.list_open_previews(b, n, now, false, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // Card LIM-1 (backlog T-129): only the `secrets` of each open preview's manifest, in the
    // same order and with the same cursors.
    let sec = h.app_node(a, ua).await;
    s.insert_app(&c, app(sec, &unique("secrets")))
        .await
        .unwrap()
        .unwrap();
    let mut want = Vec::new();
    for (i, secrets) in [
        Some(serde_json::json!(["API_KEY"])),
        None,
        Some(serde_json::json!({ "SESSION": { "generate": "hex32" } })),
    ]
    .into_iter()
    .enumerate()
    {
        let mut d = deployment(sec, Environment::Preview, DeploymentState::Ready);
        let mut m = serde_json::json!({ "runtime": "node22", "start": format!("node {i}.js") });
        if let Some(v) = &secrets {
            m["secrets"] = v.clone();
        }
        d.manifest = Some(m);
        s.insert_deployment(&c, d).await.unwrap();
        want.push(secrets);
    }
    // An ended preview with secrets is not read.
    let mut ended = deployment(sec, Environment::Preview, DeploymentState::Failed);
    ended.manifest = Some(serde_json::json!({ "runtime": "node22", "secrets": ["OLD"] }));
    s.insert_deployment(&c, ended).await.unwrap();
    want.reverse();
    let mut got = Vec::new();
    let mut cursor = None;
    loop {
        let page = s
            .open_preview_secrets(
                a,
                sec,
                now,
                PageRequest {
                    cursor: cursor.clone(),
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        let rows = s
            .list_open_previews(
                a,
                sec,
                now,
                false,
                PageRequest {
                    cursor,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        assert_eq!(page.next_cursor, rows.next_cursor, "the same cursors");
        got.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(got, want);
    // Another tenant reads none of them.
    assert!(
        s.open_preview_secrets(b, sec, now, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

/// A preview's stages, its finish (with draft supersession), a failure, releases with the
/// compare of the live deployment, versions and their deployments, approvals and the expiry
/// of previews (card W-2s).
pub(crate) async fn previews_releases_and_versions(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, &unique("planner")))
        .await
        .unwrap()
        .unwrap();
    // Two previews of one draft: the older ready one is superseded by the newer one.
    let mut d1 = deployment(n, Environment::Preview, DeploymentState::Running);
    d1.draft = Some("sortable".into());
    let p1 = s.insert_deployment(&c, d1).await.unwrap();
    let stages = serde_json::json!([{ "name": "image", "state": "running" }]);
    assert!(s.update_stages(a, p1.id, &stages).await.unwrap());
    let check = serde_json::json!({ "passed": true });
    assert_eq!(
        s.finish_preview(&c, p1.id, &stages, Some(&check))
            .await
            .unwrap(),
        DeploymentState::Ready
    );
    let got = s.get_deployment(a, n, p1.id).await.unwrap().unwrap();
    assert_eq!(
        (got.state, got.stages.clone()),
        (DeploymentState::Ready, stages.clone())
    );
    assert_eq!(got.check_result, Some(check.clone()));
    // A finished preview takes no more stages.
    assert!(!s.update_stages(a, p1.id, &stages).await.unwrap());
    let mut d2 = deployment(n, Environment::Preview, DeploymentState::Running);
    d2.draft = Some("sortable".into());
    let p2 = s.insert_deployment(&c, d2).await.unwrap();
    let mut d3 = deployment(n, Environment::Preview, DeploymentState::Running);
    d3.draft = Some("colours".into());
    let p3 = s.insert_deployment(&c, d3).await.unwrap();
    s.finish_preview(&c, p2.id, &stages, None).await.unwrap();
    s.finish_preview(&c, p3.id, &stages, None).await.unwrap();
    let state = |id| async move { s.get_deployment(a, n, id).await.unwrap().unwrap().state };
    assert_eq!(state(p1.id).await, DeploymentState::Superseded);
    assert_eq!(state(p2.id).await, DeploymentState::Ready);
    assert_eq!(state(p3.id).await, DeploymentState::Ready);
    // A failure.
    let p4 = s
        .insert_deployment(
            &c,
            deployment(n, Environment::Preview, DeploymentState::Running),
        )
        .await
        .unwrap();
    s.fail_deployment(&c, p4.id, &stages, None, "image", "image_failed")
        .await
        .unwrap();
    assert_eq!(state(p4.id).await, DeploymentState::Failed);
    // The first release: the live deployment must still be none.
    let mut r1 = deployment(n, Environment::Live, DeploymentState::Live);
    r1.published_from = Some(p2.id);
    r1.migrations = serde_json::json!([
        {
            "binding": "main",
            "database_id": Uuid::now_v7(),
            "name": "0001_init",
            "status": "applied"
        }
    ]);
    let wrong = Release {
        kind: ReleaseKind::Publish,
        expected_live: Some(p3.id),
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 1,
        rollback: None,
    };
    let e = s.release(&c, r1.clone(), wrong).await.unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert!(s.get_deployment(a, n, r1.id).await.unwrap().is_none());
    let publish = Release {
        kind: ReleaseKind::Publish,
        expected_live: None,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 1,
        rollback: None,
    };
    let v1 = s.release(&c, r1.clone(), publish.clone()).await.unwrap();
    assert_eq!(v1.deployment.version_id, Some(v1.version.id));
    assert_eq!(v1.deployment.state, DeploymentState::Live);
    assert_eq!(v1.deployment.migrations, r1.migrations);
    assert_eq!(v1.version.node_id, n);
    assert_eq!(v1.version.actor, Actor::user(ua));
    let row = s.get_app(a, n).await.unwrap().unwrap();
    assert_eq!(row.live_deployment_id, Some(r1.id));
    assert!(row.slug_fixed_at.is_some());
    // A rollback copy: the live deployment is compared, the old one is superseded.
    let r2 = deployment(n, Environment::Live, DeploymentState::Live);
    let stale = s
        .release(&c, r2.clone(), publish.clone())
        .await
        .unwrap_err();
    assert_eq!(stale.http_status(), 409);
    let v2 = s
        .release(
            &c,
            r2.clone(),
            Release {
                kind: ReleaseKind::Rollback,
                expected_live: Some(r1.id),
                restored_from: Some(v1.version.id),
                rollback_of: Some(r1.id),
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(v2.version.restored_from, Some(v1.version.id));
    assert_eq!(state(r1.id).await, DeploymentState::Superseded);
    let versions = s
        .list_versions(
            a,
            n,
            crate::versions::VersionFilter::default(),
            PageRequest::default(),
        )
        .await
        .unwrap();
    let ids: Vec<VersionId> = versions.items.iter().map(|v| v.id).collect();
    assert_eq!(ids, [v2.version.id, v1.version.id]);
    let (v, d) = s.release_of(a, n, v1.version.id).await.unwrap().unwrap();
    assert_eq!((v.id, d), (v1.version.id, r1.id));
    assert!(
        s.release_of(a, n, VersionId::new())
            .await
            .unwrap()
            .is_none()
    );
    // An approval request of an agent's publish.
    let ap = s
        .insert_approval(
            &c,
            NewApproval {
                id: Uuid::now_v7(),
                app_node_id: n,
                deployment_id: p3.id,
                changes: serde_json::json!({ "roles_added": [] }),
                bound_archive_hash: [7; 32],
                bound_manifest_hash: [8; 32],
                bound_bindings: serde_json::json!([]),
                expires_at: crate::now() + time::Duration::hours(1),
            },
        )
        .await
        .unwrap();
    assert_eq!((ap.status.as_str(), ap.deployment_id), ("pending", p3.id));
    assert_eq!(ap.requested_by, Actor::user(ua));
    // The sweeper ends a ready preview whose expiry passed, and only that one.
    let mut old = deployment(n, Environment::Preview, DeploymentState::Ready);
    old.expires_at = Some(crate::now() - time::Duration::minutes(1));
    let old = s.insert_deployment(&c, old).await.unwrap();
    let mut fresh = deployment(n, Environment::Preview, DeploymentState::Ready);
    fresh.expires_at = Some(crate::now() + time::Duration::days(1));
    let fresh = s.insert_deployment(&c, fresh).await.unwrap();
    let mut ended = Vec::new();
    for _ in 0..100 {
        let got = s.expire_previews(crate::now(), 1000).await.unwrap();
        if got.is_empty() {
            break;
        }
        ended.extend(got);
    }
    assert!(
        ended
            .iter()
            .any(|e| e.id == old.id && e.tenant_id == a && e.app_node_id == n)
    );
    assert!(!ended.iter().any(|e| e.id == fresh.id));
    assert_eq!(state(old.id).await, DeploymentState::Expired);
    assert_eq!(state(fresh.id).await, DeploymentState::Ready);
    // A purge removes the app with its deployments, also while an agent's approval is
    // pending (the approval names a deployment; review W-2s, Kimi 2).
    s.remove_app(a, n).await.unwrap();
    assert!(s.get_app(a, n).await.unwrap().is_none());
    assert!(s.get_deployment(a, n, p3.id).await.unwrap().is_none());
}

/// The deployment writes and reads of card W-2s stay in their tenant.
pub(crate) async fn deployments_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    s.insert_app(&ca, app(n, &unique("planner")))
        .await
        .unwrap()
        .unwrap();
    let p = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Running),
        )
        .await
        .unwrap();
    let stages = serde_json::json!([]);
    assert!(!s.update_stages(b, p.id, &stages).await.unwrap());
    assert!(s.finish_preview(&cb, p.id, &stages, None).await.is_err());
    assert!(
        s.fail_deployment(&cb, p.id, &stages, None, "image", "x")
            .await
            .is_err()
    );
    assert!(s.get_deployment(b, n, p.id).await.unwrap().is_none());
    // A release under another tenant's app is refused; nothing changes in A.
    let r = deployment(n, Environment::Live, DeploymentState::Live);
    let publish = Release {
        kind: ReleaseKind::Publish,
        expected_live: None,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback: None,
    };
    assert!(s.release(&cb, r.clone(), publish.clone()).await.is_err());
    assert!(
        s.get_app(a, n)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id
            .is_none()
    );
    let v = s.release(&ca, r, publish).await.unwrap();
    assert!(s.release_of(b, n, v.version.id).await.unwrap().is_none());
    assert!(
        s.list_versions(
            b,
            n,
            crate::versions::VersionFilter::default(),
            PageRequest::default()
        )
        .await
        .unwrap()
        .items
        .is_empty()
    );
    assert_eq!(
        s.get_deployment(a, n, p.id).await.unwrap().unwrap().state,
        DeploymentState::Running
    );
}

/// The garbage collection of static sites reads which deployments may still be served or
/// deployed again: live ones (also superseded releases, a rollback deploys them again) and
/// previews that have not ended, and which may still write their site (pending and running
/// ones, with their creation time); only the tenant's own (backlog W2S-1).
pub(crate) async fn static_deployments_say_what_is_reachable(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, &unique("static")))
        .await
        .unwrap()
        .unwrap();
    let mut ids = std::collections::HashMap::new();
    for (env, state) in [
        (Environment::Preview, DeploymentState::Pending),
        (Environment::Preview, DeploymentState::Running),
        (Environment::Preview, DeploymentState::Ready),
        (Environment::Live, DeploymentState::Live),
        (Environment::Live, DeploymentState::Live),
    ] {
        let d = s
            .insert_deployment(&c, deployment(n, env, state))
            .await
            .unwrap();
        let writing = matches!(state, DeploymentState::Pending | DeploymentState::Running);
        ids.insert(d.id, (true, writing));
    }
    for state in [
        DeploymentState::Failed,
        DeploymentState::Expired,
        DeploymentState::Superseded,
    ] {
        let d = s
            .insert_deployment(
                &c,
                deployment(n, Environment::Preview, DeploymentState::Running),
            )
            .await
            .unwrap();
        assert!(s.set_deployment_state(a, d.id, state).await.unwrap());
        ids.insert(d.id, (false, false));
    }
    let start = crate::now() - time::Duration::minutes(5);
    let got: std::collections::HashMap<Uuid, (bool, bool)> = s
        .static_deployments(a)
        .await
        .unwrap()
        .into_iter()
        .map(|d| {
            assert_eq!(d.app_node_id, n);
            if let Some(t) = d.in_flight_since {
                assert!(t > start, "{t}");
            }
            (d.id, (d.reachable, d.in_flight_since.is_some()))
        })
        .collect();
    // The first live release is superseded by the second, and still reachable.
    assert_eq!(got, ids);
    // Another tenant sees none of them; its usage starts empty.
    let other = h.app_node(b, ub).await;
    s.insert_app(&ctx(b, ub), app(other, &unique("static")))
        .await
        .unwrap()
        .unwrap();
    assert!(s.static_deployments(b).await.unwrap().is_empty());
    assert_eq!(s.storage_usage(b).await.unwrap().file_bytes, 0);
    // The site lock can be taken and dropped, shared and exclusive.
    let wait = std::time::Duration::from_secs(5);
    let one = s.lock_static_sites(a, false, wait).await.unwrap();
    let two = s.lock_static_sites(a, false, wait).await.unwrap();
    drop((one, two));
    let all = s.lock_static_sites(a, true, wait).await.unwrap();
    drop(all);
}

/// The purge of an app's static sites reads keyset pages of that app's deployment IDs only, in
/// ID order, and keeps its cursor per app until the app's rows go; another tenant sees neither
/// (backlog W2S-4).
pub(crate) async fn purge_pages_stay_in_their_app(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let c = ctx(a, ua);
    let n = h.app_node(a, ua).await;
    let other = h.app_node(a, ua).await;
    s.insert_app(&c, app(n, &unique("purged")))
        .await
        .unwrap()
        .unwrap();
    s.insert_app(&c, app(other, &unique("kept")))
        .await
        .unwrap()
        .unwrap();
    let mut mine = Vec::new();
    for _ in 0..5 {
        // Rows of the other app between the purged app's rows.
        s.insert_deployment(
            &c,
            deployment(other, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
        let d = s
            .insert_deployment(
                &c,
                deployment(n, Environment::Preview, DeploymentState::Ready),
            )
            .await
            .unwrap();
        mine.push(d.id);
    }
    mine.sort_unstable();
    let first = s.app_deployment_ids_after(a, n, None, 2).await.unwrap();
    assert_eq!(first, mine[..2]);
    let second = s
        .app_deployment_ids_after(a, n, Some(first[1]), 2)
        .await
        .unwrap();
    assert_eq!(second, mine[2..4]);
    let rest = s
        .app_deployment_ids_after(a, n, Some(second[1]), 10)
        .await
        .unwrap();
    assert_eq!(rest, mine[4..]);
    assert!(
        s.app_deployment_ids_after(a, n, Some(mine[4]), 10)
            .await
            .unwrap()
            .is_empty()
    );
    // The cursor: none at first, then the last stored one, per app.
    assert_eq!(s.static_purge_cursor(a, n).await.unwrap(), None);
    s.set_static_purge_cursor(a, n, mine[1]).await.unwrap();
    s.set_static_purge_cursor(a, n, mine[3]).await.unwrap();
    assert_eq!(s.static_purge_cursor(a, n).await.unwrap(), Some(mine[3]));
    assert_eq!(s.static_purge_cursor(a, other).await.unwrap(), None);
    // Another tenant sees no page and no cursor of tenant A's app, and its own cursor of the
    // same app node ID stays apart.
    assert!(
        s.app_deployment_ids_after(b, n, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    // Also not after a cursor: the page after a cursor is its own statement on Postgres.
    assert!(
        s.app_deployment_ids_after(b, n, Some(Uuid::nil()), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.static_purge_cursor(b, n).await.unwrap(), None);
    let bn = h.app_node(b, ub).await;
    s.set_static_purge_cursor(b, bn, mine[0]).await.unwrap();
    assert_eq!(s.static_purge_cursor(a, bn).await.unwrap(), None);
    assert_eq!(s.static_purge_cursor(b, bn).await.unwrap(), Some(mine[0]));
    // The cursor goes with the app's rows; the other app keeps its rows.
    s.remove_app(a, n).await.unwrap();
    assert_eq!(s.static_purge_cursor(a, n).await.unwrap(), None);
    assert!(
        s.app_deployment_ids_after(a, n, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.app_deployment_ids_after(a, other, None, 10)
            .await
            .unwrap()
            .len(),
        5
    );
    assert_eq!(s.static_purge_cursor(b, bn).await.unwrap(), Some(mine[0]));
}

fn new_binding(app: NodeId, dep: Uuid, name: &str, target: NodeId) -> NewBinding {
    NewBinding {
        id: Uuid::now_v7(),
        app_node_id: app,
        deployment_id: dep,
        principal_id: dep,
        name: name.into(),
        kind: BindingKind::Node,
        target_node_id: target,
        role: Some(crate::authz::Role::View),
        api: None,
        scopes: Vec::new(),
        on_behalf_of_user: false,
    }
}

/// Whether `app:<principal>` may `call` `app_api_scope:<target>/orders/orders|read` (card B-3b).
async fn can_call(authz: &dyn crate::authz::Authz, principal: Uuid, target: NodeId) -> bool {
    authz
        .check(
            &crate::authz::SubjectRef::object(crate::authz::ObjectRef::new("app", principal)),
            "call",
            &crate::apps::bindings::api_scope_object(target, "orders", "orders.read"),
            None,
        )
        .await
        .unwrap()
}

async fn app_sees(authz: &dyn crate::authz::Authz, principal: Uuid, node: NodeId) -> bool {
    authz
        .check(
            &crate::authz::SubjectRef::object(crate::authz::ObjectRef::new("app", principal)),
            "view",
            &crate::authz::ObjectRef::node(node),
            None,
        )
        .await
        .unwrap()
}

/// Binding rows (card B-1): a grant writes the row, its entry and its tuple; a revoke marks
/// the row and deletes the tuple only when no other active row of the principal implies it;
/// ended previews, targets and tenants are listed; a purge deletes rows and tuples.
pub(crate) async fn bindings_rows_and_their_end(h: &dyn Harness) {
    let s = h.store();
    let authz = crate::authz::memory::MemoryAuthz::default();
    let (t, u) = h.tenant().await;
    let n = h.app_node(t, u).await;
    let c = ctx(t, u);
    s.insert_app(&c, app(n, &unique("bound")))
        .await
        .unwrap()
        .unwrap();
    let p = s
        .insert_deployment(
            &c,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    // The app node is the target: a node of the tenant in both backends.
    let rows = s
        .grant_bindings(
            &c,
            &authz,
            vec![
                new_binding(n, p.id, "docs", n),
                new_binding(n, p.id, "again", n),
            ],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.is_active() && r.granted_by == c.actor)
    );
    assert!(app_sees(&authz, p.id, n).await);
    let listed = s
        .list_bindings(
            t,
            &BindingQuery {
                principal: Some(p.id),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed, rows);
    // A keyset page starts after the given row.
    let after = s
        .list_bindings(
            t,
            &BindingQuery {
                principal: Some(p.id),
                after: Some(rows[0].id),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(after, rows[1..]);
    // Two rows imply one tuple: it stays until the last goes.
    let first = s
        .revoke_bindings(&c, &authz, &[rows[0].id], RevokeReason::Dropped)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].revoke_reason, Some(RevokeReason::Dropped));
    assert!(app_sees(&authz, p.id, n).await);
    // A second revoke of the same row ends nothing.
    assert!(
        s.revoke_bindings(&c, &authz, &[rows[0].id], RevokeReason::Dropped)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.binding_targets(t, None, 10).await.unwrap(), vec![n]);
    assert!(s.binding_targets(t, Some(n), 10).await.unwrap().is_empty());
    assert!(s.binding_tenants(None, 100_000).await.unwrap().contains(&t));
    // The preview ends: its active row is listed as ended.
    assert!(
        s.ended_preview_bindings(t, Some(n), 10)
            .await
            .unwrap()
            .is_empty()
    );
    s.set_deployment_state(t, p.id, DeploymentState::Expired)
        .await
        .unwrap();
    let ended = s.ended_preview_bindings(t, Some(n), 10).await.unwrap();
    assert_eq!(ended.iter().map(|b| b.id).collect::<Vec<_>>(), [rows[1].id]);
    s.revoke_bindings(&c, &authz, &[rows[1].id], RevokeReason::PreviewExpired)
        .await
        .unwrap();
    assert!(!app_sees(&authz, p.id, n).await);
    // A target whose rows are all revoked leaves the main repair pass (Kimi run 13 B-1,
    // finding 3); its tenant stays listed for the slow pass.
    assert!(s.binding_targets(t, None, 10).await.unwrap().is_empty());
    assert!(s.binding_tenants(None, 100_000).await.unwrap().contains(&t));
    // A grant to a deployment of nothing is refused.
    assert!(
        s.grant_bindings(&c, &authz, vec![new_binding(n, Uuid::now_v7(), "x", n)])
            .await
            .is_err()
    );
    // The purge deletes every row.
    let again = s
        .grant_bindings(&c, &authz, vec![new_binding(n, p.id, "docs", n)])
        .await
        .unwrap();
    assert!(app_sees(&authz, again[0].principal_id, n).await);
    // In bounded batches, oldest first (Kimi run 13 B-1, finding 4).
    assert_eq!(s.delete_app_bindings(t, &authz, n, 2).await.unwrap(), 2);
    assert_eq!(s.delete_app_bindings(t, &authz, n, 2).await.unwrap(), 1);
    assert_eq!(s.delete_app_bindings(t, &authz, n, 2).await.unwrap(), 0);
    assert!(!app_sees(&authz, p.id, n).await);
    assert!(
        s.list_bindings(
            t,
            &BindingQuery {
                limit: 10,
                ..Default::default()
            }
        )
        .await
        .unwrap()
        .is_empty()
    );
}

/// Binding rows stay in their tenant: another tenant lists, revokes and deletes nothing.
pub(crate) async fn bindings_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let authz = crate::authz::memory::MemoryAuthz::default();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    s.insert_app(&ca, app(n, &unique("bound")))
        .await
        .unwrap()
        .unwrap();
    let p = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let rows = s
        .grant_bindings(&ca, &authz, vec![new_binding(n, p.id, "docs", n)])
        .await
        .unwrap();
    // Tenant B cannot grant on A's deployment.
    assert!(
        s.grant_bindings(&cb, &authz, vec![new_binding(n, p.id, "docs", n)])
            .await
            .is_err()
    );
    let all = BindingQuery {
        limit: 10,
        ..Default::default()
    };
    for q in [
        all.clone(),
        BindingQuery {
            principal: Some(p.id),
            ..all.clone()
        },
        BindingQuery {
            app: Some(n),
            ..all.clone()
        },
        BindingQuery {
            target: Some(n),
            ..all.clone()
        },
        BindingQuery {
            deployment: Some(p.id),
            ..all.clone()
        },
        BindingQuery {
            after: Some(Uuid::nil()),
            ..all.clone()
        },
    ] {
        assert!(s.list_bindings(b, &q).await.unwrap().is_empty(), "{q:?}");
    }
    assert!(s.binding_targets(b, None, 10).await.unwrap().is_empty());
    s.set_deployment_state(a, p.id, DeploymentState::Expired)
        .await
        .unwrap();
    assert!(
        s.ended_preview_bindings(b, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.revoke_bindings(&cb, &authz, &[rows[0].id], RevokeReason::Dropped)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.delete_app_bindings(b, &authz, n, 10).await.unwrap(), 0);
    assert!(app_sees(&authz, p.id, n).await);
    assert_eq!(s.list_bindings(a, &all).await.unwrap().len(), 1);

    // Card B-3b: API binding rows write `app_api_scope` tuples, allow 0 preview_scopes on
    // preview rows (migration 0042), stay isolated by tenant on revoke, and remove their
    // consumer tuples when revoked by their own tenant.
    let api_row = NewBinding {
        id: Uuid::now_v7(),
        app_node_id: n,
        deployment_id: p.id,
        principal_id: p.id,
        name: "shop".into(),
        kind: BindingKind::Api,
        target_node_id: n,
        role: None,
        api: Some("orders".into()),
        scopes: vec!["orders.read".into()],
        on_behalf_of_user: false,
    };
    let empty_preview_api = NewBinding {
        id: Uuid::now_v7(),
        app_node_id: n,
        deployment_id: p.id,
        principal_id: p.id,
        name: "empty_shop".into(),
        kind: BindingKind::Api,
        target_node_id: n,
        role: None,
        api: Some("orders".into()),
        scopes: Vec::new(),
        on_behalf_of_user: false,
    };
    let granted_api = s
        .grant_bindings(&ca, &authz, vec![api_row, empty_preview_api])
        .await
        .unwrap();
    assert_eq!(granted_api.len(), 2);
    assert!(can_call(&authz, p.id, n).await);
    // Tenant B cannot revoke tenant A's API binding.
    assert!(
        s.revoke_bindings(&cb, &authz, &[granted_api[0].id], RevokeReason::Dropped)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(can_call(&authz, p.id, n).await);
    // Tenant A revoking removes the consumer tuple.
    let revoked = s
        .revoke_bindings(&ca, &authz, &[granted_api[0].id], RevokeReason::Dropped)
        .await
        .unwrap();
    assert_eq!(revoked.len(), 1);
    assert!(!can_call(&authz, p.id, n).await);
}

/// Card B-1d: the active `database_branch` rows of an app's binding by the draft label of
/// their preview, in their tenant only (another tenant, another name, another label, another
/// kind and a revoked row are not found).
pub(crate) async fn draft_branch_bindings_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let authz = crate::authz::memory::MemoryAuthz::default();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("drafted")))
        .await
        .unwrap()
        .unwrap();
    let mut d = deployment(n, Environment::Preview, DeploymentState::Ready);
    d.draft = Some("main".into());
    let p = s.insert_deployment(&ca, d).await.unwrap();
    let branch = NewBinding {
        kind: BindingKind::DatabaseBranch,
        role: Some(crate::authz::Role::Edit),
        ..new_binding(n, p.id, "shop", n)
    };
    let rows = s
        .grant_bindings(&ca, &authz, vec![branch, new_binding(n, p.id, "docs", n)])
        .await
        .unwrap();
    let found = s
        .draft_branch_bindings(a, n, "shop", "main", 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, rows[0].id);
    assert!(
        s.draft_branch_bindings(b, n, "shop", "main", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.draft_branch_bindings(a, n, "shop", "other", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.draft_branch_bindings(a, n, "docs", "main", 10)
            .await
            .unwrap()
            .is_empty()
    );
    s.revoke_bindings(&ca, &authz, &[rows[0].id], RevokeReason::PreviewExpired)
        .await
        .unwrap();
    assert!(
        s.draft_branch_bindings(a, n, "shop", "main", 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Card I-6: the edge's question before a certificate. A live host is known only while its app
/// has a live deployment; a preview host only with the short ID of a pending, running or ready
/// preview of that app that has not expired (review of I-6 1). Another tenant's app slug or short
/// ID, another app's short ID, an unknown slug, a swapped pair and a made-up short ID are not.
pub(crate) async fn app_hosts_are_known_only_for_real_apps(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    let ta = unique("hosta");
    let tb = unique("hostb");
    s.ensure_tenant_settings(a, std::slice::from_ref(&ta))
        .await
        .unwrap();
    s.ensure_tenant_settings(b, std::slice::from_ref(&tb))
        .await
        .unwrap();
    let slug = unique("site");
    let other_slug = unique("other");
    let b_slug = unique("bsite");
    let n = h.app_node(a, ua).await;
    let n2 = h.app_node(a, ua).await;
    let nb = h.app_node(b, ub).await;
    for (c, node, sl) in [(&ca, n, &slug), (&ca, n2, &other_slug), (&cb, nb, &b_slug)] {
        assert!(s.insert_app(c, app(node, sl)).await.unwrap().is_some());
    }
    // Never published: the live host serves nothing yet.
    assert!(!s.app_host_known(&ta, &slug, None).await.unwrap());
    let publish = Release {
        kind: ReleaseKind::Publish,
        expected_live: None,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback: None,
    };
    let live = s
        .release(
            &ca,
            deployment(n, Environment::Live, DeploymentState::Live),
            publish,
        )
        .await
        .unwrap()
        .deployment;
    assert!(s.app_host_known(&ta, &slug, None).await.unwrap());
    // The same app slug under another tenant's slug, an unknown app, an unknown tenant, the
    // slugs swapped: not known.
    assert!(!s.app_host_known(&tb, &slug, None).await.unwrap());
    assert!(!s.app_host_known(&ta, &unique("none"), None).await.unwrap());
    assert!(
        !s.app_host_known(&unique("nobody"), &slug, None)
            .await
            .unwrap()
    );
    assert!(!s.app_host_known(&slug, &ta, None).await.unwrap());
    // The live deployment's short ID is not a preview host.
    assert!(
        !s.app_host_known(&ta, &slug, Some(&live.short_id))
            .await
            .unwrap()
    );

    // A fresh preview is known from `pending` on, and while it is `ready`.
    let p = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Pending),
        )
        .await
        .unwrap();
    assert!(
        s.app_host_known(&ta, &slug, Some(&p.short_id))
            .await
            .unwrap()
    );
    assert!(
        s.set_deployment_state(a, p.id, DeploymentState::Ready)
            .await
            .unwrap()
    );
    assert!(
        s.app_host_known(&ta, &slug, Some(&p.short_id))
            .await
            .unwrap()
    );
    // A made-up short ID in front of a known app: not known.
    let made_up = super::super::slugs::short_id();
    assert!(!s.app_host_known(&ta, &slug, Some(&made_up)).await.unwrap());
    // The short ID under another tenant's slug: not known.
    assert!(
        !s.app_host_known(&tb, &slug, Some(&p.short_id))
            .await
            .unwrap()
    );
    // Another app's preview (same tenant): known for that app only.
    let p2 = s
        .insert_deployment(
            &ca,
            deployment(n2, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    assert!(
        s.app_host_known(&ta, &other_slug, Some(&p2.short_id))
            .await
            .unwrap()
    );
    assert!(
        !s.app_host_known(&ta, &slug, Some(&p2.short_id))
            .await
            .unwrap()
    );
    // Another tenant's preview: known for that tenant's host only.
    let pb = s
        .insert_deployment(
            &cb,
            deployment(nb, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    assert!(
        s.app_host_known(&tb, &b_slug, Some(&pb.short_id))
            .await
            .unwrap()
    );
    assert!(
        !s.app_host_known(&ta, &slug, Some(&pb.short_id))
            .await
            .unwrap()
    );
    assert!(
        !s.app_host_known(&ta, &b_slug, Some(&pb.short_id))
            .await
            .unwrap()
    );
    // A failed preview and an expired one: not known.
    assert!(
        s.set_deployment_state(a, p.id, DeploymentState::Failed)
            .await
            .unwrap()
    );
    assert!(
        !s.app_host_known(&ta, &slug, Some(&p.short_id))
            .await
            .unwrap()
    );
    let mut old = deployment(n, Environment::Preview, DeploymentState::Ready);
    old.expires_at = Some(crate::now() - time::Duration::minutes(1));
    let old = s.insert_deployment(&ca, old).await.unwrap();
    assert!(
        !s.app_host_known(&ta, &slug, Some(&old.short_id))
            .await
            .unwrap()
    );
}

/// The image of a server runtime (card I6-13): a running preview of its own tenant takes one
/// digest, once; an ended one, another tenant and a bad digest are refused; a release keeps the
/// digest it is given.
pub(crate) async fn image_digests_are_set_once_by_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("server")))
        .await
        .unwrap()
        .unwrap();
    let d1 = format!("sha256:{}", "1".repeat(64));
    let d2 = format!("sha256:{}", "2".repeat(64));
    let digest_of = |id: Uuid| async move {
        s.get_deployment(a, n, id)
            .await
            .unwrap()
            .unwrap()
            .image_digest
    };
    // Only a deployment that runs takes an image: pending and running, not ready or failed.
    for state in [DeploymentState::Pending, DeploymentState::Running] {
        let p = s
            .insert_deployment(&ca, deployment(n, Environment::Preview, state))
            .await
            .unwrap();
        assert!(p.image_digest.is_none());
        // Another tenant's ID changes nothing.
        assert!(!s.set_image_digest(b, p.id, &d1).await.unwrap());
        assert_eq!(digest_of(p.id).await, None);
        // A bad digest is refused before anything is written.
        for bad in [
            format!("sha256:{}", "A".repeat(64)),
            format!("sha256:{}", "a".repeat(63)),
            format!("sha256:{}", "a".repeat(65)),
            "a".repeat(64),
            format!("sha512:{}", "a".repeat(64)),
            String::new(),
        ] {
            assert!(
                s.set_image_digest(a, p.id, &bad).await.is_err(),
                "{bad:?} was taken"
            );
        }
        assert_eq!(digest_of(p.id).await, None);
        // Once only.
        assert!(s.set_image_digest(a, p.id, &d1).await.unwrap(), "{state:?}");
        assert!(!s.set_image_digest(a, p.id, &d2).await.unwrap());
        assert_eq!(digest_of(p.id).await.as_deref(), Some(d1.as_str()));
    }
    for state in [DeploymentState::Ready, DeploymentState::Failed] {
        let p = s
            .insert_deployment(&ca, deployment(n, Environment::Preview, state))
            .await
            .unwrap();
        assert!(
            !s.set_image_digest(a, p.id, &d1).await.unwrap(),
            "{state:?}"
        );
        assert_eq!(digest_of(p.id).await, None);
    }
    // An unknown deployment.
    assert!(!s.set_image_digest(a, Uuid::now_v7(), &d1).await.unwrap());
    // A release with an image reads back the same image.
    let mut r = deployment(n, Environment::Live, DeploymentState::Live);
    r.image_digest = Some(d2.clone());
    let rid = r.id;
    s.release(
        &ca,
        r,
        Release {
            kind: ReleaseKind::Publish,
            expected_live: None,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(digest_of(rid).await.as_deref(), Some(d2.as_str()));
    // A live release takes no second image.
    assert!(!s.set_image_digest(a, rid, &d1).await.unwrap());
    assert_eq!(digest_of(rid).await.as_deref(), Some(d2.as_str()));
}

/// Runs every case.
/// An agent acting for `user` (the requester of publish requests).
fn agent_of(user: UserId) -> Actor {
    Actor {
        actor: crate::actor::PrincipalRef {
            kind: crate::actor::PrincipalKind::Agent,
            id: Uuid::now_v7().into(),
        },
        on_behalf_of: Some(user),
    }
}

fn new_approval(app: NodeId, deployment: Uuid) -> NewApproval {
    NewApproval {
        id: Uuid::now_v7(),
        app_node_id: app,
        deployment_id: deployment,
        changes: serde_json::json!({ "roles_added": ["member"] }),
        bound_archive_hash: [7; 32],
        bound_manifest_hash: [8; 32],
        bound_bindings: serde_json::json!([]),
        expires_at: crate::now() + time::Duration::hours(24),
    }
}

fn decision(approve: bool) -> ApprovalDecision {
    ApprovalDecision {
        approve,
        comment: Some("fine".into()),
        telemetry_fields: serde_json::json!([]),
        classes: serde_json::json!([{ "database_id": Uuid::nil(), "schema": "main",
            "table": "plants", "column": "owner_email", "class": "secret" }]),
        trash_seq: 7,
        event: serde_json::json!({ "decision": if approve { "approve" } else { "deny" } }),
    }
}

/// The publish requests of agents (card W-3b): the repeat and the limit of a request, the list
/// with its filters and cursor, a decision once, and a take once within the use window by the
/// agent that asked, for its deployment.
pub(crate) async fn approvals_follow_their_rules(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, &unique("approver")))
        .await
        .unwrap()
        .unwrap();
    let p = s
        .insert_deployment(
            &c,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let agent = Context {
        actor: agent_of(ua),
        ..c.clone()
    };
    let now = crate::now();
    // A request, and the same again: one row.
    let (r1, made) = s
        .request_app_approval(&agent, new_approval(n, p.id), 3, now)
        .await
        .unwrap();
    assert!(made);
    assert_eq!(r1.requested_by, agent.actor);
    let (again, made) = s
        .request_app_approval(&agent, new_approval(n, p.id), 3, now)
        .await
        .unwrap();
    assert!(!made);
    assert_eq!(again.id, r1.id);
    // The counts say nothing about the publish: another count is the same request.
    let mut counted = new_approval(n, p.id);
    counted.changes["unconfirmed_telemetry_fields"] = serde_json::json!(3);
    let (again, made) = s
        .request_app_approval(&agent, counted, 3, now)
        .await
        .unwrap();
    assert!(!made);
    assert_eq!((again.id, &again.changes), (r1.id, &r1.changes));
    // Other changes make a new row, up to the limit.
    let mut other = new_approval(n, p.id);
    other.changes = serde_json::json!({ "roles_added": [] });
    let (r2, made) = s
        .request_app_approval(&agent, other.clone(), 3, now)
        .await
        .unwrap();
    assert!(made);
    let other_agent = Context {
        actor: agent_of(ua),
        ..c.clone()
    };
    let (r3, _) = s
        .request_app_approval(&other_agent, new_approval(n, p.id), 3, now)
        .await
        .unwrap();
    let mut fourth = new_approval(n, p.id);
    fourth.bound_archive_hash = [9; 32];
    let e = s
        .request_app_approval(&agent, fourth, 3, now)
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    // The list: newest first, the agent filter, the status filter, the cursor.
    let list = |q: ApprovalQuery, page: PageRequest| async move {
        s.list_approvals(a, n, q, page, crate::now()).await.unwrap()
    };
    let ids = |p: &Page<ApprovalRow>| p.items.iter().map(|r| r.id).collect::<Vec<_>>();
    let all = list(ApprovalQuery::default(), PageRequest::default()).await;
    assert_eq!(ids(&all), [r3.id, r2.id, r1.id]);
    let mine = list(
        ApprovalQuery {
            requested_by: Some(agent.actor.actor.id),
            status: None,
        },
        PageRequest::default(),
    )
    .await;
    assert_eq!(ids(&mine), [r2.id, r1.id]);
    let page = list(
        ApprovalQuery::default(),
        PageRequest {
            cursor: None,
            limit: Some(2),
        },
    )
    .await;
    assert_eq!(ids(&page), [r3.id, r2.id]);
    let rest = list(
        ApprovalQuery::default(),
        PageRequest {
            cursor: page.next_cursor.clone(),
            limit: Some(2),
        },
    )
    .await;
    assert_eq!(ids(&rest), [r1.id]);
    assert!(rest.next_cursor.is_none());
    // A decision: once, with the journal entry, the classes and the use window.
    let w = s
        .decide_approval(&c, n, r1.id, decision(true), now)
        .await
        .unwrap();
    assert_eq!(w.value.status, "approved");
    assert_eq!(w.value.decided_by, Some(ua.0));
    assert_eq!(w.value.comment.as_deref(), Some("fine"));
    assert_eq!(w.value.classes, decision(true).classes);
    assert_eq!((r1.trash_seq, w.value.trash_seq), (0, 7));
    // The hash of the request is not the hash of the approval (card APPROVER); both are stored.
    assert_ne!(w.value.bound_manifest_hash, r1.bound_manifest_hash);
    let decided_at = w.value.decided_at.unwrap();
    assert_eq!(w.value.expires_at, decided_at + time::Duration::minutes(15));
    assert_eq!(w.change.actor, c.actor);
    assert_eq!(s.get_approval(a, n, r1.id).await.unwrap().unwrap(), w.value);
    let e = s
        .decide_approval(&c, n, r1.id, decision(false), now)
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(
        s.decide_approval(&c, NodeId::new(), r2.id, decision(true), now)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
    s.decide_approval(&c, n, r2.id, decision(false), now)
        .await
        .unwrap();
    let denied = list(
        ApprovalQuery {
            requested_by: None,
            status: Some("denied"),
        },
        PageRequest::default(),
    )
    .await;
    assert_eq!(ids(&denied), [r2.id]);
    let approved = list(
        ApprovalQuery {
            requested_by: None,
            status: Some("approved"),
        },
        PageRequest::default(),
    )
    .await;
    assert_eq!(ids(&approved), [r1.id]);
    // A take: only by the agent that asked (and for its user), for its deployment and app.
    let take = |who: &Context, app: NodeId, dep: Uuid, at| {
        let who = who.clone();
        async move { s.take_approval(&who, app, r1.id, dep, at).await.unwrap() }
    };
    assert!(take(&other_agent, n, p.id, now).await.is_none());
    let elsewhere = Context {
        actor: Actor {
            on_behalf_of: Some(UserId::new()),
            ..agent.actor
        },
        ..agent.clone()
    };
    assert!(take(&elsewhere, n, p.id, now).await.is_none());
    assert!(take(&c, n, p.id, now).await.is_none());
    assert!(take(&agent, n, Uuid::now_v7(), now).await.is_none());
    assert!(take(&agent, NodeId::new(), p.id, now).await.is_none());
    // Past the use window.
    assert!(
        take(&agent, n, p.id, decided_at + time::Duration::minutes(15))
            .await
            .is_none()
    );
    // A denied or pending request is never taken.
    assert!(
        s.take_approval(&agent, n, r2.id, p.id, now)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.take_approval(&other_agent, n, r3.id, p.id, now)
            .await
            .unwrap()
            .is_none()
    );
    // The take: once.
    let at = decided_at + time::Duration::minutes(1);
    let used = take(&agent, n, p.id, at).await.unwrap();
    assert_eq!(used.status, "used");
    assert!(used.used_at.is_some());
    assert!(take(&agent, n, p.id, at).await.is_none());
    let row = s.get_approval(a, n, r1.id).await.unwrap().unwrap();
    assert_eq!(row.status, "used");
    // Expired: a pending request past its time reads as expired and is not decided.
    let mut late = new_approval(n, p.id);
    late.expires_at = crate::now() - time::Duration::seconds(1);
    let late = s.insert_approval(&agent, late).await.unwrap();
    let expired = list(
        ApprovalQuery {
            requested_by: None,
            status: Some("expired"),
        },
        PageRequest::default(),
    )
    .await;
    assert_eq!(ids(&expired), [late.id]);
    assert_eq!(
        s.decide_approval(&c, n, late.id, decision(true), crate::now())
            .await
            .unwrap_err()
            .http_status(),
        409
    );
    // At the same time: two equal requests make one row, two decisions decide once, two takes
    // take once (Kimi W-3b, 6; the Postgres run makes these real races).
    let p2 = s
        .insert_deployment(
            &c,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let now = crate::now();
    let (x, y) = futures::join!(
        s.request_app_approval(&agent, new_approval(n, p2.id), 50, now),
        s.request_app_approval(&agent, new_approval(n, p2.id), 50, now),
    );
    let (x, y) = (x.unwrap(), y.unwrap());
    assert_eq!(x.0.id, y.0.id);
    assert!(x.1 ^ y.1, "exactly one request makes the row");
    let (d1, d2) = futures::join!(
        s.decide_approval(&c, n, x.0.id, decision(true), now),
        s.decide_approval(&c, n, x.0.id, decision(false), now),
    );
    assert!(
        d1.is_ok() ^ d2.is_ok(),
        "exactly one decision: {d1:?} {d2:?}"
    );
    if d1.is_err() {
        // The deny won; approve a fresh request for the takes.
        let mut fresh = new_approval(n, p2.id);
        fresh.changes = serde_json::json!({ "fresh": true });
        let (r, _) = s
            .request_app_approval(&agent, fresh, 50, now)
            .await
            .unwrap();
        s.decide_approval(&c, n, r.id, decision(true), now)
            .await
            .unwrap();
        let (t1, t2) = futures::join!(
            s.take_approval(&agent, n, r.id, p2.id, crate::now()),
            s.take_approval(&agent, n, r.id, p2.id, crate::now()),
        );
        assert!(t1.unwrap().is_some() ^ t2.unwrap().is_some());
    } else {
        let (t1, t2) = futures::join!(
            s.take_approval(&agent, n, x.0.id, p2.id, crate::now()),
            s.take_approval(&agent, n, x.0.id, p2.id, crate::now()),
        );
        assert!(t1.unwrap().is_some() ^ t2.unwrap().is_some());
    }
    // A decision racing a take of the same pending request: the decision always lands; the
    // take succeeds only when it runs after the decision, and then the row is used.
    let mut raced = new_approval(n, p2.id);
    raced.changes = serde_json::json!({ "raced": true });
    let (r, _) = s
        .request_app_approval(&agent, raced, 50, now)
        .await
        .unwrap();
    let (d, t) = futures::join!(
        s.decide_approval(&c, n, r.id, decision(true), now),
        s.take_approval(&agent, n, r.id, p2.id, crate::now()),
    );
    d.unwrap();
    let took = t.unwrap().is_some();
    let row = s.get_approval(a, n, r.id).await.unwrap().unwrap();
    assert_eq!(row.status, if took { "used" } else { "approved" });
}

/// The approval methods of card W-3b read and write only their tenant's rows: tenant B with
/// tenant A's IDs (also with the same agent pair) finds, lists, decides and takes nothing.
pub(crate) async fn approvals_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("isolated")))
        .await
        .unwrap()
        .unwrap();
    let p = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let actor = agent_of(ua);
    let agent_a = Context {
        actor,
        ..ca.clone()
    };
    let now = crate::now();
    let (r, _) = s
        .request_app_approval(&agent_a, new_approval(n, p.id), 50, now)
        .await
        .unwrap();
    s.decide_approval(&ca, n, r.id, decision(true), now)
        .await
        .unwrap();
    // B, with A's IDs and A's agent pair.
    let agent_b = Context {
        tenant: b,
        actor,
        scope: None,
        idempotency_key: None,
    };
    assert!(s.get_approval(b, n, r.id).await.unwrap().is_none());
    assert!(
        s.list_approvals(b, n, ApprovalQuery::default(), PageRequest::default(), now)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        s.decide_approval(&ctx(b, ub), n, r.id, decision(false), now)
            .await
            .is_err()
    );
    assert!(
        s.take_approval(&agent_b, n, r.id, p.id, crate::now())
            .await
            .unwrap()
            .is_none()
    );
    // B's request under A's app and deployment is refused (the deployment is not B's).
    assert!(
        s.request_app_approval(&agent_b, new_approval(n, p.id), 50, now)
            .await
            .is_err()
    );
    // A's row is as A left it.
    let row = s.get_approval(a, n, r.id).await.unwrap().unwrap();
    assert_eq!(row.status, "approved");
    assert!(
        s.take_approval(&agent_a, n, r.id, p.id, crate::now())
            .await
            .unwrap()
            .is_some()
    );
}

/// Card ADMIN-1: the platform admin's change and its audit entry go together. A valid change
/// writes both; an entry that cannot be written (here: an empty action) leaves the approvals as
/// they were.
pub(crate) async fn approval_changes_carry_their_audit_entry(
    h: &dyn Harness,
    audit: &dyn crate::audit::AuditLog,
) {
    let s = h.store();
    let (t, owner) = h.tenant().await;
    let admin = UserId::new();
    let slug = unique("audited");
    let on = ApprovalChange {
        public_apps: Some(true),
        custom_domains: None,
        by: "https://id.ruum.test#3021".into(),
    };
    let entry = crate::audit::NewAuditEntry::new("platform.app_approval_changed")
        .target("tenant", t)
        .data(serde_json::json!({ "reason": "checked" }));
    let r = s
        .set_approval_audited(
            std::slice::from_ref(&slug),
            on.clone(),
            &ctx(t, admin),
            entry,
            audit,
        )
        .await
        .unwrap();
    assert!(r.public_apps_approved && !r.custom_domains_approved);
    assert_eq!(r.slug, slug, "the settings row is made when missing");
    let page = audit
        .list(
            &ctx(t, owner),
            crate::audit::AuditQuery {
                action: Some("platform.".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].actor, Actor::user(admin));
    assert_eq!(page.items[0].data["reason"], "checked");
    assert_eq!(page.items[0].data["before"]["public_apps"], false);
    assert_eq!(page.items[0].data["after"]["public_apps"], true);

    // A failed audit write: nothing changes.
    let off = ApprovalChange {
        public_apps: Some(false),
        custom_domains: Some(true),
        by: on.by.clone(),
    };
    let e = s
        .set_approval_audited(
            &[],
            off,
            &ctx(t, admin),
            crate::audit::NewAuditEntry::new(""),
            audit,
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    let now = s.tenant_settings(t).await.unwrap().unwrap();
    assert!(now.public_apps_approved && !now.custom_domains_approved);
}

/// Card I6-15: the shared instance slot of a sandbox deployment. One claim wins; only the
/// holder of the token ends its start; a stopped instance or an abandoned start is replaced
/// only by a claim that names it; the store's clock decides a lease; the slot stays in its
/// tenant and goes with its deployment.
pub(crate) async fn sandbox_slots_follow_their_rules(h: &dyn Harness) {
    use std::time::Duration;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("slots")))
        .await
        .unwrap()
        .unwrap();
    let d = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    let env = Environment::Preview;
    let claim = |replaces: Option<Uuid>, abandoned: Option<Uuid>, lease: u64| SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(lease),
        replaces,
        abandoned,
    };
    assert_eq!(s.sandbox_slot(a, d, env).await.unwrap(), None);
    // The first claim wins; a second one loses and sees the start in progress.
    let c1 = claim(None, None, 60);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c1).await.unwrap(), None);
    let lost = s
        .claim_sandbox_slot(a, d, env, claim(None, None, 60))
        .await
        .unwrap()
        .expect("the slot is taken");
    assert_eq!(lost.pending, Some(c1.pending));
    assert!(lost.lease_live);
    assert_eq!(lost.instance, None);
    // A live lease is not taken over, also when the claim names it.
    assert!(
        s.claim_sandbox_slot(a, d, env, claim(None, Some(c1.pending), 60))
            .await
            .unwrap()
            .is_some()
    );
    // Another tenant sees no slot, cannot claim the deployment, end the start or clear it.
    assert_eq!(s.sandbox_slot(b, d, env).await.unwrap(), None);
    assert!(
        s.claim_sandbox_slot(b, d, env, claim(None, None, 60))
            .await
            .is_err()
    );
    assert!(
        !s.end_sandbox_start(b, d, env, c1.token, Some(c1.pending), Some(1))
            .await
            .unwrap()
    );
    // Only the token's holder ends the start.
    assert!(
        !s.end_sandbox_start(a, d, env, Uuid::now_v7(), Some(c1.pending), Some(1))
            .await
            .unwrap()
    );
    assert!(
        s.end_sandbox_start(a, d, env, c1.token, Some(c1.pending), Some(3))
            .await
            .unwrap()
    );
    assert!(
        !s.end_sandbox_start(a, d, env, c1.token, Some(c1.pending), Some(3))
            .await
            .unwrap(),
        "once"
    );
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(slot.instance, Some(c1.pending));
    assert_eq!(slot.pending, None);
    assert_eq!(slot.secrets_rev, Some(3));
    assert!(!slot.lease_live);
    assert_eq!(s.sandbox_slot(a, d, Environment::Live).await.unwrap(), None);
    assert_eq!(s.sandbox_slot(b, d, env).await.unwrap(), None);
    // An instance that serves is replaced only by a claim that names it.
    let lost = s
        .claim_sandbox_slot(a, d, env, claim(None, None, 60))
        .await
        .unwrap()
        .expect("the instance serves");
    assert_eq!(lost.instance, Some(c1.pending));
    assert!(
        s.claim_sandbox_slot(a, d, env, claim(Some(Uuid::now_v7()), None, 60))
            .await
            .unwrap()
            .is_some()
    );
    let c2 = claim(Some(c1.pending), None, 60);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c2).await.unwrap(), None);
    // A start that made nothing frees the slot.
    assert!(
        s.end_sandbox_start(a, d, env, c2.token, None, Some(4))
            .await
            .unwrap()
    );
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(
        (slot.instance, slot.pending, slot.secrets_rev),
        (None, None, None)
    );
    // An abandoned start (its outcome unknown) keeps its pending ID; it is replaced only by
    // a claim that names it.
    let c3 = claim(None, None, 60);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c3).await.unwrap(), None);
    s.abandon_sandbox_start(b, d, env, c3.token).await.unwrap();
    assert!(
        s.sandbox_slot(a, d, env).await.unwrap().unwrap().lease_live,
        "not by tenant b"
    );
    s.abandon_sandbox_start(a, d, env, c3.token).await.unwrap();
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(slot.pending, Some(c3.pending));
    assert!(!slot.lease_live);
    assert!(
        s.claim_sandbox_slot(a, d, env, claim(None, None, 60))
            .await
            .unwrap()
            .is_some()
    );
    let c4 = claim(None, Some(c3.pending), 60);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c4).await.unwrap(), None);
    // The holder of the old claim cannot end the start any more.
    assert!(
        !s.end_sandbox_start(a, d, env, c3.token, Some(c3.pending), None)
            .await
            .unwrap()
    );
    // A claim is renewed by its holder only, in its tenant, and only while the lease runs (card
    // W-3f1): the abandoned lease of c3 never came back, and neither does one that ran out.
    let minute = Duration::from_secs(60);
    assert!(
        !s.renew_sandbox_start(b, d, env, c4.token, minute)
            .await
            .unwrap()
    );
    assert!(
        !s.renew_sandbox_start(a, d, env, c3.token, minute)
            .await
            .unwrap()
    );
    assert!(
        s.renew_sandbox_start(a, d, env, c4.token, minute)
            .await
            .unwrap()
    );
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!((slot.pending, slot.lease_live), (Some(c4.pending), true));
    assert!(
        s.renew_sandbox_start(a, d, env, c4.token, Duration::ZERO)
            .await
            .unwrap()
    );
    assert!(!s.sandbox_slot(a, d, env).await.unwrap().unwrap().lease_live);
    assert!(
        !s.renew_sandbox_start(a, d, env, c4.token, minute)
            .await
            .unwrap(),
        "a lease that ran out"
    );
    // The new holder ends its start; an abandoned claim keeps its token until taken over.
    s.abandon_sandbox_start(a, d, env, c4.token).await.unwrap();
    assert!(
        s.end_sandbox_start(a, d, env, c4.token, Some(c4.pending), None)
            .await
            .unwrap()
    );
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(
        (slot.instance, slot.pending, slot.secrets_rev),
        (Some(c4.pending), None, None)
    );
    // A clear names the instance.
    assert!(
        !s.clear_sandbox_instance(b, d, env, c4.pending)
            .await
            .unwrap()
    );
    assert!(
        !s.clear_sandbox_instance(a, d, env, Uuid::now_v7())
            .await
            .unwrap()
    );
    assert!(
        s.clear_sandbox_instance(a, d, env, c4.pending)
            .await
            .unwrap()
    );
    assert_eq!(
        s.sandbox_slot(a, d, env).await.unwrap().unwrap().instance,
        None
    );
    // The store's clock ends a lease: a zero lease is over at once.
    let c5 = claim(None, None, 0);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c5).await.unwrap(), None);
    assert!(!s.sandbox_slot(a, d, env).await.unwrap().unwrap().lease_live);
    let c6 = claim(None, Some(c5.pending), 60);
    assert_eq!(s.claim_sandbox_slot(a, d, env, c6).await.unwrap(), None);
    // A registration sets the instance.
    let i = Uuid::now_v7();
    s.put_sandbox_instance(a, d, env, i, Some(7)).await.unwrap();
    assert!(s.put_sandbox_instance(b, d, env, i, Some(7)).await.is_err());
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(
        (slot.instance, slot.pending, slot.secrets_rev),
        (Some(i), None, Some(7))
    );
    // The IDs that claims replaced are kept, newest last, at most SLOT_RETIRED_KEPT; a
    // registration keeps them.
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    for replaced in [c1.pending, c3.pending, c5.pending] {
        assert!(slot.retired.contains(&replaced), "{replaced}");
    }
    assert!(!slot.retired.contains(&i));
    let mut instances = vec![i];
    for _ in 0..(SLOT_RETIRED_KEPT + 4) {
        let last = *instances.last().unwrap();
        let c = claim(Some(last), None, 60);
        assert_eq!(s.claim_sandbox_slot(a, d, env, c).await.unwrap(), None);
        assert!(
            s.end_sandbox_start(a, d, env, c.token, Some(c.pending), None)
                .await
                .unwrap()
        );
        instances.push(c.pending);
    }
    let slot = s.sandbox_slot(a, d, env).await.unwrap().unwrap();
    assert_eq!(
        slot.retired,
        instances[instances.len() - 1 - SLOT_RETIRED_KEPT..instances.len() - 1].to_vec()
    );
    assert_eq!(slot.instance, instances.last().copied());
    // The slot goes with its app's deployments.
    s.remove_app(a, n).await.unwrap();
    assert_eq!(s.sandbox_slot(a, d, env).await.unwrap(), None);
}

/// Card SANDBOX-2 (RUNTIME-2): the restarts of a slot whose instance ended by itself. The first
/// crash is replaced at once, the next one after the policy's wait; an end that the platform
/// caused does not wait for the crashes before it and counts none; asked again for the same
/// instance the answer stays; the state survives every other change of the slot, stays in its
/// tenant and goes with the deployment.
pub(crate) async fn sandbox_restarts_back_off(h: &dyn Harness) {
    use std::time::Duration;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("restarts")))
        .await
        .unwrap()
        .unwrap();
    let d = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    let env = Environment::Preview;
    let hour = Duration::from_secs(3600);
    // Waits that never pass in this test, and waits that always have.
    let slow = RestartPolicy {
        crash: [hour; 4],
        platform: hour,
        quiet: hour * 2,
    };
    let fast = RestartPolicy {
        crash: [Duration::ZERO; 4],
        platform: Duration::ZERO,
        quiet: hour,
    };
    // Replaces the slot's instance as the directory does; the new one.
    let replace = |old: Option<Uuid>| {
        let s = h.store();
        async move {
            let c = SlotClaim {
                pending: Uuid::now_v7(),
                token: Uuid::now_v7(),
                lease: Duration::from_secs(60),
                replaces: old,
                abandoned: None,
            };
            assert_eq!(s.claim_sandbox_slot(a, d, env, c).await.unwrap(), None);
            assert!(
                s.end_sandbox_start(a, d, env, c.token, Some(c.pending), None)
                    .await
                    .unwrap()
            );
            c.pending
        }
    };
    // No slot: nothing to wait for.
    assert!(
        s.admit_sandbox_restart(a, d, env, Uuid::now_v7(), true, slow)
            .await
            .unwrap()
    );
    let first = replace(None).await;
    assert_eq!(s.last_sandbox_crash(a, d, env).await.unwrap(), None);
    // The first crash is replaced at once, and the answer stays for that instance.
    for _ in 0..2 {
        assert!(
            s.admit_sandbox_restart(a, d, env, first, true, slow)
                .await
                .unwrap()
        );
    }
    let crash = s.last_sandbox_crash(a, d, env).await.unwrap();
    assert_eq!(crash.map(|c| c.0), Some(first));
    // The next instance crashes: not yet.
    let second = replace(Some(first)).await;
    assert!(
        !s.admit_sandbox_restart(a, d, env, second, true, slow)
            .await
            .unwrap(),
        "the second crash waits"
    );
    assert!(
        !s.admit_sandbox_restart(a, d, env, second, false, slow)
            .await
            .unwrap(),
        "a platform end waits its own short time"
    );
    assert_eq!(
        s.last_sandbox_crash(a, d, env).await.unwrap().map(|c| c.0),
        Some(first),
        "a refused restart records nothing"
    );
    // Another tenant reads and changes nothing.
    assert_eq!(s.last_sandbox_crash(b, d, env).await.unwrap(), None);
    s.admit_sandbox_restart(b, d, env, second, true, fast)
        .await
        .unwrap();
    assert_eq!(
        s.last_sandbox_crash(a, d, env).await.unwrap().map(|c| c.0),
        Some(first)
    );
    // An instance the slot does not name (any more): the claim decides.
    assert!(
        s.admit_sandbox_restart(a, d, env, first, true, slow)
            .await
            .unwrap()
    );
    // An end that the platform caused goes on past the crash's wait and is no crash.
    let platform = RestartPolicy {
        platform: Duration::ZERO,
        ..slow
    };
    assert!(
        s.admit_sandbox_restart(a, d, env, second, false, platform)
            .await
            .unwrap()
    );
    assert_eq!(
        s.last_sandbox_crash(a, d, env).await.unwrap().map(|c| c.0),
        Some(first)
    );
    let third = replace(Some(second)).await;
    // The count of crashes in a row is still one: the wait after it holds.
    assert!(
        !s.admit_sandbox_restart(a, d, env, third, true, slow)
            .await
            .unwrap()
    );
    // A cleared slot and a registration keep the state.
    assert!(s.clear_sandbox_instance(a, d, env, third).await.unwrap());
    let put = Uuid::now_v7();
    s.put_sandbox_instance(a, d, env, put, None).await.unwrap();
    assert!(
        !s.admit_sandbox_restart(a, d, env, put, true, slow)
            .await
            .unwrap()
    );
    // Two at once for one crash: both may go on, and it counts once.
    let (x, y) = tokio::join!(
        s.admit_sandbox_restart(a, d, env, put, true, fast),
        s.admit_sandbox_restart(a, d, env, put, true, fast)
    );
    assert!(x.unwrap() && y.unwrap());
    let last = replace(Some(put)).await;
    let after_two = RestartPolicy {
        crash: [Duration::ZERO, hour, Duration::ZERO, Duration::ZERO],
        ..fast
    };
    assert!(
        !s.admit_sandbox_restart(a, d, env, last, true, after_two)
            .await
            .unwrap(),
        "two crashes in a row, not three"
    );
    s.remove_app(a, n).await.unwrap();
    assert_eq!(s.last_sandbox_crash(a, d, env).await.unwrap(), None);
}

/// The steps of [`RestartPolicy`] with its default numbers.
#[test]
fn the_restart_backoff_follows_its_steps() {
    use std::time::Duration;
    let p = RestartPolicy::default();
    let s = Duration::from_secs;
    assert_eq!(p.step(None, true), Some(1), "the first crash: at once");
    assert_eq!(p.step(None, false), Some(0));
    for (crashes, wait) in [(1, 10), (2, 30), (3, 120), (4, 300), (9, 300)] {
        assert_eq!(
            p.step(Some((crashes, s(wait - 1))), true),
            None,
            "{crashes}"
        );
        assert_eq!(p.step(Some((crashes, s(wait))), true), Some(crashes + 1));
    }
    // A platform end waits only its own time and keeps the count; quiet time clears it.
    assert_eq!(p.step(Some((4, s(4))), false), None);
    assert_eq!(p.step(Some((4, s(5))), false), Some(4));
    assert_eq!(p.step(Some((0, s(0))), true), Some(1));
    assert_eq!(p.step(Some((4, s(600))), true), Some(1));
    assert_eq!(p.step(Some((4, s(600))), false), Some(0));
}

/// Card LIM-1: the workspace limits. A sandbox slot counts while its `active_until` runs or a
/// start holds a live lease; an admission under the limit counts the slot, one at the limit
/// changes nothing; the slot's own key never counts against itself; idle, a start that made
/// nothing and a cleared instance stop counting; a workspace's own limit wins over the server's;
/// another tenant's slots never count. Build slots: one per deployment and token while the lease
/// runs; a renewal needs the token; a released or expired slot frees a place.
pub(crate) async fn workspace_limits_count_only_their_tenant(h: &dyn Harness) {
    use std::time::Duration;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let ca = ctx(a, ua);
    let cb = ctx(b, ub);
    let na = h.app_node(a, ua).await;
    s.insert_app(&ca, app(na, &unique("lima")))
        .await
        .unwrap()
        .unwrap();
    let nb = h.app_node(b, ub).await;
    s.insert_app(&cb, app(nb, &unique("limb")))
        .await
        .unwrap()
        .unwrap();
    let mut deps = Vec::new();
    for _ in 0..4 {
        deps.push(
            s.insert_deployment(
                &ca,
                deployment(na, Environment::Preview, DeploymentState::Ready),
            )
            .await
            .unwrap()
            .id,
        );
    }
    let db = s
        .insert_deployment(
            &cb,
            deployment(nb, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    let env = Environment::Preview;
    let long = Duration::from_secs(600);
    let admit = |d: Uuid, limit: u32| s.admit_sandbox(a, d, env, limit, long);
    // Two of two: the third is refused, and the first again is admitted (its own key).
    assert_eq!(admit(deps[0], 2).await.unwrap(), Admission::Admitted);
    assert_eq!(admit(deps[1], 2).await.unwrap(), Admission::Admitted);
    assert_eq!(
        admit(deps[2], 2).await.unwrap(),
        Admission::Full { limit: 2 }
    );
    assert_eq!(admit(deps[0], 2).await.unwrap(), Admission::Admitted);
    // The live environment of the same deployment is another key.
    assert_eq!(
        s.admit_sandbox(a, deps[0], Environment::Live, 2, long)
            .await
            .unwrap(),
        Admission::Full { limit: 2 }
    );
    // Tenant B's slots are not A's: B is admitted at a limit of one, and A still counts two.
    assert_eq!(
        s.admit_sandbox(b, db, env, 1, long).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(admit(deps[2], 3).await.unwrap(), Admission::Admitted);
    assert_eq!(
        admit(deps[3], 3).await.unwrap(),
        Admission::Full { limit: 3 }
    );
    // A deployment of another tenant is not found.
    assert_eq!(
        s.admit_sandbox(a, db, env, 9, long)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
    // An instance that scaled to zero stops counting, but only by its own instance ID.
    let c = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    assert_eq!(
        s.claim_sandbox_slot(a, deps[2], env, c).await.unwrap(),
        None
    );
    assert!(
        s.end_sandbox_start(a, deps[2], env, c.token, Some(c.pending), None)
            .await
            .unwrap()
    );
    let seen = s
        .sandbox_slot(a, deps[2], env)
        .await
        .unwrap()
        .unwrap()
        .activity
        .expect("an admitted slot has a running time");
    s.mark_sandbox_idle(a, deps[2], env, Uuid::now_v7(), seen)
        .await
        .unwrap();
    assert_eq!(
        admit(deps[3], 3).await.unwrap(),
        Admission::Full { limit: 3 }
    );
    // A mark idle of a version that changed since (another replica woke it) keeps it.
    // Its time still runs, so it keeps its place, also over a lowered limit.
    let longer = long + Duration::from_secs(5);
    assert_eq!(
        s.mark_sandbox_active(a, deps[2], env, c.pending, 1, longer)
            .await
            .unwrap(),
        Some(Admission::Admitted)
    );
    s.mark_sandbox_idle(a, deps[2], env, c.pending, seen)
        .await
        .unwrap();
    assert_eq!(
        admit(deps[3], 3).await.unwrap(),
        Admission::Full { limit: 3 }
    );
    let seen = s
        .sandbox_slot(a, deps[2], env)
        .await
        .unwrap()
        .unwrap()
        .activity
        .unwrap();
    s.mark_sandbox_idle(a, deps[2], env, c.pending, seen)
        .await
        .unwrap();
    assert_eq!(admit(deps[3], 3).await.unwrap(), Admission::Admitted);
    // A request moves an instance's time on (here: back to counting).
    // Another instance than the slot's does not (card LR-2).
    let mark_at = |of: TenantId, instance, limit: u32| {
        s.mark_sandbox_active(of, deps[2], env, instance, limit, long)
    };
    let mark = async |of: TenantId, instance| {
        mark_at(of, instance, 4)
            .await
            .map(|m| m == Some(Admission::Admitted))
    };
    let running = async || s.sandbox_slot(a, deps[2], env).await.unwrap().unwrap();
    assert!(!mark(a, Uuid::now_v7()).await.unwrap());
    assert!(!mark(TenantId::new(), c.pending).await.unwrap());
    assert_eq!(mark_at(a, Uuid::now_v7(), 4).await.unwrap(), None);
    assert_eq!(running().await.activity, None);
    // Its time ended and another deployment has its place: at the limit it gets none back.
    assert_eq!(
        mark_at(a, c.pending, 3).await.unwrap(),
        Some(Admission::Full { limit: 3 })
    );
    assert_eq!(running().await.activity, None);
    assert!(mark(a, c.pending).await.unwrap());
    let runs = running().await.activity;
    assert!(runs.is_some());
    // Also while its time runs, no other instance moves it on (the slot was given to a new one).
    assert_eq!(mark_at(a, Uuid::now_v7(), 4).await.unwrap(), None);
    assert_eq!(running().await.activity, runs);
    assert_eq!(
        s.admit_sandbox(a, Uuid::now_v7(), env, 4, long)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
    // Four count now; a cleared instance does not.
    assert!(
        s.clear_sandbox_instance(a, deps[2], env, c.pending)
            .await
            .unwrap()
            && !mark(a, c.pending).await.unwrap()
    );
    let c2 = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    // A start holds a live lease: it counts without an admission.
    assert_eq!(
        s.claim_sandbox_slot(a, deps[2], env, c2).await.unwrap(),
        None
    );
    // deps 0 and 3 admitted and 2 pending: three others of deps[1], which counts already, so
    // it is admitted again at a limit of three (it takes no new place).
    assert_eq!(
        s.admit_sandbox(a, deps[1], env, 3, long).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        s.admit_sandbox(a, deps[1], env, 4, long).await.unwrap(),
        Admission::Admitted,
        "its own key does not count"
    );
    // deps 0, 1, 3 admitted and 2 pending: four; a new key at a limit of four is refused.
    let extra = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    assert_eq!(admit(extra, 4).await.unwrap(), Admission::Full { limit: 4 });
    // A start that made nothing frees its place.
    assert!(
        s.end_sandbox_start(a, deps[2], env, c2.token, None, None)
            .await
            .unwrap()
    );
    assert_eq!(admit(extra, 4).await.unwrap(), Admission::Admitted);
    // The workspace's own limit wins over the server's.
    h.set_workspace_limits(a, Some(9), None).await;
    let more = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    assert_eq!(admit(more, 1).await.unwrap(), Admission::Admitted);
    h.set_workspace_limits(a, Some(1), None).await;
    let last = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    assert_eq!(admit(last, 50).await.unwrap(), Admission::Full { limit: 1 });
    // A slot that counts already is admitted again over the lowered limit (it takes no place).
    assert_eq!(admit(more, 50).await.unwrap(), Admission::Admitted);
    // An admission whose time ran out stops counting (the store's clock decides).
    let short = Duration::from_millis(300);
    h.set_workspace_limits(b, Some(1), None).await;
    let db2 = s
        .insert_deployment(
            &cb,
            deployment(nb, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    s.mark_sandbox_idle(b, db, env, Uuid::now_v7(), 0)
        .await
        .unwrap();
    assert_eq!(
        s.admit_sandbox(b, db2, env, 1, long).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    // B's first slot has no instance; its admission is replaced by a short one, then ends.
    s.remove_app(b, nb).await.unwrap();
    let nb2 = h.app_node(b, ub).await;
    s.insert_app(&cb, app(nb2, &unique("limb2")))
        .await
        .unwrap()
        .unwrap();
    let d1 = s
        .insert_deployment(
            &cb,
            deployment(nb2, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    let d2 = s
        .insert_deployment(
            &cb,
            deployment(nb2, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    assert_eq!(
        s.admit_sandbox(b, d1, env, 1, short).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        s.admit_sandbox(b, d2, env, 1, long).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        s.admit_sandbox(b, d2, env, 1, long).await.unwrap(),
        Admission::Admitted
    );

    // Build slots.
    h.set_workspace_limits(a, None, None).await;
    let lease = Duration::from_secs(60);
    let (t1, t2, t3) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    assert_eq!(
        s.claim_build_slot(a, deps[0], t1, lease, 1).await.unwrap(),
        Admission::Admitted
    );
    // The same token again renews its claim; another token of the same deployment waits.
    assert_eq!(
        s.claim_build_slot(a, deps[0], t1, lease, 1).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        s.claim_build_slot(a, deps[0], t2, lease, 5).await.unwrap(),
        Admission::Full { limit: 5 }
    );
    assert_eq!(
        s.claim_build_slot(a, deps[1], t2, lease, 1).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    // Another tenant's build is not A's.
    assert_eq!(
        s.claim_build_slot(b, d1, t3, lease, 1).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        s.claim_build_slot(a, d1, t3, lease, 9)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
    // A renewal needs the token; a release by another token changes nothing.
    assert!(s.renew_build_slot(a, deps[0], t1, lease).await.unwrap());
    assert!(!s.renew_build_slot(a, deps[0], t2, lease).await.unwrap());
    s.release_build_slot(a, deps[0], t2).await.unwrap();
    assert_eq!(
        s.claim_build_slot(a, deps[1], t2, lease, 1).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    // The workspace's own limit wins.
    h.set_workspace_limits(a, None, Some(2)).await;
    assert_eq!(
        s.claim_build_slot(a, deps[1], t2, lease, 1).await.unwrap(),
        Admission::Admitted
    );
    h.set_workspace_limits(a, None, None).await;
    s.release_build_slot(a, deps[0], t1).await.unwrap();
    s.release_build_slot(a, deps[1], t2).await.unwrap();
    assert!(!s.renew_build_slot(a, deps[0], t1, lease).await.unwrap());
    // A lease that ran out frees the place, and its deployment can be claimed by a new token.
    assert_eq!(
        s.claim_build_slot(a, deps[2], t1, Duration::from_millis(300), 1)
            .await
            .unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        s.claim_build_slot(a, deps[3], t2, lease, 1).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    // A lease that ran out is not renewed: another claim may have counted its place.
    assert!(!s.renew_build_slot(a, deps[2], t1, lease).await.unwrap());
    assert_eq!(
        s.claim_build_slot(a, deps[3], t2, lease, 1).await.unwrap(),
        Admission::Admitted
    );
    s.release_build_slot(a, deps[3], t2).await.unwrap();
    s.release_build_slot(a, deps[2], t1).await.unwrap();
    assert_eq!(
        s.claim_build_slot(a, deps[2], Uuid::now_v7(), Duration::from_millis(300), 1)
            .await
            .unwrap(),
        Admission::Admitted
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        s.claim_build_slot(a, deps[2], t3, lease, 1).await.unwrap(),
        Admission::Admitted,
        "an expired claim of the same deployment is taken over"
    );
    // The slots go with their app's deployments.
    s.remove_app(a, na).await.unwrap();
    assert_eq!(
        s.claim_build_slot(a, deps[2], t3, lease, 1)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
}

/// A claim under the workspace limit counts and claims in one step (Kimi review of LIM-1, run
/// 24, finding 1): a claim that loses takes no place, a claim that would win at the limit
/// changes nothing, and a start that ends with nothing made frees its place for the next claim
/// to count again.
pub(crate) async fn sandbox_claims_take_their_place_with_the_claim(h: &dyn Harness) {
    use std::time::Duration;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let ca = ctx(a, ua);
    let na = h.app_node(a, ua).await;
    s.insert_app(&ca, app(na, &unique("limc")))
        .await
        .unwrap()
        .unwrap();
    let mut deps = Vec::new();
    for _ in 0..3 {
        deps.push(
            s.insert_deployment(
                &ca,
                deployment(na, Environment::Preview, DeploymentState::Ready),
            )
            .await
            .unwrap()
            .id,
        );
    }
    let (x, y, z) = (deps[0], deps[1], deps[2]);
    let env = Environment::Preview;
    let long = Duration::from_secs(600);
    let claim = || SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    // Replica A claims X at a limit of one: claimed, and X counts.
    let ca1 = claim();
    assert_eq!(
        s.claim_sandbox_slot_within(a, x, env, ca1, 1, long)
            .await
            .unwrap(),
        SlotClaimed::Claimed
    );
    let slot = s.sandbox_slot(a, x, env).await.unwrap().unwrap();
    assert_eq!(slot.pending, Some(ca1.pending));
    assert!(slot.activity.is_some(), "a claimed slot has a running time");
    // Another workspace's claim is not counted against A's limit.
    let nb = h.app_node(b, ub).await;
    let cb = ctx(b, ub);
    s.insert_app(&cb, app(nb, &unique("limd")))
        .await
        .unwrap()
        .unwrap();
    let db = s
        .insert_deployment(
            &cb,
            deployment(nb, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap()
        .id;
    assert_eq!(
        s.claim_sandbox_slot_within(b, db, env, claim(), 1, long)
            .await
            .unwrap(),
        SlotClaimed::Claimed
    );
    // A claim of Y would win, but the workspace is full: nothing changes.
    assert_eq!(
        s.claim_sandbox_slot_within(a, y, env, claim(), 1, long)
            .await
            .unwrap(),
        SlotClaimed::Full { limit: 1 }
    );
    assert_eq!(s.sandbox_slot(a, y, env).await.unwrap(), None);
    // Replica B's claim of X loses to A's live start: the slot as it is, and nothing changes.
    match s
        .claim_sandbox_slot_within(a, x, env, claim(), 1, long)
        .await
        .unwrap()
    {
        SlotClaimed::Lost(slot) => {
            assert_eq!(slot.pending, Some(ca1.pending));
            assert!(slot.lease_live);
        }
        other => panic!("a claim of a slot with a live start won: {other:?}"),
    }
    // A's start ends with nothing made: X no longer counts, and Y takes the place.
    assert!(
        s.end_sandbox_start(a, x, env, ca1.token, None, None)
            .await
            .unwrap()
    );
    let cy = claim();
    assert_eq!(
        s.claim_sandbox_slot_within(a, y, env, cy, 1, long)
            .await
            .unwrap(),
        SlotClaimed::Claimed
    );
    // B now claims X again: its claim would win, so it counts again, and the workspace is full.
    assert_eq!(
        s.claim_sandbox_slot_within(a, x, env, claim(), 1, long)
            .await
            .unwrap(),
        SlotClaimed::Full { limit: 1 }
    );
    let slot = s.sandbox_slot(a, x, env).await.unwrap().unwrap();
    assert_eq!((slot.instance, slot.pending), (None, None));
    // A slot that counts already takes no new place: Y's instance replaced (found gone) by a
    // new claim of Y, at a limit that Z would not get.
    assert!(
        s.end_sandbox_start(a, y, env, cy.token, Some(cy.pending), None)
            .await
            .unwrap()
    );
    let mut again = claim();
    again.replaces = Some(cy.pending);
    assert_eq!(
        s.claim_sandbox_slot_within(a, y, env, again, 1, long)
            .await
            .unwrap(),
        SlotClaimed::Claimed
    );
    assert_eq!(
        s.claim_sandbox_slot_within(a, z, env, claim(), 1, long)
            .await
            .unwrap(),
        SlotClaimed::Full { limit: 1 }
    );
    // A deployment of another tenant is not found.
    assert_eq!(
        s.claim_sandbox_slot_within(a, db, env, claim(), 9, long)
            .await
            .unwrap_err()
            .http_status(),
        404
    );
}

/// Former addresses (card ADDR-1): a slug of an app that is gone may be given to another app of
/// the same tenant only through `insert_app_reusing`; it shows a "moved" page while a person
/// keeps one; another tenant never sees or changes it.
pub(crate) async fn former_addresses_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    let log = crate::audit::memory::MemoryAuditLog::default();
    let ta = unique("forma");
    let tb = unique("formb");
    s.ensure_tenant_settings(a, std::slice::from_ref(&ta))
        .await
        .unwrap();
    s.ensure_tenant_settings(b, std::slice::from_ref(&tb))
        .await
        .unwrap();
    let old = unique("orchard");
    let x = h.app_node(a, ua).await;
    let target = h.app_node(a, ua).await;
    let target_slug = unique("grove");
    assert!(s.insert_app(&ca, app(x, &old)).await.unwrap().is_some());
    s.note_app_name(a, &old, x, "Orchard").await.unwrap();
    // A name for another node changes nothing.
    s.note_app_name(a, &old, target, "Wrong").await.unwrap();
    assert!(
        s.insert_app(&ca, app(target, &target_slug))
            .await
            .unwrap()
            .is_some()
    );
    // Held by an app: not a former address, no reuse, no moved page.
    assert_eq!(s.retired_slug(a, &old).await.unwrap(), None);
    let y = h.app_node(a, ua).await;
    assert!(
        s.insert_app_reusing(&ca, app(y, &old), &log, entry("app.address_reused"))
            .await
            .unwrap()
            .is_none()
    );
    let held = s
        .set_moved_from(
            &ca,
            target,
            &add_slugs(&[old.as_str()]),
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        api_code(&held),
        (ErrorCode::ValidationFailed, Some("/add/0".into()))
    );
    // A slug the tenant never used is not reusable either.
    assert!(
        s.insert_app_reusing(
            &ca,
            app(y, &unique("never")),
            &log,
            entry("app.address_reused")
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(s.get_app(a, y).await.unwrap().is_none());

    // X is purged: its slug is a former address of A, with the recorded name.
    s.remove_app(a, x).await.unwrap();
    let r = s.retired_slug(a, &old).await.unwrap().unwrap();
    assert_eq!(r.app_name.as_deref(), Some("Orchard"));
    assert_eq!(r.moved_to, None);
    // Tenant B never sees it and cannot point it anywhere.
    assert_eq!(s.retired_slug(b, &old).await.unwrap(), None);
    let page = s
        .list_retired_slugs(b, PageRequest::default())
        .await
        .unwrap();
    assert!(page.items.iter().all(|r| r.slug != old), "{:?}", page.items);
    let nb = h.app_node(b, ub).await;
    let b_slug = unique("bapp");
    assert!(s.insert_app(&cb, app(nb, &b_slug)).await.unwrap().is_some());
    let cross = s
        .set_moved_from(
            &cb,
            nb,
            &add_slugs(&[old.as_str()]),
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        api_code(&cross),
        (ErrorCode::ValidationFailed, Some("/add/0".into()))
    );
    // A's target is not an app of B.
    assert!(matches!(
        s.set_moved_from(&cb, target, &MovedChange::default(), &log, entry("app.address_moved")).await,
        Err(Error::Api(e)) if e.code == ErrorCode::NotFound
    ));
    // B may use the same slug for its own app (hosts carry the tenant slug); A keeps its row.
    let nb2 = h.app_node(b, ub).await;
    assert!(s.insert_app(&cb, app(nb2, &old)).await.unwrap().is_some());
    assert!(s.retired_slug(a, &old).await.unwrap().is_some());

    // A moved page: listed, known to the host check, ended on reuse.
    assert!(!s.app_host_known(&ta, &old, None).await.unwrap());
    assert_eq!(
        s.set_moved_from(
            &ca,
            target,
            &add_slugs(&[old.as_str()]),
            &log,
            entry("app.address_moved")
        )
        .await
        .unwrap(),
        vec![old.clone()]
    );
    let page = s
        .list_retired_slugs(a, PageRequest::default())
        .await
        .unwrap();
    let listed = page.items.iter().find(|r| r.slug == old).expect("listed");
    assert_eq!(listed.moved_to, Some(target));
    assert!(s.app_host_known(&ta, &old, None).await.unwrap());
    // Not as a preview host, and not in tenant B's host names.
    assert!(!s.app_host_known(&ta, &old, Some("k3m9q2xa")).await.unwrap());
    assert!(
        !s.app_host_known(&tb, &unique("nothing"), None)
            .await
            .unwrap()
    );
    // Another app of A cannot take the page while it links to the target.
    let other = h.app_node(a, ua).await;
    assert!(
        s.insert_app(&ca, app(other, &unique("meadow")))
            .await
            .unwrap()
            .is_some()
    );
    let elsewhere = s
        .set_moved_from(
            &ca,
            other,
            &add_slugs(&[old.as_str()]),
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        api_code(&elsewhere),
        (ErrorCode::Conflict, Some("moved_elsewhere".into()))
    );
    // Repeats and bad slugs are refused before anything is written.
    let dup = s
        .set_moved_from(
            &ca,
            target,
            &MovedChange {
                add: vec![old.clone(), old.clone()],
                remove: vec![],
            },
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        api_code(&dup),
        (ErrorCode::ValidationFailed, Some("/add/1".into()))
    );

    // The reuse: the row moves to Y, its name and its page end.
    let reused = s
        .insert_app_reusing(&ca, app(y, &old), &log, entry("app.address_reused"))
        .await
        .unwrap()
        .expect("reused");
    assert_eq!(reused.slug, old);
    assert_eq!(s.retired_slug(a, &old).await.unwrap(), None);
    assert_eq!(s.slug_state(a, &old, y).await.unwrap(), SlugState::Free);
    assert!(!s.app_host_known(&ta, &old, None).await.unwrap());
    // The target's list no longer has it; an empty list clears the rest.
    assert!(
        s.set_moved_from(
            &ca,
            target,
            &MovedChange::default(),
            &log,
            entry("app.address_moved")
        )
        .await
        .unwrap()
        .is_empty()
    );
    // Y is purged too: the slug is a former address again, without the old name or page.
    s.remove_app(a, y).await.unwrap();
    let r = s.retired_slug(a, &old).await.unwrap().unwrap();
    assert_eq!(r.app_name, None);
    assert_eq!(r.moved_to, None);
    // A page to the target ends when the target is purged.
    s.set_moved_from(
        &ca,
        target,
        &add_slugs(&[old.as_str()]),
        &log,
        entry("app.address_moved"),
    )
    .await
    .unwrap();
    s.remove_app(a, target).await.unwrap();
    assert_eq!(
        s.retired_slug(a, &old).await.unwrap().unwrap().moved_to,
        None
    );
    assert!(!s.app_host_known(&ta, &old, None).await.unwrap());
}

/// An audit entry with only its action (Postgres records it in the transaction; the memory
/// store through the log it is given).
fn entry(action: &str) -> crate::audit::NewAuditEntry {
    crate::audit::NewAuditEntry::new(action)
}

/// A change that adds these former addresses.
fn add_slugs(slugs: &[&str]) -> MovedChange {
    MovedChange {
        add: slugs.iter().map(|s| s.to_string()).collect(),
        remove: Vec::new(),
    }
}

/// A change that removes these former addresses.
fn remove_slugs(slugs: &[&str]) -> MovedChange {
    MovedChange {
        add: Vec::new(),
        remove: slugs.iter().map(|s| s.to_string()).collect(),
    }
}

/// The code and hint of an API error.
fn api_code(e: &Error) -> (ErrorCode, Option<String>) {
    match e {
        Error::Api(a) => (a.code, a.hint.clone()),
        other => panic!("not an API error: {other:?}"),
    }
}

/// Pages of former addresses follow the slug order and lose nothing.
pub(crate) async fn former_addresses_page_by_slug(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let c = ctx(a, ua);
    let base = unique("pg");
    let mut want = Vec::new();
    for i in 0..5 {
        let n = h.app_node(a, ua).await;
        let slug = format!("{base}-{i}");
        assert!(s.insert_app(&c, app(n, &slug)).await.unwrap().is_some());
        if i != 2 {
            s.remove_app(a, n).await.unwrap();
            want.push(slug);
        }
    }
    let mut got = Vec::new();
    let mut cursor = None;
    loop {
        let p = s
            .list_retired_slugs(
                a,
                PageRequest {
                    cursor: cursor.clone(),
                    limit: Some(2),
                },
            )
            .await
            .unwrap();
        assert!(p.items.len() <= 2);
        got.extend(p.items.into_iter().map(|r| r.slug));
        match p.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(got, want);
}

/// Moved pages change one address at a time (Kimi re-check 4 of ADDR-1): an add from an editor
/// that did not see another add keeps it, and a repeated request changes nothing more.
pub(crate) async fn moved_pages_change_one_address_at_a_time(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let c = ctx(a, ua);
    let log = crate::audit::memory::MemoryAuditLog::default();
    let base = unique("one");
    let (p1, p2) = (format!("{base}-p1"), format!("{base}-p2"));
    let target = h.app_node(a, ua).await;
    s.insert_app(&c, app(target, &format!("{base}-target")))
        .await
        .unwrap()
        .unwrap();
    for slug in [&p1, &p2] {
        let n = h.app_node(a, ua).await;
        s.insert_app(&c, app(n, slug)).await.unwrap().unwrap();
        s.remove_app(a, n).await.unwrap();
    }
    let mv = entry("app.address_moved");
    assert_eq!(
        s.set_moved_from(&c, target, &add_slugs(&[p1.as_str()]), &log, mv.clone())
            .await
            .unwrap(),
        vec![p1.clone()]
    );
    // The second editor saw no page and adds p2 only: p1 stays.
    assert_eq!(
        s.set_moved_from(&c, target, &add_slugs(&[p2.as_str()]), &log, mv.clone())
            .await
            .unwrap(),
        vec![p1.clone(), p2.clone()]
    );
    // Repeats change nothing more.
    assert_eq!(
        s.set_moved_from(&c, target, &add_slugs(&[p2.as_str()]), &log, mv.clone())
            .await
            .unwrap(),
        vec![p1.clone(), p2.clone()]
    );
    for _ in 0..2 {
        assert_eq!(
            s.set_moved_from(&c, target, &remove_slugs(&[p1.as_str()]), &log, mv.clone())
                .await
                .unwrap(),
            vec![p2.clone()]
        );
    }
    // A slug in both lists is refused.
    let both = MovedChange {
        add: vec![p1.clone()],
        remove: vec![p1.clone()],
    };
    assert_eq!(
        api_code(
            &s.set_moved_from(&c, target, &both, &log, mv)
                .await
                .unwrap_err()
        ),
        (ErrorCode::ValidationFailed, Some("/remove/0".into()))
    );
}

/// Card W-3s: a suggestion marks a watch once, only for the holder of its claim, only in its
/// tenant and only while the setting is on; the state and the claim stay.
pub(crate) async fn a_rollback_suggestion_is_a_mark_of_its_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let ca = ctx(a, ua);
    let node = h.app_node(a, ua).await;
    s.insert_app(&ca, app(node, &unique("rb-hint")))
        .await
        .unwrap();
    assert!(s.latest_rollback_watch(a, node).await.unwrap().is_none());
    let mut live = Vec::new();
    for _ in 0..3 {
        let d = deployment(node, Environment::Live, DeploymentState::Live);
        let id = d.id;
        let release = Release {
            kind: ReleaseKind::Publish,
            expected_live: live.last().copied(),
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        s.release(&ca, d, release).await.unwrap();
        live.push(id);
    }
    let d = live[2];
    let latest = s.latest_rollback_watch(a, node).await.unwrap().unwrap();
    assert_eq!(latest.deployment_id, d);
    assert!(s.latest_rollback_watch(b, node).await.unwrap().is_none());

    let now = crate::now().replace_nanosecond(0).unwrap();
    let plan = serde_json::json!({"kind": "suggested"});
    let hint = RollbackSuggestion {
        signal: RollbackSignal::ErrorRate,
        target: Some(live[1]),
        blocked_by: Some(SuggestionBlock::NoDataBefore),
        plan: &plan,
    };
    let claim = Some(Uuid::now_v7());
    // Another tenant, a claim that the watch does not hold, a watch that ended.
    assert!(!s.suggest_rollback(b, d, None, now, hint).await.unwrap());
    assert!(!s.suggest_rollback(a, d, claim, now, hint).await.unwrap());
    assert!(
        !s.suggest_rollback(a, live[1], None, now, hint)
            .await
            .unwrap()
    );
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!((w.suggested_at, w.signal, w.issue_plan), (None, None, None));

    assert!(s.suggest_rollback(a, d, None, now, hint).await.unwrap());
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!(w.state, RollbackWatchState::Watching);
    assert_eq!((w.suggested_at, w.claim_token), (Some(now), None));
    assert_eq!(w.signal.as_deref(), Some("error_rate"));
    assert_eq!(w.issue_plan, Some(plan.clone()));
    // Once.
    let later = now + time::Duration::minutes(1);
    assert!(!s.suggest_rollback(a, d, None, later, hint).await.unwrap());

    let issue = NodeId::new();
    s.set_rollback_suggestion_issue(b, d, issue).await.unwrap();
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!((w.suggested_at, w.suggestion_issue_id), (Some(now), None));
    s.set_rollback_suggestion_issue(a, d, issue).await.unwrap();
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!(
        (w.suggestion_issue_id, w.issue_node_id),
        (Some(issue), None)
    );
}

/// Card W-3f1: the start check writes its record only for the holder of the watch's claim, only
/// in its tenant and only while the watch watches. A start is counted before it begins; a result
/// ends the claim and is recorded once.
pub(crate) async fn a_start_check_is_recorded_by_the_holder_of_the_claim(h: &dyn Harness) {
    use std::time::Duration;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let ca = ctx(a, ua);
    let node = h.app_node(a, ua).await;
    s.insert_app(&ca, app(node, &unique("rb-start")))
        .await
        .unwrap();
    let mut live = Vec::new();
    for _ in 0..3 {
        let d = deployment(node, Environment::Live, DeploymentState::Live);
        let id = d.id;
        let release = Release {
            kind: ReleaseKind::Publish,
            expected_live: live.last().copied(),
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        s.release(&ca, d, release).await.unwrap();
        live.push(id);
    }
    let d = live[2];
    let now = crate::now().replace_nanosecond(0).unwrap();
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!(
        (w.check_starts, w.check_failures, w.check_result, w.check_at),
        (0, 0, None, None)
    );
    // Takes the watch as a tick does, and answers the token of the claim.
    let claim = async |at: OffsetDateTime| {
        s.claim_rollback_watches(at, at + Duration::from_secs(60), 1000, 1000)
            .await
            .unwrap()
            .into_iter()
            .find(|w| w.deployment_id == d)
            .expect("due")
            .claim_token
            .unwrap()
    };
    let token = claim(now).await;
    let ok = StartCheckResult::Ok;
    // Another tenant, a claim that the watch does not hold, a watch that ended.
    let other = Uuid::now_v7();
    for (t, dep, c) in [(b, d, token), (a, d, other), (a, live[1], token)] {
        assert!(!s.count_start_check(t, dep, c, now).await.unwrap());
        assert!(!s.end_start_check(t, dep, c, ok, now).await.unwrap());
    }
    assert!(s.count_start_check(a, d, token, now).await.unwrap());
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!((w.check_starts, w.check_at), (1, Some(now)));
    assert_eq!((w.check_result, w.claim_token), (None, Some(token)));

    let later = now + time::Duration::minutes(1);
    let failed = StartCheckResult::Failed;
    assert!(s.end_start_check(a, d, token, failed, later).await.unwrap());
    // Once: the claim went with the record.
    assert!(!s.end_start_check(a, d, token, failed, later).await.unwrap());
    assert!(!s.count_start_check(a, d, token, later).await.unwrap());
    let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
    assert_eq!((w.check_starts, w.check_failures), (1, 1));
    assert_eq!(w.check_result.as_deref(), Some("failed"));
    assert_eq!((w.check_at, w.checked_at), (Some(later), Some(later)));
    assert_eq!((w.claim_token, w.claimed_until), (None, None));
    assert_eq!(w.state, RollbackWatchState::Watching);
    assert_eq!((w.attempts, w.crash_count, w.unhealthy_count), (0, 0, 0));

    for (result, failures) in [
        (StartCheckResult::Unknown, 1),
        (StartCheckResult::Failed, 2),
        (StartCheckResult::Ok, 0),
    ] {
        let token = claim(later).await;
        assert!(s.end_start_check(a, d, token, result, later).await.unwrap());
        let w = s.get_rollback_watch(a, d).await.unwrap().unwrap();
        assert_eq!(w.check_result.as_deref(), Some(result.as_str()));
        assert_eq!(w.check_failures, failures, "{result:?}");
    }
}

/// Card W-3c: `app_gateway_metrics` and `app_rollback_watches` stay in their tenant, ignore
/// previews/unknown/invalid deltas, create watches only for forward publishes with a previous
/// live version, and mark replaced deployments `rolled_back` on automatic rollback.
pub(crate) async fn gateway_metrics_and_rollback_watches_stay_in_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let ca = ctx(a, ua);
    let app_a = h.app_node(a, ua).await;
    let app_b = h.app_node(b, ub).await;
    s.insert_app(&ca, app(app_a, &unique("rb-a")))
        .await
        .unwrap();
    s.insert_app(&ctx(b, ub), app(app_b, &unique("rb-b")))
        .await
        .unwrap();

    // A preview deployment must never accept gateway metrics.
    let prev = deployment(app_a, Environment::Preview, DeploymentState::Ready);
    let prev_id = prev.id;
    s.insert_deployment(&ca, prev).await.unwrap();

    // First publish: no previous live version -> no rollback watch.
    let d1 = deployment(app_a, Environment::Live, DeploymentState::Live);
    let d1_id = d1.id;
    let v1 = s
        .release(
            &ca,
            d1,
            Release {
                kind: ReleaseKind::Publish,
                expected_live: None,
                restored_from: None,
                rollback_of: None,
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();
    assert!(s.get_rollback_watch(a, d1_id).await.unwrap().is_none());

    let now = crate::now();
    let slot = |deployment: Uuid, slot_at: OffsetDateTime, requests: u64| GatewayMetricSlot {
        tenant_id: a,
        app_node_id: app_a,
        deployment_id: deployment,
        gateway_id: Uuid::nil(),
        slot_at,
        requests,
        upstream_5xx: 0,
        gateway_5xx: 0,
        sources: 0,
        error_sources: 0,
        anonymous: false,
        anonymous_error: false,
        people: 0,
        error_people: 0,
    };
    // While d1 is live, its counts are taken (the baseline of the next publish).
    let gw1 = Uuid::now_v7();
    let base_at = now - time::Duration::minutes(10);
    assert_eq!(
        s.record_gateway_metrics(
            a,
            &[GatewayMetricSlot {
                gateway_id: gw1,
                upstream_5xx: 1,
                sources: 10,
                error_sources: 1,
                anonymous: true,
                ..slot(d1_id, base_at, 50)
            }],
            now,
        )
        .await
        .unwrap(),
        1
    );

    // Second publish: creates a `watching` row referencing d1.
    let d2 = deployment(app_a, Environment::Live, DeploymentState::Live);
    let d2_id = d2.id;
    s.release(
        &ca,
        d2,
        Release {
            kind: ReleaseKind::Publish,
            expected_live: Some(d1_id),
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 2,
            rollback: None,
        },
    )
    .await
    .unwrap();
    let w = s.get_rollback_watch(a, d2_id).await.unwrap().unwrap();
    assert_eq!(w.tenant_id, a);
    assert_eq!(w.app_node_id, app_a);
    assert_eq!(w.previous_deployment_id, d1_id);
    assert_eq!(w.migrations_applied, 2);
    assert_eq!(w.state, RollbackWatchState::Watching);
    assert_eq!((w.attempts, w.next_attempt_at), (0, None));
    // Tenant B cannot see or mutate tenant A's watch.
    assert!(s.get_rollback_watch(b, d2_id).await.unwrap().is_none());
    assert!(
        !s.resolve_rollback_watch(
            b,
            d2_id,
            None,
            RollbackWatchState::Passed,
            crate::now(),
            None,
            None,
            None,
        )
        .await
        .unwrap()
    );

    // Gateway metrics: only the app's current live deployment (d2) is taken; previews, a
    // deployment that is no longer live, wrong tenants and invalid counts are skipped.
    let gw2 = Uuid::now_v7();
    let d2_slot = GatewayMetricSlot {
        gateway_id: gw2,
        upstream_5xx: 4,
        gateway_5xx: 2,
        sources: 6,
        error_sources: 5,
        anonymous: true,
        anonymous_error: true,
        people: 5,
        error_people: 3,
        ..slot(d2_id, now, 20)
    };
    let recorded = s
        .record_gateway_metrics(
            a,
            &[
                d2_slot,
                // Preview: skipped.
                GatewayMetricSlot {
                    upstream_5xx: 10,
                    ..slot(prev_id, now, 10)
                },
                // d1 is no longer live: skipped.
                GatewayMetricSlot {
                    gateway_id: gw1,
                    upstream_5xx: 9,
                    ..slot(d1_id, base_at, 90)
                },
                // Invalid counts: skipped.
                GatewayMetricSlot {
                    upstream_5xx: 6,
                    ..slot(d2_id, now, 5)
                },
                GatewayMetricSlot {
                    sources: 3,
                    error_sources: 4,
                    ..slot(d2_id, now, 5)
                },
                GatewayMetricSlot {
                    anonymous_error: true,
                    ..slot(d2_id, now, 5)
                },
                GatewayMetricSlot {
                    people: 4,
                    sources: 3,
                    ..slot(d2_id, now, 5)
                },
                GatewayMetricSlot {
                    people: 1,
                    error_people: 2,
                    sources: 3,
                    error_sources: 3,
                    upstream_5xx: 3,
                    ..slot(d2_id, now, 5)
                },
                // More people with an error of the app than such errors.
                GatewayMetricSlot {
                    people: 3,
                    error_people: 3,
                    sources: 3,
                    error_sources: 3,
                    upstream_5xx: 2,
                    gateway_5xx: 1,
                    ..slot(d2_id, now, 5)
                },
                // Cross-tenant: skipped.
                GatewayMetricSlot {
                    tenant_id: b,
                    app_node_id: app_b,
                    ..slot(d2_id, now, 10)
                },
            ],
            now,
        )
        .await
        .unwrap();
    assert_eq!(recorded, 1);
    // The same cumulative counts again, and an older smaller report: nothing changes.
    s.record_gateway_metrics(a, &[d2_slot, d2_slot], now)
        .await
        .unwrap();
    s.record_gateway_metrics(
        a,
        &[GatewayMetricSlot {
            requests: 3,
            upstream_5xx: 1,
            gateway_5xx: 0,
            sources: 1,
            error_sources: 1,
            anonymous: false,
            anonymous_error: false,
            people: 1,
            error_people: 1,
            ..d2_slot
        }],
        now,
    )
    .await
    .unwrap();

    let window = |from: OffsetDateTime| (from, now + time::Duration::minutes(1));
    let (from, to) = window(now - time::Duration::minutes(1));
    let after = s
        .gateway_metric_totals(a, app_a, d2_id, from, to)
        .await
        .unwrap();
    assert_eq!(
        after,
        GatewayMetricTotals {
            min_upstream_error_visitors: 4,
            requests: 20,
            gateway_5xx: 2,
            upstream_5xx: 4,
            sources: 6,
            error_sources: 5,
            anonymous: true,
            anonymous_error: true,
            people: 5,
            error_people: 3,
        }
    );
    assert_eq!((after.visitors(), after.visitors_with_errors()), (7, 6));
    // A larger count of the same slot raises it. Another gateway's slot adds its requests, but
    // the visitors are the largest count of one slot: the same person can reach several
    // gateways (review of round 2, finding 2).
    s.record_gateway_metrics(
        a,
        &[
            GatewayMetricSlot {
                requests: 30,
                sources: 8,
                people: 7,
                error_people: 4,
                ..d2_slot
            },
            GatewayMetricSlot {
                gateway_id: Uuid::now_v7(),
                sources: 1,
                people: 1,
                ..slot(d2_id, now, 4)
            },
        ],
        now,
    )
    .await
    .unwrap();
    let after = s
        .gateway_metric_totals(a, app_a, d2_id, from, to)
        .await
        .unwrap();
    assert_eq!(
        (after.requests, after.sources, after.error_sources),
        (34, 8, 5)
    );
    assert_eq!((after.people, after.error_people), (7, 4));
    // A slot is counted by its start: `[from, to)`.
    let empty = s
        .gateway_metric_totals(a, app_a, d2_id, now + time::Duration::seconds(1), to)
        .await
        .unwrap();
    assert_eq!(empty, GatewayMetricTotals::default());

    let (from, to) = window(now - time::Duration::hours(1));
    let baseline = s
        .gateway_metric_totals(a, app_a, d1_id, from, to)
        .await
        .unwrap();
    assert_eq!(baseline.requests, 50);
    assert_eq!(baseline.upstream_5xx, 1);
    assert_eq!((baseline.sources, baseline.error_sources), (10, 1));

    // Tenant B sees zero for tenant A's app.
    let cross = s
        .gateway_metric_totals(b, app_a, d2_id, from, to)
        .await
        .unwrap();
    assert_eq!(cross, GatewayMetricTotals::default());

    // Kimi round 2, finding 3: a slot that starts in the watch window takes no report the core
    // receives after the window ends (its cumulative counts could hold later requests). A slot
    // that starts after the window is stored as before.
    let watch_until = s
        .get_rollback_watch(a, d2_id)
        .await
        .unwrap()
        .unwrap()
        .watch_until;
    let late = watch_until + time::Duration::seconds(1);
    let grown = GatewayMetricSlot {
        requests: 500,
        error_sources: 6,
        ..d2_slot
    };
    assert_eq!(
        s.record_gateway_metrics(a, &[grown], late).await.unwrap(),
        0
    );
    let in_window = s
        .gateway_metric_totals(
            a,
            app_a,
            d2_id,
            now - time::Duration::minutes(1),
            watch_until,
        )
        .await
        .unwrap();
    assert_eq!((in_window.requests, in_window.error_sources), (34, 5));
    assert_eq!(
        s.record_gateway_metrics(
            a,
            &[GatewayMetricSlot {
                gateway_id: Uuid::now_v7(),
                ..slot(d2_id, watch_until, 3)
            }],
            late,
        )
        .await
        .unwrap(),
        1
    );
    // Received just before the end, the same slot still grows.
    let just_before = watch_until - time::Duration::seconds(1);
    assert_eq!(
        s.record_gateway_metrics(
            a,
            &[GatewayMetricSlot {
                requests: 40,
                ..d2_slot
            }],
            just_before
        )
        .await
        .unwrap(),
        1
    );
    let in_window = s
        .gateway_metric_totals(
            a,
            app_a,
            d2_id,
            now - time::Duration::minutes(1),
            watch_until,
        )
        .await
        .unwrap();
    assert_eq!(in_window.requests, 44);

    // A failed try defers the watch: it is not due until `next_attempt_at`.
    let due = |at: OffsetDateTime| async move {
        s.list_active_rollback_watches(at, 1_000, 1_000)
            .await
            .unwrap()
            .into_iter()
            .any(|w| w.tenant_id == a && w.deployment_id == d2_id)
    };
    assert!(due(now).await);
    // The store adds each try, and the next try only moves later (an earlier one, of a slower
    // replica, never shortens it).
    s.defer_rollback_watch(a, d2_id, None, now + time::Duration::minutes(2))
        .await
        .unwrap();
    s.defer_rollback_watch(a, d2_id, None, now + time::Duration::minutes(1))
        .await
        .unwrap();
    // Tenant B cannot defer tenant A's watch.
    s.defer_rollback_watch(b, d2_id, None, now + time::Duration::hours(9))
        .await
        .unwrap();
    let w = s.get_rollback_watch(a, d2_id).await.unwrap().unwrap();
    assert_eq!(w.attempts, 2);
    assert_eq!(
        w.next_attempt_at.map(|t| t.unix_timestamp()),
        Some((now + time::Duration::minutes(2)).unix_timestamp())
    );
    assert!(!due(now).await);
    assert!(due(now + time::Duration::minutes(3)).await);

    // An automatic rollback refuses in the release itself when the setting is off now
    // (Kimi finding 1): nothing changes.
    let current = s.get_app(a, app_a).await.unwrap().unwrap();
    let mut off = current.settings.clone();
    off.auto_rollback.enabled = false;
    s.update_settings(&ca, app_a, &current.settings, &off, serde_json::json!({}))
        .await
        .unwrap()
        .expect("settings written");
    let refused = s
        .release(
            &ca,
            deployment(app_a, Environment::Live, DeploymentState::Live),
            Release {
                kind: ReleaseKind::Rollback,
                expected_live: Some(d2_id),
                restored_from: Some(v1.version.id),
                rollback_of: Some(d1_id),
                approval_id: None,
                migrations_applied: 0,
                rollback: Some(RollbackDetails {
                    reason: RollbackReason::FailedCheck,
                    error_rate_before: None,
                    error_rate_after: None,
                    claim: None,
                }),
            },
        )
        .await;
    match refused {
        Err(crate::Error::Api(e)) => {
            assert_eq!(e.code, crate::error::ErrorCode::Conflict);
            assert_eq!(e.hint.as_deref(), Some("auto_rollback_disabled"));
        }
        other => panic!("expected auto_rollback_disabled, got {other:?}"),
    }
    let after_refusal = s.get_app(a, app_a).await.unwrap().unwrap();
    assert_eq!(after_refusal.live_deployment_id, Some(d2_id));
    assert_eq!(
        s.get_rollback_watch(a, d2_id).await.unwrap().unwrap().state,
        RollbackWatchState::Watching
    );
    s.update_settings(&ca, app_a, &off, &current.settings, serde_json::json!({}))
        .await
        .unwrap()
        .expect("settings written back");

    // Update runtime signals on the watch.
    let inst = Uuid::now_v7();
    s.update_rollback_watch_signals(a, d2_id, None, 1, 2, Some(inst))
        .await
        .unwrap();
    let w = s.get_rollback_watch(a, d2_id).await.unwrap().unwrap();
    assert_eq!(
        (w.crash_count, w.unhealthy_count, w.last_crashed_instance),
        (1, 2, Some(inst))
    );

    // Kimi round 5: an automatic rollback whose claim is not the watch's (a tick whose claim
    // ran out) is refused in the release, and nothing changes.
    let refused = s
        .release(
            &ca,
            deployment(app_a, Environment::Live, DeploymentState::Live),
            Release {
                kind: ReleaseKind::Rollback,
                expected_live: Some(d2_id),
                restored_from: Some(v1.version.id),
                rollback_of: Some(d1_id),
                approval_id: None,
                migrations_applied: 0,
                rollback: Some(RollbackDetails {
                    reason: RollbackReason::ErrorRate,
                    error_rate_before: Some(0.02),
                    error_rate_after: Some(0.30),
                    claim: Some(Uuid::now_v7()),
                }),
            },
        )
        .await;
    match refused {
        Err(crate::Error::Api(e)) => {
            assert_eq!(e.code, crate::error::ErrorCode::Conflict);
            assert_eq!(e.hint.as_deref(), Some(AUTO_ROLLBACK_CLAIM_LOST));
        }
        other => panic!("expected auto_rollback_claim_lost, got {other:?}"),
    }
    assert_eq!(
        s.get_app(a, app_a)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id,
        Some(d2_id)
    );
    assert_eq!(
        s.get_rollback_watch(a, d2_id).await.unwrap().unwrap().state,
        RollbackWatchState::Watching
    );

    // Automatic rollback marks d2 `rolled_back`, resolves the watch `rolled_back`, and creates
    // no new watch for the rollback release.
    let d3 = deployment(app_a, Environment::Live, DeploymentState::Live);
    let d3_id = d3.id;
    s.release(
        &ca,
        d3,
        Release {
            kind: ReleaseKind::Rollback,
            expected_live: Some(d2_id),
            restored_from: Some(v1.version.id),
            rollback_of: Some(d1_id),
            approval_id: None,
            migrations_applied: 0,
            rollback: Some(RollbackDetails {
                reason: RollbackReason::ErrorRate,
                error_rate_before: Some(0.02),
                error_rate_after: Some(0.30),
                claim: None,
            }),
        },
    )
    .await
    .unwrap();
    let d2_row = s.get_deployment(a, app_a, d2_id).await.unwrap().unwrap();
    assert_eq!(d2_row.state, DeploymentState::RolledBack);
    let w = s.get_rollback_watch(a, d2_id).await.unwrap().unwrap();
    assert_eq!(w.state, RollbackWatchState::RolledBack);
    assert_eq!(w.rolled_back_to_id, Some(d3_id));
    assert_eq!(w.reason.as_deref(), Some("error_rate"));
    assert!(s.get_rollback_watch(a, d3_id).await.unwrap().is_none());

    // A resolved watch without its issue is claimed for another try at it until it has one;
    // each try moves the next one later (1 minute, then 2).
    let t = crate::now();
    let around = (t - time::Duration::hours(1), t + time::Duration::hours(1));
    let claimed = |at: OffsetDateTime, from: OffsetDateTime| async move {
        s.claim_rollback_issue_retries(from, around.1, at, 1_000, 1_000)
            .await
            .unwrap()
            .into_iter()
            .find(|w| w.tenant_id == a && w.deployment_id == d2_id)
    };
    assert!(
        claimed(t, around.1).await.is_none(),
        "only the given window"
    );
    let first = claimed(t, around.0).await.expect("claimed");
    assert_eq!(first.issue_attempts, 1);
    assert!(claimed(t, around.0).await.is_none(), "backs off");
    let second = claimed(t + time::Duration::minutes(1), around.0)
        .await
        .expect("due again after a minute");
    assert_eq!(second.issue_attempts, 2);
    assert!(
        claimed(t + time::Duration::minutes(2), around.0)
            .await
            .is_none()
    );
    // The issue plan is stored only while the watch watches.
    s.set_rollback_watch_plan(a, d2_id, None, &serde_json::json!({"kind": "gave_up"}))
        .await
        .unwrap();
    assert_eq!(
        s.get_rollback_watch(a, d2_id)
            .await
            .unwrap()
            .unwrap()
            .issue_plan,
        None
    );

    // Link issue node ID to the resolved watch.
    let issue_id = NodeId::new();
    s.set_rollback_watch_issue(a, d2_id, issue_id)
        .await
        .unwrap();
    assert_eq!(
        s.get_rollback_watch(a, d2_id)
            .await
            .unwrap()
            .unwrap()
            .issue_node_id,
        Some(issue_id)
    );
    assert!(
        claimed(t + time::Duration::hours(1), around.0)
            .await
            .is_none()
    );

    // Pruning drops only slots that start before the limit.
    let pruned = s
        .prune_gateway_metrics(now - time::Duration::minutes(5))
        .await
        .unwrap();
    assert!(pruned >= 1);
    let (from, to) = window(now - time::Duration::hours(1));
    assert_eq!(
        s.gateway_metric_totals(a, app_a, d1_id, from, to)
            .await
            .unwrap(),
        GatewayMetricTotals::default()
    );
    let after_prune = s
        .gateway_metric_totals(a, app_a, d2_id, from, to)
        .await
        .unwrap();
    assert_eq!(after_prune.requests, 44);
}

/// A new app of `tenant` with two forward publishes: the second is watched. Returns it.
async fn watched_publish(h: &dyn Harness, tenant: TenantId, user: UserId) -> Uuid {
    let s = h.store();
    let c = ctx(tenant, user);
    let node = h.app_node(tenant, user).await;
    s.insert_app(&c, app(node, &unique("rb-fair")))
        .await
        .unwrap();
    let mut live = None;
    for _ in 0..2 {
        let d = deployment(node, Environment::Live, DeploymentState::Live);
        let id = d.id;
        s.release(
            &c,
            d,
            Release {
                kind: ReleaseKind::Publish,
                expected_live: live,
                restored_from: None,
                rollback_of: None,
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();
        live = Some(id);
    }
    live.unwrap()
}

/// Card W-3c (review of round 2, finding 7; Kimi round 2, finding 5): the watcher's list
/// applies the limit per tenant before the overall one, and takes the watches checked longest
/// ago first, so neither one tenant's many watches nor the same earliest watches take every
/// tick. A tenant can record a check only on its own watch.
pub(crate) async fn rollback_watches_are_taken_fairly(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let mut mine = Vec::new();
    for _ in 0..3 {
        mine.push(watched_publish(h, a, ua).await);
    }
    let theirs = watched_publish(h, b, ub).await;
    let now = crate::now();
    let listed = |per_tenant: u32| async move {
        s.list_active_rollback_watches(now, per_tenant, 10_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.tenant_id == a || w.tenant_id == b)
            .map(|w| w.deployment_id)
            .collect::<Vec<Uuid>>()
    };
    // Two of tenant a's (never checked: the earliest publishes) and tenant b's one.
    let two = listed(2).await;
    assert_eq!(two.len(), 3, "{two:?}");
    assert!(two.contains(&mine[0]) && two.contains(&mine[1]) && two.contains(&theirs));
    assert_eq!(listed(10).await.len(), 4);

    // A checked watch goes behind the ones not checked since. Tenant b cannot touch a's watch.
    s.touch_rollback_watch(a, mine[0], None, now).await.unwrap();
    s.touch_rollback_watch(b, mine[1], None, now).await.unwrap();
    let w = s.get_rollback_watch(a, mine[0]).await.unwrap().unwrap();
    assert_eq!(
        w.checked_at.map(|t| t.unix_timestamp()),
        Some(now.unix_timestamp())
    );
    assert_eq!(
        s.get_rollback_watch(a, mine[1])
            .await
            .unwrap()
            .unwrap()
            .checked_at,
        None
    );
    let two = listed(2).await;
    assert!(two.contains(&mine[1]) && two.contains(&mine[2]) && !two.contains(&mine[0]));
    // The overall limit keeps the earliest of all: never-checked watches first.
    let first = s.list_active_rollback_watches(now, 2, 1).await.unwrap();
    assert_eq!(first.len(), 1);
    assert!(first[0].checked_at.is_none());

    // Kimi round 3, finding 3: a tick claims its watches; another replica's tick gets none of
    // them while the claim holds, and a recorded check or failure ends the claim.
    let ours = |ws: Vec<RollbackWatch>| {
        ws.into_iter()
            .filter(|w| w.tenant_id == a || w.tenant_id == b)
            .map(|w| w.deployment_id)
            .collect::<Vec<Uuid>>()
    };
    let until = now + time::Duration::minutes(6);
    let claimed = s
        .claim_rollback_watches(now, until, 10, 10_000)
        .await
        .unwrap();
    let token = claimed
        .iter()
        .find(|w| w.tenant_id == a)
        .and_then(|w| w.claim_token);
    assert!(token.is_some());
    let one = ours(claimed);
    assert_eq!(one.len(), 4, "{one:?}");
    let other = ours(
        s.claim_rollback_watches(now, until, 10, 10_000)
            .await
            .unwrap(),
    );
    assert!(other.is_empty(), "{other:?}");
    assert!(listed(10).await.is_empty());
    let w = s.get_rollback_watch(a, mine[2]).await.unwrap().unwrap();
    assert_eq!(
        w.claimed_until.map(|t| t.unix_timestamp()),
        Some(until.unix_timestamp())
    );
    assert_eq!(w.claim_token, token);
    s.touch_rollback_watch(a, mine[2], token, now)
        .await
        .unwrap();
    s.defer_rollback_watch(b, theirs, token, now).await.unwrap();
    let back = listed(10).await;
    assert!(
        back.contains(&mine[2]) && back.contains(&theirs) && back.len() == 2,
        "{back:?}"
    );
    // A claim that ran out (a tick that died) is taken again.
    let later = ours(
        s.claim_rollback_watches(until, until + time::Duration::minutes(6), 10, 10_000)
            .await
            .unwrap(),
    );
    assert_eq!(later.len(), 4, "{later:?}");
}

/// The sweep of app images (card REG-CAP) reads which deployments of a tenant have an image
/// and whether it must stay: the live release history (rollback targets), previews that have
/// not ended, and deployments whose sandbox slot still counts as running. Ended rows that the
/// sweep marked are left out; marks and reads stay in their tenant.
pub(crate) async fn image_deployments_say_what_must_stay(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let c = ctx(a, ua);
    s.insert_app(&c, app(n, &unique("images")))
        .await
        .unwrap()
        .unwrap();
    let digest = |i: u8| format!("sha256:{}", format!("{i:x}").repeat(64));
    // A node22 deployment that takes `state` after it got the image `i`.
    let made = |env: Environment, state: DeploymentState, i: Option<u8>| {
        let c = c.clone();
        async move {
            let mut d = deployment(n, env, DeploymentState::Running);
            d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
            let d = s.insert_deployment(&c, d).await.unwrap();
            if let Some(i) = i {
                assert!(s.set_image_digest(a, d.id, &digest(i)).await.unwrap());
            }
            if state != DeploymentState::Running {
                assert!(s.set_deployment_state(a, d.id, state).await.unwrap());
            }
            d.id
        }
    };
    let mut want = std::collections::HashMap::new();
    for (env, state, keep) in [
        (Environment::Preview, DeploymentState::Pending, true),
        (Environment::Preview, DeploymentState::Running, true),
        (Environment::Preview, DeploymentState::Ready, true),
        (Environment::Preview, DeploymentState::Failed, false),
        (Environment::Preview, DeploymentState::Expired, false),
        (Environment::Preview, DeploymentState::Superseded, false),
        (Environment::Live, DeploymentState::Running, true),
    ] {
        let i = want.len() as u8 + 1;
        let id = made(env, state, Some(i)).await;
        want.insert(id, (Some(digest(i)), keep, false));
    }
    // A node22 deployment that has no image yet is listed (it may still push one).
    let bare = made(Environment::Preview, DeploymentState::Running, None).await;
    want.insert(bare, (None, true, false));
    // A static deployment without an image is not.
    s.insert_deployment(
        &c,
        deployment(n, Environment::Preview, DeploymentState::Ready),
    )
    .await
    .unwrap();
    // An expired preview whose sandbox slot has a live start lease stays.
    let slotted = made(Environment::Preview, DeploymentState::Expired, Some(9)).await;
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: std::time::Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    assert_eq!(
        s.claim_sandbox_slot(a, slotted, Environment::Preview, claim)
            .await
            .unwrap(),
        None
    );
    want.insert(slotted, (Some(digest(9)), true, false));
    let hour = std::time::Duration::from_secs(3600);
    let long = ImageClock {
        grace: hour,
        drain: hour,
    };
    let read = |t: TenantId| async move {
        s.image_deployments(t, None, long)
            .await
            .unwrap()
            .into_iter()
            .map(|d| {
                assert_eq!(d.app_node_id, n);
                (d.id, (d.image_digest, d.keep, d.swept))
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    assert_eq!(read(a).await, want);
    // Another tenant sees none of them and cannot mark them.
    let other = h.app_node(b, ub).await;
    s.insert_app(&ctx(b, ub), app(other, &unique("images")))
        .await
        .unwrap()
        .unwrap();
    assert!(s.image_deployments(b, None, long).await.unwrap().is_empty());
    let all: Vec<Uuid> = want.keys().copied().collect();
    s.mark_images_swept(b, &all).await.unwrap();
    assert_eq!(read(a).await, want);
    // Builds in flight: pending and running rows younger than the drain time.
    let flights = |clock: ImageClock| async move {
        s.image_deployments(a, None, clock)
            .await
            .unwrap()
            .into_iter()
            .filter(|d| d.in_flight)
            .count()
    };
    assert_eq!(
        flights(long).await,
        4,
        "pending, running preview, running live, bare"
    );
    let zero = std::time::Duration::ZERO;
    assert_eq!(
        flights(ImageClock {
            grace: hour,
            drain: zero
        })
        .await,
        0
    );
    // The grace time: unmarked rows are not ripe; marked ones are once the grace time passed;
    // a mark is cleared again; another tenant's marks change nothing.
    let unkept_ids: Vec<Uuid> = want
        .iter()
        .filter(|(_, (_, keep, _))| !*keep)
        .map(|(id, _)| *id)
        .collect();
    let states = |clock: ImageClock| async move {
        s.image_deployments(a, None, clock)
            .await
            .unwrap()
            .into_iter()
            .map(|d| (d.id, (d.unkept, d.ripe)))
            .collect::<std::collections::HashMap<_, _>>()
    };
    let now_grace = ImageClock {
        grace: zero,
        drain: hour,
    };
    assert!(
        states(now_grace)
            .await
            .values()
            .all(|v| *v == (false, false))
    );
    s.mark_images_unkept(b, &unkept_ids, true).await.unwrap();
    assert!(
        states(now_grace)
            .await
            .values()
            .all(|v| *v == (false, false))
    );
    s.mark_images_unkept(a, &unkept_ids, true).await.unwrap();
    s.mark_images_unkept(a, &[], true).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let st = states(now_grace).await;
    for id in &unkept_ids {
        assert_eq!(
            st[id],
            (true, true),
            "a marked row is ripe at once with no grace"
        );
    }
    assert!(
        st.iter()
            .filter(|(id, _)| !unkept_ids.contains(id))
            .all(|(_, v)| *v == (false, false))
    );
    let st = states(long).await;
    for id in &unkept_ids {
        assert_eq!(st[id], (true, false), "not ripe within the grace time");
    }
    s.mark_images_unkept(a, &unkept_ids[..1], false)
        .await
        .unwrap();
    assert_eq!(states(now_grace).await[&unkept_ids[0]], (false, false));
    s.mark_images_unkept(a, &unkept_ids[..1], true)
        .await
        .unwrap();
    // Marked rows that are not kept are left out; kept ones stay, marked.
    s.mark_images_swept(a, &all).await.unwrap();
    s.mark_images_swept(a, &[]).await.unwrap();
    let kept: std::collections::HashMap<_, _> = want
        .into_iter()
        .filter(|(_, (_, keep, _))| *keep)
        .map(|(id, (d, keep, _))| (id, (d, keep, true)))
        .collect();
    assert_eq!(read(a).await, kept);
}

/// The scheduler's list (card R-5): only the live deployment of an app, only with `jobs`, in
/// pages over every tenant.
async fn only_live_deployments_have_jobs(h: &dyn Harness) {
    let s = h.store();
    let with_jobs = |app, env, state, n: u32| NewDeployment {
        manifest: Some(serde_json::json!({ "runtime": "node22", "jobs": { "n": n } })),
        ..deployment(app, env, state)
    };
    let live = |app, n| with_jobs(app, Environment::Live, DeploymentState::Live, n);
    let mut want = Vec::new();
    let mut tenants = Vec::new();
    for _ in 0..2 {
        let (t, u) = h.tenant().await;
        let c = ctx(t, u);
        tenants.push(t);
        let mut apps = Vec::new();
        for i in 0..4 {
            let node = h.app_node(t, u).await;
            s.insert_app(&c, app(node, &unique(&format!("jobs{i}"))))
                .await
                .unwrap()
                .unwrap();
            apps.push(node);
        }
        // Replaced: only the second one counts.
        s.insert_deployment(&c, live(apps[0], 1)).await.unwrap();
        let second = s.insert_deployment(&c, live(apps[0], 2)).await.unwrap();
        want.push((t, apps[0], second.id));
        let third = s.insert_deployment(&c, live(apps[1], 2)).await.unwrap();
        want.push((t, apps[1], third.id));
        // A preview only, and a live deployment without jobs (its former one had some).
        let preview = with_jobs(apps[2], Environment::Preview, DeploymentState::Ready, 3);
        s.insert_deployment(&c, preview).await.unwrap();
        s.insert_deployment(&c, live(apps[3], 1)).await.unwrap();
        let without = NewDeployment {
            manifest: Some(serde_json::json!({ "runtime": "node22", "jobs": {} })),
            ..deployment(apps[3], Environment::Live, DeploymentState::Live)
        };
        s.insert_deployment(&c, without).await.unwrap();
    }
    want.sort();
    let mut got = Vec::new();
    let mut after = None;
    loop {
        let page = s.live_job_apps(after, 1).await.unwrap();
        let Some(j) = page.into_iter().next() else {
            break;
        };
        after = Some((j.tenant_id, j.app_id));
        if tenants.contains(&j.tenant_id) {
            got.push((j.tenant_id, j.app_id, j.deployment_id));
        }
    }
    assert_eq!(got, want);
}

/// The keeper's list (card LR-5a): only the live deployment of a server app that asks for an instance
/// that always runs, in pages over every tenant, the oldest app of a tenant first.
async fn only_live_server_apps_are_always_on(h: &dyn Harness) {
    let s = h.store();
    let asks = |app, env, state, manifest: Value| NewDeployment {
        manifest: Some(manifest),
        ..deployment(app, env, state)
    };
    let live = |app, manifest| asks(app, Environment::Live, DeploymentState::Live, manifest);
    let min =
        |n: u32| serde_json::json!({ "runtime": "node22", "resources": { "min_instances": n } });
    let mut want = Vec::new();
    let mut tenants = Vec::new();
    for _ in 0..2 {
        let (t, u) = h.tenant().await;
        let c = ctx(t, u);
        tenants.push(t);
        let mut apps = Vec::new();
        for i in 0..9 {
            let node = h.app_node(t, u).await;
            s.insert_app(&c, app(node, &unique(&format!("always{i}"))))
                .await
                .unwrap()
                .unwrap();
            apps.push(node);
        }
        // The newer app first: the order is the age of the app, not of the release.
        let newer = s
            .insert_deployment(&c, live(apps[1], min(2)))
            .await
            .unwrap();
        s.insert_deployment(&c, live(apps[0], min(1)))
            .await
            .unwrap();
        let second = s
            .insert_deployment(&c, live(apps[0], min(1)))
            .await
            .unwrap();
        want.push((t, apps[0], second.id));
        want.push((t, apps[1], newer.id));
        // A preview only; a release that no longer asks; none; no server; no number.
        let preview = asks(
            apps[2],
            Environment::Preview,
            DeploymentState::Ready,
            min(1),
        );
        s.insert_deployment(&c, preview).await.unwrap();
        s.insert_deployment(&c, live(apps[3], min(1)))
            .await
            .unwrap();
        s.insert_deployment(&c, live(apps[3], min(0)))
            .await
            .unwrap();
        let none = serde_json::json!({ "runtime": "node22" });
        s.insert_deployment(&c, live(apps[4], none)).await.unwrap();
        let mut site = min(1);
        site["runtime"] = "static".into();
        s.insert_deployment(&c, live(apps[5], site)).await.unwrap();
        let mut null = min(1);
        null["resources"]["min_instances"] = Value::Null;
        s.insert_deployment(&c, live(apps[6], null)).await.unwrap();
        // The schema takes 1.0 for an integer. Postgres sorts `true` above every number.
        let mut float = min(1);
        float["resources"]["min_instances"] = serde_json::json!(1.0);
        let float = s.insert_deployment(&c, live(apps[7], float)).await.unwrap();
        want.push((t, apps[7], float.id));
        let mut yes = min(1);
        yes["resources"]["min_instances"] = true.into();
        s.insert_deployment(&c, live(apps[8], yes)).await.unwrap();
    }
    want.sort();
    let mut got = Vec::new();
    let mut after = None;
    while let Some(a) = s.always_on_apps(after, 1).await.unwrap().pop() {
        after = Some((a.tenant_id, a.app_id));
        if tenants.contains(&a.tenant_id) {
            got.push((a.tenant_id, a.app_id, a.deployment_id));
        }
    }
    assert_eq!(got, want);
}

/// The plans of [`Harness::smaller_plan`] for the memory store.
static SMALL_PLANS: std::sync::Mutex<Vec<TenantId>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn always_on_plans() -> crate::apps::keeper::PlanAllows {
    std::sync::Arc::new(|t| {
        let small = SMALL_PLANS.lock().unwrap().contains(&t);
        Box::pin(async move { Ok(!small) })
    })
}

/// The limit of always-on apps and their kept place (card LR-5b): at a publish, two at the same time, a
/// trash and a restore, a rollback and a smaller plan.
async fn an_always_on_app_has_one_place_of_its_own(h: &dyn Harness) {
    use crate::apps::limits::AlwaysOnStanding;
    use std::time::Duration;
    let s = h.store();
    let long = Duration::from_secs(600);
    let (live_env, prev_env) = (Environment::Live, Environment::Preview);
    let release = |t, u, app, expected_live, kind, min: Value| async move {
        let mut d = deployment(app, Environment::Live, DeploymentState::Live);
        d.manifest =
            Some(serde_json::json!({ "runtime": "node22", "resources": { "min_instances": min } }));
        let r = Release {
            kind,
            expected_live,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        Ok::<_, Error>(s.release(&ctx(t, u), d, r).await?.deployment.id)
    };
    let refused = |r: Result<Uuid>| {
        let e = r.expect_err("refused").to_api();
        assert_eq!(e.code, ErrorCode::PlanLimitReached, "{e:?}");
        assert!(e.hint.is_some());
    };
    let two_apps = || async {
        let (t, u) = h.tenant().await;
        let mut apps = Vec::new();
        for _ in 0..2 {
            let node = h.app_node(t, u).await;
            s.insert_app(&ctx(t, u), app(node, &unique("kept")))
                .await
                .unwrap()
                .unwrap();
            apps.push(node);
        }
        (t, u, apps[0], apps[1])
    };
    let (publish, rollback) = (ReleaseKind::Publish, ReleaseKind::Rollback);
    let one = || serde_json::json!(1);

    // Off: no limit and no place.
    let (t, u, a, b) = two_apps().await;
    let a1 = release(t, u, a, None, publish, one()).await.unwrap();
    release(t, u, b, None, publish, one()).await.unwrap();
    assert_eq!(s.always_on_places(t).await.unwrap(), None);
    assert_eq!(s.always_on_standing(t, a, a1, 4).await.unwrap(), None);

    s.set_always_on(Some(always_on_plans()));
    // Two publishes at the same time: one goes live.
    for _ in 0..5 {
        let (t, u, a, b) = two_apps().await;
        let (x, y) = tokio::join!(
            release(t, u, a, None, publish, one()),
            release(t, u, b, None, publish, one()),
        );
        assert_ne!(x.is_ok(), y.is_ok(), "{x:?} {y:?}");
        refused(if x.is_ok() { y } else { x });
        let places = s.always_on_places(t).await.unwrap().unwrap();
        assert_eq!(places.apps.len(), 1, "{places:?}");
    }

    let (t, u, a, b) = two_apps().await;
    let a1 = release(t, u, a, None, publish, serde_json::json!(1.0))
        .await
        .unwrap();
    refused(release(t, u, b, None, publish, one()).await);
    // Nothing of the refused one is left.
    assert_eq!(
        s.get_app(t, b).await.unwrap().unwrap().live_deployment_id,
        None
    );
    // An app that does not ask for it goes live, and one that has the place gets its next version.
    let b1 = release(t, u, b, None, publish, serde_json::json!(0))
        .await
        .unwrap();
    let a2 = release(t, u, a, Some(a1), publish, one()).await.unwrap();

    // The place of `a`, which is down, is taken: one of two is left for the others.
    let mut previews = Vec::new();
    for _ in 0..3 {
        let d = deployment(b, prev_env, DeploymentState::Ready);
        previews.push(s.insert_deployment(&ctx(t, u), d).await.unwrap().id);
    }
    let preview = |n: usize, limit| s.admit_sandbox(t, previews[n], prev_env, limit, long);
    assert_eq!(preview(0, 2).await.unwrap(), Admission::Admitted);
    assert_eq!(preview(1, 2).await.unwrap(), Admission::Full { limit: 2 });
    let claim = |pending| SlotClaim {
        pending,
        token: Uuid::now_v7(),
        lease: long,
        replaces: None,
        abandoned: None,
    };
    assert_eq!(
        s.claim_sandbox_slot_within(t, b1, live_env, claim(Uuid::now_v7()), 2, long)
            .await
            .unwrap(),
        SlotClaimed::Full { limit: 2 }
    );
    let down = AlwaysOnStanding {
        allowed: true,
        kept: true,
        up: false,
        full: false,
        last_restart: None,
    };
    let standing = |limit| s.always_on_standing(t, a, a2, limit);
    assert_eq!(standing(2).await.unwrap(), Some(down));
    assert_eq!(
        standing(1).await.unwrap(),
        Some(AlwaysOnStanding { full: true, ..down })
    );
    // A workspace that is full of others keeps the app waiting, too.
    assert_eq!(
        s.admit_sandbox(t, a2, live_env, 1, long).await.unwrap(),
        Admission::Full { limit: 1 }
    );
    // The old and the new version of it are one place.
    assert_eq!(
        s.claim_sandbox_slot_within(t, a1, live_env, claim(Uuid::now_v7()), 2, long)
            .await
            .unwrap(),
        SlotClaimed::Claimed
    );
    assert_eq!(
        s.admit_sandbox(t, a2, live_env, 2, long).await.unwrap(),
        Admission::Admitted
    );
    assert_eq!(
        standing(2).await.unwrap(),
        Some(AlwaysOnStanding { up: true, ..down })
    );
    assert_eq!(preview(1, 2).await.unwrap(), Admission::Full { limit: 2 });
    assert_eq!(preview(1, 3).await.unwrap(), Admission::Admitted);
    assert_eq!(preview(2, 3).await.unwrap(), Admission::Full { limit: 3 });

    // In the trash it has no place, so another app gets it. After the restore the older one has it.
    h.set_trashed(t, a, true).await;
    let b2 = release(t, u, b, Some(b1), publish, one()).await.unwrap();
    let kept = || async { s.always_on_places(t).await.unwrap().unwrap().kept() };
    assert_eq!(kept().await, [b]);
    h.set_trashed(t, a, false).await;
    assert_eq!(kept().await, [a]);
    let waits = s.always_on_standing(t, b, b2, 9).await.unwrap().unwrap();
    assert!(waits.allowed && !waits.kept, "{waits:?}");
    // It asked for it already, so its next version adds nothing.
    let b3 = release(t, u, b, Some(b2), publish, one()).await.unwrap();
    let b4 = release(t, u, b, Some(b3), publish, serde_json::json!(0))
        .await
        .unwrap();
    refused(release(t, u, b, Some(b4), publish, one()).await);
    // A rollback goes through (card ALWAYSON2), and the limit holds: it is not kept.
    release(t, u, b, Some(b4), rollback, one()).await.unwrap();
    assert_eq!(kept().await, [a]);

    // A smaller plan keeps none, and an old version comes back all the same.
    h.smaller_plan(t).await;
    assert_eq!(kept().await, []);
    assert!(
        !s.always_on_standing(t, a, a2, 9)
            .await
            .unwrap()
            .unwrap()
            .allowed
    );
    refused(release(t, u, a, Some(a2), publish, one()).await);
    release(t, u, a, Some(a2), rollback, one()).await.unwrap();
    // Now each instance counts for itself: two of `a` and two previews.
    assert_eq!(preview(2, 4).await.unwrap(), Admission::Full { limit: 4 });
    assert_eq!(preview(2, 5).await.unwrap(), Admission::Admitted);
    s.set_always_on(None);
}

/// The manifest of a server app that asks for `min` instances.
fn asks(min: u32) -> Option<Value> {
    Some(serde_json::json!({ "runtime": "node22", "resources": { "min_instances": min } }))
}

pub(crate) async fn live_release(
    s: &dyn AppStore,
    (t, u): (TenantId, UserId),
    app: NodeId,
    expected_live: Option<Uuid>,
    kind: ReleaseKind,
    min: u32,
) -> Result<Uuid> {
    let mut d = deployment(app, Environment::Live, DeploymentState::Live);
    d.manifest = asks(min);
    let r = Release {
        kind,
        expected_live,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback: None,
    };
    Ok(s.release(&ctx(t, u), d, r).await?.deployment.id)
}

/// Apps of one tenant, the oldest first.
async fn apps_of(h: &dyn Harness, (t, u): (TenantId, UserId), n: usize) -> Vec<NodeId> {
    let mut apps = Vec::new();
    for _ in 0..n {
        let node = h.app_node(t, u).await;
        h.store()
            .insert_app(&ctx(t, u), app(node, &unique("turn")))
            .await
            .unwrap()
            .unwrap();
        apps.push(node);
    }
    apps.sort();
    apps
}

/// A rollback to an always-on version while a newer app has the place (card ALWAYSON2): it goes through, and
/// the newer app keeps the place, whatever the older one releases next.
async fn a_rollback_to_an_always_on_version_waits_its_turn(h: &dyn Harness) {
    use ReleaseKind::{Publish, Rollback};
    let s = h.store();
    s.set_always_on(Some(always_on_plans()));
    let who = h.tenant().await;
    let t = who.0;
    let apps = apps_of(h, who, 3).await;
    let (a, b, c) = (apps[0], apps[1], apps[2]);
    let kept = || async { s.always_on_places(t).await.unwrap().unwrap().kept() };
    let release = |app, live, kind, min| live_release(s, who, app, live, kind, min);

    let a1 = release(a, None, Publish, 1).await.unwrap();
    // A rollback of the app that has the place does not lose it.
    let a2 = release(a, Some(a1), Rollback, 1).await.unwrap();
    let c1 = release(c, None, Publish, 0).await.unwrap();
    let c2 = release(c, Some(c1), Rollback, 1).await.unwrap();
    assert_eq!(kept().await, [a]);
    let a3 = release(a, Some(a2), Publish, 0).await.unwrap();
    // The place is free: the app that waited has it, and then the oldest app does not take it.
    assert_eq!(kept().await, [c]);
    let a4 = release(a, Some(a3), Rollback, 1).await.unwrap();
    assert_eq!(kept().await, [c]);
    let waits = s.always_on_standing(t, a, a4, 9).await.unwrap().unwrap();
    assert!(waits.allowed && !waits.kept, "{waits:?}");
    // The next version of the one that waits, and of the one that has the place, change nothing.
    let a5 = release(a, Some(a4), Publish, 1).await.unwrap();
    assert_eq!(kept().await, [c]);
    let c3 = release(c, Some(c2), Publish, 1).await.unwrap();
    assert_eq!(kept().await, [c]);
    // A third one waits behind the one that waited first, also when it is older.
    release(b, None, Rollback, 1).await.unwrap();
    release(a, Some(a5), Rollback, 1).await.unwrap();
    release(c, Some(c3), Publish, 0).await.unwrap();
    assert_eq!(kept().await, [a]);

    // A server without the setting writes the same: the older app rolls back there and waits.
    let who = h.tenant().await;
    let apps = apps_of(h, who, 2).await;
    let release = |app, live, kind, min| live_release(s, who, app, live, kind, min);
    release(apps[1], None, Publish, 1).await.unwrap();
    s.set_always_on(None);
    release(apps[0], None, Rollback, 1).await.unwrap();
    s.set_always_on(Some(always_on_plans()));
    let places = s.always_on_places(who.0).await.unwrap().unwrap();
    assert_eq!(places.kept(), [apps[1]]);
    s.set_always_on(None);
}

/// Publishes that are faster than the end of the old versions (card ALWAYSON2): next to the other sandboxes,
/// at most the live version and one old one run on the place of the app.
async fn fast_publishes_run_at_most_two_versions_on_one_place(h: &dyn Harness) {
    use ReleaseKind::Publish;
    let s = h.store();
    s.set_always_on(Some(always_on_plans()));
    let who = h.tenant().await;
    let t = who.0;
    let apps = apps_of(h, who, 2).await;
    let long = std::time::Duration::from_secs(600);
    let admit = |id, env, limit| s.admit_sandbox(t, id, env, limit, long);
    let (live, preview) = (Environment::Live, Environment::Preview);
    let (yes, full) = (Admission::Admitted, |limit| Admission::Full { limit });
    let mut previews = Vec::new();
    for _ in 0..2 {
        let d = deployment(apps[1], preview, DeploymentState::Ready);
        let row = s.insert_deployment(&ctx(t, who.1), d).await.unwrap();
        previews.push(row.id);
    }
    // The limit is 2: one preview and the always-on app.
    assert_eq!(admit(previews[0], preview, 2).await.unwrap(), yes);
    let v1 = live_release(s, who, apps[0], None, Publish, 1)
        .await
        .unwrap();
    assert_eq!(admit(v1, live, 2).await.unwrap(), yes);
    let v2 = live_release(s, who, apps[0], Some(v1), Publish, 1)
        .await
        .unwrap();
    assert_eq!(admit(v2, live, 2).await.unwrap(), yes);
    let v3 = live_release(s, who, apps[0], Some(v2), Publish, 1)
        .await
        .unwrap();
    // Two old ones run: the third one waits for the end of one, also as a claim.
    assert_eq!(admit(v3, live, 2).await.unwrap(), full(2));
    let standing = |limit| s.always_on_standing(t, apps[0], v3, limit);
    assert!(standing(2).await.unwrap().unwrap().full);
    assert!(!standing(3).await.unwrap().unwrap().full);
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: long,
        replaces: None,
        abandoned: None,
    };
    assert_eq!(
        s.claim_sandbox_slot_within(t, v3, live, claim, 2, long)
            .await
            .unwrap(),
        SlotClaimed::Full { limit: 2 }
    );
    // In a larger space the second old one takes a place from the others.
    assert_eq!(admit(v3, live, 3).await.unwrap(), yes);
    assert_eq!(admit(previews[1], preview, 3).await.unwrap(), full(3));
    assert_eq!(admit(previews[1], preview, 4).await.unwrap(), yes);
    s.set_always_on(None);
}

pub(crate) async fn run_all(h: &dyn Harness) {
    tenant_slugs_span_tenants(h).await;
    apps_stay_in_their_tenant(h).await;
    used_slugs_are_never_given_again(h).await;
    deployments_list_and_releases(h).await;
    open_previews_are_filtered_in_the_query(h).await;
    previews_releases_and_versions(h).await;
    deployments_stay_in_their_tenant(h).await;
    static_deployments_say_what_is_reachable(h).await;
    purge_pages_stay_in_their_app(h).await;
    bindings_rows_and_their_end(h).await;
    bindings_stay_in_their_tenant(h).await;
    draft_branch_bindings_stay_in_their_tenant(h).await;
    app_hosts_are_known_only_for_real_apps(h).await;
    approvals_follow_their_rules(h).await;
    approvals_stay_in_their_tenant(h).await;
    image_digests_are_set_once_by_their_tenant(h).await;
    image_deployments_say_what_must_stay(h).await;
    sandbox_slots_follow_their_rules(h).await;
    sandbox_restarts_back_off(h).await;
    workspace_limits_count_only_their_tenant(h).await;
    sandbox_claims_take_their_place_with_the_claim(h).await;
    former_addresses_stay_in_their_tenant(h).await;
    former_addresses_page_by_slug(h).await;
    moved_pages_change_one_address_at_a_time(h).await;
    gateway_metrics_and_rollback_watches_stay_in_their_tenant(h).await;
    a_rollback_suggestion_is_a_mark_of_its_tenant(h).await;
    a_start_check_is_recorded_by_the_holder_of_the_claim(h).await;
    rollback_watches_are_taken_fairly(h).await;
    a_claim_that_ran_out_changes_nothing(h).await;
    a_release_holds_the_claim_under_its_own_token(h).await;
    issue_retries_take_every_tenant_in_turn(h).await;
    release_starts_are_records_of_their_tenant(h).await;
    previews_without_a_runner_end_once(h).await;
    release_runs_are_records_of_their_app(h).await;
    image_heals_begin_once_within_their_bound(h).await;
    only_live_deployments_have_jobs(h).await;
    only_live_server_apps_are_always_on(h).await;
    an_always_on_app_has_one_place_of_its_own(h).await;
    a_rollback_to_an_always_on_version_waits_its_turn(h).await;
    fast_publishes_run_at_most_two_versions_on_one_place(h).await;
    version_retention_keeps_live_and_last_ten_and_marks_reclaimed(h).await;
    the_last_versions_are_the_last_ones_that_were_live(h).await;
    a_request_of_a_server_that_is_behind_keeps_its_version(h).await;
    a_rebuilt_version_still_counts_once(h).await;
    sweep_leases_prevent_duplicate_runs_and_allow_takeover(h).await;
    purge_tombstones_stay_in_their_tenant_and_clear(h).await;
    retired_sandbox_slots_follow_their_rules(h).await;
}

/// Card LR-4: the slots of all tenants that name an instance of a deployment that no longer serves,
/// in pages. Not what is live, a preview that is ready or runs its stages, or a slot without an
/// instance.
pub(crate) async fn retired_sandbox_slots_follow_their_rules(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    let na = h.app_node(a, ua).await;
    let nb = h.app_node(b, ub).await;
    s.insert_app(&ca, app(na, &unique("ret-slot-a")))
        .await
        .unwrap()
        .unwrap();
    s.insert_app(&cb, app(nb, &unique("ret-slot-b")))
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let publish = |expected: Option<Uuid>, rollback: Option<RollbackDetails>| Release {
        kind: if rollback.is_some() {
            ReleaseKind::Rollback
        } else {
            ReleaseKind::Publish
        },
        expected_live: expected,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback,
    };
    // Live chain: r1 (superseded) -> r2 (rolled_back) -> r3 (live, serving).
    let r1 = s
        .release(
            &ca,
            deployment(na, Environment::Live, DeploymentState::Live),
            publish(None, None),
        )
        .await
        .unwrap()
        .deployment;
    let r2 = s
        .release(
            &ca,
            deployment(na, Environment::Live, DeploymentState::Live),
            publish(Some(r1.id), None),
        )
        .await
        .unwrap()
        .deployment;
    let r3 = s
        .release(
            &ca,
            deployment(na, Environment::Live, DeploymentState::Live),
            publish(
                Some(r2.id),
                Some(RollbackDetails {
                    reason: RollbackReason::ErrorRate,
                    error_rate_before: Some(0.0),
                    error_rate_after: Some(0.5),
                    claim: None,
                }),
            ),
        )
        .await
        .unwrap()
        .deployment;
    let cleared = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Superseded),
        )
        .await
        .unwrap();
    // Previews: ready (serving), running (start check), pending, expired-by-time, expired-state,
    // superseded, failed, and a retired preview in tenant B.
    let mut p_ready = deployment(na, Environment::Preview, DeploymentState::Ready);
    p_ready.expires_at = Some(now + time::Duration::hours(1));
    let p_ready = s.insert_deployment(&ca, p_ready).await.unwrap();
    let mut p_running = deployment(na, Environment::Preview, DeploymentState::Running);
    p_running.expires_at = Some(now + time::Duration::hours(1));
    let p_running = s.insert_deployment(&ca, p_running).await.unwrap();
    let mut p_pending = deployment(na, Environment::Preview, DeploymentState::Pending);
    p_pending.expires_at = Some(now + time::Duration::hours(1));
    let p_pending = s.insert_deployment(&ca, p_pending).await.unwrap();
    let mut p_past = deployment(na, Environment::Preview, DeploymentState::Ready);
    p_past.expires_at = Some(now - time::Duration::minutes(1));
    let p_past = s.insert_deployment(&ca, p_past).await.unwrap();
    let p_expired = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Expired),
        )
        .await
        .unwrap();
    let p_superseded = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Superseded),
        )
        .await
        .unwrap();
    let p_failed = s
        .insert_deployment(
            &ca,
            deployment(na, Environment::Preview, DeploymentState::Failed),
        )
        .await
        .unwrap();
    let pb_retired = s
        .insert_deployment(
            &cb,
            deployment(nb, Environment::Preview, DeploymentState::Superseded),
        )
        .await
        .unwrap();

    let mut want = Vec::new();
    for (t, dep, env, retired) in [
        (a, r1.id, Environment::Live, true),
        (a, r2.id, Environment::Live, true),
        (a, r3.id, Environment::Live, false),
        (a, p_ready.id, Environment::Preview, false),
        (a, p_running.id, Environment::Preview, false),
        (a, p_pending.id, Environment::Preview, false),
        (a, p_past.id, Environment::Preview, true),
        (a, p_expired.id, Environment::Preview, true),
        (a, p_superseded.id, Environment::Preview, true),
        (a, p_failed.id, Environment::Preview, true),
        (b, pb_retired.id, Environment::Preview, true),
    ] {
        let inst = Uuid::now_v7();
        s.put_sandbox_instance(t, dep, env, inst, None)
            .await
            .unwrap();
        if retired {
            want.push((t, dep, env, inst));
        }
    }
    // A slot whose instance was cleared.
    let cleared_inst = Uuid::now_v7();
    s.put_sandbox_instance(a, cleared.id, Environment::Preview, cleared_inst, None)
        .await
        .unwrap();
    assert!(
        s.clear_sandbox_instance(a, cleared.id, Environment::Preview, cleared_inst)
            .await
            .unwrap()
    );
    // A start of a retired deployment: once its lease ran out.
    let mut claimed = Vec::new();
    for lease in [0, 600] {
        let d = deployment(na, Environment::Preview, DeploymentState::Superseded);
        let row = s.insert_deployment(&ca, d).await.unwrap();
        let claim = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: std::time::Duration::from_secs(lease),
            replaces: None,
            abandoned: None,
        };
        let env = Environment::Preview;
        let lost = s.claim_sandbox_slot(a, row.id, env, claim).await.unwrap();
        assert!(lost.is_none());
        claimed.push((a, row.id, env, claim.pending));
    }
    let abandoned = claimed[0];
    want.push(abandoned);
    want.sort_by_key(|(t, d, _, _)| (*t, *d));

    let read = async || {
        let (mut got, mut after) = (Vec::new(), None);
        loop {
            let page = s.retired_sandbox_slots(after, now, 2).await.unwrap();
            assert!(page.len() <= 2);
            let Some(last) = page.last() else {
                break got;
            };
            after = Some(last.key());
            // Other tests may share the store.
            got.extend(
                page.iter()
                    .filter(|r| r.tenant_id == a || r.tenant_id == b)
                    .map(|r| {
                        assert_eq!(r.app_node_id, if r.tenant_id == a { na } else { nb });
                        assert_eq!(r.pending, r.deployment_id == abandoned.1);
                        (r.tenant_id, r.deployment_id, r.environment, r.instance_id)
                    }),
            );
        }
    };
    assert_eq!(read().await, want);
    let (t, dep, env, inst) = want.remove(0);
    assert!(s.clear_sandbox_instance(t, dep, env, inst).await.unwrap());
    assert_eq!(read().await, want);
}

/// Card IMAGE-LIFE (decision 0011-2, backlogs T-304, W2S-4, T-303, T-311): both
/// `static_deployments` and `image_deployments` keep the live version and the last
/// [`KEPT_RELEASES`] previous versions, mark older ones as `old_release`, filter by app when
/// requested, keep `mark_versions_reclaimed` / `mark_images_delete_failed` tenant-scoped and
/// refuse to mark the live deployment or heal a reclaimed release.
pub(crate) async fn version_retention_keeps_live_and_last_ten_and_marks_reclaimed(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let ca = ctx(a, ua);
    let cb = ctx(b, ub);
    let server_app = h.app_node(a, ua).await;
    let static_app = h.app_node(a, ua).await;
    let other_app = h.app_node(b, ub).await;
    s.insert_app(&ca, app(server_app, &unique("ret-srv")))
        .await
        .unwrap()
        .unwrap();
    s.insert_app(&ca, app(static_app, &unique("ret-st")))
        .await
        .unwrap()
        .unwrap();
    s.insert_app(&cb, app(other_app, &unique("ret-b")))
        .await
        .unwrap()
        .unwrap();
    let total_releases = KEPT_RELEASES + 4;
    let mut server_ids = Vec::with_capacity(total_releases);
    let mut static_ids = Vec::with_capacity(total_releases);
    for i in 0..total_releases {
        let digest = format!("sha256:{:064x}", i + 1);
        let mut srv = deployment(server_app, Environment::Live, DeploymentState::Live);
        srv.manifest = Some(serde_json::json!({ "runtime": "node22" }));
        srv.image_digest = Some(digest);
        let r = s.insert_deployment(&ca, srv).await.unwrap();
        server_ids.push(r.id);

        let mut st = deployment(static_app, Environment::Live, DeploymentState::Live);
        st.manifest = Some(serde_json::json!({ "runtime": "static" }));
        st.archive.content_hash = [i as u8; 32];
        let r = s.insert_deployment(&ca, st).await.unwrap();
        static_ids.push(r.id);
        // Ensure distinct ordering timestamps/UUIDv7s across releases.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let clock = ImageClock {
        grace: std::time::Duration::from_secs(3600),
        drain: std::time::Duration::from_secs(3600),
    };
    // App filter on image_deployments (T-303): returns only the requested app's rows.
    let img_rows = s
        .image_deployments(a, Some(server_app), clock)
        .await
        .unwrap();
    assert_eq!(img_rows.len(), total_releases);
    assert!(img_rows.iter().all(|r| r.app_node_id == server_app));
    assert!(
        s.image_deployments(a, Some(static_app), clock)
            .await
            .unwrap()
            .is_empty()
    );
    let img_by_id: std::collections::HashMap<Uuid, ImageDeployment> =
        img_rows.into_iter().map(|r| (r.id, r)).collect();
    // Oldest 3 (indices 0..3) are outside live + last 10; indices 3..total_releases stay kept.
    let old_count = total_releases - KEPT_RELEASES - 1;
    for (idx, id) in server_ids.iter().enumerate() {
        let r = &img_by_id[id];
        if idx < old_count {
            assert!(!r.keep && r.old_release && !r.reclaimed, "idx {idx}: {r:?}");
        } else {
            assert!(r.keep && !r.old_release && !r.reclaimed, "idx {idx}: {r:?}");
        }
    }
    // static_deployments keeps live + last 10 of static_app, marks older static releases as
    // old_release, and NEVER marks node22 releases as old_release.
    let st_by_id: std::collections::HashMap<Uuid, StaticDeployment> = s
        .static_deployments(a)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    for (idx, id) in static_ids.iter().enumerate() {
        let r = &st_by_id[id];
        if idx < old_count {
            assert!(
                !r.reachable && r.old_release && !r.reclaimed,
                "idx {idx}: {r:?}"
            );
        } else {
            assert!(
                r.reachable && !r.old_release && !r.reclaimed,
                "idx {idx}: {r:?}"
            );
        }
    }
    for id in &server_ids {
        assert!(
            st_by_id[id].reachable && !st_by_id[id].old_release,
            "the static collection leaves the releases of a server runtime alone"
        );
    }
    let oldest_server = server_ids[0];
    let live_server = *server_ids.last().unwrap();
    // Another tenant cannot mark tenant a's versions reclaimed or delete_failed.
    assert_eq!(
        s.mark_versions_reclaimed(b, &[oldest_server])
            .await
            .unwrap(),
        Vec::<Uuid>::new()
    );
    s.mark_images_delete_failed(b, &[oldest_server])
        .await
        .unwrap();
    // Tenant a cannot mark its currently live deployment reclaimed.
    assert_eq!(
        s.mark_versions_reclaimed(a, &[live_server]).await.unwrap(),
        Vec::<Uuid>::new()
    );
    assert!(
        s.get_deployment(a, server_app, live_server)
            .await
            .unwrap()
            .unwrap()
            .artifacts_reclaimed_at
            .is_none()
    );
    // Marking the oldest release reclaimed sets artifacts_reclaimed_at, is idempotent, and
    // prevents begin_image_heal from starting a rebuild.
    assert_eq!(
        s.mark_versions_reclaimed(a, &[oldest_server])
            .await
            .unwrap(),
        vec![oldest_server]
    );
    assert_eq!(
        s.mark_versions_reclaimed(a, &[oldest_server])
            .await
            .unwrap(),
        Vec::<Uuid>::new()
    );
    let row = s
        .get_deployment(a, server_app, oldest_server)
        .await
        .unwrap()
        .unwrap();
    assert!(row.artifacts_reclaimed_at.is_some());
    assert_eq!(
        s.begin_image_heal(
            a,
            server_app,
            oldest_server,
            HealTrigger::Release,
            row.image_digest.as_deref().unwrap(),
            crate::apps::image_heal::heal_bound(),
            1,
        )
        .await
        .unwrap(),
        HealBegin::Changed
    );
    // mark_images_delete_failed records failure only for tenant a (backlog T-311).
    s.mark_images_delete_failed(a, &[oldest_server])
        .await
        .unwrap();
    let after: std::collections::HashMap<Uuid, ImageDeployment> = s
        .image_deployments(a, Some(server_app), clock)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    assert!(after[&oldest_server].reclaimed);
    assert!(after[&oldest_server].delete_failed);
    assert!(!after[&server_ids[1]].delete_failed);
}

/// Card IMAGE-LIFE: which versions are the last 10 ([`KEPT_RELEASES`]), when people go back and
/// publish again, when releases have the same content, when a request waits for a person, and while
/// a run still uses a version. Both sweeps answer the same.
pub(crate) async fn the_last_versions_are_the_last_ones_that_were_live(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let c = ctx(t, u);
    let (server, still) = (h.app_node(t, u).await, h.app_node(t, u).await);
    for (n, slug) in [(server, "last-server"), (still, "last-static")] {
        s.insert_app(&c, app(n, &unique(slug)))
            .await
            .unwrap()
            .unwrap();
    }
    let publish = |content: u8| async move {
        let mut d = deployment(server, Environment::Live, DeploymentState::Live);
        d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
        d.image_digest = Some(format!("sha256:{content:064x}"));
        let image = s.insert_deployment(&ctx(t, u), d).await.unwrap().id;
        let mut d = deployment(still, Environment::Live, DeploymentState::Live);
        d.archive.content_hash = [content; 32];
        let site = s.insert_deployment(&ctx(t, u), d).await.unwrap().id;
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        (image, site)
    };
    let hour = std::time::Duration::from_secs(3600);
    let clock = ImageClock {
        grace: hour,
        drain: hour,
    };
    // The places in `all` of the old releases.
    let old = |all: Vec<(Uuid, Uuid)>| async move {
        let images: Vec<Uuid> = s
            .image_deployments(t, Some(server), clock)
            .await
            .unwrap()
            .into_iter()
            .inspect(|d| assert_eq!(d.keep, !d.old_release))
            .filter(|d| d.old_release)
            .map(|d| d.id)
            .collect();
        let sites: Vec<Uuid> = s
            .static_deployments(t)
            .await
            .unwrap()
            .into_iter()
            .filter(|d| d.app_node_id == still)
            .inspect(|d| assert_eq!(d.reachable, !d.old_release))
            .filter(|d| d.old_release)
            .map(|d| d.id)
            .collect();
        let at = |ids: &[Uuid], f: fn(&(Uuid, Uuid)) -> Uuid| -> Vec<usize> {
            (0..all.len())
                .filter(|i| ids.contains(&f(&all[*i])))
                .collect()
        };
        (at(&images, |r| r.0), at(&sites, |r| r.1))
    };
    let mut all = Vec::new();
    for content in 1..=12 {
        all.push(publish(content).await);
    }
    // 12 is live, 2 to 11 are the last 10.
    assert_eq!(old(all.clone()).await, (vec![0], vec![0]));
    // The person goes back to 2, which was live long ago, and publishes 13: 2 went live after 12,
    // so it stays with its first release, and 3 is now the oldest.
    all.push(publish(2).await);
    assert_eq!(old(all.clone()).await, (vec![0], vec![0]));
    all.push(publish(13).await);
    assert_eq!(old(all.clone()).await, (vec![0, 2], vec![0, 2]));
    // Going back and forth between two versions pushes nothing out.
    for content in [12, 13, 12, 13, 12, 13, 12, 13, 12, 13, 12, 13] {
        all.push(publish(content).await);
    }
    assert_eq!(old(all.clone()).await, (vec![0, 2], vec![0, 2]));
    // An open request of an agent to go back keeps its version; one that ran out does not.
    let at = crate::now();
    for (node, d) in [(server, all[0].0), (still, all[0].1)] {
        s.request_app_approval(&c, new_approval(node, d), 10, at)
            .await
            .unwrap();
    }
    let mut ran_out = Vec::new();
    for (node, d) in [(server, all[2].0), (still, all[2].1)] {
        let mut a = new_approval(node, d);
        a.expires_at = at + time::Duration::milliseconds(1);
        ran_out.push(a.id);
        s.request_app_approval(&c, a, 10, at).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(old(all.clone()).await, (vec![2], vec![2]));
    // A run that still uses the version (a scheduled job, or a visitor) keeps its image, also when
    // the platform gave the version up already.
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: hour,
        replaces: None,
        abandoned: None,
    };
    s.claim_sandbox_slot(t, all[2].0, Environment::Live, claim)
        .await
        .unwrap();
    assert_eq!(old(all.clone()).await.0, Vec::<usize>::new());
    let marked = s.mark_versions_reclaimed(t, &[all[2].0]).await.unwrap();
    assert_eq!(marked, vec![all[2].0]);
    assert_eq!(old(all.clone()).await.0, Vec::<usize>::new());
    // An open request keeps every release of the content it names, and the mark itself looks again:
    // a request may come after the sweep read the rows.
    let twin = publish(1).await;
    for content in [12, 13] {
        publish(content).await;
    }
    for id in [all[0].0, twin.0, all[0].1, twin.1] {
        let marked = s.mark_versions_reclaimed(t, &[id]).await.unwrap();
        assert_eq!(marked, Vec::<Uuid>::new());
    }
    // Nobody can ask for a version that was given up, also not again with a request that a server
    // whose clock is behind takes for open. A yes there does not open it again; a no is fine.
    let again = s.request_app_approval(&c, new_approval(server, all[2].0), 10, at);
    let e = again.await.unwrap_err().to_api();
    assert_eq!(e.details.unwrap()["reason"], "version_reclaimed");
    let late = |yes| s.decide_approval(&c, server, ran_out[0], decision(yes), at);
    let e = late(true).await.unwrap_err().to_api();
    assert_eq!(e.details.unwrap()["reason"], "version_reclaimed");
    assert_eq!(late(false).await.unwrap().value.status, "denied");
    let gone = s.request_app_approval(&c, new_approval(server, all[2].0), 10, crate::now());
    let e = gone.await.unwrap_err().to_api();
    assert_eq!(e.details.unwrap()["reason"], "version_reclaimed");
    // A version that was given up stays so, also when its content is live again.
    s.mark_versions_reclaimed(t, &[all[2].1]).await.unwrap();
    all.push(publish(3).await);
    assert_eq!(old(all.clone()).await.1, vec![2, 3, 4]);
}

/// Card IMAGE-LIFE (decision 0011-2): the end of a request is written with the clock of a server. A
/// request that a server whose clock is behind wrote or approved keeps its version for its whole time,
/// for the sweep and for the mark.
pub(crate) async fn a_request_of_a_server_that_is_behind_keeps_its_version(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let c = ctx(t, u);
    let n = h.app_node(t, u).await;
    s.insert_app(&c, app(n, &unique("behind")))
        .await
        .unwrap()
        .unwrap();
    let mut releases = Vec::new();
    for content in 1..=KEPT_RELEASES as u8 + 3 {
        let mut d = deployment(n, Environment::Live, DeploymentState::Live);
        d.archive.content_hash = [content; 32];
        releases.push(s.insert_deployment(&c, d).await.unwrap().id);
    }
    // Both are old. By the clock of the sweep, the 15 minutes of the yes to the first one and the 24
    // hours of the request for the second one are over when they begin.
    let behind = [(releases[0], 3, true), (releases[1], 48, false)];
    for (d, hours, yes) in behind {
        let there = crate::now() - time::Duration::hours(hours);
        let mut a = new_approval(n, d);
        a.expires_at = there + time::Duration::hours(24);
        let id = a.id;
        let mut end = a.expires_at;
        s.request_app_approval(&c, a, 10, there).await.unwrap();
        if yes {
            let w = s.decide_approval(&c, n, id, decision(true), there).await;
            end = w.unwrap().value.expires_at;
        }
        assert!(end < crate::now());
    }
    let old: Vec<Uuid> = s
        .static_deployments(t)
        .await
        .unwrap()
        .into_iter()
        .filter(|d| d.old_release)
        .map(|d| d.id)
        .collect();
    assert_eq!(old, Vec::<Uuid>::new());
    let marked = s.mark_versions_reclaimed(t, &releases[..2]).await.unwrap();
    assert_eq!(marked, Vec::<Uuid>::new());
}

/// Card IMAGE-LIFE (review, 1): a rebuild gives a version a new image. Every release of that version
/// moves to it, and one that commits at that moment with the lost image is still the same version, also
/// after a rebuild of its own. So the version counts once and none of the last 10 falls out. A release
/// of another app that names the same digest stays as it is.
pub(crate) async fn a_rebuilt_version_still_counts_once(h: &dyn Harness) {
    let s = h.store();
    let (t, u) = h.tenant().await;
    let c = ctx(t, u);
    let (n, other) = (h.app_node(t, u).await, h.app_node(t, u).await);
    for (n, slug) in [(n, "once"), (other, "once-other")] {
        s.insert_app(&c, app(n, &unique(slug)))
            .await
            .unwrap()
            .unwrap();
    }
    let digest = |i: usize| format!("sha256:{i:064x}");
    let publish = |n: NodeId, content: usize| async move {
        let mut d = deployment(n, Environment::Live, DeploymentState::Live);
        d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
        d.image_digest = Some(digest(content));
        s.insert_deployment(&ctx(t, u), d).await.unwrap().id
    };
    let newest = KEPT_RELEASES + 1;
    let mut releases = Vec::new();
    // The live version and the last 10; then the person goes back and forth between the newest two.
    for content in (1..=newest).chain([newest - 1, newest, newest - 1, newest]) {
        releases.push((publish(n, content).await, content));
    }
    let elsewhere = publish(other, newest).await;
    let hour = std::time::Duration::from_secs(3600);
    let clock = ImageClock {
        grace: hour,
        drain: hour,
    };
    let old = || async move {
        let rows = s.image_deployments(t, Some(n), clock).await.unwrap();
        rows.into_iter().filter(|r| r.old_release).count()
    };
    assert_eq!(old().await, 0);
    // The images of the newest two are lost; one release of each is rebuilt.
    let rebuild = |release: Uuid, lost: usize, new: usize| async move {
        let log = crate::audit::memory::MemoryAuditLog::default();
        let bound = crate::apps::image_heal::heal_bound();
        let HealBegin::Started(heal) = s
            .begin_image_heal(t, n, release, HealTrigger::Sweep, &digest(lost), bound, 5)
            .await
            .unwrap()
        else {
            panic!("a rebuild begins");
        };
        let moved = s.replace_image_digest(&heal, &digest(new), &log).await;
        assert!(moved.unwrap());
    };
    for (at, content, new) in [(newest - 1, newest, 901), (newest - 2, newest - 1, 902)] {
        rebuild(releases[at].0, content, new).await;
        assert_eq!(old().await, 0, "version {content} still counts once");
        for (id, _) in releases.iter().filter(|(_, c)| *c == content) {
            let d = s.get_deployment(t, n, *id).await.unwrap().unwrap();
            assert_eq!(d.image_digest, Some(digest(new)));
        }
    }
    let d = s.get_deployment(t, other, elsewhere).await.unwrap();
    assert_eq!(d.unwrap().image_digest, Some(digest(newest)));
    // A release that found the lost image still there commits now, and is rebuilt on its own.
    let late = publish(n, newest).await;
    assert_eq!(old().await, 0, "a late release is the same version");
    rebuild(late, newest, 903).await;
    let d = s.get_deployment(t, n, late).await.unwrap().unwrap();
    assert_eq!(d.image_digest, Some(digest(903)));
    assert_eq!(old().await, 0, "two rebuilds of one image are one version");
    let mut version: Vec<Uuid> = releases
        .iter()
        .filter(|(_, c)| *c == newest)
        .map(|(id, _)| *id)
        .chain([late])
        .collect();
    version.sort();
    let mark = |id: Uuid| async move {
        let mut marked = s.mark_versions_reclaimed(t, &[id]).await.unwrap();
        marked.sort();
        marked
    };
    // The version is live, by the late release: no release of it is given up.
    assert_eq!(mark(version[0]).await, Vec::<Uuid>::new());
    // Another version is another content.
    publish(n, 904).await;
    assert_eq!(old().await, 1);
    // A request for one release keeps all of its version.
    let asked = new_approval(n, late);
    let request = asked.id;
    s.request_app_approval(&c, asked, 10, crate::now())
        .await
        .unwrap();
    assert_eq!(mark(version[0]).await, Vec::<Uuid>::new());
    s.decide_approval(&c, n, request, decision(false), crate::now())
        .await
        .unwrap();
    // All releases of a version are given up together, whatever image each names: a request for
    // another one is refused as well.
    assert_eq!(mark(version[0]).await, version);
    let gone = s.request_app_approval(&c, new_approval(n, late), 10, crate::now());
    let e = gone.await.unwrap_err().to_api();
    assert_eq!(e.details.unwrap()["reason"], "version_reclaimed");
}

/// Card IMAGE-LIFE (backlog T-303): platform-wide sweep leases ensure two replicas never
/// run the same periodic sweep twice, keep `ImageGc` and `StaticGc` independent, enforce
/// cooldown after completion, and allow takeover once a lease expires.
pub(crate) async fn sweep_leases_prevent_duplicate_runs_and_allow_takeover(h: &dyn Harness) {
    let s = h.store();
    let h1 = Uuid::now_v7();
    let h2 = Uuid::now_v7();
    let lease = std::time::Duration::from_secs(60);
    assert!(
        s.claim_sweep_lease(SweepKind::ImageGc, h1, lease)
            .await
            .unwrap()
    );
    // Second replica cannot claim while held; wrong holder cannot renew.
    assert!(
        !s.claim_sweep_lease(SweepKind::ImageGc, h2, lease)
            .await
            .unwrap()
    );
    assert!(
        !s.renew_sweep_lease(SweepKind::ImageGc, h2, lease)
            .await
            .unwrap()
    );
    assert!(
        s.renew_sweep_lease(SweepKind::ImageGc, h1, lease)
            .await
            .unwrap()
    );
    // StaticGc uses its own independent row.
    assert!(
        s.claim_sweep_lease(SweepKind::StaticGc, h2, lease)
            .await
            .unwrap()
    );
    s.finish_sweep_lease(SweepKind::StaticGc, h2, std::time::Duration::ZERO)
        .await
        .unwrap();
    // Finishing with a cooldown blocks immediate re-claim by another replica.
    s.finish_sweep_lease(SweepKind::ImageGc, h1, std::time::Duration::from_secs(60))
        .await
        .unwrap();
    assert!(
        !s.claim_sweep_lease(SweepKind::ImageGc, h2, lease)
            .await
            .unwrap()
    );
    // Reset to zero cooldown so a short lease can be tested for expiry takeover.
    s.finish_sweep_lease(SweepKind::ImageGc, h1, std::time::Duration::ZERO)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    assert!(
        s.claim_sweep_lease(SweepKind::ImageGc, h1, std::time::Duration::from_millis(20))
            .await
            .unwrap()
    );
    tokio::time::sleep(std::time::Duration::from_millis(35)).await;
    // Expired lease: holder 1 cannot renew, holder 2 takes over.
    assert!(
        !s.renew_sweep_lease(SweepKind::ImageGc, h1, lease)
            .await
            .unwrap()
    );
    assert!(
        s.claim_sweep_lease(SweepKind::ImageGc, h2, lease)
            .await
            .unwrap()
    );
    s.finish_sweep_lease(SweepKind::ImageGc, h2, std::time::Duration::ZERO)
        .await
        .unwrap();
}

/// Card IMAGE-LIFE (backlog T-301): `remove_app` writes a durable purge tombstone scoped to
/// its tenant, another tenant cannot read or clear it, and `clear_purge_tombstone` removes it.
pub(crate) async fn purge_tombstones_stay_in_their_tenant_and_clear(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _ub) = h.tenant().await;
    let ca = ctx(a, ua);
    let n = h.app_node(a, ua).await;
    s.insert_app(&ca, app(n, &unique("tomb")))
        .await
        .unwrap()
        .unwrap();
    let mut server = deployment(n, Environment::Preview, DeploymentState::Running);
    server.manifest = Some(serde_json::json!({ "runtime": "node22" }));
    s.insert_deployment(&ca, server).await.unwrap();
    // An app that never had an image leaves none.
    let still = h.app_node(a, ua).await;
    s.insert_app(&ca, app(still, &unique("tomb-static")))
        .await
        .unwrap()
        .unwrap();
    s.insert_deployment(
        &ca,
        deployment(still, Environment::Live, DeploymentState::Live),
    )
    .await
    .unwrap();
    s.remove_app(a, still).await.unwrap();
    assert!(s.purge_tombstone(a, still).await.unwrap().is_none());
    assert!(s.purge_tombstone(a, n).await.unwrap().is_none());
    s.remove_app(a, n).await.unwrap();
    let purged_at = s
        .purge_tombstone(a, n)
        .await
        .unwrap()
        .expect("remove_app writes a purge tombstone");
    // Another tenant sees nothing and cannot clear tenant a's tombstone.
    assert!(s.purge_tombstone(b, n).await.unwrap().is_none());
    assert_eq!(s.purged_apps(a).await.unwrap(), vec![n]);
    assert!(s.purged_apps(b).await.unwrap().is_empty());
    s.clear_purge_tombstone(b, n).await.unwrap();
    assert_eq!(s.purge_tombstone(a, n).await.unwrap(), Some(purged_at));
    // The clean-up sees only old ones.
    let old = |age| async move { s.old_purge_tombstones(age, 10_000).await.unwrap() };
    let hour = std::time::Duration::from_secs(3600);
    assert!(!old(hour).await.contains(&(a, n)));
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert!(old(std::time::Duration::ZERO).await.contains(&(a, n)));
    // Clearing in tenant a removes it; removing an already-gone app does not re-insert it.
    s.clear_purge_tombstone(a, n).await.unwrap();
    assert!(s.purge_tombstone(a, n).await.unwrap().is_none());
    s.remove_app(a, n).await.unwrap();
    assert!(s.purge_tombstone(a, n).await.unwrap().is_none());
}

/// Card PUBLISH-2 (RELIABILITY-3): a running preview is stale with a lease that ran out or past its
/// end, and without a lease only when the caller asks for those; only such a preview is interrupted,
/// once, in its own tenant.
pub(crate) async fn previews_without_a_runner_end_once(h: &dyn Harness) {
    use std::time::Duration as D;
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let (ca, cb) = (ctx(a, ua), ctx(b, ub));
    s.insert_app(&ca, app(n, &unique("interrupted")))
        .await
        .unwrap()
        .unwrap();
    let hour = D::from_secs(3600);
    let stages = serde_json::json!([{ "name": "image", "state": "failed" }]);
    let stale = |unleased: Option<D>, id: Uuid| async move {
        s.stale_previews(unleased, 10_000)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
    };
    let running = || deployment(n, Environment::Preview, DeploymentState::Running);
    // A new preview has a lease from its row on, whatever its age counts for.
    let p = s.insert_deployment(&ca, running()).await.unwrap().id;
    tokio::time::sleep(D::from_millis(5)).await;
    assert_eq!(stale(Some(D::ZERO), p).await, None);
    assert!(
        !s.interrupt_preview(&ca, p, &stages, "image", Some(D::ZERO))
            .await
            .unwrap(),
        "its runner has the lease"
    );
    // Another tenant cannot give one. It ran out.
    assert!(!s.renew_preview_run(b, p, hour).await.unwrap());
    assert!(s.renew_preview_run(a, p, D::ZERO).await.unwrap());
    tokio::time::sleep(D::from_millis(5)).await;
    assert_eq!(stale(None, p).await.unwrap().app_node_id, n);
    assert!(
        !s.interrupt_preview(&cb, p, &stages, "image", None)
            .await
            .unwrap()
    );
    assert!(
        s.interrupt_preview(&ca, p, &stages, "image", None)
            .await
            .unwrap()
    );
    let row = s.get_deployment(a, n, p).await.unwrap().unwrap();
    assert_eq!(
        (row.state, row.stages),
        (DeploymentState::Failed, stages.clone())
    );
    assert!(
        !s.interrupt_preview(&ca, p, &stages, "image", None)
            .await
            .unwrap(),
        "once"
    );
    assert!(!s.renew_preview_run(a, p, hour).await.unwrap());
    // A late failure of the runner changes nothing.
    assert!(
        s.fail_deployment(&ca, p, &serde_json::json!([]), None, "image", "late")
            .await
            .is_err()
    );
    // Past its end, also with a lease (stages that never stop).
    let mut old = running();
    old.expires_at = Some(crate::now() - time::Duration::minutes(1));
    let old = s.insert_deployment(&ca, old).await.unwrap().id;
    assert!(stale(None, old).await.is_some());
    // A preview of the release before has no lease: counted, and ended only when that is asked
    // for, also past its end.
    let before = s.count_unleased_previews(D::ZERO).await.unwrap();
    h.drop_preview_lease(a, old).await;
    tokio::time::sleep(D::from_millis(5)).await;
    assert_eq!(
        s.count_unleased_previews(D::ZERO).await.unwrap(),
        before + 1
    );
    assert_eq!(stale(None, old).await, None);
    assert!(
        !s.interrupt_preview(&ca, old, &stages, "image", None)
            .await
            .unwrap()
    );
    assert_eq!(stale(Some(hour), old).await, None);
    assert!(stale(Some(D::ZERO), old).await.is_some());
    assert!(
        s.interrupt_preview(&ca, old, &stages, "image", Some(D::ZERO))
            .await
            .unwrap()
    );
    // A ready preview has no runner and needs none.
    let ready = deployment(n, Environment::Preview, DeploymentState::Ready);
    let ready = s.insert_deployment(&ca, ready).await.unwrap().id;
    assert!(!s.renew_preview_run(a, ready, hour).await.unwrap());
    assert_eq!(stale(Some(D::ZERO), ready).await, None);
}

/// Card PUBLISH-2 (RELIABILITY-1): the record of a release that changes the live side: who
/// published, ended alone or with every record of its app, and only in its tenant.
pub(crate) async fn release_runs_are_records_of_their_app(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, _) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let ca = ctx(a, ua);
    s.insert_app(&ca, app(n, &unique("release-run")))
        .await
        .unwrap()
        .unwrap();
    let mine = || async {
        let mut ids: Vec<Uuid> = s
            .release_runs(10_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.tenant_id == a)
            .map(|r| r.deployment_id)
            .collect();
        ids.sort();
        ids
    };
    let (d1, d2, d3) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let run = |d: Uuid| NewReleaseRun {
        trash_seq: 0,
        app_node_id: n,
        deployment_id: d,
        regrant_live: (d != d2).then_some(d3),
        migrations: vec![RunMigration {
            database_id: n,
            name: "0001_plants".into(),
        }],
        targets: RunTargets {
            release: [("docs".to_string(), n)].into(),
            live: Default::default(),
        },
    };
    for d in [d1, d2, d3] {
        s.begin_release_run(&ca, run(d)).await.unwrap();
    }
    assert_eq!(mine().await, [d1, d2, d3]);
    let r = s.release_run(a, d1).await.unwrap().unwrap();
    assert_eq!((r.app_node_id, r.actor), (n, Actor::user(ua)));
    assert_eq!(
        (r.regrant_live, r.migrations.clone()),
        (Some(d3), run(d1).migrations)
    );
    assert_eq!(r.targets, run(d1).targets);
    // A newer release took the older records, and is the owner of its own.
    assert_ne!(r.fence(), RunFence::of_release(d1));
    let newest = s.release_run(a, d3).await.unwrap().unwrap();
    assert_eq!(newest.fence(), RunFence::of_release(d3));
    let nowhere = NewReleaseRun {
        app_node_id: NodeId::new(),
        ..run(Uuid::now_v7())
    };
    let e = s.request_release_repair(&ca, nowhere).await.unwrap_err();
    assert_eq!(e.http_status(), 404);
    // The trash takes the records from before it (their `trash_seq` is 0), and only of its app.
    s.disown_release_runs(b, n, 5).await.unwrap();
    s.disown_release_runs(a, NodeId::new(), 5).await.unwrap();
    s.disown_release_runs(a, n, 0).await.unwrap();
    assert_eq!(s.release_run(a, d1).await.unwrap(), Some(r.clone()));
    s.disown_release_runs(a, n, 1).await.unwrap();
    let by_trash = s.release_run(a, d1).await.unwrap().unwrap();
    assert_ne!(by_trash.owner, r.owner);
    let r = by_trash;
    let newest = s.release_run(a, d3).await.unwrap().unwrap();
    assert_ne!(newest.fence(), RunFence::of_release(d3));
    // A repair is asked for: a record that is there stays, but nobody who works on it ends it.
    let bare = NewReleaseRun {
        regrant_live: None,
        migrations: Vec::new(),
        targets: Default::default(),
        ..run(d1)
    };
    s.request_release_repair(&ca, bare).await.unwrap();
    assert!(!s.end_release_run(a, n, Some(r.fence())).await.unwrap());
    let again = s.release_run(a, d1).await.unwrap().unwrap();
    assert_ne!(again.owner, r.owner);
    let owner = r.owner;
    assert_eq!(ReleaseRun { owner, ..again }, r);
    let d4 = Uuid::now_v7();
    s.request_release_repair(&ca, run(d4)).await.unwrap();
    let asked = s.release_run(a, d4).await.unwrap().unwrap();
    assert_ne!(asked.fence(), RunFence::of_release(d4));
    assert_eq!(s.release_run(a, d3).await.unwrap(), Some(newest));
    assert!(s.end_release_run(a, n, Some(asked.fence())).await.unwrap());
    assert!(!s.end_release_run(a, n, Some(asked.fence())).await.unwrap());
    let second = s.release_run(a, d2).await.unwrap().unwrap().fence();
    assert_eq!(
        s.release_run(a, d2).await.unwrap().unwrap().regrant_live,
        None
    );
    assert_eq!(s.release_run(b, d1).await.unwrap(), None);
    s.end_release_run(b, n, None).await.unwrap();
    assert_eq!(mine().await.len(), 3, "another tenant ends nothing");
    assert!(s.end_release_run(a, n, Some(second)).await.unwrap());
    assert_eq!(mine().await, [d1, d3]);
    // A sweep takes a record over: the release that made it ends nothing and writes nothing.
    assert_eq!(s.take_release_run(b, d1).await.unwrap(), None);
    assert_eq!(s.take_release_run(a, d2).await.unwrap(), None);
    let taken = s.take_release_run(a, d1).await.unwrap().unwrap();
    assert_ne!(taken.owner, d1);
    assert_eq!(s.release_run(a, d1).await.unwrap(), Some(taken.clone()));
    let order: Vec<Uuid> = s
        .release_runs(10_000)
        .await
        .unwrap()
        .iter()
        .filter(|r| r.tenant_id == a)
        .map(|r| r.deployment_id)
        .collect();
    assert_eq!(order, [d3, d1], "the one taken last comes last");
    s.end_release_run(a, n, Some(RunFence::of_release(d1)))
        .await
        .unwrap();
    assert_eq!(mine().await, [d1, d3]);
    let authz = crate::authz::memory::MemoryAuthz::default();
    let p = s
        .insert_deployment(
            &ca,
            deployment(n, Environment::Preview, DeploymentState::Ready),
        )
        .await
        .unwrap();
    let kept = s
        .grant_bindings(&ca, &authz, vec![new_binding(n, p.id, "docs", n)])
        .await
        .unwrap();
    let live = deployment(n, Environment::Live, DeploymentState::Live);
    let publish = Release {
        kind: ReleaseKind::Publish,
        expected_live: None,
        restored_from: None,
        rollback_of: None,
        approval_id: None,
        migrations_applied: 0,
        rollback: None,
    };
    assert!(
        s.hold_release_run(a, taken.fence())
            .await
            .unwrap()
            .is_some()
    );
    let of_nothing = RunFence::of_release(d2);
    let elsewhere = RunFence {
        deployment: d3,
        ..taken.fence()
    };
    assert!(
        s.hold_release_run(b, taken.fence())
            .await
            .unwrap()
            .is_none()
    );
    for lost in [RunFence::of_release(d1), of_nothing, elsewhere] {
        assert!(s.hold_release_run(a, lost).await.unwrap().is_none());
        let row = vec![new_binding(n, p.id, "again", n)];
        let e = s.grant_bindings_of_run(&ca, &authz, row, Some(lost)).await;
        assert_eq!(e.unwrap_err().http_status(), 409);
        let e = s
            .revoke_bindings_of_run(
                &ca,
                &authz,
                &[kept[0].id],
                RevokeReason::Dropped,
                Some(lost),
            )
            .await;
        assert_eq!(e.unwrap_err().http_status(), 409);
        let e = s
            .release_of_run(&ca, live.clone(), publish.clone(), Some(lost))
            .await;
        assert_eq!(e.unwrap_err().http_status(), 409);
    }
    let rows = s
        .list_bindings(
            a,
            &BindingQuery {
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rows, kept);
    assert_eq!(
        s.get_app(a, n).await.unwrap().unwrap().live_deployment_id,
        None
    );
    let mine_now = Some(taken.fence());
    let row = vec![new_binding(n, p.id, "again", n)];
    let again = s.grant_bindings_of_run(&ca, &authz, row, mine_now).await;
    let ended = s
        .revoke_bindings_of_run(
            &ca,
            &authz,
            &[again.unwrap()[0].id],
            RevokeReason::Dropped,
            mine_now,
        )
        .await
        .unwrap();
    assert_eq!(ended.len(), 1);
    s.release_of_run(&ca, live, publish, mine_now)
        .await
        .unwrap();
    s.delete_app_bindings(a, &authz, n, 10).await.unwrap();
    s.end_release_run(a, n, None).await.unwrap();
    assert!(mine().await.is_empty());
    // A purge takes them along.
    s.begin_release_run(&ca, run(d1)).await.unwrap();
    s.remove_app(a, n).await.unwrap();
    assert!(mine().await.is_empty());
}

/// Card RT-SEC (backlog T-307): the start before a release is a record of its tenant and app
/// until it ends or expires; another tenant, another app and another deployment never see it.
pub(crate) async fn release_starts_are_records_of_their_tenant(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let n = h.app_node(a, ua).await;
    let m = h.app_node(b, ub).await;
    s.insert_app(&ctx(a, ua), app(n, &unique("release-start")))
        .await
        .unwrap()
        .unwrap();
    s.insert_app(&ctx(b, ub), app(m, &unique("release-start")))
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let dep = Uuid::now_v7();
    assert!(!s.release_start_open(a, n, dep, now).await.unwrap());
    s.open_release_start(a, n, dep, now + time::Duration::minutes(10))
        .await
        .unwrap();
    assert!(s.release_start_open(a, n, dep, now).await.unwrap());
    // Not past its expiry, not for another app, deployment or tenant.
    assert!(
        !s.release_start_open(a, n, dep, now + time::Duration::minutes(10))
            .await
            .unwrap()
    );
    assert!(!s.release_start_open(a, m, dep, now).await.unwrap());
    assert!(
        !s.release_start_open(a, n, Uuid::now_v7(), now)
            .await
            .unwrap()
    );
    assert!(!s.release_start_open(b, n, dep, now).await.unwrap());
    assert!(!s.release_start_open(b, m, dep, now).await.unwrap());
    // Only for an app of the tenant.
    assert!(matches!(
        s.open_release_start(b, n, Uuid::now_v7(), now + time::Duration::minutes(10))
            .await,
        Err(Error::Api(e)) if e.code == ErrorCode::NotFound
    ));
    // Card PROVSAFE: the starts of an app are among what may run of it, with no deployment row.
    let runs = |tenant, app| async move {
        let list = s.app_sandboxes(tenant, app).await.unwrap();
        list.into_iter()
            .filter(|x| x.release_start)
            .map(|x| (x.deployment_id, x.environment, x.lease_live))
            .collect::<Vec<_>>()
    };
    assert_eq!(runs(a, n).await, [(dep, Environment::Live, true)]);
    assert_eq!(runs(b, m).await, []);
    assert_eq!(runs(b, n).await, []);
    // One that has its time left strays only when its app is in the trash.
    let strays = |at: OffsetDateTime| async move {
        let list = s.stray_release_starts(None, at, 1000).await.unwrap();
        list.into_iter()
            .filter(|x| [a, b].contains(&x.tenant_id))
            .map(|x| (x.tenant_id, x.app_node_id, x.deployment_id, x.until <= at))
            .collect::<Vec<_>>()
    };
    assert_eq!(strays(now).await, []);
    let later = now + time::Duration::minutes(10);
    assert_eq!(strays(later).await, [(a, n, dep, true)]);
    let page = s.stray_release_starts(None, later, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    let rest = s
        .stray_release_starts(page.last().map(StrayReleaseStart::key), later, 1000)
        .await
        .unwrap();
    assert!(!rest.contains(&page[0]));
    // Ending it in another tenant changes nothing; ending it in its own ends it.
    s.end_release_start(b, dep).await.unwrap();
    assert!(s.release_start_open(a, n, dep, now).await.unwrap());
    s.end_release_start(a, dep).await.unwrap();
    assert!(!s.release_start_open(a, n, dep, now).await.unwrap());
    s.end_release_start(a, dep).await.unwrap();
    // Card PROVSAFE: a start that did not pass counts no longer, and its record stays for the sweep.
    let failed = Uuid::now_v7();
    s.open_release_start(a, n, failed, later).await.unwrap();
    s.expire_release_start(b, failed).await.unwrap();
    assert!(s.release_start_open(a, n, failed, now).await.unwrap());
    s.expire_release_start(a, failed).await.unwrap();
    s.expire_release_start(a, Uuid::now_v7()).await.unwrap();
    let soon = crate::now() + time::Duration::seconds(1);
    assert!(!s.release_start_open(a, n, failed, soon).await.unwrap());
    assert_eq!(strays(soon).await, [(a, n, failed, true)]);
    // Its instance can still come, so a purge waits for the lease of a start after that.
    assert_eq!(runs(a, n).await, [(failed, Environment::Live, true)]);
    let past = Uuid::now_v7();
    let lease = crate::apps::sandboxes::SLOT_LEASE;
    s.open_release_start(a, n, past, crate::now() - lease)
        .await
        .unwrap();
    assert!(runs(a, n).await.contains(&(past, Environment::Live, false)));
    s.end_release_start(a, past).await.unwrap();
    // It stays at the tenant's next start too. One that no sweep ended for long goes; others stay.
    let long = RELEASE_START_KEPT + time::Duration::seconds(1);
    let stale = Uuid::now_v7();
    s.open_release_start(a, n, stale, crate::now() - long)
        .await
        .unwrap();
    let other = Uuid::now_v7();
    s.open_release_start(b, m, other, crate::now() - long)
        .await
        .unwrap();
    let fresh = Uuid::now_v7();
    s.open_release_start(a, n, fresh, crate::now() + time::Duration::minutes(1))
        .await
        .unwrap();
    let past = crate::now() - long - time::Duration::minutes(1);
    assert!(s.release_start_open(a, n, failed, past).await.unwrap());
    assert!(
        !s.release_start_open(a, n, stale, past).await.unwrap(),
        "gone"
    );
    assert!(
        s.release_start_open(b, m, other, past).await.unwrap(),
        "another tenant's stays"
    );
    assert!(
        s.release_start_open(a, n, fresh, crate::now())
            .await
            .unwrap()
    );
}

/// Card APP-HEAL: a rebuild of a lost image begins only for a release that still names the lost
/// digest, once at a time per deployment (a claim that ran out is taken over and recorded as
/// `abandoned`), not again after `source_gone`, not before `retry_after` after a failure, and
/// at most `limit` per tenant in the window; only its claim ends it; the release moves to the
/// new digest only from the old one. Another tenant sees and changes nothing.
pub(crate) async fn image_heals_begin_once_within_their_bound(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let digest = |i: u8| format!("sha256:{}", format!("{i:x}").repeat(64));
    // A node22 release of a new app of tenant `t` with the image `i`.
    let release = |t: TenantId, u: UserId, i: u8| async move {
        let n = h.app_node(t, u).await;
        let c = ctx(t, u);
        s.insert_app(&c, app(n, &unique("heal")))
            .await
            .unwrap()
            .unwrap();
        let mut d = deployment(n, Environment::Live, DeploymentState::Live);
        d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
        d.image_digest = Some(digest(i));
        let d = s.insert_deployment(&c, d).await.unwrap();
        assert!(d.version_id.is_some(), "a release has an app version");
        (n, d.id)
    };
    let log = crate::audit::memory::MemoryAuditLog::default();
    let bound = HealBound {
        window: std::time::Duration::from_secs(3600),
        max: 3,
        retry_after: std::time::Duration::from_secs(3600),
        lease: std::time::Duration::from_secs(3600),
    };
    let (n, dep) = release(a, ua, 1).await;
    // Not the digest the release names, or another app: nothing to do.
    assert_eq!(
        s.begin_image_heal(a, n, dep, HealTrigger::Start, &digest(2), bound, 3)
            .await
            .unwrap(),
        HealBegin::Changed
    );
    assert_eq!(
        s.begin_image_heal(
            a,
            NodeId::new(),
            dep,
            HealTrigger::Start,
            &digest(1),
            bound,
            3
        )
        .await
        .unwrap(),
        HealBegin::Changed
    );
    // Another tenant cannot begin one of tenant a's releases.
    let (nb, _) = release(b, ub, 1).await;
    assert_eq!(
        s.begin_image_heal(b, n, dep, HealTrigger::Start, &digest(1), bound, 3)
            .await
            .unwrap(),
        HealBegin::Changed
    );
    // A preview is not a release.
    let c = ctx(a, ua);
    let mut p = deployment(n, Environment::Preview, DeploymentState::Running);
    p.manifest = Some(serde_json::json!({ "runtime": "node22" }));
    let p = s.insert_deployment(&c, p).await.unwrap();
    assert!(s.set_image_digest(a, p.id, &digest(4)).await.unwrap());
    assert_eq!(
        s.begin_image_heal(a, n, p.id, HealTrigger::Start, &digest(4), bound, 3)
            .await
            .unwrap(),
        HealBegin::Changed
    );
    // The first begin starts; a second finds it running.
    let HealBegin::Started(first) = s
        .begin_image_heal(a, n, dep, HealTrigger::Start, &digest(1), bound, 3)
        .await
        .unwrap()
    else {
        panic!("the first rebuild starts");
    };
    assert_eq!(first.state, HealState::Running);
    assert!(s.image_heal_running(a, n).await.unwrap());
    assert!(!s.image_heal_running(b, n).await.unwrap());
    assert!(!s.image_heal_running(a, NodeId::new()).await.unwrap());
    // Only its claim renews it.
    let hour = std::time::Duration::from_secs(3600);
    assert!(
        s.renew_image_heal(a, first.id, first.claim_token, hour)
            .await
            .unwrap()
    );
    assert!(
        !s.renew_image_heal(a, first.id, Uuid::now_v7(), hour)
            .await
            .unwrap()
    );
    assert!(
        !s.renew_image_heal(b, first.id, first.claim_token, hour)
            .await
            .unwrap()
    );
    assert_eq!(first.trigger, HealTrigger::Start);
    assert_eq!(first.old_digest, digest(1));
    assert_eq!(
        s.begin_image_heal(a, n, dep, HealTrigger::Sweep, &digest(1), bound, 3)
            .await
            .unwrap(),
        HealBegin::Running
    );
    // Only its claim ends it; tenant b cannot.
    assert!(
        !s.end_image_heal(
            a,
            first.id,
            Uuid::now_v7(),
            HealState::Failed,
            None,
            Some("x")
        )
        .await
        .unwrap()
    );
    assert!(
        !s.end_image_heal(
            b,
            first.id,
            first.claim_token,
            HealState::Failed,
            None,
            Some("x")
        )
        .await
        .unwrap()
    );
    assert!(
        s.end_image_heal(
            a,
            first.id,
            first.claim_token,
            HealState::Failed,
            None,
            Some("build_failed")
        )
        .await
        .unwrap()
    );
    assert!(
        !s.end_image_heal(
            a,
            first.id,
            first.claim_token,
            HealState::Done,
            Some(&digest(3)),
            None
        )
        .await
        .unwrap(),
        "an ended rebuild ends once"
    );
    assert!(
        !s.image_heal_running(a, n).await.unwrap(),
        "an ended rebuild runs no more"
    );
    // A failure waits for `retry_after`; with none, the next one starts.
    assert_eq!(
        s.begin_image_heal(a, n, dep, HealTrigger::Start, &digest(1), bound, 3)
            .await
            .unwrap(),
        HealBegin::Waiting
    );
    let no_wait = HealBound {
        retry_after: std::time::Duration::ZERO,
        lease: std::time::Duration::ZERO,
        ..bound
    };
    let HealBegin::Started(second) = s
        .begin_image_heal(a, n, dep, HealTrigger::Command, &digest(1), no_wait, 3)
        .await
        .unwrap()
    else {
        panic!("a rebuild after a failure starts after retry_after");
    };
    // Its claim (lease zero) ran out: it no longer holds a purge; the next begin takes over and
    // records it abandoned.
    assert!(!s.image_heal_running(a, n).await.unwrap());
    // It is never revived, and its rebuild moves no release any more.
    assert!(
        !s.renew_image_heal(a, second.id, second.claim_token, hour)
            .await
            .unwrap()
    );
    assert!(
        !s.replace_image_digest(&second, &digest(3), &log)
            .await
            .unwrap()
    );
    let live_claim = HealBound {
        lease: hour,
        ..no_wait
    };
    let HealBegin::Started(third) = s
        .begin_image_heal(a, n, dep, HealTrigger::Sweep, &digest(1), live_claim, 3)
        .await
        .unwrap()
    else {
        panic!("a rebuild whose claim ran out is taken over");
    };
    let heals = s.image_heals(a, dep).await.unwrap();
    assert_eq!(heals.len(), 3);
    assert_eq!(heals[0].id, third.id);
    let abandoned = heals.iter().find(|x| x.id == second.id).unwrap();
    assert_eq!(abandoned.state, HealState::Failed);
    assert_eq!(abandoned.reason.as_deref(), Some("abandoned"));
    assert!(abandoned.ended_at.is_some());
    // The old claim ends nothing any more.
    assert!(
        !s.end_image_heal(
            a,
            second.id,
            second.claim_token,
            HealState::Done,
            Some(&digest(3)),
            None
        )
        .await
        .unwrap()
    );
    // The bound: three began in the window; a fourth of the tenant (another release) waits.
    let (n2, dep2) = release(a, ua, 6).await;
    assert_eq!(
        s.begin_image_heal(a, n2, dep2, HealTrigger::Start, &digest(6), bound, 3)
            .await
            .unwrap(),
        HealBegin::Bounded { count: 3 }
    );
    // A caller's lower limit (the sweep's share) counts the same rows.
    assert_eq!(
        s.begin_image_heal(a, n2, dep2, HealTrigger::Sweep, &digest(6), bound, 1)
            .await
            .unwrap(),
        HealBegin::Bounded { count: 3 }
    );
    // Tenant b has its own bound.
    let HealBegin::Started(theirs) = s
        .begin_image_heal(
            b,
            nb,
            s_release_id(s, b, nb).await,
            HealTrigger::Start,
            &digest(1),
            bound,
            3,
        )
        .await
        .unwrap()
    else {
        panic!("another tenant's bound is its own");
    };
    assert!(
        s.image_heals(a, theirs.deployment_id)
            .await
            .unwrap()
            .is_empty()
    );
    // Done: the release moves from the old digest to the new one, once, and only by the
    // rebuild that holds the claim.
    assert!(
        s.replace_image_digest(&third, "sha256:nothex", &log)
            .await
            .is_err()
    );
    assert!(
        !s.replace_image_digest(&second, &digest(3), &log)
            .await
            .unwrap()
    );
    let other_tenant = ImageHeal {
        tenant_id: b,
        ..third.clone()
    };
    assert!(
        !s.replace_image_digest(&other_tenant, &digest(3), &log)
            .await
            .unwrap()
    );
    assert!(
        s.replace_image_digest(&third, &digest(3), &log)
            .await
            .unwrap()
    );
    assert!(
        !s.replace_image_digest(&third, &digest(3), &log)
            .await
            .unwrap()
    );
    assert!(
        s.end_image_heal(
            a,
            third.id,
            third.claim_token,
            HealState::Done,
            Some(&digest(3)),
            None
        )
        .await
        .unwrap()
    );
    assert_eq!(
        s.get_deployment(a, n, dep)
            .await
            .unwrap()
            .unwrap()
            .image_digest,
        Some(digest(3))
    );
    // The old digest is no longer named: a late trigger changes nothing.
    assert_eq!(
        s.begin_image_heal(a, n, dep, HealTrigger::Start, &digest(1), no_wait, 3)
            .await
            .unwrap(),
        HealBegin::Changed
    );
    // source_gone stops every later rebuild of the deployment, and keeps its issue.
    assert!(
        s.end_image_heal(
            b,
            theirs.id,
            theirs.claim_token,
            HealState::Failed,
            None,
            Some("registry_unavailable")
        )
        .await
        .unwrap()
    );
    let HealBegin::Started(gone) = s
        .begin_image_heal(
            b,
            nb,
            theirs.deployment_id,
            HealTrigger::Start,
            &digest(1),
            no_wait,
            3,
        )
        .await
        .unwrap()
    else {
        panic!("tenant b may try again with no retry_after");
    };
    assert!(
        s.end_image_heal(
            b,
            gone.id,
            gone.claim_token,
            HealState::SourceGone,
            None,
            Some("source_gone")
        )
        .await
        .unwrap()
    );
    let issue = NodeId::new();
    s.set_image_heal_issue(b, gone.id, issue).await.unwrap();
    // Tenant a cannot change tenant b's row.
    s.set_image_heal_issue(a, gone.id, NodeId::new())
        .await
        .unwrap();
    match s
        .begin_image_heal(
            b,
            nb,
            theirs.deployment_id,
            HealTrigger::Start,
            &digest(1),
            no_wait,
            3,
        )
        .await
        .unwrap()
    {
        HealBegin::SourceGone(row) => {
            assert_eq!(row.id, gone.id);
            assert_eq!(row.issue_node_id, Some(issue));
            assert_eq!(row.reason.as_deref(), Some("source_gone"));
        }
        other => panic!("source_gone stops later rebuilds, got {other:?}"),
    }
}

/// Card APP-HEAL (review 1): the move of a release to its rebuilt image is one entry in the
/// audit log of its own tenant, with the app as actor and nobody behind it; a rebuild without
/// its claim moves nothing and writes nothing. `audit` is where the store's entries are read.
pub(crate) async fn a_rebuilt_image_is_in_the_audit_log(
    h: &dyn Harness,
    audit: &dyn crate::audit::AuditLog,
) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let (b, ub) = h.tenant().await;
    let digest = |i: u8| format!("sha256:{}", format!("{i:x}").repeat(64));
    let n = h.app_node(a, ua).await;
    s.insert_app(&ctx(a, ua), app(n, &unique("healaudit")))
        .await
        .unwrap()
        .unwrap();
    let mut d = deployment(n, Environment::Live, DeploymentState::Live);
    d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
    d.image_digest = Some(digest(1));
    let dep = s.insert_deployment(&ctx(a, ua), d).await.unwrap().id;
    let entries = |t: TenantId, u: UserId| async move {
        audit
            .list(
                &ctx(t, u),
                crate::audit::AuditQuery {
                    action: Some("app.image_".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .items
    };
    let hour = std::time::Duration::from_secs(3600);
    let bound = HealBound {
        window: hour,
        max: 5,
        retry_after: std::time::Duration::ZERO,
        lease: std::time::Duration::ZERO,
    };
    // The claim of the first rebuild ran out.
    let HealBegin::Started(lost) = s
        .begin_image_heal(a, n, dep, HealTrigger::Start, &digest(1), bound, 5)
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    assert!(
        !s.replace_image_digest(&lost, &digest(2), audit)
            .await
            .unwrap()
    );
    assert!(entries(a, ua).await.is_empty());
    let held = HealBound {
        lease: hour,
        ..bound
    };
    let HealBegin::Started(heal) = s
        .begin_image_heal(a, n, dep, HealTrigger::Command, &digest(1), held, 5)
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    assert!(
        s.replace_image_digest(&heal, &digest(2), audit)
            .await
            .unwrap()
    );
    assert!(
        !s.replace_image_digest(&heal, &digest(2), audit)
            .await
            .unwrap()
    );
    let got = entries(a, ua).await;
    assert_eq!(got.len(), 1, "{got:?}");
    let e = &got[0];
    assert_eq!(e.action, "app.image_rebuilt");
    assert_eq!(e.actor.actor.kind, crate::actor::PrincipalKind::App);
    assert_eq!(e.actor.actor.id.0, n.0);
    assert_eq!(e.actor.on_behalf_of, None);
    assert_eq!(e.target_type.as_deref(), Some("node"));
    assert_eq!(e.target_id, Some(n.to_string()));
    assert_eq!(
        e.data,
        serde_json::json!({
            "deployment_id": dep,
            "rebuild_id": heal.id,
            "old_digest": digest(1),
            "new_digest": digest(2),
            "trigger": "command",
        })
    );
    assert!(entries(b, ub).await.is_empty());
    // A second release of the version (the person went back to it) moves too, and the entry names it.
    let mut d = deployment(n, Environment::Live, DeploymentState::Live);
    d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
    d.image_digest = Some(digest(2));
    let twin = s.insert_deployment(&ctx(a, ua), d).await.unwrap().id;
    let HealBegin::Started(heal) = s
        .begin_image_heal(a, n, twin, HealTrigger::Start, &digest(2), held, 5)
        .await
        .unwrap()
    else {
        panic!("a rebuild begins");
    };
    assert!(
        s.replace_image_digest(&heal, &digest(3), audit)
            .await
            .unwrap()
    );
    let got = entries(a, ua).await;
    assert_eq!(got.len(), 2, "{got:?}");
    let e = got
        .iter()
        .find(|e| e.data["deployment_id"] == twin.to_string());
    let others = &e.unwrap().data["other_deployment_ids"];
    assert_eq!(*others, serde_json::json!([dep]));
}

/// The release of `app` of the tenant (its live deployment).
async fn s_release_id(s: &dyn AppStore, t: TenantId, app: NodeId) -> Uuid {
    s.get_app(t, app)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id
        .expect("a live deployment")
}

/// Kimi round 7, finding 2: the automatic release takes the claim from the deciding tick under
/// a token of its own (only while the watch watches and the tick holds it). Then neither the
/// tick's token nor another tick changes the watch until the release hands it back.
pub(crate) async fn a_release_holds_the_claim_under_its_own_token(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let watched = watched_publish(h, a, ua).await;
    let now = crate::now();
    let lease = time::Duration::minutes(6);
    assert!(
        !s.hand_over_rollback_watch(a, watched, None, Some(Uuid::now_v7()), now + lease)
            .await
            .unwrap()
    );
    let tick = s
        .claim_rollback_watches(now, now + lease, 10, 10_000)
        .await
        .unwrap()
        .into_iter()
        .find(|w| w.tenant_id == a && w.deployment_id == watched)
        .and_then(|w| w.claim_token)
        .expect("claimed");
    let hold = Uuid::now_v7();
    let held_until = now + time::Duration::minutes(30);
    // A token the watch does not hold takes nothing; another tenant's watch is not there.
    assert!(
        !s.hand_over_rollback_watch(a, watched, Some(hold), Some(hold), held_until)
            .await
            .unwrap()
    );
    assert!(
        !s.hand_over_rollback_watch(a, watched, None, Some(hold), held_until)
            .await
            .unwrap()
    );
    let (b, _) = h.tenant().await;
    assert!(
        !s.hand_over_rollback_watch(b, watched, Some(tick), Some(hold), held_until)
            .await
            .unwrap()
    );
    assert!(
        s.hand_over_rollback_watch(a, watched, Some(tick), Some(hold), held_until)
            .await
            .unwrap()
    );
    let w = s.get_rollback_watch(a, watched).await.unwrap().unwrap();
    assert_eq!(w.claim_token, Some(hold));
    // Stored to the microsecond (Postgres).
    let until = w.claimed_until.expect("held");
    assert!((until - held_until).abs() < time::Duration::milliseconds(1));
    // After the tick's lease: no other tick takes it, and the tick's writes change nothing.
    let later = now + lease + time::Duration::minutes(1);
    assert!(
        !s.claim_rollback_watches(later, later + lease, 10, 10_000)
            .await
            .unwrap()
            .iter()
            .any(|w| w.tenant_id == a && w.deployment_id == watched)
    );
    s.defer_rollback_watch(a, watched, Some(tick), later)
        .await
        .unwrap();
    assert_eq!(s.get_rollback_watch(a, watched).await.unwrap().unwrap(), w);
    // Handed back: the tick records its result again.
    assert!(
        s.hand_over_rollback_watch(a, watched, Some(hold), Some(tick), later)
            .await
            .unwrap()
    );
    s.defer_rollback_watch(a, watched, Some(tick), later)
        .await
        .unwrap();
    let w = s.get_rollback_watch(a, watched).await.unwrap().unwrap();
    assert_eq!((w.attempts, w.claim_token), (1, None));
    // A resolved watch is never taken.
    assert!(
        s.resolve_rollback_watch(
            a,
            watched,
            None,
            RollbackWatchState::Passed,
            later,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    );
    assert!(
        !s.hand_over_rollback_watch(a, watched, None, Some(hold), held_until)
            .await
            .unwrap()
    );
}

/// Kimi round 4, finding 4: a tick whose claim ran out (it stalled past the lease) and that
/// another tick took over changes nothing with its writes: not the signals, the plan, the
/// check, the try count, the claim or the state. The tick that holds the claim still can.
pub(crate) async fn a_claim_that_ran_out_changes_nothing(h: &dyn Harness) {
    let s = h.store();
    let (a, ua) = h.tenant().await;
    let watched = watched_publish(h, a, ua).await;
    let now = crate::now();
    let lease = time::Duration::minutes(6);
    let token_of = |ws: Vec<RollbackWatch>| {
        ws.into_iter()
            .find(|w| w.tenant_id == a && w.deployment_id == watched)
            .and_then(|w| w.claim_token)
            .expect("claimed")
    };
    let stale = token_of(
        s.claim_rollback_watches(now, now + lease, 10, 10_000)
            .await
            .unwrap(),
    );
    // The first tick stalls; its claim runs out and another tick takes the watch.
    let later = now + lease;
    let fresh = token_of(
        s.claim_rollback_watches(later, later + lease, 10, 10_000)
            .await
            .unwrap(),
    );
    assert_ne!(stale, fresh);
    let before = s.get_rollback_watch(a, watched).await.unwrap().unwrap();
    assert_eq!(before.claim_token, Some(fresh));

    // The stalled tick wakes up: every write of its own is refused.
    for claim in [Some(stale), None] {
        s.update_rollback_watch_signals(a, watched, claim, 7, 7, Some(Uuid::now_v7()))
            .await
            .unwrap();
        s.set_rollback_watch_plan(a, watched, claim, &serde_json::json!({"kind": "gave_up"}))
            .await
            .unwrap();
        s.touch_rollback_watch(a, watched, claim, later)
            .await
            .unwrap();
        s.defer_rollback_watch(a, watched, claim, later + time::Duration::hours(1))
            .await
            .unwrap();
        assert!(
            !s.resolve_rollback_watch(
                a,
                watched,
                claim,
                RollbackWatchState::Passed,
                later,
                None,
                None,
                None,
            )
            .await
            .unwrap()
        );
    }
    let after = s.get_rollback_watch(a, watched).await.unwrap().unwrap();
    assert_eq!(after, before, "a stale claim changed the watch");

    // The tick that holds the claim records its result, and that ends the claim.
    s.update_rollback_watch_signals(a, watched, Some(fresh), 1, 0, None)
        .await
        .unwrap();
    s.touch_rollback_watch(a, watched, Some(fresh), later)
        .await
        .unwrap();
    let w = s.get_rollback_watch(a, watched).await.unwrap().unwrap();
    assert_eq!(w.crash_count, 1);
    assert_eq!((w.claimed_until, w.claim_token), (None, None));
    // An unclaimed watch takes the writes of a caller without a claim (and only those).
    s.defer_rollback_watch(a, watched, Some(stale), later)
        .await
        .unwrap();
    assert_eq!(
        s.get_rollback_watch(a, watched)
            .await
            .unwrap()
            .unwrap()
            .attempts,
        0
    );
    assert!(
        s.resolve_rollback_watch(
            a,
            watched,
            None,
            RollbackWatchState::Passed,
            later,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    );
}

/// Kimi round 4, finding 2: many tenants whose resolved watches never get an issue cannot keep
/// another tenant's row out of the issue retries. Each tick takes every tenant's first row
/// before any tenant's second, so with ten such tenants (two rows each would fill a tick of
/// twenty, oldest first) a newer row of an eleventh tenant is still taken.
pub(crate) async fn issue_retries_take_every_tenant_in_turn(h: &dyn Harness) {
    let s = h.store();
    // A window of its own, far from the other tests' rows.
    let base = crate::now() - time::Duration::days(30);
    let mut hostile = Vec::new();
    for t in 0..10i64 {
        let (tenant, user) = h.tenant().await;
        hostile.push(tenant);
        for r in 0..3i64 {
            let id = watched_publish(h, tenant, user).await;
            assert!(
                s.resolve_rollback_watch(
                    tenant,
                    id,
                    None,
                    RollbackWatchState::RollbackBlocked,
                    base + time::Duration::seconds(t * 3 + r),
                    Some("the rollback failed on the server"),
                    None,
                    None,
                )
                .await
                .unwrap()
            );
        }
    }
    let (victim, vu) = h.tenant().await;
    let mine = watched_publish(h, victim, vu).await;
    assert!(
        s.resolve_rollback_watch(
            victim,
            mine,
            None,
            RollbackWatchState::RollbackBlocked,
            base + time::Duration::minutes(10),
            Some("the rollback failed on the server"),
            None,
            None,
        )
        .await
        .unwrap()
    );
    let window = (
        base - time::Duration::seconds(1),
        base + time::Duration::hours(1),
    );
    let at = window.1;
    let taken = s
        .claim_rollback_issue_retries(window.0, window.1, at, 2, 20)
        .await
        .unwrap();
    assert_eq!(taken.len(), 20, "{taken:?}");
    assert!(
        taken
            .iter()
            .any(|w| w.tenant_id == victim && w.deployment_id == mine),
        "the newer row of the eleventh tenant was kept out"
    );
    for t in &hostile {
        let n = taken.iter().filter(|w| w.tenant_id == *t).count();
        assert!((1..=2).contains(&n), "{n} rows of one tenant");
    }
    // The rows taken back off; at the same time the next tick takes the rest, fewest tries
    // first.
    let next = s
        .claim_rollback_issue_retries(window.0, window.1, at, 2, 20)
        .await
        .unwrap();
    assert!(next.iter().all(|w| w.issue_attempts == 1), "{next:?}");
    assert!(!next.iter().any(|w| w.tenant_id == victim));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::apps::store::memory::MemoryAppStore;
    use crate::apps::store::postgres::PgAppStore;
    use crate::journal::memory::MemoryJournal;
    use std::sync::Arc;

    struct Mem(MemoryAppStore);

    #[async_trait]
    impl Harness for Mem {
        fn store(&self) -> &dyn AppStore {
            &self.0
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            (TenantId::new(), UserId::new())
        }
        async fn app_node(&self, _: TenantId, _: UserId) -> NodeId {
            NodeId::new()
        }
        async fn set_workspace_limits(&self, t: TenantId, sb: Option<u32>, bd: Option<u32>) {
            self.0.set_workspace_limits(t, sb, bd);
        }
        async fn drop_preview_lease(&self, t: TenantId, id: Uuid) {
            self.0.drop_preview_lease(t, id);
        }
        async fn set_trashed(&self, _: TenantId, app: NodeId, on: bool) {
            let mut trash = self.0.faults.in_trash.lock().unwrap();
            trash.retain(|a| *a != app);
            if on {
                trash.push(app);
            }
        }
        async fn smaller_plan(&self, t: TenantId) {
            SMALL_PLANS.lock().unwrap().push(t);
        }
    }

    #[tokio::test]
    async fn memory_store_conforms() {
        run_all(&Mem(MemoryAppStore::new(Some(Arc::new(
            MemoryJournal::default(),
        )))))
        .await;
    }

    /// An audit log whose writes fail (after the entry passed its checks).
    struct FailingAudit;

    #[async_trait]
    impl crate::audit::AuditLog for FailingAudit {
        async fn record(&self, _: &Context, _: crate::audit::NewAuditEntry) -> Result<()> {
            Err(Error::Internal("the audit store is down".into()))
        }
        async fn record_first_use(
            &self,
            _: &Context,
            _: Uuid,
            _: crate::audit::NewAuditEntry,
        ) -> Result<bool> {
            Err(Error::Internal("the audit store is down".into()))
        }
        async fn list(
            &self,
            _: &Context,
            _: crate::audit::AuditQuery,
        ) -> Result<Page<crate::audit::AuditEntry>> {
            Ok(Page::empty())
        }
    }

    /// Card ADMIN-1 (Kimi review, finding 4): when the memory store's audit record fails, the
    /// approvals are put back.
    #[tokio::test]
    async fn memory_a_failed_audit_record_puts_the_approvals_back() {
        let s = MemoryAppStore::new(None);
        let t = TenantId::new();
        let slug = unique("failing");
        let e = s
            .set_approval_audited(
                std::slice::from_ref(&slug),
                ApprovalChange {
                    public_apps: Some(true),
                    custom_domains: Some(true),
                    by: "x".into(),
                },
                &ctx(t, UserId::new()),
                crate::audit::NewAuditEntry::new("platform.app_approval_changed"),
                &FailingAudit,
            )
            .await
            .unwrap_err();
        assert_eq!(e.http_status(), 500);
        let now = s.tenant_settings(t).await.unwrap().unwrap();
        assert!(!now.public_apps_approved && !now.custom_domains_approved);
    }

    /// Card ADDR-1 (Kimi review, finding 2): when the memory store's audit record fails, a
    /// reuse and a moved-page change are undone.
    #[tokio::test]
    async fn memory_a_failed_audit_record_undoes_a_reuse_and_a_moved_page() {
        let s = MemoryAppStore::new(None);
        let (t, u) = (TenantId::new(), UserId::new());
        let c = ctx(t, u);
        s.ensure_tenant_settings(t, &[unique("undo")])
            .await
            .unwrap();
        let (x, target, y) = (NodeId::new(), NodeId::new(), NodeId::new());
        s.insert_app(&c, app(x, "orchard")).await.unwrap().unwrap();
        s.insert_app(&c, app(target, "grove"))
            .await
            .unwrap()
            .unwrap();
        s.note_app_name(t, "orchard", x, "Orchard").await.unwrap();
        s.remove_app(t, x).await.unwrap();
        let log = crate::audit::memory::MemoryAuditLog::default();
        s.set_moved_from(
            &c,
            target,
            &add_slugs(&["orchard"]),
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap();
        let e = s
            .set_moved_from(
                &c,
                target,
                &remove_slugs(&["orchard"]),
                &FailingAudit,
                entry("app.address_moved"),
            )
            .await
            .unwrap_err();
        assert_eq!(e.http_status(), 500);
        assert_eq!(
            s.retired_slug(t, "orchard")
                .await
                .unwrap()
                .unwrap()
                .moved_to,
            Some(target)
        );
        let e = s
            .insert_app_reusing(
                &c,
                app(y, "orchard"),
                &FailingAudit,
                entry("app.address_reused"),
            )
            .await
            .unwrap_err();
        assert_eq!(e.http_status(), 500);
        assert!(s.get_app(t, y).await.unwrap().is_none());
        let r = s.retired_slug(t, "orchard").await.unwrap().unwrap();
        assert_eq!(r.app_name.as_deref(), Some("Orchard"));
        assert_eq!(r.moved_to, Some(target));
        assert_eq!(
            s.slug_state(t, "orchard", y).await.unwrap(),
            SlugState::Retired
        );
    }

    /// An audit log whose record waits for `go`, then fails.
    struct SlowFailingAudit {
        go: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl crate::audit::AuditLog for SlowFailingAudit {
        async fn record(&self, _: &Context, _: crate::audit::NewAuditEntry) -> Result<()> {
            self.go.notified().await;
            Err(Error::Internal("the audit store is down".into()))
        }
        async fn record_first_use(
            &self,
            _: &Context,
            _: Uuid,
            _: crate::audit::NewAuditEntry,
        ) -> Result<bool> {
            Err(Error::Internal("the audit store is down".into()))
        }
        async fn list(
            &self,
            _: &Context,
            _: crate::audit::AuditQuery,
        ) -> Result<Page<crate::audit::AuditEntry>> {
            Ok(Page::empty())
        }
    }

    /// Kimi re-check of ADDR-1, finding 1: the undo of a failed change touches only its own
    /// rows; a change that succeeded while the record waited stays.
    #[tokio::test]
    async fn memory_a_late_failed_audit_keeps_a_change_made_meanwhile() {
        let s = Arc::new(MemoryAppStore::new(None));
        let (t, u) = (TenantId::new(), UserId::new());
        let c = ctx(t, u);
        s.ensure_tenant_settings(t, &[unique("late")])
            .await
            .unwrap();
        let (a, b, x, y) = (NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new());
        for (n, slug) in [(a, "app-a"), (b, "app-b"), (x, "old-a"), (y, "old-b")] {
            s.insert_app(&c, app(n, slug)).await.unwrap().unwrap();
        }
        s.remove_app(t, x).await.unwrap();
        s.remove_app(t, y).await.unwrap();
        let go = Arc::new(tokio::sync::Notify::new());
        let slow = {
            let (s, c, go) = (s.clone(), c.clone(), go.clone());
            tokio::spawn(async move {
                s.set_moved_from(
                    &c,
                    a,
                    &add_slugs(&["old-a"]),
                    &SlowFailingAudit { go },
                    entry("app.address_moved"),
                )
                .await
            })
        };
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // B waits for the pending unit of A (the memory store serializes them).
        let other = {
            let (s, c) = (s.clone(), c.clone());
            tokio::spawn(async move {
                let log = crate::audit::memory::MemoryAuditLog::default();
                s.set_moved_from(
                    &c,
                    b,
                    &add_slugs(&["old-b"]),
                    &log,
                    entry("app.address_moved"),
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        go.notify_one();
        assert!(slow.await.unwrap().is_err());
        other.await.unwrap().unwrap();
        assert_eq!(
            s.retired_slug(t, "old-a").await.unwrap().unwrap().moved_to,
            None
        );
        assert_eq!(
            s.retired_slug(t, "old-b").await.unwrap().unwrap().moved_to,
            Some(b)
        );
    }

    /// Kimi re-check 2 of ADDR-1: changes of the same row wait for a pending one (no ABA), and
    /// a call dropped during its audit record leaves nothing behind.
    #[tokio::test]
    async fn memory_address_changes_are_serialized_and_undone_when_dropped() {
        let s = Arc::new(MemoryAppStore::new(None));
        let (t, u) = (TenantId::new(), UserId::new());
        let c = ctx(t, u);
        s.ensure_tenant_settings(t, &[unique("aba")]).await.unwrap();
        let (target, x, y) = (NodeId::new(), NodeId::new(), NodeId::new());
        for (n, slug) in [(target, "app-t"), (x, "old-a")] {
            s.insert_app(&c, app(n, slug)).await.unwrap().unwrap();
        }
        s.remove_app(t, x).await.unwrap();
        let log = crate::audit::memory::MemoryAuditLog::default();
        // A pending failed set of old-a; B (clear) and C (set again) wait for it.
        let go = Arc::new(tokio::sync::Notify::new());
        let slow = {
            let (s, c, go) = (s.clone(), c.clone(), go.clone());
            tokio::spawn(async move {
                s.set_moved_from(
                    &c,
                    target,
                    &add_slugs(&["old-a"]),
                    &SlowFailingAudit { go },
                    entry("app.address_moved"),
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let later = {
            let (s, c) = (s.clone(), c.clone());
            tokio::spawn(async move {
                let log = crate::audit::memory::MemoryAuditLog::default();
                s.set_moved_from(
                    &c,
                    target,
                    &remove_slugs(&["old-a"]),
                    &log,
                    entry("app.address_moved"),
                )
                .await
                .unwrap();
                s.set_moved_from(
                    &c,
                    target,
                    &add_slugs(&["old-a"]),
                    &log,
                    entry("app.address_moved"),
                )
                .await
                .unwrap();
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        go.notify_one();
        assert!(slow.await.unwrap().is_err());
        later.await.unwrap();
        assert_eq!(
            s.retired_slug(t, "old-a").await.unwrap().unwrap().moved_to,
            Some(target)
        );
        // A reuse dropped while its record waits: the address is a former one again.
        let go = Arc::new(tokio::sync::Notify::new());
        let dropped = {
            let (s, c, go) = (s.clone(), c.clone(), go.clone());
            tokio::spawn(async move {
                s.insert_app_reusing(
                    &c,
                    app(y, "old-a"),
                    &SlowFailingAudit { go },
                    entry("app.address_reused"),
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            s.get_app(t, y).await.unwrap().is_some(),
            "the reuse is pending"
        );
        dropped.abort();
        let _ = dropped.await;
        assert!(s.get_app(t, y).await.unwrap().is_none());
        let r = s.retired_slug(t, "old-a").await.unwrap().unwrap();
        assert_eq!(r.moved_to, Some(target));
        // And a moved-page change dropped the same way.
        let go = Arc::new(tokio::sync::Notify::new());
        let dropped = {
            let (s, c, go) = (s.clone(), c.clone(), go.clone());
            tokio::spawn(async move {
                s.set_moved_from(
                    &c,
                    target,
                    &remove_slugs(&["old-a"]),
                    &SlowFailingAudit { go },
                    entry("app.address_moved"),
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        dropped.abort();
        let _ = dropped.await;
        assert_eq!(
            s.retired_slug(t, "old-a").await.unwrap().unwrap().moved_to,
            Some(target)
        );
        drop(log);
    }

    #[tokio::test]
    async fn memory_approval_changes_carry_their_audit_entry() {
        let h = Mem(MemoryAppStore::new(None));
        let audit = crate::audit::memory::MemoryAuditLog::default();
        approval_changes_carry_their_audit_entry(&h, &audit).await;
    }

    #[tokio::test]
    async fn memory_a_rebuilt_image_is_in_the_audit_log() {
        let h = Mem(MemoryAppStore::new(None));
        let audit = crate::audit::memory::MemoryAuditLog::default();
        a_rebuilt_image_is_in_the_audit_log(&h, &audit).await;
    }

    /// Card APP-HEAL: when the memory store's audit record fails, the release keeps its image,
    /// as the rollback of the Postgres transaction leaves it.
    #[tokio::test]
    async fn memory_a_failed_audit_record_keeps_the_old_image() {
        let s = MemoryAppStore::new(None);
        let (t, u, n) = (TenantId::new(), UserId::new(), NodeId::new());
        let c = ctx(t, u);
        s.insert_app(&c, app(n, "healfail")).await.unwrap().unwrap();
        let digest = |i: &str| format!("sha256:{}", i.repeat(64));
        let mut d = deployment(n, Environment::Live, DeploymentState::Live);
        d.image_digest = Some(digest("1"));
        let dep = s.insert_deployment(&c, d.clone()).await.unwrap().id;
        d.id = Uuid::now_v7();
        d.short_id = crate::apps::slugs::short_id();
        let twin = s.insert_deployment(&c, d).await.unwrap().id;
        let bound = crate::apps::image_heal::heal_bound();
        let HealBegin::Started(heal) = s
            .begin_image_heal(t, n, dep, HealTrigger::Start, &digest("1"), bound, 5)
            .await
            .unwrap()
        else {
            panic!("a rebuild begins");
        };
        assert!(
            s.replace_image_digest(&heal, &digest("2"), &FailingAudit)
                .await
                .is_err()
        );
        for id in [dep, twin] {
            let now = s.get_deployment(t, n, id).await.unwrap().unwrap();
            assert_eq!(now.image_digest, Some(digest("1")));
        }
    }

    pub(crate) struct Pg {
        pub pool: sqlx::PgPool,
        pub store: PgAppStore,
    }

    /// A tenant with a root folder and a user, written as the system.
    pub(crate) async fn pg_tenant(pool: &sqlx::PgPool) -> (TenantId, UserId) {
        let (t, u, root) = (TenantId::new(), UserId::new(), NodeId::new());
        let mut tx = pool.begin().await.unwrap();
        for sql in [
            "set local ruum.system = 'on'",
            "set constraints all deferred",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.unwrap();
        }
        sqlx::query(
            "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
             values ($1, 't', 'team', 'team', $2, 'user', $3)",
        )
        .bind(t)
        .bind(root)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'x')",
        )
        .bind(u.0)
        .bind(t)
        .bind(format!("{}@example.test", u.0))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
             created_by, updated_kind, updated_by) \
             values ($1, $2, null, 'root', 'folder', $3, 'user', $3, 'user', $3)",
        )
        .bind(root)
        .bind(t)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (t, u)
    }

    /// A typed `webapp` node under the tenant root, with its manifest version and its
    /// `typed_nodes` row, written as the system.
    pub(crate) async fn pg_app_node(pool: &sqlx::PgPool, t: TenantId, u: UserId) -> NodeId {
        let (node, v) = (NodeId::new(), VersionId::new());
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&serde_json::json!({}));
        let mut tx = pool.begin().await.unwrap();
        for sql in [
            "set local ruum.system = 'on'",
            "set constraints all deferred",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.unwrap();
        }
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, type, head_version, \
             owner_id, created_kind, created_by, updated_kind, updated_by) \
             select $1, $2, root_node_id, $3, 'typed', 'webapp', $4, $5, 'user', $5, 'user', $5 \
             from tenants where id = $2",
        )
        .bind(node)
        .bind(t)
        .bind(node.to_string())
        .bind(v)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, actor_kind, actor) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, \
             $6, 'user', $7)",
        )
        .bind(v)
        .bind(t)
        .bind(node)
        .bind(&bytes)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        crate::providers::postgres::insert_typed_node(
            &mut tx,
            &crate::providers::store::NewTypedNode {
                tenant_id: t,
                node_id: node,
                provider: crate::apps::PROVIDER_ID.into(),
                type_name: crate::apps::NODE_TYPE.into(),
                desired_version: v,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        node
    }

    #[async_trait]
    impl Harness for Pg {
        fn store(&self) -> &dyn AppStore {
            &self.store
        }
        async fn tenant(&self) -> (TenantId, UserId) {
            pg_tenant(&self.pool).await
        }
        async fn app_node(&self, t: TenantId, u: UserId) -> NodeId {
            pg_app_node(&self.pool, t, u).await
        }
        async fn set_workspace_limits(&self, t: TenantId, sb: Option<u32>, bd: Option<u32>) {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("update tenants set max_sandboxes = $2, max_builds = $3 where id = $1")
                .bind(t.0)
                .bind(sb.map(i64::from))
                .bind(bd.map(i64::from))
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        async fn drop_preview_lease(&self, t: TenantId, id: Uuid) {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "update app_deployments set run_lease_until = null where tenant_id = $1 and id = $2",
            )
            .bind(t.0)
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        async fn set_trashed(&self, t: TenantId, app: NodeId, on: bool) {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "update nodes set trashed_at = case when $3 then now() end, \
                 trash_root = case when $3 then id end where tenant_id = $1 and id = $2",
            )
            .bind(t.0)
            .bind(app)
            .bind(on)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        async fn smaller_plan(&self, t: TenantId) {
            let mut tx = self.pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("update tenants set plan = 'free' where id = $1")
                .bind(t.0)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    }

    /// Card RT-SEC (backlog T-307): the Postgres store's compat window of release starts ends
    /// RELEASE_START_COMPAT after the migration of `app_release_starts` was installed, whatever
    /// number it has, and no other migration opens or closes it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_release_start_compat_follows_the_migration(pool: sqlx::PgPool) {
        let s = super::super::postgres::PgAppStore::new(pool.clone());
        let until = s
            .release_start_compat_until()
            .await
            .unwrap()
            .expect("the migration of app_release_starts ran");
        let now = crate::now();
        let compat = time::Duration::try_from(RELEASE_START_COMPAT).unwrap();
        assert!(until > now, "{until} {now}");
        assert!(
            until <= now + compat + time::Duration::minutes(1),
            "{until} {now}"
        );
        // Exactly one migration has the name, and it is the one whose file makes the table.
        let named: Vec<i64> =
            sqlx::query_scalar("select version from _sqlx_migrations where description = $1")
                .bind(RELEASE_START_MIGRATION)
                .fetch_all(&pool)
                .await
                .unwrap();
        let makes: Vec<i64> = sqlx::migrate!("../../migrations")
            .iter()
            .filter(|m| m.sql.as_str().contains("create table app_release_starts"))
            .map(|m| m.version)
            .collect();
        assert_eq!(named, makes);
        assert_eq!(named.len(), 1, "{named:?}");
        // Only this migration is old: the window is closed, although every other one is new.
        sqlx::query(
            "update _sqlx_migrations set installed_on = now() - interval '1 hour' where version = $1",
        )
        .bind(named[0])
        .execute(&pool)
        .await
        .unwrap();
        let until = s.release_start_compat_until().await.unwrap().unwrap();
        assert!(until < crate::now(), "{until}");
        // Every other migration is old and this one is new: the window is open.
        sqlx::query(
            "update _sqlx_migrations set installed_on = \
             case when version = $1 then now() else now() - interval '1 hour' end",
        )
        .bind(named[0])
        .execute(&pool)
        .await
        .unwrap();
        let until = s.release_start_compat_until().await.unwrap().unwrap();
        assert!(until > crate::now(), "{until}");
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_conforms(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        run_all(&h).await;
    }

    /// Kimi round 4, finding 3: a tick of another replica that picked a watch before this one
    /// deferred it (a failed try: `next_attempt_at` later) and waited for the row lock claims
    /// nothing. The update checks the whole due rule again on the newest row version. The test
    /// holds the row lock, lets the claim pick the row and wait for it, defers the watch, and
    /// lets go.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_claim_checks_a_deferral_made_meanwhile(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let (a, ua) = h.tenant().await;
        let watched = watched_publish(&h, a, ua).await;
        let now = crate::now();

        let mut holder = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *holder)
            .await
            .unwrap();
        sqlx::query(
            "select 1 from app_rollback_watches \
             where tenant_id = $1 and deployment_id = $2 for update",
        )
        .bind(a)
        .bind(watched)
        .execute(&mut *holder)
        .await
        .unwrap();

        let other = PgAppStore::new(pool.clone());
        let claim = tokio::spawn(async move {
            other
                .claim_rollback_watches(now, now + time::Duration::minutes(6), 10, 10_000)
                .await
                .unwrap()
        });
        // Wait until the claim waits for the row lock.
        let mut waiting = false;
        for _ in 0..200 {
            let n: i64 = sqlx::query_scalar(
                "select count(*) from pg_stat_activity \
                 where datname = current_database() and wait_event_type = 'Lock' \
                   and query like 'update app_rollback_watches w set claimed_until%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if n > 0 {
                waiting = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waiting, "the claim never waited for the row lock");

        // Meanwhile this replica's try failed: the watch waits five minutes.
        sqlx::query(
            "update app_rollback_watches \
             set attempts = attempts + 1, next_attempt_at = $3, claimed_until = null, \
                 claim_token = null \
             where tenant_id = $1 and deployment_id = $2",
        )
        .bind(a)
        .bind(watched)
        .bind(now + time::Duration::minutes(5))
        .execute(&mut *holder)
        .await
        .unwrap();
        holder.commit().await.unwrap();

        let claimed = claim.await.unwrap();
        assert!(
            !claimed.iter().any(|w| w.deployment_id == watched),
            "a deferred watch was claimed: {claimed:?}"
        );
        let w = h
            .store()
            .get_rollback_watch(a, watched)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((w.attempts, w.claim_token), (1, None));
    }

    /// Kimi re-check 5 of ADDR-1: the previous release's purge does not clear a moved page's
    /// link; a link to an app that is gone counts as none, and another app may take the address.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_link_to_a_gone_app_counts_as_none(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let log = crate::audit::memory::MemoryAuditLog::default();
        let base = unique("stale");
        let (old, t1, t2) = (
            h.app_node(a, ua).await,
            h.app_node(a, ua).await,
            h.app_node(a, ua).await,
        );
        for (n, slug) in [
            (old, format!("{base}-old")),
            (t1, format!("{base}-t1")),
            (t2, format!("{base}-t2")),
        ] {
            s.insert_app(&c, app(n, &slug)).await.unwrap().unwrap();
        }
        let old_slug = format!("{base}-old");
        s.remove_app(a, old).await.unwrap();
        s.set_moved_from(
            &c,
            t1,
            &add_slugs(&[old_slug.as_str()]),
            &log,
            entry("app.address_moved"),
        )
        .await
        .unwrap();
        // The previous release's remove_app: the rows go, the link stays.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("delete from apps where tenant_id = $1 and node_id = $2")
            .bind(a)
            .bind(t1)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            s.retired_slug(a, &old_slug)
                .await
                .unwrap()
                .unwrap()
                .moved_to,
            None
        );
        assert_eq!(
            s.set_moved_from(
                &c,
                t2,
                &add_slugs(&[old_slug.as_str()]),
                &log,
                entry("app.address_moved")
            )
            .await
            .unwrap(),
            vec![old_slug.clone()]
        );
        assert_eq!(
            s.retired_slug(a, &old_slug)
                .await
                .unwrap()
                .unwrap()
                .moved_to,
            Some(t2)
        );
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_approval_changes_carry_their_audit_entry(pool: sqlx::PgPool) {
        let audit = crate::audit::postgres::PgAuditLog::new(pool.clone());
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        approval_changes_carry_their_audit_entry(&h, &audit).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_rebuilt_image_is_in_the_audit_log(pool: sqlx::PgPool) {
        let audit = crate::audit::postgres::PgAuditLog::new(pool.clone());
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        a_rebuilt_image_is_in_the_audit_log(&h, &audit).await;
    }

    /// Card I-6 (review of I-6 1): an app in the trash serves nothing, so its live host gets no
    /// certificate. Only the Postgres store sees the trash (`nodes.trashed_at`).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_app_hosts_of_trashed_apps_are_not_known(pool: sqlx::PgPool) {
        let s = PgAppStore::new(pool.clone());
        let (t, u) = pg_tenant(&pool).await;
        let tenant_slug = unique("trash");
        s.ensure_tenant_settings(t, std::slice::from_ref(&tenant_slug))
            .await
            .unwrap();
        let n = pg_app_node(&pool, t, u).await;
        let slug = unique("bin");
        let c = ctx(t, u);
        assert!(s.insert_app(&c, app(n, &slug)).await.unwrap().is_some());
        let publish = Release {
            kind: ReleaseKind::Publish,
            expected_live: None,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        s.release(
            &c,
            deployment(n, Environment::Live, DeploymentState::Live),
            publish,
        )
        .await
        .unwrap();
        assert!(s.app_host_known(&tenant_slug, &slug, None).await.unwrap());
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
        )
        .bind(t)
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(!s.app_host_known(&tenant_slug, &slug, None).await.unwrap());
    }

    /// The plan of one page of a prepared statement in its generic form, which Postgres may
    /// choose after five runs and which sqlx's statement cache keeps (`EXPLAIN ANALYZE`, as
    /// text). `params` are the SQL literals of the statement's parameters.
    async fn generic_plan(
        pool: &sqlx::PgPool,
        tenant: TenantId,
        sql: &str,
        types: &str,
        params: &str,
    ) -> String {
        let tx = crate::journal::postgres::begin_tenant(pool, tenant)
            .await
            .unwrap();
        generic_plan_in(tx, sql, types, params).await
    }

    /// [`generic_plan`] in the transaction `tx`.
    async fn generic_plan_in(
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        sql: &str,
        types: &str,
        params: &str,
    ) -> String {
        for setting in [
            "set local plan_cache_mode = force_generic_plan",
            // A test table is small: without these the planner may read it all at once.
            "set local enable_seqscan = off",
            "set local enable_bitmapscan = off",
        ] {
            sqlx::query(setting).execute(&mut *tx).await.unwrap();
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "prepare purge_page ({types}) as {sql}"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        let lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "explain (analyze, costs off, timing off, summary off) execute purge_page ({params})"
        )))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        sqlx::raw_sql("deallocate purge_page")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        lines.join("\n")
    }

    /// Card LR-4: a page of the retired slots reads the partial index of migration 0103 from the
    /// cursor on, also in a generic plan: no slot without an instance and none before the cursor.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_retired_sandbox_slots_uses_its_partial_index(pool: sqlx::PgPool) {
        use crate::apps::store::postgres::retired_sandbox_slots_sql;
        use time::format_description::well_known::Rfc3339;
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("retired-plan")))
            .await
            .unwrap()
            .unwrap();
        // Historical cleared slots (instance_id is null): absent from sandbox_slots_instance_idx.
        for _ in 0..120 {
            let d = deployment(n, Environment::Preview, DeploymentState::Superseded);
            let row = store.insert_deployment(&c, d).await.unwrap();
            let inst = Uuid::now_v7();
            store
                .put_sandbox_instance(t, row.id, Environment::Preview, inst, None)
                .await
                .unwrap();
            store
                .clear_sandbox_instance(t, row.id, Environment::Preview, inst)
                .await
                .unwrap();
        }
        let mut active = Vec::new();
        for _ in 0..40 {
            let d = deployment(n, Environment::Preview, DeploymentState::Superseded);
            let row = store.insert_deployment(&c, d).await.unwrap();
            let inst = Uuid::now_v7();
            store
                .put_sandbox_instance(t, row.id, Environment::Preview, inst, None)
                .await
                .unwrap();
            active.push((t, row.id));
        }
        active.sort();
        sqlx::query("analyze sandbox_slots, app_deployments")
            .execute(&pool)
            .await
            .unwrap();
        let now = crate::now();
        let cursor = active[29];
        assert_eq!(
            store
                .retired_sandbox_slots(Some(cursor), now, 5)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.key())
                .collect::<Vec<_>>(),
            active[30..35]
        );
        assert_eq!(
            store
                .retired_sandbox_slots(None, now, 5)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.key())
                .collect::<Vec<_>>(),
            active[..5]
        );

        let now_str = now.format(&Rfc3339).unwrap();
        let late = generic_plan_in(
            pg_system(&pool).await,
            &retired_sandbox_slots_sql(true),
            "timestamptz, bigint, uuid, uuid",
            &format!("'{now_str}', 5, '{}', '{}'", cursor.0.0, cursor.1),
        )
        .await;
        assert!(late.contains("sandbox_slots_instance_idx"), "{late}");
        assert!(!late.contains("Seq Scan on sandbox_slots"), "{late}");
        assert!(
            late.lines()
                .any(|l| l.contains("Index Cond:") && l.contains("$3")),
            "the cursor is not an index bound:\n{late}"
        );
        assert!(!late.contains("Rows Removed by Filter"), "{late}");
        let first = generic_plan_in(
            pg_system(&pool).await,
            &retired_sandbox_slots_sql(false),
            "timestamptz, bigint",
            &format!("'{now_str}', 5"),
        )
        .await;
        assert!(first.contains("sandbox_slots_instance_idx"), "{first}");
        assert!(!first.contains("Seq Scan on sandbox_slots"), "{first}");
        assert!(!first.contains("Rows Removed by Filter"), "{first}");
    }

    /// Card LR-5a: a page of the always-on apps reads the partial index of migration 0106 from the
    /// cursor on, also in a generic plan: no deployment that asks for nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_always_on_apps_uses_its_partial_index(pool: sqlx::PgPool) {
        use crate::apps::store::postgres::always_on_apps_sql;
        let (t, u) = pg_tenant(&pool).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        let mut want = Vec::new();
        for i in 0..600 {
            let n = pg_app_node(&pool, t, u).await;
            store
                .insert_app(&c, app(n, &unique("always-plan")))
                .await
                .unwrap()
                .unwrap();
            let min = u32::from(i % 60 == 0);
            let d = NewDeployment {
                manifest: Some(
                    serde_json::json!({ "runtime": "node22", "resources": { "min_instances": min } }),
                ),
                ..deployment(n, Environment::Live, DeploymentState::Live)
            };
            store.insert_deployment(&c, d).await.unwrap();
            if min > 0 {
                want.push((t, n));
            }
        }
        sqlx::query("analyze app_deployments, apps")
            .execute(&pool)
            .await
            .unwrap();
        let cursor = want[4];
        let page = store.always_on_apps(Some(cursor), 3).await.unwrap();
        let page: Vec<_> = page.iter().map(|a| (a.tenant_id, a.app_id)).collect();
        assert_eq!(page, want[5..8]);
        let late = generic_plan_in(
            pg_system(&pool).await,
            &always_on_apps_sql(true),
            "bigint, uuid, uuid",
            &format!("3, '{}', '{}'", cursor.0.0, cursor.1.0),
        )
        .await;
        assert!(late.contains("app_deployments_always_on_idx"), "{late}");
        assert!(
            late.lines()
                .any(|l| l.contains("Index Cond:") && l.contains("$2")),
            "the cursor is not an index bound:\n{late}"
        );
        let first = generic_plan_in(
            pg_system(&pool).await,
            &always_on_apps_sql(false),
            "bigint",
            "3",
        )
        .await;
        for plan in [late, first] {
            assert!(plan.contains("app_deployments_always_on_idx"), "{plan}");
            assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
        }
    }

    /// A release that is counted waits a short time for the lock of the space, before it locks any row of
    /// its own, and then a short time for the app's row (card ALWAYSON2). Both ends are an answer that one
    /// can repeat.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_counted_release_waits_shortly_and_first_for_the_space(pool: sqlx::PgPool) {
        use crate::apps::store::postgres::workspace_limit_key;
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        h.store.set_always_on(Some(always_on_plans()));
        let who = pg_tenant(&pool).await;
        let app = apps_of(&h, who, 1).await[0];
        let release = |live| live_release(&h.store, who, app, live, ReleaseKind::Publish, 1);
        let busy = |r: Result<Uuid>| {
            let e = r.expect_err("busy").to_api();
            assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
            assert_eq!(e.details.as_deref().unwrap()["reason"], "space_busy");
            assert!(e.retry_after.is_some());
        };
        let app_row = "select 1 from apps where node_id = $1 for update nowait";

        let mut space = pg_system(&pool).await;
        sqlx::query("select pg_advisory_xact_lock($1)")
            .bind(workspace_limit_key("sandboxes", who.0))
            .execute(&mut *space)
            .await
            .unwrap();
        let begun = std::time::Instant::now();
        let (r, ()) = tokio::join!(release(None), async {
            // It waits now, and nobody waits for it.
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            let mut other = pg_system(&pool).await;
            sqlx::query(app_row)
                .bind(app)
                .execute(&mut *other)
                .await
                .expect("the release holds no row while it waits for the space");
        });
        busy(r);
        assert!(begun.elapsed() < std::time::Duration::from_secs(6));
        space.rollback().await.unwrap();

        let mut row = pg_system(&pool).await;
        sqlx::query(app_row)
            .bind(app)
            .execute(&mut *row)
            .await
            .unwrap();
        busy(release(None).await);
        row.rollback().await.unwrap();
        let live = release(None)
            .await
            .expect("the same call goes through later");

        // The writes after the decision have a limit too: the release holds the lock of the space.
        let mut row = pg_system(&pool).await;
        sqlx::query("select 1 from app_deployments where id = $1 for update nowait")
            .bind(live)
            .execute(&mut *row)
            .await
            .unwrap();
        let wait = std::time::Duration::from_secs(9);
        let answer = tokio::time::timeout(wait, release(Some(live))).await;
        busy(answer.expect("the write does not wait for ever"));
        row.rollback().await.unwrap();
        release(Some(live)).await.expect("and so does this one");
    }

    /// Card ALWAYSON2: what the reads of the always-on apps cost at an admission. Not a check: run it by
    /// name with `--ignored --nocapture` on a machine without other work, and read the numbers.
    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "a measurement"]
    async fn postgres_measures_an_admission(pool: sqlx::PgPool) {
        const ROUNDS: usize = 1000;
        let s = PgAppStore::new(pool.clone());
        let h = Pg {
            store: s.clone(),
            pool: pool.clone(),
        };
        let long = std::time::Duration::from_secs(600);
        // `all`: every app asks, which only rollbacks can reach. Each app has 20 older versions.
        for (n, all) in [
            (1, false),
            (10, false),
            (200, false),
            (10, true),
            (200, true),
        ] {
            let who = pg_tenant(&pool).await;
            let apps = apps_of(&h, who, n).await;
            let mut live = Vec::new();
            for (i, app) in apps.iter().enumerate() {
                let mut last = None;
                let min = u32::from(all || i == 0);
                for _ in 0..21 {
                    let id = live_release(&s, who, *app, last, ReleaseKind::Rollback, min);
                    last = Some(id.await.unwrap());
                }
                live.push(last.unwrap());
            }
            sqlx::query("analyze").execute(&pool).await.unwrap();
            // Three sandboxes run; the live version of the first app asks again and again.
            for id in live.iter().take(3) {
                s.admit_sandbox(who.0, *id, Environment::Live, 999, long)
                    .await
                    .unwrap();
            }
            for on in [false, true, false, true] {
                s.set_always_on(on.then(always_on_plans));
                let mut took = Vec::new();
                for _ in 0..ROUNDS {
                    let t0 = std::time::Instant::now();
                    s.admit_sandbox(who.0, live[0], Environment::Live, 999, long)
                        .await
                        .unwrap();
                    took.push(t0.elapsed().as_micros());
                }
                took.sort_unstable();
                println!(
                    "MEASURED apps={n} asking={} setting={} p50={}us p95={}us p99={}us",
                    if all { n } else { 1 },
                    if on { "on" } else { "off" },
                    took[ROUNDS / 2],
                    took[ROUNDS * 95 / 100],
                    took[ROUNDS * 99 / 100],
                );
            }
            s.set_always_on(None);
        }
    }

    /// Card LR-4: migration 0103 after a build that was interrupted. The broken index stops the next
    /// run, and after the repair that the file names the same file makes a valid one.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_the_index_of_slots_survives_an_interrupted_build(pool: sqlx::PgPool) {
        const MIGRATION: &str =
            include_str!("../../../../../migrations/0103_sandbox_slots_instance_idx.sql");
        let repair = "drop index concurrently sandbox_slots_instance_idx";
        let valid = async || {
            sqlx::query_scalar::<_, bool>(
                "select indisvalid from pg_index \
                 where indexrelid = to_regclass('sandbox_slots_instance_idx')",
            )
            .fetch_optional(&pool)
            .await
            .unwrap()
        };
        assert!(MIGRATION.contains(repair));
        assert_eq!(valid().await, Some(true));
        sqlx::query(repair).execute(&pool).await.unwrap();
        // The build waits for this writer until it is stopped.
        let mut writer = pool.begin().await.unwrap();
        sqlx::query("lock table sandbox_slots in row exclusive mode")
            .execute(&mut *writer)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        for timeout in ["500ms", "0"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "set statement_timeout = '{timeout}'"
            )))
            .execute(&mut *conn)
            .await
            .unwrap();
            let run = sqlx::raw_sql(MIGRATION).execute(&mut *conn).await;
            assert!(run.is_err());
            assert_eq!(valid().await, Some(false));
        }
        writer.rollback().await.unwrap();
        sqlx::query(repair).execute(&pool).await.unwrap();
        sqlx::raw_sql(MIGRATION).execute(&mut *conn).await.unwrap();
        assert_eq!(valid().await, Some(true));
    }

    /// A late page of the purge of a big app is a range scan from the cursor, also in the
    /// generic plan of the prepared statement: the index bound includes `id > $3`, and no row
    /// before the cursor is read and filtered out (Kimi run 13 of W2S-4: the form
    /// `$3 is null or id > $3` is a filter in a generic plan, so a late page read the app's
    /// whole history).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_purge_page_is_a_range_scan_from_the_cursor(pool: sqlx::PgPool) {
        use crate::apps::store::postgres::deployment_ids_sql;
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("big")))
            .await
            .unwrap()
            .unwrap();
        let mut ids = Vec::new();
        for _ in 0..40 {
            let d = deployment(n, Environment::Preview, DeploymentState::Ready);
            ids.push(store.insert_deployment(&c, d).await.unwrap().id);
        }
        ids.sort_unstable();
        let cursor = ids[29];
        // The store reads the page after the cursor and the first page.
        assert_eq!(
            store
                .app_deployment_ids_after(t, n, Some(cursor), 5)
                .await
                .unwrap(),
            ids[30..35]
        );
        assert_eq!(
            store.app_deployment_ids_after(t, n, None, 5).await.unwrap(),
            ids[..5]
        );

        let late = generic_plan(
            &pool,
            t,
            deployment_ids_sql(true),
            "uuid, uuid, uuid, bigint",
            &format!("'{}', '{}', '{cursor}', 5", t.0, n),
        )
        .await;
        assert!(late.contains("app_deployments_app_id_idx"), "{late}");
        assert!(
            late.lines()
                .any(|l| l.contains("Index Cond:") && l.contains("(id > $3)")),
            "the cursor is not an index bound:\n{late}"
        );
        assert!(
            !late.contains("Rows Removed by Filter"),
            "rows before the cursor were read and filtered out:\n{late}"
        );
        let first = generic_plan(
            &pool,
            t,
            deployment_ids_sql(false),
            "uuid, uuid, bigint",
            &format!("'{}', '{}', 5", t.0, n),
        )
        .await;
        assert!(first.contains("app_deployments_app_id_idx"), "{first}");
        assert!(!first.contains("Rows Removed by Filter"), "{first}");
    }

    /// A page of the open previews is a range scan of the partial index
    /// `app_deployments_open_previews_idx` (migration 0024), also in the generic plan of the
    /// prepared statement: ended previews and live deployments are not in the index, so they
    /// are never read and filtered out, and a late page starts at the cursor (Kimi review
    /// sec2k of SEC-2, finding 2: the scan of the app's whole history to fill one page).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_open_previews_page_is_a_range_scan_of_the_open_ones(pool: sqlx::PgPool) {
        use crate::apps::store::postgres::open_previews_sql;
        use time::format_description::well_known::Rfc3339;
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("crowded")))
            .await
            .unwrap()
            .unwrap();
        let mut open = Vec::new();
        for i in 0..40 {
            let state = match i % 4 {
                0 => DeploymentState::Ready,
                1 => DeploymentState::Failed,
                2 => DeploymentState::Superseded,
                _ => DeploymentState::Expired,
            };
            let d = deployment(n, Environment::Preview, state);
            let row = store.insert_deployment(&c, d).await.unwrap();
            if state == DeploymentState::Ready {
                open.push(row);
            }
        }
        open.reverse();
        let now = crate::now();
        let first = store
            .list_open_previews(
                t,
                n,
                now,
                false,
                PageRequest {
                    cursor: None,
                    limit: Some(4),
                },
            )
            .await
            .unwrap();
        let ids = |p: &Page<DeploymentRow>| p.items.iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(
            ids(&first),
            open[..4].iter().map(|d| d.id).collect::<Vec<_>>()
        );
        let late = store
            .list_open_previews(
                t,
                n,
                now,
                true,
                PageRequest {
                    cursor: first.next_cursor.clone(),
                    limit: Some(4),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            ids(&late),
            open[4..8].iter().map(|d| d.id).collect::<Vec<_>>()
        );

        let at = open[3].created_at.format(&Rfc3339).unwrap();
        let now = now.format(&Rfc3339).unwrap();
        for ready_only in [false, true] {
            let late = generic_plan(
                &pool,
                t,
                &open_previews_sql(true),
                "uuid, uuid, timestamptz, boolean, bigint, timestamptz, uuid",
                &format!(
                    "'{}', '{}', '{now}', {ready_only}, 5, '{at}', '{}'",
                    t.0, n, open[3].id
                ),
            )
            .await;
            assert!(late.contains("app_deployments_open_previews_idx"), "{late}");
            assert!(
                late.lines()
                    .any(|l| l.contains("Index Cond:") && l.contains("$6")),
                "the cursor is not an index bound:\n{late}"
            );
            assert!(
                !late.contains("Rows Removed by Filter"),
                "ended previews or rows before the cursor were read and filtered out:\n{late}"
            );
            let first = generic_plan(
                &pool,
                t,
                &open_previews_sql(false),
                "uuid, uuid, timestamptz, boolean, bigint",
                &format!("'{}', '{}', '{now}', {ready_only}, 5", t.0, n),
            )
            .await;
            assert!(
                first.contains("app_deployments_open_previews_idx"),
                "{first}"
            );
            assert!(!first.contains("Rows Removed by Filter"), "{first}");
        }
    }

    /// The site lock of a tenant is held across connections (processes): writers share it,
    /// the garbage collection takes it alone, and another tenant is not held up (W2S-1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_site_lock_is_shared_by_writers_and_exclusive_for_the_collection(
        pool: sqlx::PgPool,
    ) {
        use std::time::Duration;
        let (t, _) = pg_tenant(&pool).await;
        let (other, _) = pg_tenant(&pool).await;
        let one = PgAppStore::new(pool.clone());
        let two = PgAppStore::new(pool.clone());
        // `short` only where the lock must be refused; a step that must get the lock waits
        // `free`, so a slow runner (a new connection of the lock pool, a loaded database) does
        // not turn it into `Conflict` (backlog T-80).
        let short = Duration::from_millis(200);
        let free = Duration::from_secs(10);
        let writer = one.lock_static_sites(t, false, free).await.unwrap();
        let second = two.lock_static_sites(t, false, free).await.unwrap();
        let busy = two
            .lock_static_sites(t, true, short)
            .await
            .err()
            .expect("writers hold the lock");
        assert!(
            matches!(&busy, Error::Api(e) if e.code == crate::error::ErrorCode::Conflict),
            "{busy:?}"
        );
        let elsewhere = two.lock_static_sites(other, true, free).await.unwrap();
        drop((writer, second));
        let gc = two.lock_static_sites(t, true, free).await.unwrap();
        assert!(one.lock_static_sites(t, false, short).await.is_err());
        drop((gc, elsewhere));
        one.lock_static_sites(t, false, free).await.unwrap();
    }

    /// The file usage of a tenant is the sum of its node sizes, and its member count leaves
    /// out guests (the quota of static sites, W2S-1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_storage_usage_counts_files_and_members(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let store = PgAppStore::new(pool.clone());
        assert_eq!(
            store.storage_usage(t).await.unwrap(),
            StorageUsage::default()
        );
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        for size in [1000_i64, 234] {
            sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, size_bytes, owner_id, \
                 created_kind, created_by, updated_kind, updated_by) \
                 select $1, $2, root_node_id, $3, 'file', $4, $5, 'user', $5, 'user', $5 \
                 from tenants where id = $2",
            )
            .bind(NodeId::new())
            .bind(t)
            .bind(format!("f{size}"))
            .bind(size)
            .bind(u.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        sqlx::query(
            "insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
             values ($1, $2, 'owner', 'user', $2)",
        )
        .bind(t)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let usage = store.storage_usage(t).await.unwrap();
        assert_eq!(usage.file_bytes, 1234);
        assert_eq!(usage.members, 1);
        // Another tenant's files are not counted.
        let (other, _) = pg_tenant(&pool).await;
        assert_eq!(store.storage_usage(other).await.unwrap().file_bytes, 0);
    }

    /// The live switch of one app is held across connections (processes) until the guard
    /// drops; another app is not held up (Kimi W-2s run 10b, 1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_live_switch_lock_serializes_one_app(pool: sqlx::PgPool) {
        use std::time::Duration;
        let (t, u) = pg_tenant(&pool).await;
        let (a, b) = (
            pg_app_node(&pool, t, u).await,
            pg_app_node(&pool, t, u).await,
        );
        // Two stores on one database, as two processes would have.
        let one = PgAppStore::new(pool.clone());
        let two = PgAppStore::new(pool.clone());
        let held = one
            .lock_live_switch(t, a, Duration::from_secs(30))
            .await
            .unwrap();
        let busy = two
            .lock_live_switch(t, a, Duration::from_millis(200))
            .await
            .err()
            .expect("the switch of the app is held");
        assert!(
            matches!(&busy, Error::Api(e) if e.code == crate::error::ErrorCode::Conflict),
            "{busy:?}"
        );
        let other = two
            .lock_live_switch(t, b, Duration::from_secs(30))
            .await
            .unwrap();
        drop(held);
        let again = two
            .lock_live_switch(t, a, Duration::from_secs(5))
            .await
            .unwrap();
        drop((other, again));
    }

    /// The live-switch lock takes no connection of the store pool (Kimi W-2s run 11, 3): with a
    /// store pool of one connection, a holder still does its store work, and many switches of
    /// different apps at once do not deadlock (the lock pool bounds them; the rest wait).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_live_switch_lock_needs_no_store_connection(pool: sqlx::PgPool) {
        use std::time::Duration;
        let (t, u) = pg_tenant(&pool).await;
        let one = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let store = PgAppStore::new(one);
        let a = pg_app_node(&pool, t, u).await;
        let held = store
            .lock_live_switch(t, a, Duration::from_secs(1))
            .await
            .unwrap();
        // The holder's own store work (a pool of one: the lock is not on it).
        store.get_app(t, a).await.unwrap();
        drop(held);
        let mut apps = Vec::new();
        for _ in 0..(crate::apps::store::postgres::LIVE_SWITCH_CONNECTIONS as usize + 3) {
            apps.push(pg_app_node(&pool, t, u).await);
        }
        let runs = apps.into_iter().map(|app| {
            let store = store.clone();
            async move {
                let held = store
                    .lock_live_switch(t, app, Duration::from_secs(10))
                    .await?;
                store.get_app(t, app).await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
                drop(held);
                Ok::<_, Error>(())
            }
        });
        let all = tokio::time::timeout(Duration::from_secs(30), futures::future::join_all(runs))
            .await
            .expect("the switches deadlocked");
        for r in all {
            r.unwrap();
        }
    }

    /// The slug of an app whose node was purged is retired at once, while the app row still
    /// waits for the provider's `purged` delivery (the node is a hidden tombstone; review
    /// W-2s, 1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_slug_of_a_purged_app_is_retired_at_once(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let slug = unique("purged");
        store
            .insert_app(&ctx(t, u), app(n, &slug))
            .await
            .unwrap()
            .unwrap();
        let other = NodeId::new();
        assert_eq!(
            store.slug_state(t, &slug, other).await.unwrap(),
            SlugState::InUse(n)
        );
        // A trashed app (not purged) still holds its slug.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update nodes set trash_root = id, trashed_at = now() where tenant_id = $1 and id = $2",
        )
        .bind(t)
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.slug_state(t, &slug, other).await.unwrap(),
            SlugState::InUse(n)
        );
        // The purge makes it a tombstone: under the root, with the root as its trash root.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update nodes set parent_id = r.id, trash_root = r.id from nodes r \
             where nodes.tenant_id = $1 and nodes.id = $2 and r.tenant_id = $1 \
             and r.parent_id is null",
        )
        .bind(t)
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.slug_state(t, &slug, other).await.unwrap(),
            SlugState::Retired
        );
        // The same node gets its slug back (a restore is not possible, but the rule holds).
        assert_eq!(
            store.slug_state(t, &slug, n).await.unwrap(),
            SlugState::Free
        );
    }

    /// The chunk garbage collection reads the chunk lists of app releases (`app_release_v1`)
    /// and of previews that have not ended, and frees the chunks of an expired preview (card
    /// W-2s, P-60; the mutation `apps-deploy-gc-ignores-releases` drops the release lists).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_gc_keeps_release_chunks_and_frees_ended_previews(pool: sqlx::PgPool) {
        use crate::blobs::{BlobStore, ChunkRef, ContentSigner, Hash, Manifest, ManifestFormat};
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("gc")))
            .await
            .unwrap()
            .unwrap();
        let blobs = Arc::new(crate::blobs::memory::MemoryBlobStore::default());
        let mut hashes = Vec::new();
        for name in ["release", "ready", "expired"] {
            let data = format!("{name} archive {}", Uuid::now_v7());
            let h = Hash::of(data.as_bytes());
            blobs
                .put_chunk(t, h, bytes::Bytes::from(data.clone()))
                .await
                .unwrap();
            hashes.push((h, data.len() as u32));
        }
        // The chunk rows come from the store, with each deployment (review W-2s, 3): no row
        // is written by hand here.
        let rows = |(h, size): (Hash, u32)| vec![ChunkRef { hash: h, size }];
        let list = |(h, size): (Hash, u32)| {
            Manifest {
                format: ManifestFormat::ChunksV1,
                chunking: "fastcdc-2020-16k-32k-64k".into(),
                chunks: vec![ChunkRef { hash: h, size }],
                size: u64::from(size),
                content_hash: h,
            }
            .encode()
        };
        // A release: its version names the archive. The deployment row's own list is emptied,
        // so only the version keeps the chunk (as after the row is gone).
        let mut r = deployment(n, Environment::Live, DeploymentState::Live);
        r.archive.chunks = list(hashes[0]);
        r.new_chunks = rows(hashes[0]);
        let released = store
            .release(
                &c,
                r,
                Release {
                    kind: ReleaseKind::Publish,
                    expected_live: None,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied: 0,
                    rollback: None,
                },
            )
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("update app_deployments set archive_chunks = ''::bytea where id = $1")
            .bind(released.deployment.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // A ready preview and an expired one.
        let mut ready = deployment(n, Environment::Preview, DeploymentState::Ready);
        ready.archive.chunks = list(hashes[1]);
        ready.new_chunks = rows(hashes[1]);
        store.insert_deployment(&c, ready).await.unwrap();
        let mut gone = deployment(n, Environment::Preview, DeploymentState::Ready);
        gone.archive.chunks = list(hashes[2]);
        gone.new_chunks = rows(hashes[2]);
        let gone = store.insert_deployment(&c, gone).await.unwrap();
        assert!(
            store
                .set_deployment_state(t, gone.id, DeploymentState::Expired)
                .await
                .unwrap()
        );
        let authz: Arc<dyn crate::authz::Authz> =
            Arc::new(crate::authz::memory::MemoryAuthz::default());
        let nodes = Arc::new(crate::nodes::memory::MemoryNodeStore::new(
            authz.clone(),
            Arc::new(MemoryJournal::default()),
        ));
        let content = crate::blobs::postgres::PgContentStore::new(
            pool.clone(),
            authz,
            nodes,
            blobs.clone(),
            ContentSigner::random(),
        );
        let report = content
            .collect_garbage(t, time::Duration::ZERO)
            .await
            .unwrap();
        let recorded: i64 = {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            let n = sqlx::query_scalar("select count(*) from chunks where tenant_id = $1")
                .bind(t)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            n
        };
        assert_eq!(
            recorded, 2,
            "the expired preview's row is gone, the others stay"
        );
        assert_eq!(report.deleted, 1, "{report:?}");
        let have = blobs
            .has_chunks(t, &[hashes[0].0, hashes[1].0, hashes[2].0])
            .await
            .unwrap();
        assert_eq!(have, [true, true, false]);
    }

    /// A transaction as the system (no tenant filter of row-level security).
    async fn pg_system(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// A version of `node` made 3 years ago (past every plan's retention), unnamed.
    async fn pg_old_version(
        pool: &sqlx::PgPool,
        t: TenantId,
        u: UserId,
        node: NodeId,
        encoding: &str,
        manifest: &[u8],
    ) -> VersionId {
        let at = time::OffsetDateTime::now_utc() - time::Duration::days(3 * 365);
        pg_version_at(pool, t, u, node, encoding, manifest, at).await
    }

    /// An unnamed version of `node` made at `at`.
    async fn pg_version_at(
        pool: &sqlx::PgPool,
        t: TenantId,
        u: UserId,
        node: NodeId,
        encoding: &str,
        manifest: &[u8],
        at: time::OffsetDateTime,
    ) -> VersionId {
        let v = VersionId::new();
        let hash = crate::blobs::Hash::of(manifest);
        let mut tx = pg_system(pool).await;
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, actor_kind, actor, created_at) values ($1, $2, $3, $4, $5, $6, $7, \
             'user', $8, $9)",
        )
        .bind(v)
        .bind(t)
        .bind(node)
        .bind(manifest)
        .bind(encoding)
        .bind(manifest.len() as i64)
        .bind(hash.0.to_vec())
        .bind(u.0)
        .bind(at)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        v
    }

    /// Runs content maintenance of the tenant once; it must not fail.
    async fn pg_maintain(pool: &sqlx::PgPool, t: TenantId) {
        let authz: Arc<dyn crate::authz::Authz> =
            Arc::new(crate::authz::memory::MemoryAuthz::default());
        let nodes = Arc::new(crate::nodes::memory::MemoryNodeStore::new(
            authz.clone(),
            Arc::new(MemoryJournal::default()),
        ));
        let content = crate::blobs::postgres::PgContentStore::new(
            pool.clone(),
            authz,
            nodes,
            Arc::new(crate::blobs::memory::MemoryBlobStore::default()),
            crate::blobs::ContentSigner::random(),
        );
        content
            .maintain(t, crate::blobs::gc::DEFAULT_GRACE)
            .await
            .expect("maintenance must not stop on a version that another row names");
    }

    /// Which of `ids` still exist, sorted.
    async fn pg_versions_left(pool: &sqlx::PgPool, t: TenantId, ids: &[VersionId]) -> Vec<Uuid> {
        let mut tx = pg_system(pool).await;
        let left: Vec<Uuid> = sqlx::query_scalar(
            "select id from versions where tenant_id = $1 and id = any($2) order by id",
        )
        .bind(t)
        .bind(ids.iter().map(|v| v.0).collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        left
    }

    fn sorted(ids: &[VersionId]) -> Vec<Uuid> {
        let mut v: Vec<Uuid> = ids.iter().map(|v| v.0).collect();
        v.sort();
        v
    }

    /// Content maintenance keeps app releases (card APPS-STG): on staging, the pass of a tenant
    /// with a live node22 app stopped every hour on the foreign key
    /// `app_deployments_tenant_id_version_id_fkey`, because an app node also has a typed
    /// manifest version and the release of an earlier publish was past retention. A release
    /// that no deployment names any more stays too (the rollback list, card W-2s); an old
    /// version that nothing names is still removed. The mutations
    /// `blobs-maintenance-prunes-app-releases` and `blobs-maintenance-prunes-referenced-versions`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_maintenance_keeps_a_deployed_release_past_retention(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("keep")))
            .await
            .unwrap()
            .unwrap();
        let release = |expected_live| Release {
            kind: ReleaseKind::Publish,
            expected_live,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        // Unnamed releases (a label would keep them anyway), with an empty archive list (no
        // chunk to collect).
        let live = || {
            let mut d = deployment(n, Environment::Live, DeploymentState::Live);
            d.label = None;
            d.archive.chunks = Vec::new();
            d
        };
        let r1 = store.release(&c, live(), release(None)).await.unwrap();
        let r2 = store
            .release(&c, live(), release(Some(r1.deployment.id)))
            .await
            .unwrap();
        assert!(r1.version.label.is_none() && r2.version.label.is_none());
        // A release that no deployment names, and a typed manifest version that nothing names.
        let orphan = pg_old_version(
            &pool,
            t,
            u,
            n,
            "app_release_v1",
            br#"{"archive":{"chunks":""}}"#,
        )
        .await;
        let (bytes, _) = crate::nodes::typed_manifest_bytes(&serde_json::json!({"old": 1}));
        let loose = pg_old_version(&pool, t, u, n, "typed_manifest_v1", &bytes).await;
        let mut tx = pg_system(&pool).await;
        // Both releases are far past any plan's retention.
        sqlx::query(
            "update versions set created_at = now() - interval '3 years' \
             where tenant_id = $1 and id = any($2)",
        )
        .bind(t)
        .bind(vec![r1.version.id.0, r2.version.id.0])
        .execute(&mut *tx)
        .await
        .unwrap();
        // The precondition of the staging failure: the releases are not the node's head.
        let head: Option<Uuid> =
            sqlx::query_scalar("select head_version from nodes where tenant_id = $1 and id = $2")
                .bind(t)
                .bind(n)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        assert!(head.is_some());
        assert_ne!(head, Some(r1.version.id.0));
        assert_ne!(head, Some(r2.version.id.0));

        pg_maintain(&pool, t).await;

        let all = [r1.version.id, r2.version.id, orphan, loose];
        assert_eq!(
            pg_versions_left(&pool, t, &all).await,
            sorted(&[r1.version.id, r2.version.id, orphan]),
            "the releases stay, the loose old version goes"
        );
    }

    /// Content maintenance keeps the versions that a typed node (desired, observed) and a
    /// confirmed database column name (card APPS-STG, review of Kimi): each would break its
    /// foreign key and stop the tenant's pass. An unnamed old version of the same node goes. A
    /// held version does not take a thinning bucket: an unnamed version of the same day, inside
    /// retention, stays (second review of Kimi). A version named by a row about another node
    /// stays too (the candidate guard). The mutations `blobs-maintenance-holds-no-node-references`
    /// and `blobs-maintenance-prunes-referenced-versions`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_maintenance_keeps_referenced_versions(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let manifest = |k: &str| crate::nodes::typed_manifest_bytes(&serde_json::json!({ k: 1 })).0;
        let desired = pg_old_version(&pool, t, u, n, "typed_manifest_v1", &manifest("d")).await;
        // The observed version and an unnamed one, 20 days old, in the same day (one thinning
        // bucket), the observed one newer.
        let day = time::OffsetDateTime::now_utc().replace_time(time::Time::MIDNIGHT)
            - time::Duration::days(20);
        let same_day = pg_version_at(
            &pool,
            t,
            u,
            n,
            "typed_manifest_v1",
            &manifest("s"),
            day + time::Duration::hours(1),
        )
        .await;
        let observed = pg_version_at(
            &pool,
            t,
            u,
            n,
            "typed_manifest_v1",
            &manifest("o"),
            day + time::Duration::hours(2),
        )
        .await;
        let confirmed = pg_old_version(&pool, t, u, n, "typed_manifest_v1", &manifest("c")).await;
        let loose = pg_old_version(&pool, t, u, n, "typed_manifest_v1", &manifest("l")).await;
        // A version of this node that a row about another node names (the candidate guard).
        let cross = pg_old_version(&pool, t, u, n, "typed_manifest_v1", &manifest("x")).await;
        let other = pg_app_node(&pool, t, u).await;
        let mut tx = pg_system(&pool).await;
        sqlx::query(
            "update typed_nodes set observed_version = $3 where tenant_id = $1 and node_id = $2",
        )
        .bind(t)
        .bind(other)
        .bind(cross)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "update typed_nodes set desired_version = $3, observed_version = $4 \
             where tenant_id = $1 and node_id = $2",
        )
        .bind(t)
        .bind(n)
        .bind(desired)
        .bind(observed)
        .execute(&mut *tx)
        .await
        .unwrap();
        // The node is reused as a database here: database_columns needs a databases row.
        sqlx::query(
            "insert into databases (tenant_id, node_id, engine, engine_version, cluster, \
             engine_name, extensions, size_bytes) values ($1, $2, 'postgres', '17', 'dev', $3, \
             '{}', 0)",
        )
        .bind(t)
        .bind(n)
        .bind(format!("d_{}", &Uuid::now_v7().simple().to_string()[16..]))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into database_columns (tenant_id, node_id, schema_name, table_name, \
             column_name, data_type, unconfirmed_reason, confirmed_version) \
             values ($1, $2, 'public', 'plants', 'name', 'text', 'new', $3)",
        )
        .bind(t)
        .bind(n)
        .bind(confirmed)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();

        pg_maintain(&pool, t).await;

        assert_eq!(
            pg_versions_left(
                &pool,
                t,
                &[desired, observed, confirmed, loose, same_day, cross]
            )
            .await,
            sorted(&[desired, observed, confirmed, same_day, cross]),
            "the named versions and the unnamed one of the held one's day stay, the old loose one goes"
        );
    }

    /// Content maintenance keeps the source versions of kept deployments (card APP-HEAL,
    /// backlog T-286): the file version a release names as its `file` source, and the file
    /// version an open preview packed from a folder (`source_files`). The source of an ended
    /// preview is a record only, and an old version nothing names goes. The mutations
    /// `blobs-maintenance-holds-no-file-sources` and `blobs-maintenance-holds-no-folder-sources`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_maintenance_keeps_the_sources_of_kept_deployments(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        // The source file node (any node with versions).
        let src = pg_app_node(&pool, t, u).await;
        let manifest = |k: &str| crate::nodes::typed_manifest_bytes(&serde_json::json!({ k: 1 })).0;
        let of_release =
            pg_old_version(&pool, t, u, src, "typed_manifest_v1", &manifest("r")).await;
        let of_preview =
            pg_old_version(&pool, t, u, src, "typed_manifest_v1", &manifest("p")).await;
        let of_ended = pg_old_version(&pool, t, u, src, "typed_manifest_v1", &manifest("e")).await;
        let loose = pg_old_version(&pool, t, u, src, "typed_manifest_v1", &manifest("l")).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("sources")))
            .await
            .unwrap()
            .unwrap();
        // A release whose source is one version of the file.
        let mut live = deployment(n, Environment::Live, DeploymentState::Live);
        live.archive.chunks = Vec::new();
        live.source = DeploymentSource {
            kind: "file".into(),
            node_id: Some(src),
            version_id: Some(of_release),
            files: None,
        };
        store
            .release(
                &c,
                live,
                Release {
                    kind: ReleaseKind::Publish,
                    expected_live: None,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied: 0,
                    rollback: None,
                },
            )
            .await
            .unwrap();
        // A folder preview that is open, and one that ended, each with a packed file version.
        let folder = |v: VersionId, state: DeploymentState| {
            let mut d = deployment(n, Environment::Preview, state);
            d.archive.chunks = Vec::new();
            d.source = DeploymentSource {
                kind: "folder".into(),
                node_id: Some(NodeId::new()),
                version_id: None,
                files: Some(vec![
                    SourceFile {
                        node_id: NodeId::new(),
                        version_id: VersionId::new(),
                        path: "other.js".into(),
                    },
                    SourceFile {
                        node_id: src,
                        version_id: v,
                        path: "server.js".into(),
                    },
                ]),
            };
            d
        };
        store
            .insert_deployment(&c, folder(of_preview, DeploymentState::Ready))
            .await
            .unwrap();
        store
            .insert_deployment(&c, folder(of_ended, DeploymentState::Expired))
            .await
            .unwrap();

        pg_maintain(&pool, t).await;

        assert_eq!(
            pg_versions_left(&pool, t, &[of_release, of_preview, of_ended, loose]).await,
            sorted(&[of_release, of_preview]),
            "the sources of the release and of the open preview stay; the ended preview's and \
             the loose one go"
        );
    }

    /// The gap between the read of a source and the insert of its deployment (card APP-HEAL,
    /// Kimi review): an insert whose source version is gone, or is being deleted, writes
    /// nothing; and maintenance that met an insert in progress waits for it and then keeps the
    /// version. The mutation `blobs-maintenance-misses-a-new-source`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_deployment_never_names_a_pruned_source(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let src = pg_app_node(&pool, t, u).await;
        let manifest = crate::nodes::typed_manifest_bytes(&serde_json::json!({ "s": 1 })).0;
        let version = pg_old_version(&pool, t, u, src, "typed_manifest_v1", &manifest).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("gap")))
            .await
            .unwrap()
            .unwrap();
        let preview = |v: VersionId| {
            let mut d = deployment(n, Environment::Preview, DeploymentState::Running);
            d.archive.chunks = Vec::new();
            d.source = DeploymentSource {
                kind: "file".into(),
                node_id: Some(src),
                version_id: Some(v),
                files: None,
            };
            d
        };
        // A version that is gone.
        let refused = preview(VersionId::new());
        let id = refused.id;
        assert!(
            store
                .insert_deployment_of_source(&c, refused)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.get_deployment(t, n, id).await.unwrap().is_none());
        // A version that a pass deletes now (it holds the row): refused at once, no wait.
        let mut pass = pg_system(&pool).await;
        sqlx::query("select id from versions where tenant_id = $1 and id = $2 for update")
            .bind(t)
            .bind(version)
            .execute(&mut *pass)
            .await
            .unwrap();
        assert!(
            store
                .insert_deployment_of_source(&c, preview(version))
                .await
                .unwrap()
                .is_none()
        );
        pass.rollback().await.unwrap();
        // An insert in progress: it holds its key share lock, and its row is not visible yet
        // (here an open preview that takes the version as its source).
        let row = store
            .insert_deployment(&c, {
                let mut d = preview(version);
                d.source.version_id = None;
                d
            })
            .await
            .unwrap();
        let mut insert = pg_system(&pool).await;
        sqlx::query("select id from versions where tenant_id = $1 and id = $2 for key share")
            .bind(t)
            .bind(version)
            .execute(&mut *insert)
            .await
            .unwrap();
        sqlx::query(
            "update app_deployments set source_version_id = $3 where tenant_id = $1 and id = $2",
        )
        .bind(t)
        .bind(row.id)
        .bind(version)
        .execute(&mut *insert)
        .await
        .unwrap();
        let maintain = {
            let pool = pool.clone();
            tokio::spawn(async move { pg_maintain(&pool, t).await })
        };
        // Maintenance waits for the insert.
        let mut waits = false;
        for _ in 0..1000 {
            waits = sqlx::query_scalar(
                "select exists (select 1 from pg_stat_activity where datname = current_database() \
                 and wait_event_type = 'Lock')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waits {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            waits,
            "maintenance waits for the insert that names the version"
        );
        insert.commit().await.unwrap();
        maintain.await.unwrap();
        assert_eq!(
            pg_versions_left(&pool, t, &[version]).await,
            sorted(&[version]),
            "the version the new deployment names stays"
        );
        assert!(
            store
                .insert_deployment_of_source(&c, preview(version))
                .await
                .unwrap()
                .is_some()
        );
    }

    /// No rebuild of a lost image begins for an app in the trash (card APP-HEAL): its purge may
    /// come at any time, and the image would outlive the app.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_trashed_app_begins_no_image_heal(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("trashheal")))
            .await
            .unwrap()
            .unwrap();
        let old = format!("sha256:{}", "a".repeat(64));
        let mut live = deployment(n, Environment::Live, DeploymentState::Live);
        live.archive.chunks = Vec::new();
        live.image_digest = Some(old.clone());
        let row = store.insert_deployment(&c, live).await.unwrap();
        let trash = |on: bool| {
            let pool = pool.clone();
            async move {
                let mut tx = pg_system(&pool).await;
                sqlx::query(
                    "update nodes set trashed_at = case when $3 then now() end, \
                     trash_root = case when $3 then id end \
                     where tenant_id = $1 and id = $2",
                )
                .bind(t)
                .bind(n)
                .bind(on)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }
        };
        let bound = crate::apps::image_heal::heal_bound();
        trash(true).await;
        assert_eq!(
            store
                .begin_image_heal(t, n, row.id, HealTrigger::Sweep, &old, bound, 5)
                .await
                .unwrap(),
            HealBegin::Changed
        );
        trash(false).await;
        assert!(matches!(
            store
                .begin_image_heal(t, n, row.id, HealTrigger::Sweep, &old, bound, 5)
                .await
                .unwrap(),
            HealBegin::Started(_)
        ));
    }

    /// A rebuild whose claim ran out ends `source_gone` while another one begins (Kimi review 2
    /// of APP-HEAL): the begin waits for that end and reads it, so no rebuild begins again and
    /// the end is not lost.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_a_begin_waits_for_the_end_of_the_last_heal(pool: sqlx::PgPool) {
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let store = PgAppStore::new(pool.clone());
        let c = ctx(t, u);
        store
            .insert_app(&c, app(n, &unique("healrace")))
            .await
            .unwrap()
            .unwrap();
        let old = format!("sha256:{}", "a".repeat(64));
        let mut live = deployment(n, Environment::Live, DeploymentState::Live);
        live.archive.chunks = Vec::new();
        live.image_digest = Some(old.clone());
        let row = store.insert_deployment(&c, live).await.unwrap();
        let bound = crate::apps::image_heal::heal_bound();
        let expired = HealBound {
            lease: std::time::Duration::ZERO,
            ..bound
        };
        let HealBegin::Started(first) = store
            .begin_image_heal(t, n, row.id, HealTrigger::Start, &old, expired, 5)
            .await
            .unwrap()
        else {
            panic!("a rebuild begins");
        };
        // The end of the first rebuild, not committed yet (as `end_image_heal` writes it).
        let mut end = pg_system(&pool).await;
        sqlx::query(
            "update app_image_heals set state = 'source_gone', reason = 'source_gone', \
             ended_at = now() where tenant_id = $1 and id = $2 and claim_token = $3 \
             and state = 'running'",
        )
        .bind(t)
        .bind(first.id)
        .bind(first.claim_token)
        .execute(&mut *end)
        .await
        .unwrap();
        let begin = {
            let (store, old, id) = (PgAppStore::new(pool.clone()), old.clone(), row.id);
            tokio::spawn(async move {
                store
                    .begin_image_heal(t, n, id, HealTrigger::Sweep, &old, bound, 5)
                    .await
            })
        };
        let mut waits = false;
        for _ in 0..1000 {
            waits = sqlx::query_scalar(
                "select exists (select 1 from pg_stat_activity where datname = current_database() \
                 and wait_event_type = 'Lock')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waits {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(waits, "the begin waits for the end of the last rebuild");
        end.commit().await.unwrap();
        match begin.await.unwrap().unwrap() {
            HealBegin::SourceGone(h) => assert_eq!(h.id, first.id),
            other => panic!("source_gone is read, got {other:?}"),
        }
        let heals = store.image_heals(t, row.id).await.unwrap();
        assert_eq!(heals.len(), 1);
        assert_eq!(heals[0].state, HealState::SourceGone);
    }

    /// Every foreign key to `versions` is one that content maintenance knows, column by
    /// column (card APPS-STG): a column in `blobs::postgres::VERSION_REFERENCES` is probed by
    /// the candidate guard of `prune`, which is built from that list, and the columns of
    /// `VERSION_REFERENCES_HANDLED_BY_PRUNE` are handled by `prune` itself. A new foreign key to
    /// `versions` fails here until it is in one of the two lists, or maintenance would stop on
    /// it again. Every foreign key must pair its column with `tenant_id`, as the guard's arms
    /// do.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_maintenance_knows_every_reference_to_a_version(pool: sqlx::PgPool) {
        let fks: Vec<(String, Vec<String>, Vec<String>)> = sqlx::query_as(
            "select c.conrelid::regclass::text, \
               array(select a.attname::text from unnest(c.conkey) with ordinality k(n, o) \
                     join pg_attribute a on a.attrelid = c.conrelid and a.attnum = k.n \
                     order by k.o), \
               array(select a.attname::text from unnest(c.confkey) with ordinality k(n, o) \
                     join pg_attribute a on a.attrelid = c.confrelid and a.attnum = k.n \
                     order by k.o) \
             from pg_constraint c where c.contype = 'f' and c.confrelid = 'versions'::regclass",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let mut got: Vec<(String, String)> = Vec::new();
        for (table, from, to) in fks {
            let pairs: Vec<(&str, &str)> = from
                .iter()
                .map(String::as_str)
                .zip(to.iter().map(String::as_str))
                .collect();
            assert_eq!(
                pairs.len(),
                2,
                "{table} {from:?}: one column next to tenant_id"
            );
            assert!(
                pairs.contains(&("tenant_id", "tenant_id")),
                "{table} {from:?}: the foreign key stays inside the tenant"
            );
            let (column, _) = pairs
                .iter()
                .find(|(f, _)| *f != "tenant_id")
                .copied()
                .unwrap();
            assert!(
                pairs.contains(&(column, "id")),
                "{table} {from:?}: the column names versions.id"
            );
            got.push((table, column.to_owned()));
        }
        got.sort();
        let mut want: Vec<(String, String)> = crate::blobs::postgres::VERSION_REFERENCES
            .iter()
            .chain(crate::blobs::postgres::VERSION_REFERENCES_HANDLED_BY_PRUNE)
            .map(|(t, c)| ((*t).to_owned(), (*c).to_owned()))
            .collect();
        want.sort();
        assert_eq!(got, want);
    }

    /// Card PUBLISH-2 (second review): as many releases as there are live switches hold their
    /// records at the same time, each under its switch. None of them reads its record as lost.
    #[sqlx::test(migrations = "../../migrations")]
    async fn every_release_under_a_live_switch_holds_its_record(pool: sqlx::PgPool) {
        use crate::apps::deployments::runs::RunGuard;
        use std::time::Duration;
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        let s = h.store.clone();
        let (a, ua) = h.tenant().await;
        let ca = ctx(a, ua);
        let mut switches = Vec::new();
        let mut guards = Vec::new();
        for _ in 0..crate::apps::store::postgres::LIVE_SWITCH_CONNECTIONS {
            let n = h.app_node(a, ua).await;
            s.insert_app(&ca, app(n, &unique("busy-run")))
                .await
                .unwrap()
                .unwrap();
            switches.push(
                s.lock_live_switch(a, n, Duration::from_secs(5))
                    .await
                    .unwrap(),
            );
            let d = Uuid::now_v7();
            s.begin_release_run(
                &ca,
                NewReleaseRun {
                    trash_seq: 0,
                    app_node_id: n,
                    deployment_id: d,
                    regrant_live: None,
                    migrations: Vec::new(),
                    targets: Default::default(),
                },
            )
            .await
            .unwrap();
            let store: std::sync::Arc<dyn AppStore> = std::sync::Arc::new(s.clone());
            guards.push(RunGuard::new(store, a, RunFence::of_release(d)));
        }
        // All at once, and each stays held (a restore) while the others ask.
        let held = futures::future::join_all(guards.iter().map(|g| g.hold())).await;
        let got: Vec<bool> = held.iter().map(Option::is_some).collect();
        assert_eq!(got, vec![true; switches.len()]);
        drop(held);
        // And again, one hold after the other.
        for g in &guards {
            assert!(g.holds().await);
        }
    }

    /// Card PUBLISH-2 (Kimi r9, 1): while a release holds its record (it restores a database), nobody
    /// takes the record over, ends it or begins a newer release. After that they do.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_held_release_run_is_not_taken(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let n = h.app_node(a, ua).await;
        let ca = ctx(a, ua);
        s.insert_app(&ca, app(n, &unique("held-run")))
            .await
            .unwrap()
            .unwrap();
        let run = |d: Uuid| NewReleaseRun {
            trash_seq: 0,
            app_node_id: n,
            deployment_id: d,
            regrant_live: None,
            migrations: Vec::new(),
            targets: Default::default(),
        };
        let (d1, d2) = (Uuid::now_v7(), Uuid::now_v7());
        s.begin_release_run(&ca, run(d1)).await.unwrap();
        let mine = RunFence::of_release(d1);
        let held = s.hold_release_run(a, mine).await.unwrap();
        assert!(held.is_some());
        let (disown, take, end, begin) = tokio::join!(
            s.disown_release_runs(a, n, 1),
            s.take_release_run(a, d1),
            s.end_release_run(a, n, None),
            s.begin_release_run(&ca, run(d2)),
        );
        assert!(disown.is_err() && take.is_err() && end.is_err() && begin.is_err());
        let still = s.release_run(a, d1).await.unwrap().unwrap();
        assert_eq!(still.fence(), mine);
        assert!(s.release_run(a, d2).await.unwrap().is_none());
        drop(held);
        assert!(s.take_release_run(a, d1).await.unwrap().is_some());
        assert!(s.hold_release_run(a, mine).await.unwrap().is_none());
    }

    /// Card IMAGE-LIFE (Kimi round 1): a request for an old version that is written while a sweep
    /// marks it wins: the mark waits for it and leaves the version alone.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_request_that_is_being_written_keeps_its_version(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let n = h.app_node(a, ua).await;
        s.insert_app(&c, app(n, &unique("fence")))
            .await
            .unwrap()
            .unwrap();
        let mut releases = Vec::new();
        for i in 1..=2 {
            let mut d = deployment(n, Environment::Live, DeploymentState::Live);
            d.archive.content_hash = [i; 32];
            releases.push(s.insert_deployment(&c, d).await.unwrap().id);
        }
        let old = releases[0];
        let mut asked = new_approval(n, old);
        let now = crate::now();
        asked.expires_at = now + time::Duration::milliseconds(1);
        let (row, _) = s.request_app_approval(&c, asked, 10, now).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        // The request as `request_app_approval` writes it, before its commit: the row of the version,
        // then the approval.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        sqlx::query("select 1 from app_deployments where tenant_id = $1 and id = $2 for share")
            .bind(a)
            .bind(old)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update app_approvals set expires_at = now() + interval '1 hour' \
             where tenant_id = $1 and id = $2",
        )
        .bind(a)
        .bind(row.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        let store = PgAppStore::new(pool.clone());
        let mark = tokio::spawn(async move { store.mark_versions_reclaimed(a, &[old]).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!mark.is_finished(), "the mark waits for the request");
        tx.commit().await.unwrap();
        assert_eq!(mark.await.unwrap().unwrap(), Vec::<Uuid>::new());

        // The other way round: the request waits for the mark, and is refused.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        sqlx::query("update app_approvals set expires_at = now() where tenant_id = $1")
            .bind(a)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        sqlx::query(
            "update app_deployments set artifacts_reclaimed_at = now() \
             where tenant_id = $1 and id = $2",
        )
        .bind(a)
        .bind(old)
        .execute(&mut *tx)
        .await
        .unwrap();
        let store = PgAppStore::new(pool.clone());
        let ask = tokio::spawn(async move {
            let asked = new_approval(n, old);
            store
                .request_app_approval(&ctx(a, ua), asked, 10, crate::now())
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!ask.is_finished(), "the request waits for the mark");
        tx.commit().await.unwrap();
        let e = ask.await.unwrap().unwrap_err().to_api();
        assert_eq!(e.details.unwrap()["reason"], "version_reclaimed");
    }

    /// Card IMAGE-LIFE (Kimi's second review of the fixes, 1): a server of the release before moves only
    /// one release of a version to the rebuilt image, and records the rebuild as it always did. The
    /// version still counts once.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_rebuild_of_the_release_before_splits_no_version(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let n = h.app_node(a, ua).await;
        s.insert_app(&c, app(n, &unique("mixed")))
            .await
            .unwrap()
            .unwrap();
        let digest = |i: usize| format!("sha256:{i:064x}");
        let newest = KEPT_RELEASES + 1;
        let mut releases = Vec::new();
        for content in (1..=newest).chain([newest - 1, newest]) {
            let mut d = deployment(n, Environment::Live, DeploymentState::Live);
            d.manifest = Some(serde_json::json!({ "runtime": "node22" }));
            d.image_digest = Some(digest(content));
            releases.push(s.insert_deployment(&c, d).await.unwrap().id);
        }
        let live = *releases.last().unwrap();
        let bound = crate::apps::image_heal::heal_bound();
        let HealBegin::Started(heal) = s
            .begin_image_heal(a, n, live, HealTrigger::Start, &digest(newest), bound, 5)
            .await
            .unwrap()
        else {
            panic!("a rebuild begins");
        };
        // `replace_image_digest` of the release before.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        sqlx::query(
            "update app_deployments set image_digest = $3 where tenant_id = $1 and id = $2",
        )
        .bind(a)
        .bind(live)
        .bind(digest(901))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let hour = std::time::Duration::from_secs(3600);
        let clock = ImageClock {
            grace: hour,
            drain: hour,
        };
        let one_version = async || {
            let rows = s.image_deployments(a, Some(n), clock).await.unwrap();
            assert_eq!(rows.len(), releases.len());
            assert!(rows.iter().all(|r| r.keep && !r.old_release));
        };
        // Also when that server stops here.
        one_version().await;
        // Or stopped here before the trigger was there: the migration reads the audit entry.
        let ran_before = "update app_image_heals set moved_to = null where tenant_id = $1";
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        let done = sqlx::query(ran_before).bind(a).execute(&mut *tx).await;
        assert_eq!(done.unwrap().rows_affected(), 1);
        let actor = crate::apps::rollback::app_actor_context(a, n);
        let entry = super::super::image_rebuilt_entry(&heal, &digest(901), &[live]);
        crate::audit::postgres::record_in(&mut tx, &actor, entry)
            .await
            .unwrap();
        // The clock of that server was behind.
        let behind = "update audit set at = at - interval '3 days' where tenant_id = $1";
        let done = sqlx::query(behind).bind(a).execute(&mut *tx).await;
        assert_eq!(done.unwrap().rows_affected(), 1);
        tx.commit().await.unwrap();
        let migration = include_str!("../../../../../migrations/0092_app_release_order.sql");
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        one_version().await;
        let (token, new) = (heal.claim_token, digest(901));
        let ended = s.end_image_heal(a, heal.id, token, HealState::Done, Some(&new), None);
        assert!(ended.await.unwrap());
        one_version().await;
    }

    /// Card IMAGE-LIFE (Kimi round 1): the clocks of two servers differ. A release comes after the
    /// one it replaces also when the server that made that one was ahead.
    #[sqlx::test(migrations = "../../migrations")]
    async fn releases_keep_their_order_when_the_clocks_of_servers_differ(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let n = h.app_node(a, ua).await;
        s.insert_app(&c, app(n, &unique("clocks")))
            .await
            .unwrap()
            .unwrap();
        let release = || deployment(n, Environment::Live, DeploymentState::Live);
        let ahead = s.insert_deployment(&c, release()).await.unwrap();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        let done = sqlx::query(
            "update app_deployments set created_at = now() + interval '1 hour' where id = $1",
        )
        .bind(ahead.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(done.rows_affected(), 1);
        let ahead = s.get_deployment(a, n, ahead.id).await.unwrap().unwrap();
        let next = s.insert_deployment(&c, release()).await.unwrap();
        assert!(next.created_at > ahead.created_at);
        assert_eq!(next.published_at, Some(next.created_at));
        assert!(next.created_at < ahead.created_at + time::Duration::seconds(1));
        // A preview has the time of its server.
        let preview = deployment(n, Environment::Preview, DeploymentState::Ready);
        let preview = s.insert_deployment(&c, preview).await.unwrap();
        assert!(preview.created_at < ahead.created_at);
        assert_eq!(preview.published_at, None);
    }

    /// Backlog T-569: a server whose clock runs ahead does not give a release a time in the future.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_release_is_never_ahead_of_the_database(pool: sqlx::PgPool) {
        let mut conn = pool.acquire().await.unwrap();
        let now = crate::now();
        let hour = time::Duration::hours(1);
        let ahead = super::super::postgres::not_ahead(&mut conn, now + hour).await;
        assert!(ahead.unwrap() < now + time::Duration::minutes(5));
        let behind = super::super::postgres::not_ahead(&mut conn, now - hour).await;
        // The database keeps microseconds.
        let lost = (now - hour) - behind.unwrap();
        assert!(lost.abs() < time::Duration::milliseconds(1), "{lost}");

        // The two ways to a release, with a database clock that is an hour behind this server.
        sqlx::raw_sql(
            "create schema behind; create function behind.clock_timestamp() returns timestamptz \
             language sql as $$ select pg_catalog.clock_timestamp() - interval '1 hour' $$",
        )
        .execute(&pool)
        .await
        .unwrap();
        let options = pool.connect_options().as_ref().clone();
        let options = options.options([("search_path", "behind,public,pg_catalog")]);
        let behind = sqlx::PgPool::connect_with(options).await.unwrap();
        let h = Pg {
            store: PgAppStore::new(behind.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let limit = crate::now() - time::Duration::minutes(55);
        for direct in [true, false] {
            let n = h.app_node(a, ua).await;
            let new = app(n, &unique("ahead"));
            s.insert_app(&c, new).await.unwrap().unwrap();
            let live = deployment(n, Environment::Live, DeploymentState::Live);
            let row = if direct {
                s.insert_deployment(&c, live).await.unwrap()
            } else {
                let publish = Release {
                    kind: ReleaseKind::Publish,
                    expected_live: None,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied: 0,
                    rollback: None,
                };
                s.release(&c, live, publish).await.unwrap().deployment
            };
            assert!(row.created_at < limit, "{direct}: {}", row.created_at);
            assert_eq!(row.published_at, Some(row.created_at));
            // A preview has the time of its server.
            let preview = deployment(n, Environment::Preview, DeploymentState::Ready);
            let preview = s.insert_deployment(&c, preview).await.unwrap();
            assert!(preview.created_at > limit);
        }
        behind.close().await;
    }

    /// Card IMAGE-LIFE (Kimi round 4): the migration puts the releases that are there already in the
    /// order of the journal. A release in order keeps its time.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_migration_orders_the_releases_that_are_there(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let c = ctx(a, ua);
        let n = h.app_node(a, ua).await;
        s.insert_app(&c, app(n, &unique("before")))
            .await
            .unwrap()
            .unwrap();
        // Microseconds. The third release comes from a server whose clock is two hours behind, and the
        // fourth is so close to the second that the third needs its place.
        let written = [0, 1_000_000, -7_200_000_000, 1_000_001, 5_000_000];
        let start = time::macros::datetime!(2026-12-01 10:00 UTC);
        let at = |us: i64| start + time::Duration::microseconds(us);
        // The other app was published first by a server whose clock was hours ahead, and the retention has
        // deleted the journal entries of its first two releases.
        let pruned = h.app_node(a, ua).await;
        s.insert_app(&c, app(pruned, &unique("pruned")))
            .await
            .unwrap()
            .unwrap();
        let written_pruned = [7_200_000_000, 7_200_000_001, 0, 1_000_000];
        let both = written.map(|us| (n, us, true)).into_iter();
        let both = both.chain((0..4).map(|i| (pruned, written_pruned[i], i > 1)));
        let mut releases = Vec::new();
        for (n, us, journaled) in both {
            let d = deployment(n, Environment::Live, DeploymentState::Live);
            let id = s.insert_deployment(&c, d).await.unwrap().id;
            releases.push((n, id));
            let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
                .await
                .unwrap();
            sqlx::query("update app_deployments set created_at = $2 where id = $1")
                .bind(id)
                .bind(at(us))
                .execute(&mut *tx)
                .await
                .unwrap();
            let entry = crate::journal::NewEntry {
                node_id: Some(n),
                revision: None,
                event: crate::journal::EventType::AppDeployed,
                data: serde_json::json!({ "deployment_id": id, "environment": "live" }),
            };
            if journaled {
                crate::journal::postgres::append(&mut tx, &c, entry)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
        }
        let times = async || {
            let mut out = Vec::new();
            for (n, id) in &releases {
                let d = s.get_deployment(a, *n, *id).await.unwrap().unwrap();
                out.push(d.created_at);
            }
            out
        };
        let all = |one: [i64; 5], other: [i64; 4]| -> Vec<time::OffsetDateTime> {
            one.into_iter().chain(other).map(at).collect()
        };
        assert_eq!(times().await, all(written, written_pruned));
        // Another app, whose releases are in order, is published meanwhile: the migration does not wait
        // for it and locks no table, so apps are served and published while it runs.
        let busy = h.app_node(a, ua).await;
        s.insert_app(&c, app(busy, &unique("busy")))
            .await
            .unwrap()
            .unwrap();
        let release = || deployment(busy, Environment::Live, DeploymentState::Live);
        s.insert_deployment(&c, release()).await.unwrap();
        let mut publish = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        for sql in [
            "select 1 from apps where tenant_id = $1 and node_id = $2 for update",
            "update app_deployments set label = label where tenant_id = $1 and app_node_id = $2",
        ] {
            sqlx::query(sql)
                .bind(a)
                .bind(busy)
                .execute(&mut *publish)
                .await
                .unwrap();
        }
        let migration = include_str!("../../../../../migrations/0092_app_release_order.sql");
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local lock_timeout = '5s'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
        // Before its commit: the other apps are read and published.
        s.get_deployment(a, n, releases[0].1)
            .await
            .unwrap()
            .unwrap();
        publish.commit().await.unwrap();
        s.insert_deployment(&c, release()).await.unwrap();
        tx.commit().await.unwrap();
        let ordered = [0, 1_000_000, 1_000_001, 1_000_002, 5_000_000];
        let hours = 7_200_000_000;
        let ordered_pruned = [hours, hours + 1, hours + 2, hours + 3];
        assert_eq!(times().await, all(ordered, ordered_pruned));
    }

    /// Card IMAGE-LIFE: the lease of a sweep belongs to the platform. A connection in the context of
    /// a tenant can neither see, take nor end it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_tenant_cannot_touch_the_sweep_leases(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let (a, _) = h.tenant().await;
        let begin = || crate::journal::postgres::begin_tenant(&pool, a);
        let insert = "insert into app_sweep_leases (kind, holder, claimed_until, next_run_at) \
                      values ('image_gc', gen_random_uuid(), now(), now())";
        let mut tx = begin().await.unwrap();
        let e = sqlx::query(insert).execute(&mut *tx).await.unwrap_err();
        assert_eq!(e.as_database_error().unwrap().code().unwrap(), "42501");
        drop(tx);
        let (holder, lease) = (Uuid::now_v7(), std::time::Duration::from_secs(60));
        let s = h.store();
        assert!(
            s.claim_sweep_lease(SweepKind::ImageGc, holder, lease)
                .await
                .unwrap()
        );
        for change in [
            "update app_sweep_leases set claimed_until = now()",
            "delete from app_sweep_leases",
        ] {
            let mut tx = begin().await.unwrap();
            let done = sqlx::query(change).execute(&mut *tx).await.unwrap();
            assert_eq!(done.rows_affected(), 0);
            tx.commit().await.unwrap();
        }
        assert!(
            s.renew_sweep_lease(SweepKind::ImageGc, holder, lease)
                .await
                .unwrap()
        );
    }

    /// Card PUBLISH-2 (Kimi r12, 1): the app goes to the trash while a release runs, and a server of the
    /// release before runs the hook, which leaves the record. The release writes nothing more.
    /// A trash of another app or from before the record changes nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_trash_ends_the_fence_of_a_release_that_runs(pool: sqlx::PgPool) {
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool: pool.clone(),
        };
        let s = h.store();
        let (a, ua) = h.tenant().await;
        let (n, other) = (h.app_node(a, ua).await, h.app_node(a, ua).await);
        let ca = ctx(a, ua);
        s.insert_app(&ca, app(n, &unique("trash-run")))
            .await
            .unwrap()
            .unwrap();
        // A trash as the nodes area writes it; it counts once the transaction commits.
        let trash = async |node: NodeId| {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
                .await
                .unwrap();
            let entry = crate::journal::NewEntry {
                node_id: Some(node),
                revision: None,
                event: crate::journal::EventType::NodeTrashed,
                data: serde_json::json!({}),
            };
            let seq = crate::journal::postgres::append(&mut tx, &ca, entry)
                .await
                .unwrap()
                .seq;
            sqlx::query(
                "insert into provider_deliveries \
                 (tenant_id, delivery_id, provider, hook, node_id, seq, payload) \
                 values ($1, $2, 'ruum.webapp', 'trashed', $3, $4, '{}')",
            )
            .bind(a)
            .bind(Uuid::now_v7())
            .bind(node)
            .bind(seq)
            .execute(&mut *tx)
            .await
            .unwrap();
            (tx, seq)
        };
        let d = Uuid::now_v7();
        let (tx, seen) = trash(n).await;
        tx.commit().await.unwrap();
        // This one began before the record and commits after it (Kimi r13).
        let (late, _) = trash(n).await;
        s.begin_release_run(
            &ca,
            NewReleaseRun {
                app_node_id: n,
                deployment_id: d,
                regrant_live: None,
                migrations: Vec::new(),
                targets: Default::default(),
                trash_seq: seen,
            },
        )
        .await
        .unwrap();
        let mine = RunFence::of_release(d);
        assert!(s.hold_release_run(a, mine).await.unwrap().is_some());
        // What a publish asks before each migration (Kimi r15).
        let store: std::sync::Arc<dyn AppStore> =
            std::sync::Arc::new(PgAppStore::new(pool.clone()));
        let guard = crate::apps::deployments::runs::RunGuard::new(store, a, mine);
        assert!(guard.holds().await);
        late.commit().await.unwrap();
        assert!(!guard.holds().await);
        assert!(s.hold_release_run(a, mine).await.unwrap().is_none());
        // A trash of another app changes nothing.
        let d2 = Uuid::now_v7();
        let (tx, seen) = trash(n).await;
        tx.commit().await.unwrap();
        s.begin_release_run(
            &ca,
            NewReleaseRun {
                app_node_id: n,
                deployment_id: d2,
                regrant_live: None,
                migrations: Vec::new(),
                targets: Default::default(),
                trash_seq: seen,
            },
        )
        .await
        .unwrap();
        trash(other).await.0.commit().await.unwrap();
        let second = s.hold_release_run(a, RunFence::of_release(d2)).await;
        assert!(second.unwrap().is_some());
        // A write of the release that passed its check: a trash waits for its end, so the hook
        // sees what it wrote (Kimi r14).
        let begin = || crate::journal::postgres::begin_tenant(&pool, a);
        let mut write = begin().await.unwrap();
        let fence = Some(RunFence::of_release(d2));
        super::super::postgres::hold_fence_and_app(&mut write, a, fence)
            .await
            .unwrap();
        for written in [false, true] {
            let mut tx = begin().await.unwrap();
            sqlx::query("set local lock_timeout = '200ms'")
                .execute(&mut *tx)
                .await
                .unwrap();
            let done = sqlx::query(
                "update nodes set trashed_at = now(), trash_root = $2, \
                 purge_after = now() + interval '30 days' where tenant_id = $1 and id = $2",
            )
            .bind(a)
            .bind(n)
            .execute(&mut *tx)
            .await;
            assert_eq!(done.is_ok(), written, "{done:?}");
            drop(tx);
            if !written {
                write = {
                    write.commit().await.unwrap();
                    begin().await.unwrap()
                };
            }
        }
        drop(write);
        let live = NewDeployment {
            id: d,
            ..deployment(n, Environment::Live, DeploymentState::Live)
        };
        let publish = Release {
            kind: ReleaseKind::Publish,
            expected_live: None,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        let e = s.release_of_run(&ca, live, publish, Some(mine)).await;
        assert_eq!(e.unwrap_err().http_status(), 409);
        // The sweep still finds the record and ends it.
        let taken = s.take_release_run(a, d).await.unwrap().unwrap();
        assert!(s.end_release_run(a, n, Some(taken.fence())).await.unwrap());
    }

    /// The Postgres store keeps every row in its tenant with row-level security off, so only
    /// the tenant filters of its statements hold (the mutation `apps-tenant-filter-postgres`
    /// drops one).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
        for table in [
            "tenant_app_settings",
            "apps",
            "retired_app_slugs",
            "app_deployments",
            "app_release_runs",
            "app_approvals",
            "app_purge_progress",
            "app_image_purge_tombstones",
            "app_bindings",
            "journal",
            "typed_nodes",
            "versions",
            "nodes",
            "sandbox_slots",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "alter table {table} no force row level security"
            )))
            .execute(&pool)
            .await
            .unwrap();
        }
        let h = Pg {
            store: PgAppStore::new(pool.clone()),
            pool,
        };
        apps_stay_in_their_tenant(&h).await;
        sandbox_restarts_back_off(&h).await;
        used_slugs_are_never_given_again(&h).await;
        former_addresses_stay_in_their_tenant(&h).await;
        deployments_stay_in_their_tenant(&h).await;
        purge_pages_stay_in_their_app(&h).await;
        bindings_stay_in_their_tenant(&h).await;
        draft_branch_bindings_stay_in_their_tenant(&h).await;
        approvals_stay_in_their_tenant(&h).await;
        previews_without_a_runner_end_once(&h).await;
        release_runs_are_records_of_their_app(&h).await;
        version_retention_keeps_live_and_last_ten_and_marks_reclaimed(&h).await;
        purge_tombstones_stay_in_their_tenant_and_clear(&h).await;
        the_last_versions_are_the_last_ones_that_were_live(&h).await;
        a_rebuilt_version_still_counts_once(&h).await;
    }
}
