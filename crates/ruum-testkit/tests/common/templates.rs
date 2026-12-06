//! The cases of card L-2: a gallery template ("static site") through `instantiateTemplate` to a
//! ready preview, with `project.yaml` and the copied archive in the new project, and the long
//! poll of `getTemplateSetup`. Who may call the two operations is in the permission and
//! isolation suites (`permissions.rs`, `isolation.rs`).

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
    ]
}
