//! The cases of card L-2: a gallery template ("static site") through `instantiateTemplate` to a
//! ready preview, with `project.yaml` and the copied archive in the new project, and the long
//! poll of `getTemplateSetup`. Who may call the two operations is in the permission and
//! isolation suites (`permissions.rs`, `isolation.rs`). The review cases (review L-2): guests
//! and agents, placeholders a guest may fill, the binding check of a template's app, never
//! into the template itself, the template's own `project.yaml`, the cap of running setups.
//! Tenant templates of these cases are made through the services as `member` (the template
//! files are not what the cases test).

use super::api::hint_has;
use super::{Case, Ctx, Fail};
use crate::{case, check};
use ruum_testkit::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn instantiate(cx: &Ctx, template: &str, name: &str) -> RequestSpec {
    RequestSpec::post(format!("/v1/templates/{template}/instantiate"))
        .tenant(cx.a().id)
        .json(json!({ "parent_id": cx.a().projects, "name": name }))
}

fn setup(cx: &Ctx, id: &str, wait: u64) -> RequestSpec {
    RequestSpec::get(format!("/v1/template-setups/{id}?wait={wait}")).tenant(cx.a().id)
}

/// Polls the setup until it is no longer `running` (at most two minutes).
async fn finished(cx: &Ctx, who: Who, id: &str) -> Result<Value, Fail> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let s = cx.ok(who, setup(cx, id, 10), &[200]).await?;
        if s["state"] != "running" {
            return Ok(s);
        }
        check!(Instant::now() < deadline, "the setup did not end: {s}");
    }
}

/// `member`'s context in tenant A (for the services).
fn member_ctx(cx: &Ctx) -> ruum_core::actor::Context {
    ruum_core::actor::Context {
        tenant: cx.a().id,
        actor: ruum_core::actor::Actor::user(cx.a().user_id(Who::Member)),
        scope: None,
        idempotency_key: None,
    }
}

fn failed(what: &str, e: impl std::fmt::Display) -> Fail {
    Fail::Failed(format!("{what}: {e}"))
}

/// A tenant template folder in `Projects` with these files (flat), made by `member` through
/// the services. Returns its ID.
async fn tenant_template(cx: &Ctx, name: &str, files: &[(&str, Vec<u8>)]) -> Result<String, Fail> {
    use ruum_core::nodes::{NewNode, NodeKind, OnConflict};
    let s = &cx.state.services;
    let c = member_ctx(cx);
    let folder = s
        .nodes
        .create(
            &c,
            NewNode {
                parent_id: cx.a().projects,
                name: name.into(),
                kind: NodeKind::Folder,
                node_type: Some(ruum_core::templates::NODE_TYPE.into()),
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .map_err(|e| failed("the template folder", e))?
        .value
        .id;
    for (file, data) in files {
        let f = s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: folder,
                    name: (*file).into(),
                    kind: NodeKind::File,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .map_err(|e| failed("a template file", e))?
            .value
            .id;
        s.transfers
            .put_content(&c, f, data.clone().into(), None, None)
            .await
            .map_err(|e| failed("a template file's content", e))?;
    }
    Ok(folder.to_string())
}

/// The names of the children of `node` (as the owner).
async fn names(cx: &Ctx, node: &str) -> Result<Vec<String>, Fail> {
    let kids = cx
        .ok(
            Who::Owner,
            RequestSpec::get(format!("/v1/nodes/{node}/children")).tenant(cx.a().id),
            &[200],
        )
        .await?;
    Ok(kids["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| n["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

fn instantiate_in(cx: &Ctx, template: &str, parent: &str, body: Value) -> RequestSpec {
    let mut body = body;
    body["parent_id"] = json!(parent);
    RequestSpec::post(format!("/v1/templates/{template}/instantiate"))
        .tenant(cx.a().id)
        .json(body)
}

fn id_of(v: &Value) -> Result<String, Fail> {
    match v["id"].as_str() {
        Some(id) => Ok(id.to_string()),
        None => crate::fail!("no id in {v}"),
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "a_gallery_template_makes_a_project_with_a_ready_preview",
            [
                "instantiateTemplate",
                "getTemplateSetup",
                "listChildren",
                "trashNode",
                "purgeNode"
            ],
            "instantiateTemplate answers 202 with the setup (running, every step pending or \
             running); the static site template ends done with its app and a ready preview; the \
             project holds project.yaml and the archive, never template.yaml; the project can be \
             trashed and purged with its setup (card L-2)",
            |cx| {
                let first = cx
                    .ok(
                        Who::Member,
                        instantiate(&cx, "gallery:static-site", "brochure"),
                        &[202],
                    )
                    .await?;
                check!(first["state"] == "running", "{first}");
                check!(first["template_id"] == "gallery:static-site", "{first}");
                check!(first["template_version"] == "1.0.0", "{first}");
                check!(first["open_placeholders"] == json!([]), "{first}");
                let id = id_of(&first)?;
                let done = finished(&cx, Who::Member, &id).await?;
                check!(done["state"] == "done", "{done}");
                let kinds: Vec<&str> = done["steps"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|s| s["kind"].as_str()).collect())
                    .unwrap_or_default();
                check!(
                    kinds == ["file", "app", "preview", "grants"],
                    "the steps: {done}"
                );
                check!(
                    done["steps"]
                        .as_array()
                        .is_some_and(|a| a.iter().all(|s| s["state"] == "done")),
                    "{done}"
                );
                let Some(project) = done["project_id"].as_str() else {
                    crate::fail!("no project_id: {done}");
                };
                let kids = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/nodes/{project}/children")).tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                let names: Vec<&str> = kids["items"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|n| n["name"].as_str()).collect())
                    .unwrap_or_default();
                for n in ["project.yaml", "app.tar.gz", "site"] {
                    check!(names.contains(&n), "{n} is in the project: {names:?}");
                }
                check!(!names.contains(&"template.yaml"), "{names:?}");
                // The project goes to the trash and is purged; its setup goes with it.
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{project}/trash")).tenant(cx.a().id),
                    &[200],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::new(axum::http::Method::DELETE, format!("/v1/nodes/{project}"))
                        .tenant(cx.a().id),
                    &[200, 204],
                )
                .await?;
                cx.refused(Who::Member, setup(&cx, &id, 0), 404, &["not_found"])
                    .await?;
                Ok(())
            }
        ),
        case!(
            "get_template_setup_holds_until_a_step_changes",
            ["instantiateTemplate", "getTemplateSetup"],
            "getTemplateSetup with wait holds at most that long and answers early when a step \
             changes; a finished setup answers at once (card L-2, like getAppDeployment)",
            |cx| {
                let first = cx
                    .ok(
                        Who::Member,
                        instantiate(&cx, "gallery:static-site", "waiting"),
                        &[202],
                    )
                    .await?;
                let id = id_of(&first)?;
                let started = Instant::now();
                let next = cx.ok(Who::Member, setup(&cx, &id, 30), &[200]).await?;
                check!(
                    started.elapsed() < Duration::from_secs(25),
                    "the hold ends at the change"
                );
                check!(
                    next["steps"] != first["steps"] || next["state"] != first["state"],
                    "{first} then {next}"
                );
                let done = finished(&cx, Who::Member, &id).await?;
                let started = Instant::now();
                let again = cx.ok(Who::Member, setup(&cx, &id, 30), &[200]).await?;
                check!(
                    started.elapsed() < Duration::from_secs(3),
                    "no hold at the end"
                );
                check!(again == done, "{again} != {done}");
                // `wait` is 0 to 30.
                cx.refused(
                    Who::Member,
                    setup(&cx, &id, 31),
                    422,
                    &["validation_failed"],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "guests_and_agents_instantiate_only_with_their_rights",
            [
                "instantiateTemplate",
                "getTemplateSetup",
                "updateTenant",
                "listChildren"
            ],
            "a guest with edit on the parent gets 403 guests_create_resources while the policy \
             is false and nothing is written, 202 when it is true; the narrow agent (scope \
             Projects, view) gets 403 and agent_out (scope Private) 404, nothing written \
             (review L-2, change 6)",
            |cx| {
                let projects = cx.a().projects.to_string();
                let err = cx
                    .refused(
                        Who::GuestEdit,
                        instantiate(&cx, "gallery:static-site", "by guest"),
                        403,
                        &["permission_denied"],
                    )
                    .await?;
                hint_has(&err, "guests_create_resources")?;
                cx.refused(
                    Who::Agent,
                    instantiate(&cx, "gallery:static-site", "by agent"),
                    403,
                    &["permission_denied", "scope_exceeded"],
                )
                .await?;
                cx.refused(
                    Who::AgentOut,
                    instantiate(&cx, "gallery:static-site", "by agent out"),
                    404,
                    &["not_found"],
                )
                .await?;
                let now = names(&cx, &projects).await?;
                for n in ["by guest", "by agent", "by agent out"] {
                    check!(!now.iter().any(|x| x == n), "{n} was written: {now:?}");
                }
                super::api::guests_create_resources(&cx, true).await?;
                let first = cx
                    .ok(
                        Who::GuestEdit,
                        instantiate(&cx, "gallery:static-site", "by guest"),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::GuestEdit, &id_of(&first)?).await?;
                check!(done["state"] == "done", "{done}");
                Ok(())
            }
        ),
        case!(
            "a_guest_fills_only_placeholders_it_may_give",
            [
                "instantiateTemplate",
                "getTemplateSetup",
                "updateTenant",
                "listGrants"
            ],
            "a guest with edit fills a comment placeholder (a grant on the project) but not a \
             manage placeholder: the grants step fails and no manage grant is written (review \
             L-2, change 6)",
            |cx| {
                let kit = tenant_template(
                    &cx,
                    "roles kit",
                    &[(
                        "template.yaml",
                        b"kind: project\nname: Roles\nversion: \"0\"\nplaceholders:\n  lead:\n    \
                          description: The lead\n    role: manage\n  client:\n    \
                          description: The client\n    role: comment\n"
                            .to_vec(),
                    )],
                )
                .await?;
                super::api::guests_create_resources(&cx, true).await?;
                let projects = cx.a().projects.to_string();
                let grantee = json!([{ "type": "user", "id": cx.p(Who::MemberView).id }]);
                // manage: the grants step fails, no grant.
                let first = cx
                    .ok(
                        Who::GuestEdit,
                        instantiate_in(
                            &cx,
                            &kit,
                            &projects,
                            json!({ "name": "led", "placeholders": { "lead": grantee } }),
                        ),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::GuestEdit, &id_of(&first)?).await?;
                check!(done["state"] == "failed", "{done}");
                let last = &done["steps"][done["steps"]
                    .as_array()
                    .map_or(0, |a| a.len())
                    .saturating_sub(1)];
                check!(
                    last["kind"] == "grants" && last["state"] == "failed",
                    "{done}"
                );
                let project = done["project_id"].as_str().unwrap_or_default().to_string();
                let grants = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get(format!("/v1/nodes/{project}/grants")).tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                let viewer = cx.p(Who::MemberView).id.to_string();
                check!(
                    !grants["items"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|g| {
                            g["grantee"]["id"].as_str() == Some(viewer.as_str())
                                && g["inherited_from"].is_null()
                        })),
                    "a grant was written: {grants}"
                );
                // comment: done, with the grant (positive control).
                let first = cx
                    .ok(
                        Who::GuestEdit,
                        instantiate_in(
                            &cx,
                            &kit,
                            &projects,
                            json!({ "name": "reviewed", "placeholders": { "client": grantee } }),
                        ),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::GuestEdit, &id_of(&first)?).await?;
                check!(done["state"] == "done", "{done}");
                check!(done["open_placeholders"] == json!(["lead"]), "{done}");
                let project = done["project_id"].as_str().unwrap_or_default().to_string();
                let grants = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get(format!("/v1/nodes/{project}/grants")).tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                check!(
                    grants["items"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|g| {
                            g["grantee"]["id"].as_str() == Some(viewer.as_str())
                                && g["role"] == "comment"
                        })),
                    "the comment grant: {grants}"
                );
                Ok(())
            }
        ),
        case!(
            "a_template_app_binds_only_nodes_of_its_project",
            ["instantiateTemplate", "getTemplateSetup"],
            "the preview of a template's app whose binding names a node outside the new project \
             fails, and nothing deploys, though the caller may read the node (review L-2, \
             change 1)",
            |cx| {
                let archive = ruum_core::templates::source::pack_tar_gz(&[(
                    "app.yaml".to_string(),
                    false,
                    &b"runtime: static\nbindings:\n  docs:\n    node: /Projects\n    role: view\n"
                        [..],
                )])
                .map_err(|e| failed("the archive", e))?;
                let kit = tenant_template(
                    &cx,
                    "bound kit",
                    &[
                        (
                            "template.yaml",
                            b"kind: project\nname: Bound\nversion: \"0\"\nsetup:\n  - app:\n      \
                              name: site\n      archive: site.tar.gz\n"
                                .to_vec(),
                        ),
                        ("site.tar.gz", archive),
                    ],
                )
                .await?;
                let projects = cx.a().projects.to_string();
                let first = cx
                    .ok(
                        Who::Member,
                        instantiate_in(&cx, &kit, &projects, json!({ "name": "bound" })),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::Member, &id_of(&first)?).await?;
                check!(done["state"] == "failed", "{done}");
                let preview = done["steps"]
                    .as_array()
                    .and_then(|a| a.iter().find(|s| s["kind"] == "preview"))
                    .cloned()
                    .unwrap_or(Value::Null);
                check!(preview["state"] == "failed", "{done}");
                check!(
                    preview["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("outside the new project")),
                    "{preview}"
                );
                let Some(app) = done["steps"]
                    .as_array()
                    .and_then(|a| a.iter().find(|s| s["kind"] == "app"))
                    .and_then(|s| s["node_id"].as_str())
                    .and_then(|s| s.parse().ok())
                else {
                    crate::fail!("no app node: {done}");
                };
                let a = cx
                    .state
                    .services
                    .apps
                    .get(&member_ctx(&cx), ruum_core::NodeId(app))
                    .await
                    .map_err(|e| failed("getApp", e))?;
                check!(a.previews.is_empty(), "nothing deployed: {:?}", a.previews);
                Ok(())
            }
        ),
        case!(
            "a_template_is_never_instantiated_into_itself",
            ["instantiateTemplate", "getTemplateSetup", "listChildren"],
            "instantiateTemplate with the template folder as parent_id is 422 with the pointer \
             /parent_id and writes nothing; next to the template it works (review L-2, change \
             5)",
            |cx| {
                let kit = tenant_template(
                    &cx,
                    "self kit",
                    &[(
                        "template.yaml",
                        b"kind: project\nname: Self\nversion: \"0\"\n".to_vec(),
                    )],
                )
                .await?;
                let err = cx
                    .refused(
                        Who::Member,
                        instantiate_in(&cx, &kit, &kit, json!({ "name": "inside" })),
                        422,
                        &["validation_failed"],
                    )
                    .await?;
                hint_has(&err, "/parent_id")?;
                let kids = names(&cx, &kit).await?;
                check!(!kids.iter().any(|n| n == "inside"), "{kids:?}");
                let projects = cx.a().projects.to_string();
                let first = cx
                    .ok(
                        Who::Member,
                        instantiate_in(&cx, &kit, &projects, json!({ "name": "inside" })),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::Member, &id_of(&first)?).await?;
                check!(done["state"] == "done", "{done}");
                Ok(())
            }
        ),
        case!(
            "the_template_project_file_is_kept",
            ["instantiateTemplate", "getTemplateSetup", "listChildren"],
            "the template's own project.yaml (agent settings) is the base of the project's: \
             every key stays and template_ref names the template (review L-2, change 4)",
            |cx| {
                let kit = tenant_template(
                    &cx,
                    "settings kit",
                    &[
                        (
                            "template.yaml",
                            b"kind: project\nname: Settings\nversion: \"0\"\n".to_vec(),
                        ),
                        ("project.yaml", b"agents:\n  harness: x\n".to_vec()),
                    ],
                )
                .await?;
                let projects = cx.a().projects.to_string();
                let first = cx
                    .ok(
                        Who::Member,
                        instantiate_in(&cx, &kit, &projects, json!({ "name": "settings" })),
                        &[202],
                    )
                    .await?;
                let done = finished(&cx, Who::Member, &id_of(&first)?).await?;
                check!(done["state"] == "done", "{done}");
                let Some(project) = done["project_id"].as_str() else {
                    crate::fail!("no project_id: {done}");
                };
                check!(
                    names(&cx, project)
                        .await?
                        .iter()
                        .any(|n| n == "project.yaml"),
                    "project.yaml is in the project"
                );
                let s = &cx.state.services;
                let c = member_ctx(&cx);
                let file = s
                    .nodes
                    .get_by_path(
                        &c,
                        &format!(
                            "{}/project.yaml",
                            s.nodes
                                .path_of(
                                    &c,
                                    ruum_core::NodeId(
                                        project.parse().map_err(|e| failed("id", e))?
                                    )
                                )
                                .await
                                .map_err(|e| failed("path", e))?
                        ),
                    )
                    .await
                    .map_err(|e| failed("project.yaml", e))?;
                let content = s
                    .transfers
                    .open_content(&c, file.id, None, None)
                    .await
                    .map_err(|e| failed("content", e))?;
                let mut text = Vec::new();
                let mut body = content.body;
                while let Some(chunk) = futures::StreamExt::next(&mut body).await {
                    text.extend_from_slice(&chunk.map_err(|e| failed("content", e))?);
                }
                let text = String::from_utf8_lossy(&text).to_string();
                let v: Value = serde_json::from_str(text.split_once('\n').map_or("", |x| x.1))
                    .map_err(|e| failed("project.yaml is JSON", e))?;
                check!(v["agents"]["harness"] == "x", "{text}");
                check!(v["template_ref"]["template_id"] == json!(kit), "{text}");
                Ok(())
            }
        ),
        case!(
            "a_tenant_runs_at_most_the_cap_of_setups",
            ["instantiateTemplate", "listChildren"],
            "with MAX_RUNNING_SETUPS running setups in the tenant, instantiateTemplate is 409 \
             conflict and writes nothing (review L-2, change 3)",
            |cx| {
                use ruum_core::templates::setup::{
                    MAX_RUNNING_SETUPS, SetupRow, SetupState, Step, StepKind, StepState,
                };
                let c = member_ctx(&cx);
                for _ in 0..MAX_RUNNING_SETUPS {
                    cx.state
                        .services
                        .template_setups
                        .insert(&SetupRow {
                            tenant_id: cx.a().id,
                            id: uuid::Uuid::now_v7(),
                            template_id: "gallery:static-site".into(),
                            template_version: "1.0.0".into(),
                            project_node_id: cx.a().projects,
                            state: SetupState::Running,
                            steps: vec![Step {
                                name: "template files".into(),
                                kind: StepKind::File,
                                state: StepState::Running,
                                node_id: None,
                                message: None,
                            }],
                            open_placeholders: Vec::new(),
                            created_by: c.actor,
                            created_at: ruum_core::now(),
                            finished_at: None,
                        })
                        .await
                        .map_err(|e| failed("a running setup", e))?;
                }
                cx.refused(
                    Who::Member,
                    instantiate(&cx, "gallery:static-site", "over the cap"),
                    409,
                    &["conflict"],
                )
                .await?;
                let now = names(&cx, &cx.a().projects.to_string()).await?;
                check!(!now.iter().any(|n| n == "over the cap"), "{now:?}");
                Ok(())
            }
        ),
        case!(
            "a_confirmed_template_version_names_its_content",
            [
                "getTemplate",
                "instantiateTemplate",
                "getTemplateSetup",
                "listChildren"
            ],
            "The version of a tenant template names the content of its template.yaml: after a save \
             that kept the version ID, a setup with the version that a person saw is refused and \
             writes nothing; with the new version it starts (backlog T-571)",
            |cx| {
                let yaml = |name: &str| {
                    format!("kind: project\nname: {name}\nversion: \"0\"\n").into_bytes()
                };
                let files = [("template.yaml", yaml("Seen"))];
                let id = tenant_template(&cx, "confirmed kit", &files).await?;
                let get = || RequestSpec::get(format!("/v1/templates/{id}")).tenant(cx.a().id);
                let seen = cx.ok(Who::Member, get(), &[200]).await?;
                let c = member_ctx(&cx);
                let s = &cx.state.services;
                let folder: ruum_core::NodeId = id.parse().map_err(|e| failed("the ID", e))?;
                let kids = s
                    .nodes
                    .list_children(&c, folder, Default::default(), Default::default())
                    .await
                    .map_err(|e| failed("the files", e))?;
                let Some(manifest) = kids.items.iter().find(|n| n.name == "template.yaml") else {
                    crate::fail!("no template.yaml");
                };
                let saved = s
                    .transfers
                    .put_content(&c, manifest.id, yaml("Later").into(), None, None)
                    .await
                    .map_err(|e| failed("the save", e))?;
                check!(
                    Some(saved.value.1.id) == manifest.head_version,
                    "the save joined the version that is there"
                );
                let now = cx.ok(Who::Member, get(), &[200]).await?;
                check!(now["version"] != seen["version"], "{now}");
                let with = |v: &Value| {
                    let body = json!({ "name": "confirmed", "version": v });
                    instantiate_in(&cx, &id, &cx.a().projects.to_string(), body)
                };
                cx.refused(
                    Who::Member,
                    with(&seen["version"]),
                    422,
                    &["validation_failed"],
                )
                .await?;
                let there = names(&cx, &cx.a().projects.to_string()).await?;
                check!(!there.iter().any(|n| n == "confirmed"), "{there:?}");
                let started = cx.ok(Who::Member, with(&now["version"]), &[202]).await?;
                check!(started["template_version"] == now["version"], "{started}");
                let done = finished(&cx, Who::Member, &id_of(&started)?).await?;
                check!(done["state"] == "done", "{done}");
                Ok(())
            }
        ),
    ]
}
