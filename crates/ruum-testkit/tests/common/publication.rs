//! Acceptance cases of card V-1a (public projects, limited to childless items) through the HTTP
//! API on the backend of the suites (`RUUM_SUITE_BACKEND=memory|postgres`, and SpiceDB when
//! `RUUM_SUITE_AUTHZ=spicedb`).

use super::{Case, Ctx, Fail};
use crate::{case, check};
use axum::http::Method;
use ruum_core::authz::{ObjectRef, SubjectRef};
use ruum_core::{NodeId, TenantId, UserId};
use ruum_testkit::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};

fn get_pub(tenant: TenantId, project: NodeId) -> RequestSpec {
    RequestSpec::get(format!("/v1/projects/{project}/publication")).tenant(tenant)
}

fn put_pub(tenant: TenantId, project: NodeId, body: Value) -> RequestSpec {
    RequestSpec::new(Method::PUT, format!("/v1/projects/{project}/publication"))
        .tenant(tenant)
        .json(body)
}

async fn can_view(cx: &Ctx, subject: &SubjectRef, node: NodeId) -> Result<bool, Fail> {
    can(cx, subject, "view", node).await
}

/// `use` is what the gateway checks for a live app session (`may_open`), so it is how a
/// signed-in outsider reaches an app that keeps `access: platform` (audience `signed_in`).
async fn can_use(cx: &Ctx, subject: &SubjectRef, node: NodeId) -> Result<bool, Fail> {
    can(cx, subject, "use", node).await
}

async fn can(cx: &Ctx, subject: &SubjectRef, perm: &str, node: NodeId) -> Result<bool, Fail> {
    cx.state
        .services
        .authz
        .check(subject, perm, &ObjectRef::node(node), None)
        .await
        .map_err(|e| Fail::Failed(format!("authz check failed: {e}")))
}

/// Waits until the current UTC 60-second rate-limit window has at least 10 seconds left when
/// running against the UTC-minute-aligned Postgres limiter, so HTTP rate-limit assertions do not
/// straddle a minute boundary (backlog T-572).
async fn wait_away_from_public_limit_boundary(cx: &Ctx) {
    if cx.state.services.public_query_limiter.new_process().is_none() {
        return;
    }
    let window = ruum_core::databases::query::PUBLIC_LIMIT_WINDOW_SECS;
    loop {
        let into = ruum_core::now().unix_timestamp().rem_euclid(window);
        if into < window - 10 {
            return;
        }
        let wait = u64::try_from(window - into).unwrap_or(1);
        tokio::time::sleep(std::time::Duration::from_millis(wait * 1000 + 100)).await;
    }
}

async fn can_read_public_schema(
    cx: &Ctx,
    subject: &SubjectRef,
    node: NodeId,
) -> Result<bool, Fail> {
    can(cx, subject, "read_public_schema", node).await
}

async fn has_public_tuple(cx: &Ctx, node: NodeId) -> Result<bool, Fail> {
    let rels = cx
        .state
        .services
        .authz
        .read(&ObjectRef::node(node))
        .await
        .map_err(|e| Fail::Failed(format!("authz read failed: {e}")))?;
    Ok(rels.iter().any(|r| {
        (r.relation == "viewer" || r.relation == "public_schema_reader")
            && (r.subject == SubjectRef::any_anonymous() || r.subject == SubjectRef::any_user())
    }))
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "unpublishable_items_refused_with_422_and_no_tuples",
            [
                "updateProjectPublication",
                "getProjectPublication",
                "createNode",
                "createApp"
            ],
            "a folder, a file, an issue node, the issues and repo kinds, mismatched kinds and items outside the project are 422 validation_failed with hint item_not_publishable at /items/0, and no public tuple is written (cards V-1a, V-1b)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                // Make a subfolder inside Projects and an app outside Projects (under Private (Archive is inside Projects)).
                let sub = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post("/v1/nodes").tenant(tid).json(json!({
                            "parent_id": projects,
                            "name": "Subfolder",
                            "kind": "folder",
                        })),
                        &[201],
                    )
                    .await?;
                let sub_id: NodeId = serde_json::from_value(sub["node"]["id"].clone())
                    .map_err(|e| Fail::Failed(format!("sub id: {e}")))?;
                let outside_app = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post("/v1/apps").tenant(tid).json(json!({
                            "parent_id": cx.a().private,
                            "name": "outside-app",
                        })),
                        &[202],
                    )
                    .await?;
                let outside_id: NodeId =
                    serde_json::from_value(outside_app["app"]["node"]["id"].clone())
                        .map_err(|e| Fail::Failed(format!("outside app id: {e}")))?;

                let bad_items = [
                    ("folder", json!({ "node_id": sub_id, "kind": "app" })),
                    ("file", json!({ "node_id": cx.a().plan, "kind": "app" })),
                    (
                        "issue as app",
                        json!({ "node_id": cx.a().issue, "kind": "app" }),
                    ),
                    (
                        "issues kind",
                        json!({ "node_id": projects, "kind": "issues" }),
                    ),
                    ("repo kind", json!({ "node_id": projects, "kind": "repo" })),
                    (
                        "mismatched kind (app as database)",
                        json!({
                            "node_id": cx.a().app,
                            "kind": "database",
                            "public_schema": ["main.plants"],
                        }),
                    ),
                    (
                        "folder as database",
                        json!({
                            "node_id": sub_id,
                            "kind": "database",
                            "public_schema": ["main.plants"],
                        }),
                    ),
                    (
                        "mismatched kind (database as app)",
                        json!({ "node_id": cx.a().database, "kind": "app" }),
                    ),
                    (
                        "app outside project",
                        json!({ "node_id": outside_id, "kind": "app" }),
                    ),
                ];

                for (label, item) in bad_items {
                    let err = cx
                        .refused(
                            Who::Owner,
                            put_pub(
                                tid,
                                projects,
                                json!({ "audience": "public", "items": [item] }),
                            ),
                            422,
                            &["validation_failed"],
                        )
                        .await?;
                    check!(
                        err["hint"] == "item_not_publishable",
                        "{label}: expected hint item_not_publishable, got {err}"
                    );
                    check!(
                        err["details"]["pointer"] == "/items/0",
                        "{label}: expected pointer /items/0, got {err}"
                    );
                }

                // getProjectPublication declares no 422: a node that is not a folder is 404.
                cx.refused(Who::Owner, get_pub(tid, cx.a().plan), 404, &["not_found"])
                    .await?;
                cx.refused(Who::Owner, get_pub(tid, cx.a().app), 404, &["not_found"])
                    .await?;

                for n in [
                    projects,
                    sub_id,
                    cx.a().plan,
                    cx.a().issue,
                    cx.a().database,
                    cx.a().app,
                    outside_id,
                ] {
                    check!(
                        !has_public_tuple(&cx, n).await?,
                        "no public tuple should be written on {n}"
                    );
                }
                Ok(())
            }
        ),
        case!(
            "publish_app_isolation_later_nodes_copy_move_and_trash",
            [
                "getProjectPublication",
                "updateProjectPublication",
                "getApp",
                "createNode",
                "copyNode",
                "moveNode",
                "trashNode",
                "restoreNode",
            ],
            "a published app is viewable by anonymous:* and gets access public; the project folder, later nodes (also in a subfolder) and a copy stay private; moving the app out removes it from the publication, its tuple and restores its access; trashing removes the tuple and restore does not publish it again (card V-1a)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                let app = cx.a().app;
                let anon = SubjectRef::anonymous("visitor-1");
                let stranger = SubjectRef::user(UserId::new());

                // Publish app with audience: public.
                let published = cx
                    .ok(
                        Who::Owner,
                        put_pub(
                            tid,
                            projects,
                            json!({
                                "audience": "public",
                                "items": [{ "node_id": app, "kind": "app" }],
                            }),
                        ),
                        &[200],
                    )
                    .await?;
                check!(
                    published["audience"] == "public",
                    "expected public: {published}"
                );
                check!(
                    published["items"].as_array().map(|a| a.len()) == Some(1),
                    "expected 1 item: {published}"
                );
                check!(
                    can_view(&cx, &anon, app).await?,
                    "published app must be viewable by anonymous:*"
                );
                check!(
                    !can_view(&cx, &anon, projects).await?,
                    "project folder must stay private"
                );
                check!(
                    !has_public_tuple(&cx, projects).await?,
                    "project folder must have no public tuple"
                );

                // App live access is now `public` through APP-1's path.
                let app_view = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get(format!("/v1/apps/{app}")).tenant(tid),
                        &[200],
                    )
                    .await?;
                check!(
                    app_view["settings"]["access"] == "public",
                    "published app should have access=public: {app_view}"
                );

                // A new node in the project folder and inside a subfolder next to the app stay private.
                let later_file = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post("/v1/nodes").tenant(tid).json(json!({
                            "parent_id": projects,
                            "name": "later-secret.txt",
                            "kind": "file",
                        })),
                        &[201],
                    )
                    .await?;
                let later_file_id: NodeId =
                    serde_json::from_value(later_file["node"]["id"].clone())
                        .map_err(|e| Fail::Failed(format!("later file id: {e}")))?;
                let sub = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post("/v1/nodes").tenant(tid).json(json!({
                            "parent_id": projects,
                            "name": "NextSub",
                            "kind": "folder",
                        })),
                        &[201],
                    )
                    .await?;
                let sub_id: NodeId = serde_json::from_value(sub["node"]["id"].clone())
                    .map_err(|e| Fail::Failed(format!("sub id: {e}")))?;
                let nested_file = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post("/v1/nodes").tenant(tid).json(json!({
                            "parent_id": sub_id,
                            "name": "nested-secret.txt",
                            "kind": "file",
                        })),
                        &[201],
                    )
                    .await?;
                let nested_file_id: NodeId =
                    serde_json::from_value(nested_file["node"]["id"].clone())
                        .map_err(|e| Fail::Failed(format!("nested file id: {e}")))?;
                for n in [later_file_id, sub_id, nested_file_id] {
                    check!(
                        !can_view(&cx, &anon, n).await?,
                        "later node {n} must not be readable by anonymous:*"
                    );
                    check!(
                        !can_view(&cx, &stranger, n).await?,
                        "later node {n} must not be readable by user:*"
                    );
                }

                // Copy of the published app stays private.
                let copied = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post(format!("/v1/nodes/{app}/copy"))
                            .tenant(tid)
                            .json(json!({ "parent_id": projects, "name": "copied-planner" })),
                        &[201],
                    )
                    .await?;
                let copied_id: NodeId = serde_json::from_value(copied["node"]["id"].clone())
                    .map_err(|e| Fail::Failed(format!("copied id: {e}")))?;
                check!(
                    !can_view(&cx, &anon, copied_id).await?,
                    "copy of published app must stay private"
                );
                check!(
                    !can_view(&cx, &stranger, copied_id).await?,
                    "copy of published app must stay private to user:*"
                );

                // Moving the app out of the project removes it from the publication and removes its tuple.
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{app}/move"))
                        .tenant(tid)
                        .json(json!({ "parent_id": cx.a().private })),
                    &[200],
                )
                .await?;
                check!(
                    !can_view(&cx, &anon, app).await?,
                    "moved-out app must lose its anonymous:* tuple"
                );
                let after_move = cx.ok(Who::Owner, get_pub(tid, projects), &[200]).await?;
                check!(
                    after_move["audience"] == "private",
                    "expected private after last item moved out: {after_move}"
                );
                check!(
                    after_move["items"].as_array().map(|a| a.is_empty()) == Some(true),
                    "expected empty items: {after_move}"
                );
                let app_after_move = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get(format!("/v1/apps/{app}")).tenant(tid),
                        &[200],
                    )
                    .await?;
                check!(
                    app_after_move["settings"]["access"] == "platform",
                    "moved-out app should restore access=platform: {app_after_move}"
                );

                // Move back, republish, trash -> loses tuple; restore -> stays private.
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{app}/move"))
                        .tenant(tid)
                        .json(json!({ "parent_id": projects })),
                    &[200],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    ),
                    &[200],
                )
                .await?;
                check!(
                    can_view(&cx, &stranger, app).await?,
                    "republished app should be viewable by user:*"
                );
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{app}/trash")).tenant(tid),
                    &[200],
                )
                .await?;
                check!(
                    !can_view(&cx, &stranger, app).await?,
                    "trashed app must lose its user:* tuple"
                );
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{app}/restore"))
                        .tenant(tid)
                        .json(json!({})),
                    &[200],
                )
                .await?;
                check!(
                    !can_view(&cx, &stranger, app).await?,
                    "restored app must stay private"
                );
                Ok(())
            }
        ),
        case!(
            "approval_role_agent_if_match_and_private_audience",
            ["getProjectPublication", "updateProjectPublication"],
            "an agent is 403 user_required, a member is 403 tenant_admin_required, no approval is 403 public_apps_not_allowed, a stale If-Match is 412, and audience private removes every tuple (card V-1a)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                let app = cx.a().app;
                let stranger = SubjectRef::user(UserId::new());

                // Agent gets 403 user_required.
                cx.refused(
                    Who::Agent,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    ),
                    403,
                    &["user_required"],
                )
                .await?;

                // Non-admin team member gets 403 tenant_admin_required.
                let err = cx
                    .refused(
                        Who::Member,
                        put_pub(
                            tid,
                            projects,
                            json!({
                                "audience": "signed_in",
                                "items": [{ "node_id": app, "kind": "app" }],
                            }),
                        ),
                        403,
                        &["permission_denied"],
                    )
                    .await?;
                check!(
                    err["hint"] == "tenant_admin_required",
                    "expected tenant_admin_required, got {err}"
                );

                // Without public_apps approval, owner gets 403 public_apps_not_allowed.
                cx.state
                    .services
                    .apps
                    .set_tenant_approval(
                        tid,
                        ruum_core::apps::store::ApprovalChange {
                            public_apps: Some(false),
                            custom_domains: None,
                            by: "test-admin@ruum.test".into(),
                        },
                    )
                    .await
                    .map_err(|e| Fail::Failed(format!("revoke approval: {e}")))?;
                let err = cx
                    .refused(
                        Who::Owner,
                        put_pub(
                            tid,
                            projects,
                            json!({
                                "audience": "public",
                                "items": [{ "node_id": app, "kind": "app" }],
                            }),
                        ),
                        403,
                        &["permission_denied"],
                    )
                    .await?;
                check!(
                    err["hint"] == "public_apps_not_allowed",
                    "expected public_apps_not_allowed, got {err}"
                );

                // Re-approve, test If-Match mismatch (412), publish, then set audience private.
                cx.state
                    .services
                    .apps
                    .set_tenant_approval(
                        tid,
                        ruum_core::apps::store::ApprovalChange {
                            public_apps: Some(true),
                            custom_domains: None,
                            by: "test-admin@ruum.test".into(),
                        },
                    )
                    .await
                    .map_err(|e| Fail::Failed(format!("re-approve: {e}")))?;
                let res = cx.send(Who::Owner, get_pub(tid, projects)).await?;
                let etag = res
                    .headers
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("\"0\"")
                    .to_string();
                cx.refused(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    )
                    .header("if-match", "\"999999\""),
                    412,
                    &["precondition_failed"],
                )
                .await?;

                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    )
                    .header("if-match", &etag),
                    &[200],
                )
                .await?;
                check!(
                    can_view(&cx, &stranger, app).await?,
                    "signed_in tuple must exist"
                );
                check!(
                    can_use(&cx, &stranger, app).await?,
                    "audience signed_in: a user of no tenant must have use on the app (the gateway checks use)"
                );

                cx.ok(
                    Who::Owner,
                    put_pub(tid, projects, json!({ "audience": "private", "items": [] })),
                    &[200],
                )
                .await?;
                check!(
                    !can_view(&cx, &stranger, app).await?,
                    "audience private must remove every tuple"
                );
                check!(
                    !can_use(&cx, &stranger, app).await?,
                    "audience private: the outsider must lose use on the app"
                );
                check!(
                    !has_public_tuple(&cx, app).await?,
                    "no public tuple left on app"
                );
                Ok(())
            }
        ),
        case!(
            "signed_in_publication_shows_a_guest_no_sharing_lists",
            [
                "updateProjectPublication",
                "getNode",
                "getApp",
                "listGrants",
                "listAppRoleGrants",
                "listChanges",
                "addGrant",
                "addAppRoleGrant"
            ],
            "an app published to anyone signed in: a guest without a share may use it, but sees neither the node, its grants, its role grants nor its changes, and no name or address of the people on it; a guest with view sees the lists without the address of a pending invitation (card PRIV-1, finding PV-1)",
            |cx| {
                let tid = cx.a().id;
                let app = cx.a().app;
                let projects = cx.a().projects;
                let (on_folder, on_role) =
                    ("folder-invite@example.test", "role-invite@example.test");
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{projects}/grants"))
                        .tenant(tid)
                        .json(json!({
                            "grantee": { "type": "email", "email": on_folder },
                            "role": "view", "notify": false,
                        })),
                    &[201],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/apps/{app}/role-grants"))
                        .tenant(tid)
                        .json(json!({
                            "grantee": { "type": "email", "email": on_role },
                            "role": "approver",
                        })),
                    &[201],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    ),
                    &[200],
                )
                .await?;
                let guest = SubjectRef::user(UserId(cx.p(Who::Guest).id));
                check!(
                    can_use(&cx, &guest, app).await?,
                    "the publication must let the guest use the app"
                );
                for uri in [
                    format!("/v1/nodes/{app}"),
                    format!("/v1/apps/{app}"),
                    format!("/v1/nodes/{app}/grants"),
                    format!("/v1/apps/{app}/role-grants"),
                ] {
                    cx.refused(
                        Who::Guest,
                        RequestSpec::get(uri).tenant(tid),
                        404,
                        &["not_found"],
                    )
                    .await?;
                }
                let feed = RequestSpec::get("/v1/changes?limit=500").tenant(tid);
                let seen = cx.ok(Who::Guest, feed.clone(), &[200]).await?.to_string();
                check!(
                    !seen.contains(&app.to_string())
                        && !seen.contains(on_folder)
                        && !seen.contains(on_role),
                    "the feed of the guest must not name the app or anybody on it: {seen}"
                );
                for (who, sees) in [
                    (Who::Owner, true),
                    (Who::GuestView, false),
                    (Who::MemberView, false),
                ] {
                    for (uri, address) in [
                        (format!("/v1/nodes/{app}/grants?limit=100"), on_folder),
                        (format!("/v1/apps/{app}/role-grants?limit=100"), on_role),
                        ("/v1/changes?limit=500".to_string(), on_role),
                    ] {
                        let page = cx
                            .ok(who, RequestSpec::get(&uri).tenant(tid), &[200])
                            .await?;
                        check!(
                            page.to_string().contains(r#""type":"email""#),
                            "{}: {uri} must say that somebody is invited: {page}",
                            who.name()
                        );
                        check!(
                            page.to_string().contains(address) == sees,
                            "{}: {uri} must {}show the address",
                            who.name(),
                            if sees { "" } else { "not " }
                        );
                    }
                }
                Ok(())
            }
        ),
        case!(
            "revoked_approval_closes_signed_in_publication",
            ["getProjectPublication", "updateProjectPublication"],
            "withdrawing the tenant's public-apps approval makes a signed_in publication private: the outsider loses use on the app, the user:* tuple is gone, and the publication stays private when the approval comes back (card V-1a, T-199)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                let app = cx.a().app;
                let stranger = SubjectRef::user(UserId::new());
                let approve = |on: bool| {
                    let apps = cx.state.services.apps.clone();
                    async move {
                        apps.set_tenant_approval(
                            tid,
                            ruum_core::apps::store::ApprovalChange {
                                public_apps: Some(on),
                                custom_domains: None,
                                by: "test-admin@ruum.test".into(),
                            },
                        )
                        .await
                        .map_err(|e| Fail::Failed(format!("approval {on}: {e}")))
                    }
                };
                approve(true).await?;
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": app, "kind": "app" }],
                        }),
                    ),
                    &[200],
                )
                .await?;
                check!(
                    can_use(&cx, &stranger, app).await?,
                    "audience signed_in: the outsider must have use before the revocation"
                );

                approve(false).await?;
                check!(
                    !can_use(&cx, &stranger, app).await?,
                    "a revoked approval must take use on the app from the outsider"
                );
                check!(
                    !has_public_tuple(&cx, app).await?,
                    "a revoked approval must delete the user:* tuple"
                );
                let body = cx.ok(Who::Owner, get_pub(tid, projects), &[200]).await?;
                check!(
                    body["audience"] == "private" && body["items"] == json!([]),
                    "a revoked approval must make the publication private, got {body}"
                );

                approve(true).await?;
                let body = cx.ok(Who::Owner, get_pub(tid, projects), &[200]).await?;
                check!(
                    body["audience"] == "private",
                    "the publication must stay private when the approval comes back, got {body}"
                );
                check!(
                    !can_use(&cx, &stranger, app).await?,
                    "the outsider must not get use back with the approval"
                );
                Ok(())
            }
        ),
        case!(
            "cross_tenant_isolation_for_publications",
            [
                "updateProjectPublication",
                "getProjectPublication",
                "getNode"
            ],
            "an app of tenant A is a missing node in tenant B, also after tenant A publishes it, and tenant A's project publication is 404 in tenant B (card V-1a)",
            |cx| {
                let owner_b = cx.w.b.principal(Who::Owner).clone();
                // Tenant B cannot publish tenant A's app in tenant B's project: looks like a missing node (404).
                cx.refused_as(
                    &owner_b,
                    put_pub(
                        cx.w.b.id,
                        cx.w.b.projects,
                        json!({
                            "audience": "public",
                            "items": [{ "node_id": cx.a().app, "kind": "app" }],
                        }),
                    ),
                    404,
                    &["not_found"],
                )
                .await?;
                // Tenant A publishes its app as signed_in; tenant B still gets 404 on tenant A's app under tenant B.
                cx.ok(
                    Who::Owner,
                    put_pub(
                        cx.a().id,
                        cx.a().projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{ "node_id": cx.a().app, "kind": "app" }],
                        }),
                    ),
                    &[200],
                )
                .await?;
                cx.refused_as(
                    &owner_b,
                    RequestSpec::get(format!("/v1/nodes/{}", cx.a().app)).tenant(cx.w.b.id),
                    404,
                    &["not_found"],
                )
                .await?;
                cx.refused_as(
                    &owner_b,
                    get_pub(cx.w.b.id, cx.a().projects),
                    404,
                    &["not_found"],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "publish_database_public_schema_branches_guests_and_masking",
            [
                "updateProjectPublication",
                "getProjectPublication",
                "queryPublicDatabase",
                "queryDatabase",
                "getDatabase",
                "confirmColumnClasses",
                "createDatabaseBranch",
            ],
            "publishing a database writes only the non-inheriting public_schema_reader relation: branches (existing and created later) never become readable, non-public tables/schemas are refused, personal/secret/unconfirmed columns return hidden markers for every caller kind, tenant guests get no extra rights, and unpublishing removes the relation (card V-1b)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                let db = cx.a().database;
                let owner_b = cx.w.b.principal(Who::Owner).clone();
                let anon = SubjectRef::anonymous("v1b-http-anon");
                let stranger = SubjectRef::user(UserId::new());
                let pub_query_url = format!("/v1/public/tenants/{tid}/databases/{db}/query");

                // Add personal, secret and unconfirmed columns to `plants`, plus a private table.
                for sql in [
                    "alter table plants add column owner_email text",
                    "alter table plants add column api_secret text",
                    "alter table plants add column unconfirmed_note text",
                    "update plants set owner_email = 'alice@garden.test', \
                     api_secret = 'sec-token-42', unconfirmed_note = 'private-memo' where id = 1",
                    "update plants set owner_email = 'bob@garden.test', \
                     api_secret = null, unconfirmed_note = null where id = 2",
                    "create table private_ledger (id integer primary key, secret_val text)",
                    "insert into private_ledger (id, secret_val) values (1, 'ledger-secret-99')",
                ] {
                    cx.ok(
                        Who::Owner,
                        RequestSpec::post(format!("/v1/databases/{db}/query"))
                            .tenant(tid)
                            .json(json!({ "sql": sql, "mode": "write" })),
                        &[200],
                    )
                    .await?;
                }
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/databases/{db}/columns/confirm"))
                        .tenant(tid)
                        .json(json!({
                            "columns": [
                                { "schema": "main", "table": "plants", "column": "id", "class": "normal" },
                                { "schema": "main", "table": "plants", "column": "latin_name", "class": "normal" },
                                { "schema": "main", "table": "plants", "column": "common_name", "class": "normal" },
                                { "schema": "main", "table": "plants", "column": "owner_email", "class": "personal" },
                                { "schema": "main", "table": "plants", "column": "api_secret", "class": "secret" },
                            ]
                        })),
                    &[200],
                )
                .await?;

                // Make a `data: full` branch BEFORE publication.
                let br1 = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post(format!("/v1/databases/{db}/branches"))
                            .tenant(tid)
                            .json(json!({ "name": "full-before-pub", "data": "full" })),
                        &[202],
                    )
                    .await?;
                let branch_before: NodeId =
                    serde_json::from_value(br1["database"]["node"]["id"].clone())
                        .map_err(|e| Fail::Failed(format!("branch_before id: {e}")))?;
                for _ in 0..200 {
                    let s = cx
                        .ok(
                            Who::Owner,
                            RequestSpec::get(format!("/v1/databases/{branch_before}")).tenant(tid),
                            &[200],
                        )
                        .await?;
                    if s["status"]["state"] == "ready" {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }

                // A branch itself cannot be published.
                let br_err = cx
                    .refused(
                        Who::Owner,
                        put_pub(
                            tid,
                            projects,
                            json!({
                                "audience": "public",
                                "items": [{
                                    "node_id": branch_before,
                                    "kind": "database",
                                    "public_schema": ["main.plants"],
                                }],
                            }),
                        ),
                        422,
                        &["validation_failed"],
                    )
                    .await?;
                check!(
                    br_err["hint"] == "item_not_publishable",
                    "branch must be item_not_publishable: {br_err}"
                );

                // Publish live database with `main.plants` only (`private_ledger` stays private).
                let pub_ans = cx
                    .ok(
                        Who::Owner,
                        put_pub(
                            tid,
                            projects,
                            json!({
                                "audience": "public",
                                "items": [{
                                    "node_id": db,
                                    "kind": "database",
                                    "public_schema": ["main.plants"],
                                }],
                            }),
                        ),
                        &[200],
                    )
                    .await?;
                check!(pub_ans["audience"] == "public", "{pub_ans}");

                // Make a `data: full` branch AFTER publication.
                let br2 = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::post(format!("/v1/databases/{db}/branches"))
                            .tenant(tid)
                            .json(json!({ "name": "full-after-pub", "data": "full" })),
                        &[202],
                    )
                    .await?;
                let branch_after: NodeId =
                    serde_json::from_value(br2["database"]["node"]["id"].clone())
                        .map_err(|e| Fail::Failed(format!("branch_after id: {e}")))?;
                for _ in 0..200 {
                    let s = cx
                        .ok(
                            Who::Owner,
                            RequestSpec::get(format!("/v1/databases/{branch_after}")).tenant(tid),
                            &[200],
                        )
                        .await?;
                    if s["status"]["state"] == "ready" {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }

                // Authz: read_public_schema holds ONLY on `db`, NEVER on branches or folder;
                // view and query_read NEVER hold on `db` or branches.
                check!(
                    can_read_public_schema(&cx, &anon, db).await?,
                    "db must grant read_public_schema to anonymous"
                );
                check!(
                    !can_view(&cx, &anon, db).await? && !can(&cx, &anon, "query_read", db).await?,
                    "db must not grant view or query_read to anonymous"
                );
                for br in [branch_before, branch_after] {
                    check!(
                        !can_read_public_schema(&cx, &anon, br).await?,
                        "branch {br} must never inherit read_public_schema"
                    );
                    check!(
                        !can_view(&cx, &anon, br).await?
                            && !can(&cx, &anon, "query_read", br).await?,
                        "branch {br} must never inherit view or query_read"
                    );
                }

                // Every caller kind (anonymous, signed-in outsider, tenant guest, owner) sees
                // normal columns plain and personal/secret/unconfirmed columns as hidden markers.
                let query_body = json!({
                    "sql": "select id, latin_name, owner_email, api_secret, unconfirmed_note from plants order by id"
                });
                let callers: Vec<(&str, &ruum_testkit::fixtures::Principal)> = vec![
                    ("anonymous", cx.w.a.principal(Who::Anonymous)),
                    ("signed-in outsider", &owner_b),
                    ("tenant guest", cx.w.a.principal(Who::Guest)),
                    ("owner", cx.w.a.principal(Who::Owner)),
                ];
                for (label, principal) in callers {
                    let res = cx
                        .call(
                            principal,
                            RequestSpec::post(&pub_query_url).json(query_body.clone()),
                        )
                        .await?;
                    check!(
                        res.status.as_u16() == 200,
                        "{label}: expected 200, got {}: {}",
                        res.status,
                        res.text()
                    );
                    let cc = res
                        .headers
                        .get("cache-control")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    check!(
                        cc.contains("public") && cc.contains("max-age="),
                        "{label}: expected public Cache-Control, got {cc:?}"
                    );
                    let body: Value = serde_json::from_slice(&res.body)
                        .map_err(|e| Fail::Failed(format!("{label}: json: {e}")))?;
                    check!(body["row_count"] == 2, "{label}: {body}");
                    check!(body["rows"][0][0] == 1, "{label}: {body}");
                    check!(body["rows"][0][1] == "Rosa canina", "{label}: {body}");
                    check!(
                        body["rows"][0][2] == json!({ "$ruum": "hidden", "class": "personal" }),
                        "{label}: personal must be hidden marker: {body}"
                    );
                    check!(
                        body["rows"][0][3] == json!({ "$ruum": "hidden", "class": "secret" }),
                        "{label}: secret must be hidden marker: {body}"
                    );
                    check!(
                        body["rows"][0][4] == json!({ "$ruum": "hidden", "class": "personal" }),
                        "{label}: unconfirmed must be hidden marker: {body}"
                    );
                    check!(
                        body["rows"][1][3].is_null(),
                        "{label}: NULL stays NULL: {body}"
                    );
                    let raw = res.text();
                    for leak in [
                        "alice@garden.test",
                        "bob@garden.test",
                        "sec-token-42",
                        "private-memo",
                        "pseudonym",
                    ] {
                        check!(!raw.contains(leak), "{label}: leaked {leak:?}: {raw}");
                    }
                }

                // Tenant guest gets NO more than the public: 404 on queryDatabase, getDatabase
                // and both branches.
                cx.refused(
                    Who::Guest,
                    RequestSpec::get(format!("/v1/databases/{db}")).tenant(tid),
                    404,
                    &["not_found"],
                )
                .await?;
                cx.refused(
                    Who::Guest,
                    RequestSpec::post(format!("/v1/databases/{db}/query"))
                        .tenant(tid)
                        .json(json!({ "sql": "select * from plants" })),
                    404,
                    &["not_found"],
                )
                .await?;
                for br in [branch_before, branch_after] {
                    cx.refused(
                        Who::Guest,
                        RequestSpec::post(format!("/v1/databases/{br}/query"))
                            .tenant(tid)
                            .json(json!({ "sql": "select * from plants" })),
                        404,
                        &["not_found"],
                    )
                    .await?;
                    cx.refused(
                        Who::Anonymous,
                        RequestSpec::post(format!("/v1/public/tenants/{tid}/databases/{br}/query"))
                            .json(json!({ "sql": "select * from plants" })),
                        404,
                        &["not_found"],
                    )
                    .await?;
                }

                // Non-public table, system catalog and linking queries are refused 422.
                for bad_sql in [
                    "select * from private_ledger",
                    "select * from sqlite_master",
                    "select id from plants where owner_email = 'alice@garden.test'",
                    "select a.id, b.id from plants a join plants b on a.owner_email = b.owner_email",
                    "select distinct owner_email from plants",
                ] {
                    cx.refused(
                        Who::Anonymous,
                        RequestSpec::post(&pub_query_url).json(json!({ "sql": bad_sql })),
                        422,
                        &["statement_not_allowed"],
                    )
                    .await?;
                }

                // Row cap truncates results.
                let capped = cx
                    .ok(
                        Who::Anonymous,
                        RequestSpec::post(&pub_query_url)
                            .json(json!({ "sql": "select id, latin_name from plants order by id", "max_rows": 1 })),
                        &[200],
                    )
                    .await?;
                check!(
                    capped["row_count"] == 1
                        && capped["truncated"] == true
                        && capped["truncated_reason"] == "max_rows",
                    "row cap: {capped}"
                );

                // Wrong tenant path returns 404.
                cx.refused_as(
                    &owner_b,
                    RequestSpec::post(format!(
                        "/v1/public/tenants/{}/databases/{db}/query",
                        cx.w.b.id
                    ))
                    .json(json!({ "sql": "select id from plants" })),
                    404,
                    &["not_found"],
                )
                .await?;

                // Switch to signed_in: anonymous gets 404, signed-in outsider gets 200 with
                // private Cache-Control and hidden markers.
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "signed_in",
                            "items": [{
                                "node_id": db,
                                "kind": "database",
                                "public_schema": ["main.plants"],
                            }],
                        }),
                    ),
                    &[200],
                )
                .await?;
                check!(
                    !can_read_public_schema(&cx, &anon, db).await?
                        && can_read_public_schema(&cx, &stranger, db).await?,
                    "signed_in must allow user:* and deny anonymous:*"
                );
                cx.refused(
                    Who::Anonymous,
                    RequestSpec::post(&pub_query_url)
                        .json(json!({ "sql": "select id from plants" })),
                    404,
                    &["not_found"],
                )
                .await?;
                let signed_res = cx
                    .call(
                        &owner_b,
                        RequestSpec::post(&pub_query_url).json(
                            json!({ "sql": "select id, owner_email from plants order by id" }),
                        ),
                    )
                    .await?;
                check!(signed_res.status.as_u16() == 200, "{}", signed_res.text());
                let cc = signed_res
                    .headers
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                check!(
                    cc.contains("private"),
                    "signed_in must set Cache-Control: private, got {cc:?}"
                );

                // Unpublish removes the relation and returns 404 for everyone.
                cx.ok(
                    Who::Owner,
                    put_pub(tid, projects, json!({ "audience": "private", "items": [] })),
                    &[200],
                )
                .await?;
                check!(
                    !has_public_tuple(&cx, db).await?,
                    "unpublish must remove public_schema_reader tuple"
                );
                cx.refused_as(
                    &owner_b,
                    RequestSpec::post(&pub_query_url)
                        .json(json!({ "sql": "select id from plants" })),
                    404,
                    &["not_found"],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "public_database_query_rate_limits_enforced_over_http",
            ["updateProjectPublication", "queryPublicDatabase"],
            "queryPublicDatabase enforces per-visitor IP and per-database rate limits with 429 and Retry-After, and rejects invalid bearer tokens with 401 (card V-1b)",
            |cx| {
                use axum::body::Body;
                use axum::extract::ConnectInfo;
                use axum::http::{Request, header};
                use ruum_core::databases::query::PublicQueryConfig;
                use std::net::SocketAddr;
                use tower::ServiceExt as _;

                let tid = cx.a().id;
                let projects = cx.a().projects;
                let db = cx.a().database;
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "public",
                            "items": [{
                                "node_id": db,
                                "kind": "database",
                                "public_schema": ["main.plants"],
                            }],
                        }),
                    ),
                    &[200],
                )
                .await?;

                let mut cfg = cx.state.config.clone();
                cfg.public_query = PublicQueryConfig {
                    per_visitor_per_minute: 2,
                    per_database_per_minute: 3,
                    ..PublicQueryConfig::default()
                };
                let app = ruum_api::router(ruum_api::AppState::new(cx.state.services.clone(), cfg));
                let path = format!("/v1/public/tenants/{tid}/databases/{db}/query");
                let send_from = |peer: &str, auth: Option<&str>| {
                    let app = app.clone();
                    let path = path.clone();
                    let peer: SocketAddr = peer.parse().unwrap();
                    let auth = auth.map(str::to_string);
                    async move {
                        let mut b = Request::builder()
                            .method(Method::POST)
                            .uri(&path)
                            .header(header::CONTENT_TYPE, "application/json");
                        if let Some(a) = auth {
                            b = b.header(header::AUTHORIZATION, a);
                        }
                        let mut req = b
                            .body(Body::from(r#"{"sql":"select count(*) from plants"}"#))
                            .unwrap();
                        req.extensions_mut().insert(ConnectInfo(peer));
                        app.oneshot(req).await.unwrap()
                    }
                };

                // Invalid bearer token -> 401.
                let bad_auth = send_from("203.0.113.1:5000", Some("Bearer invalid-token")).await;
                check!(
                    bad_auth.status().as_u16() == 401,
                    "invalid bearer must be 401, got {}",
                    bad_auth.status()
                );

                let window = ruum_core::databases::query::PUBLIC_LIMIT_WINDOW_SECS;
                let uses_pg_window = cx
                    .state
                    .services
                    .public_query_limiter
                    .new_process()
                    .is_some();
                for attempt in 0..2u8 {
                    wait_away_from_public_limit_boundary(cx).await;
                    let w0 = ruum_core::now().unix_timestamp().div_euclid(window);
                    let ip_base = 10 + attempt * 10;
                    let ip1_a = format!("203.0.113.{ip_base}:5000");
                    let ip1_b = format!("203.0.113.{ip_base}:5001");
                    let ip2 = format!("203.0.113.{}:5000", ip_base + 1);
                    let ip3 = format!("203.0.113.{}:5000", ip_base + 2);

                    // IP 1 gets 2 requests; 3rd hits per-visitor limit (429 + Retry-After) without
                    // consuming the database's 3rd slot.
                    for _ in 0..2 {
                        let r = send_from(&ip1_a, None).await;
                        check!(r.status().as_u16() == 200, "got {}", r.status());
                    }
                    let r_vis = send_from(&ip1_b, None).await;
                    if uses_pg_window
                        && attempt == 0
                        && r_vis.status().as_u16() == 200
                        && ruum_core::now().unix_timestamp().div_euclid(window) != w0
                    {
                        continue;
                    }
                    check!(
                        r_vis.status().as_u16() == 429
                            && r_vis.headers().contains_key(header::RETRY_AFTER),
                        "expected 429 + Retry-After for visitor limit, got {}",
                        r_vis.status()
                    );

                    // IP 2 gets the 3rd database slot.
                    let r_ip2 = send_from(&ip2, None).await;
                    check!(r_ip2.status().as_u16() == 200, "got {}", r_ip2.status());

                    // IP 3 hits the per-database limit (429 + Retry-After).
                    let r_db = send_from(&ip3, None).await;
                    if uses_pg_window
                        && attempt == 0
                        && r_db.status().as_u16() == 200
                        && ruum_core::now().unix_timestamp().div_euclid(window) != w0
                    {
                        continue;
                    }
                    check!(
                        r_db.status().as_u16() == 429
                            && r_db.headers().contains_key(header::RETRY_AFTER),
                        "expected 429 + Retry-After for database limit, got {}",
                        r_db.status()
                    );
                    break;
                }
                Ok(())
            }
        ),
        case!(
            "public_database_query_limits_shared_across_two_servers",
            ["updateProjectPublication", "queryPublicDatabase"],
            "queryPublicDatabase shares visitor and per-database rate limits across two servers: on Postgres each router has its own limiter instance (its own in-process state) and they share only `public_query_limits`; in memory the limits live in one process, so both routers share that one limiter (card PUBQ-2, T-250)",
            |cx| {
                use axum::body::Body;
                use axum::extract::ConnectInfo;
                use axum::http::{Request, header};
                use ruum_core::databases::query::PublicQueryConfig;
                use std::net::SocketAddr;
                use tower::ServiceExt as _;

                let tid = cx.a().id;
                let projects = cx.a().projects;
                let db = cx.a().database;
                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "public",
                            "items": [{
                                "node_id": db,
                                "kind": "database",
                                "public_schema": ["main.plants"],
                            }],
                        }),
                    ),
                    &[200],
                )
                .await?;

                let mut cfg = cx.state.config.clone();
                cfg.public_query = PublicQueryConfig {
                    per_visitor_per_minute: 2,
                    per_database_per_minute: 3,
                    ..PublicQueryConfig::default()
                };
                // Two server router instances (separate AppState and caches). On Postgres, server
                // B gets a limiter of its own, as another process would have: the two share only
                // `public_query_limits`, not the in-process visitor pre-filter, so every 429 below
                // comes from the shared table. In memory there is no shared store (the limits
                // are per process), so both routers use the one limiter of the world.
                let server_a = ruum_api::router(ruum_api::AppState::new(
                    cx.state.services.clone(),
                    cfg.clone(),
                ));
                let mut services_b = cx.state.services.clone();
                if let Some(other) = services_b.public_query_limiter.new_process() {
                    services_b.public_query_limiter = other;
                }
                let server_b = ruum_api::router(ruum_api::AppState::new(services_b, cfg));
                let path = format!("/v1/public/tenants/{tid}/databases/{db}/query");
                let send = |app: &axum::Router, peer: &str| {
                    let app = app.clone();
                    let path = path.clone();
                    let peer: SocketAddr = peer.parse().unwrap();
                    async move {
                        let mut req = Request::builder()
                            .method(Method::POST)
                            .uri(&path)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(r#"{"sql":"select count(*) from plants"}"#))
                            .unwrap();
                        req.extensions_mut().insert(ConnectInfo(peer));
                        app.oneshot(req).await.unwrap()
                    }
                };

                // IP 1 uses 1 slot on server A and 1 slot on server B -> 3rd on server A gets 429.
                let window = ruum_core::databases::query::PUBLIC_LIMIT_WINDOW_SECS;
                let uses_pg_window = cx
                    .state
                    .services
                    .public_query_limiter
                    .new_process()
                    .is_some();
                for attempt in 0..2u8 {
                    wait_away_from_public_limit_boundary(cx).await;
                    let w0 = ruum_core::now().unix_timestamp().div_euclid(window);
                    let ip_base = 10 + attempt * 10;
                    let ip1_a = format!("198.51.100.{ip_base}:5000");
                    let ip1_b = format!("198.51.100.{ip_base}:5001");
                    let ip1_c = format!("198.51.100.{ip_base}:5002");
                    let ip2 = format!("198.51.100.{}:5000", ip_base + 1);
                    let ip3 = format!("198.51.100.{}:5000", ip_base + 2);

                    let r1 = send(&server_a, &ip1_a).await;
                    check!(
                        r1.status().as_u16() == 200,
                        "server A #1 got {}",
                        r1.status()
                    );
                    let r2 = send(&server_b, &ip1_b).await;
                    check!(
                        r2.status().as_u16() == 200,
                        "server B #2 got {}",
                        r2.status()
                    );
                    let r3 = send(&server_a, &ip1_c).await;
                    if uses_pg_window
                        && attempt == 0
                        && r3.status().as_u16() == 200
                        && ruum_core::now().unix_timestamp().div_euclid(window) != w0
                    {
                        continue;
                    }
                    check!(
                        r3.status().as_u16() == 429
                            && r3.headers().contains_key(header::RETRY_AFTER),
                        "expected shared visitor 429 on server A, got {}",
                        r3.status()
                    );

                    // IP 2 takes the database's 3rd slot on server B.
                    let r4 = send(&server_b, &ip2).await;
                    check!(
                        r4.status().as_u16() == 200,
                        "server B #3 got {}",
                        r4.status()
                    );

                    // IP 3 hits the shared per-database limit on server A.
                    let r5 = send(&server_a, &ip3).await;
                    if uses_pg_window
                        && attempt == 0
                        && r5.status().as_u16() == 200
                        && ruum_core::now().unix_timestamp().div_euclid(window) != w0
                    {
                        continue;
                    }
                    check!(
                        r5.status().as_u16() == 429
                            && r5.headers().contains_key(header::RETRY_AFTER),
                        "expected shared database 429 on server A, got {}",
                        r5.status()
                    );
                    break;
                }
                Ok(())
            }
        ),
        case!(
            "public_database_query_blocks_escapes_and_kills_slow_query",
            [
                "updateProjectPublication",
                "queryDatabase",
                "queryPublicDatabase"
            ],
            "queryPublicDatabase refuses public-schema escape queries via AST validation and kills a slow query with 504 statement_timeout (card PUBQ-2, T-247/T-249)",
            |cx| {
                let tid = cx.a().id;
                let projects = cx.a().projects;
                let db = cx.a().database;

                // Seed 25 extra rows into `plants` so a 6-way cross join exceeds 100 ms.
                let mut rows = Vec::new();
                for i in 3..=27 {
                    rows.push(format!("({i}, 'Species {i}', 'plant {i}')"));
                }
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/databases/{db}/query"))
                        .tenant(tid)
                        .json(json!({
                            "mode": "write",
                            "sql": format!(
                                "insert into plants (id, latin_name, common_name) values {}",
                                rows.join(", ")
                            ),
                        })),
                    &[200],
                )
                .await?;

                cx.ok(
                    Who::Owner,
                    put_pub(
                        tid,
                        projects,
                        json!({
                            "audience": "public",
                            "items": [{
                                "node_id": db,
                                "kind": "database",
                                "public_schema": ["main.plants"],
                            }],
                        }),
                    ),
                    &[200],
                )
                .await?;

                let pub_query_url = format!("/v1/public/tenants/{tid}/databases/{db}/query");
                for bad_sql in [
                    "select * from sqlite_master",
                    "select * from pg_class",
                    "with x as (select id from plants) select id from x",
                    "select * from plants natural join plants",
                    "select rowid from plants",
                    "select * from main.plants",
                    "select * from (select id from hidden_tbl) sub",
                ] {
                    cx.refused(
                        Who::Anonymous,
                        RequestSpec::post(&pub_query_url).json(json!({ "sql": bad_sql })),
                        422,
                        &["statement_not_allowed"],
                    )
                    .await?;
                }

                // A slow cross-join public query is killed by the timeout (504 statement_timeout).
                // `Ctx::call` fails every 5xx answer, so this one goes through the client
                // directly and checks the expected 504 itself.
                let req = RequestSpec::post(&pub_query_url).json(json!({
                    "sql": "select count(*) from plants a, plants b, plants c, plants d, plants e, plants f",
                    "timeout_ms": 100,
                }));
                if let Some(op) = super::operation_of(req.method.as_str(), &req.uri) {
                    cx.called.lock().expect("lock").insert(op);
                }
                let res = ruum_testkit::client::send(&cx.app, &req, cx.p(Who::Anonymous)).await;
                check!(
                    res.status.as_u16() == 504
                        && res.error_code().as_deref() == Some("statement_timeout"),
                    "slow public query: got {} {:?}, expected 504 statement_timeout: {}",
                    res.status,
                    res.error_code(),
                    res.text()
                );
                Ok(())
            }
        ),
    ]
}
