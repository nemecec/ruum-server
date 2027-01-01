//! App cases of card W-3a: `publishAppDeployment` for people (publish and rollback), the
//! `202` of an agent's publish, and the app branch of `restoreVersion`. See [`super::apps`].

use super::apps::*;
use super::{Case, Ctx, Fail};
use crate::{case, check};
use ruum_testkit::client::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};

/// A live app with two releases (v1, then v2) made by `member` in `Projects`. Returns the app,
/// the first live deployment and the second one.
async fn two_releases(cx: &Ctx, name: &str) -> Result<(LiveApp, Value), Fail> {
    let v1 = live_app(cx, cx.a().projects, name, STATIC_MANIFEST).await?;
    let v2 = new_release(
        cx,
        &v1.id,
        cx.a().projects,
        &format!("{name} v2"),
        "runtime: static\nenv:\n  RELEASE: two\n",
    )
    .await?;
    Ok((v1, v2))
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "publish_makes_a_preview_live_and_writes_a_version",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "getApp",
                "listVersions",
                "listAppDeployments"
            ],
            "member publishes a ready preview: 200, the deployment becomes live with a \
             version_id and published_at; listVersions of the app node lists that version; \
             getApp names it as live_deployment and its status reaches ready; \
             listAppDeployments?environment=live lists it",
            |cx| {
                let live = live_app(&cx, cx.a().projects, "published", STATIC_MANIFEST).await?;
                check!(
                    live.live["published_at"].is_string(),
                    "published_at: {}",
                    live.live
                );
                let versions = cx
                    .ok(Who::Member, list_versions(&cx, &live.id), &[200])
                    .await?;
                check!(
                    items(&versions)
                        .iter()
                        .any(|v| v["id"] == live.version().as_str()),
                    "listVersions does not list the version {} of the publish: {versions}",
                    live.version()
                );
                let a = wait_live_is(&cx, &live.id, &live.deployment()).await?;
                let start = std::time::Instant::now();
                let mut a = a;
                while a["status"]["state"] != "ready" {
                    check!(
                        start.elapsed() < DEPLOY_WITHIN,
                        "the app status after a publish: {}",
                        a["status"]
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    a = cx.ok(Who::Member, get_app(&cx, &live.id), &[200]).await?;
                }
                let page = cx
                    .ok(
                        Who::Member,
                        list_deployments(&cx, &live.id, "?environment=live"),
                        &[200],
                    )
                    .await?;
                check!(
                    items(&page)
                        .iter()
                        .any(|d| d["id"] == live.deployment().as_str()),
                    "listAppDeployments does not list the live deployment: {page}"
                );
                Ok(())
            }
        ),
        case!(
            "the_watch_of_a_publish_needs_edit",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "getApp"
            ],
            "after a second publish, getApp as member (edit) has release_watch with the new live \
             deployment in the state watching, without a signal, a target or an issue; as \
             member_view (view) release_watch is null (App.release_watch: callers with edit only)",
            |cx| {
                let (app, v2) = two_releases(&cx, "watched").await?;
                let a = cx.ok(Who::Member, get_app(&cx, &app.id), &[200]).await?;
                let w = &a["release_watch"];
                check!(
                    w["deployment_id"] == v2["id"]
                        && w["state"] == "watching"
                        && w["at"].is_string()
                        && ["signal", "target_deployment_id", "issue_id"]
                            .iter()
                            .all(|k| w.get(k).is_some_and(Value::is_null)),
                    "release_watch of {}: {w}",
                    v2["id"]
                );
                let a = cx
                    .ok(Who::MemberView, get_app(&cx, &app.id), &[200])
                    .await?;
                check!(
                    a.get("release_watch").is_some_and(Value::is_null),
                    "member_view (view) sees release_watch: {}",
                    a["release_watch"]
                );
                Ok(())
            }
        ),
        case!(
            "an_agent_publish_waits_for_a_person",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "updateAgent",
                "getApp",
            ],
            "agent (scope Projects, max_role edit) makes a preview freely, then its \
             publishAppDeployment answers 202 with a pending approval for exactly that \
             deployment and app (AppApprovalRequired); nothing goes live (design 11.1, \
             decision 0006-4)",
            |cx| {
                super::api::set_scope(&cx, Who::Agent, Some(cx.a().projects), "edit").await?;
                let app = new_app(&cx, Who::Member, cx.a().projects, "asked").await?;
                let id = app_id(&app)?;
                let s = site(
                    &cx,
                    Who::Agent,
                    cx.a().projects,
                    "bot site",
                    STATIC_MANIFEST,
                )
                .await?;
                let p = preview(&cx, Who::Agent, &id, from_folder(&s.folder, None)).await?;
                let dep = str_at(&p, "/id")?;
                let body = cx
                    .ok(Who::Agent, publish(&cx, &id, &dep, json!({})), &[202])
                    .await?;
                let a = &body["approval"];
                check!(
                    a["status"] == "pending"
                        && a["deployment_id"] == dep.as_str()
                        && a["app_id"] == id.as_str()
                        && a["id"].is_string(),
                    "the 202 of an agent's publish: {body}"
                );
                let app = cx.ok(Who::Member, get_app(&cx, &id), &[200]).await?;
                check!(
                    app["live_deployment"].is_null(),
                    "the agent's publish went live: {app}"
                );
                let d = cx
                    .ok(Who::Member, get_deployment(&cx, &id, &dep, None), &[200])
                    .await?;
                check!(d["state"] == "ready", "the preview after the 202: {d}");
                Ok(())
            }
        ),
        case!(
            "an_agent_cannot_restore_an_app_version",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "updateAgent",
                "restoreVersion",
                "getApp"
            ],
            "agent (max_role edit) gets 403 permission_denied, hint publishAppDeployment, with \
             the deployment of that version in error.details.deployment_id, for restoreVersion \
             of an app version; the live deployment stays (restoreVersion, step 3)",
            |cx| {
                let (v1, v2) = two_releases(&cx, "kept").await?;
                super::api::set_scope(&cx, Who::Agent, Some(cx.a().projects), "edit").await?;
                let err = cx
                    .refused(
                        Who::Agent,
                        restore_version(&cx, &v1.id, v1.version()),
                        403,
                        &["permission_denied"],
                    )
                    .await?;
                super::api::hint_has(&err, "publishAppDeployment")?;
                check!(
                    err["details"]["deployment_id"] == v1.deployment().as_str(),
                    "error.details.deployment_id is not {}: {err}",
                    v1.deployment()
                );
                let a = cx.ok(Who::Member, get_app(&cx, &v1.id), &[200]).await?;
                check!(
                    a["live_deployment"]["id"] == v2["id"],
                    "the live deployment changed: {}",
                    a["live_deployment"]
                );
                Ok(())
            }
        ),
        case!(
            "a_person_restoring_an_app_version_rolls_back",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "restoreVersion",
                "getApp"
            ],
            "member's restoreVersion of the first release: 200 with a new head version \
             (restored_from = that version); the first release is live again and the second \
             one is superseded (restoreVersion: a rollback with the rules of \
             publishAppDeployment)",
            |cx| {
                let (v1, v2) = two_releases(&cx, "rolled").await?;
                let w = cx
                    .ok(
                        Who::Member,
                        restore_version(&cx, &v1.id, v1.version()),
                        &[200],
                    )
                    .await?;
                check!(
                    w["version"]["restored_from"] == v1.version().as_str(),
                    "restored_from: {w}"
                );
                // The first release is live again (the same deployment, or one with its
                // manifest).
                let start = std::time::Instant::now();
                loop {
                    let a = cx.ok(Who::Member, get_app(&cx, &v1.id), &[200]).await?;
                    let l = &a["live_deployment"];
                    if l["id"] == v1.deployment().as_str()
                        || (l["id"] != v2["id"] && l["manifest"] == v1.live["manifest"])
                    {
                        break;
                    }
                    check!(
                        start.elapsed() < DEPLOY_WITHIN,
                        "the first release is not live after the restore: {l}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                let second = str_at(&v2, "/id")?;
                wait_state(&cx, Who::Member, &v1.id, &second, &["superseded"]).await?;
                Ok(())
            }
        ),
        case!(
            "publishing_an_older_live_deployment_rolls_back",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "getApp",
                "listVersions"
            ],
            "member publishes the superseded first release again: 200, it (or a new \
             deployment with its manifest, not the second release) is live again and a \
             new version is written (publishAppDeployment: a rollback; no migration runs)",
            |cx| {
                let (v1, v2) = two_releases(&cx, "back").await?;
                let before = items(
                    &cx.ok(Who::Member, list_versions(&cx, &v1.id), &[200])
                        .await?,
                )
                .len();
                let old = cx
                    .ok(
                        Who::Member,
                        get_deployment(&cx, &v1.id, v1.deployment(), None),
                        &[200],
                    )
                    .await?;
                check!(old["state"] == "superseded", "the first release: {old}");
                let p = cx
                    .ok(
                        Who::Member,
                        publish(&cx, &v1.id, v1.deployment(), json!({})),
                        &[200],
                    )
                    .await?;
                let id = str_at(&p, "/id")?;
                let back = wait_state(&cx, Who::Member, &v1.id, &id, &["live"]).await?;
                // The first release, not any deployment: the same deployment, or a new one
                // with its manifest.
                check!(
                    id == v1.deployment()
                        || (v2["id"] != id.as_str() && back["manifest"] == v1.live["manifest"]),
                    "the rollback made {id} live, which is not the first release {}: {back}",
                    v1.deployment()
                );
                wait_live_is(&cx, &v1.id, &id).await?;
                let after = items(
                    &cx.ok(Who::Member, list_versions(&cx, &v1.id), &[200])
                        .await?,
                )
                .len();
                check!(
                    after > before,
                    "a rollback wrote no version ({before} before, {after} after)"
                );
                Ok(())
            }
        ),
        case!(
            "ids_of_another_app_are_not_found",
            [
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "addAppRoleGrant",
                "removeAppRoleGrant",
                "listAppRoleGrants",
                "restoreVersion",
                "getApp"
            ],
            "two live apps X and Y of member in one tenant: under Y's path, getAppDeployment \
             and publishAppDeployment of X's live deployment and of X's ready preview, \
             removeAppRoleGrant of X's role grant and restoreVersion of X's version are each \
             404 not_found; afterwards the live deployments of X and Y, X's preview and the \
             role grants of X and Y have not changed",
            |cx| {
                let x = live_app(&cx, cx.a().projects, "app x", ROLES_MANIFEST).await?;
                let y = live_app(&cx, cx.a().projects, "app y", ROLES_MANIFEST).await?;
                let next = site(
                    &cx,
                    Who::Member,
                    cx.a().projects,
                    "app x next",
                    STATIC_MANIFEST,
                )
                .await?;
                let xp = preview(
                    &cx,
                    Who::Member,
                    &x.id,
                    from_folder(&next.folder, Some("next")),
                )
                .await?;
                let xp = str_at(&xp, "/id")?;
                let g = cx
                    .ok(
                        Who::Member,
                        add_role_grant(&cx, &x.id, "approver", Who::Guest),
                        &[201],
                    )
                    .await?;
                let grant = str_at(&g, "/id")?;
                for dep in [x.deployment(), xp.clone()] {
                    cx.refused(
                        Who::Member,
                        get_deployment(&cx, &y.id, &dep, None),
                        404,
                        &["not_found"],
                    )
                    .await?;
                    cx.refused(
                        Who::Member,
                        publish(&cx, &y.id, &dep, json!({})),
                        404,
                        &["not_found"],
                    )
                    .await?;
                }
                cx.refused(
                    Who::Member,
                    remove_role_grant(&cx, &y.id, &grant),
                    404,
                    &["not_found"],
                )
                .await?;
                cx.refused(
                    Who::Member,
                    restore_version(&cx, &y.id, x.version()),
                    404,
                    &["not_found"],
                )
                .await?;
                for app in [&x, &y] {
                    let a = cx.ok(Who::Member, get_app(&cx, &app.id), &[200]).await?;
                    check!(
                        a["live_deployment"]["id"] == app.deployment().as_str(),
                        "the live deployment of {} changed: {}",
                        app.id,
                        a["live_deployment"]
                    );
                }
                let p = cx
                    .ok(Who::Member, get_deployment(&cx, &x.id, &xp, None), &[200])
                    .await?;
                check!(p["state"] == "ready", "X's preview changed: {p}");
                let xg = items(
                    &cx.ok(Who::Member, list_role_grants(&cx, &x.id, ""), &[200])
                        .await?,
                );
                check!(
                    xg.iter().any(|g| g["id"] == grant.as_str()),
                    "X's role grant is gone: {xg:?}"
                );
                let yg = items(
                    &cx.ok(Who::Member, list_role_grants(&cx, &y.id, ""), &[200])
                        .await?,
                );
                check!(yg.is_empty(), "Y got role grants: {yg:?}");
                Ok(())
            }
        ),
        case!(
            "rollback_across_a_migration_needs_force",
            [
                "createDatabase",
                "getDatabase",
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "listDatabaseMigrations",
                "getApp"
            ],
            "after a release whose migration ran, publishing an older deployment without force \
             is refused and with force: true goes live, keeping the database as it is \
             (publishAppDeployment)",
            |cx| {
                let db = super::api::new_database(
                    &cx,
                    Who::Member,
                    cx.a().projects,
                    "rollback mig db",
                    super::api::Engine::Postgres,
                )
                .await?;
                let v1 =
                    live_app(&cx, cx.a().projects, "rollback mig app", STATIC_MANIFEST).await?;
                let manifest = format!(
                    "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n\
                     migrations:\n  db: migrations/\n"
                );
                let s2 = site(
                    &cx,
                    Who::Member,
                    cx.a().projects,
                    "rollback mig v2",
                    &manifest,
                )
                .await?;
                let mdir = new_folder(&cx, Who::Member, &s2.folder, "migrations").await?;
                write_file(
                    &cx,
                    Who::Member,
                    &mdir,
                    "0001_plants.sql",
                    b"create table plants (id integer primary key, name text);\n",
                )
                .await?;
                let p2 = preview(&cx, Who::Member, &v1.id, from_folder(&s2.folder, None)).await?;
                let p2_id = str_at(&p2, "/id")?;
                let live2 = go_live(&cx, Who::Member, &v1.id, &p2_id).await?;
                check!(
                    live2["migrations"][0]["status"] == "applied",
                    "live2 migrations: {live2}"
                );
                // Rolling back to v1 without force is 409 conflict with force_required: true.
                let err = cx
                    .refused(
                        Who::Member,
                        publish(&cx, &v1.id, v1.deployment(), json!({})),
                        409,
                        &["conflict"],
                    )
                    .await?;
                check!(
                    err["details"]["force_required"] == true && err["hint"] == "force_rollback",
                    "expected force_required: {err}"
                );
                // With force: true, the rollback goes live.
                let forced = cx
                    .ok(
                        Who::Member,
                        publish(&cx, &v1.id, v1.deployment(), json!({ "force": true })),
                        &[200],
                    )
                    .await?;
                let forced_id = str_at(&forced, "/id")?;
                wait_state(&cx, Who::Member, &v1.id, &forced_id, &["live"]).await?;
                wait_live_is(&cx, &v1.id, &forced_id).await?;
                // The database stays as it is: the migration is still applied.
                let migs = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/databases/{db}/migrations"))
                            .tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                check!(
                    migs["items"].as_array().is_some_and(|a| a
                        .iter()
                        .any(|r| r["name"] == "0001_plants" && r["status"] == "applied")),
                    "the rollback changed the database: {migs}"
                );
                Ok(())
            }
        ),
        case!(
            "publish_runs_migrations_and_skips_applied",
            [
                "createDatabase",
                "getDatabase",
                "createApp",
                "createNode",
                "putContent",
                "createAppDeployment",
                "getAppDeployment",
                "publishAppDeployment",
                "listDatabaseMigrations",
                "getApp"
            ],
            "publishing a deployment with migrations applies them on the live database and lists \
             them on the live deployment; publishing another preview with the same migrations skips \
             them (already_applied)",
            |cx| {
                let db = super::api::new_database(
                    &cx,
                    Who::Member,
                    cx.a().projects,
                    "pub mig db",
                    super::api::Engine::Postgres,
                )
                .await?;
                let app =
                    app_id(&new_app(&cx, Who::Member, cx.a().projects, "pub mig app").await?)?;
                let manifest = format!(
                    "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n\
                     migrations:\n  db: migrations/\n"
                );
                let s1 = site(&cx, Who::Member, cx.a().projects, "pub mig s1", &manifest).await?;
                let m1 = new_folder(&cx, Who::Member, &s1.folder, "migrations").await?;
                write_file(
                    &cx,
                    Who::Member,
                    &m1,
                    "0001_plants.sql",
                    b"create table plants (id integer primary key, name text);\n",
                )
                .await?;
                let p1 = preview(&cx, Who::Member, &app, from_folder(&s1.folder, None)).await?;
                let live1 = go_live(&cx, Who::Member, &app, &str_at(&p1, "/id")?).await?;
                check!(
                    live1["migrations"].as_array().map(|a| a.len()) == Some(1)
                        && live1["migrations"][0]["status"] == "applied",
                    "live1 migrations: {live1}"
                );
                let migs = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/databases/{db}/migrations"))
                            .tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                let mig_list = migs["items"]
                    .as_array()
                    .ok_or_else(|| Fail::Failed(format!("expected migrations items: {migs}")))?;
                check!(
                    mig_list
                        .iter()
                        .any(|r| r["name"] == "0001_plants" && r["status"] == "applied"),
                    "live DB migrations: {migs}"
                );

                // Republishing with identical migration skips it (`already_applied`).
                let p2 = preview(&cx, Who::Member, &app, from_folder(&s1.folder, None)).await?;
                let live2 = go_live(&cx, Who::Member, &app, &str_at(&p2, "/id")?).await?;
                check!(
                    live2["migrations"][0]["status"] == "already_applied",
                    "live2 migrations: {live2}"
                );
                Ok(())
            }
        ),
    ]
}
