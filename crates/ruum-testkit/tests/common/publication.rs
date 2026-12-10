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

async fn has_public_tuple(cx: &Ctx, node: NodeId) -> Result<bool, Fail> {
    let rels = cx
        .state
        .services
        .authz
        .read(&ObjectRef::node(node))
        .await
        .map_err(|e| Fail::Failed(format!("authz read failed: {e}")))?;
    Ok(rels.iter().any(|r| {
        r.relation == "viewer"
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
            "a folder, a file, an issue node, the issues and repo kinds, a database (it can have branch children), a mismatched kind and an app outside the project are 422 validation_failed with hint item_not_publishable at /items/0, and no public tuple is written (card V-1a)",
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
                        "database kind (has branch child_types)",
                        json!({
                            "node_id": cx.a().database,
                            "kind": "database",
                            "public_schema": ["public.plants"],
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
    ]
}
