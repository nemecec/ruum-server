//! Issue cases of card X-1 (`createIssue`, `listIssues`, `getIssue`, `updateIssue`,
//! `listIssueEvents`): who files (comment on the folder; a commenter sets no assignee, status or
//! links; an agent with scope `view` files nothing), the source from the caller, the filing
//! rate limit, mutes of at most 30 days, the manual reopen and `If-Match`, paging over more
//! than one page, the report only with `edit` and never in a copy, and an issue of tenant B
//! named by its ID. They run on the backend of `RUUM_SUITE_BACKEND` (memory and Postgres).

use super::{Case, Ctx, Fail};
use crate::{case, check};
use axum::http::Method;
use ruum_testkit::client::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};

fn bug(cx: &Ctx, title: &str) -> Value {
    json!({
        "parent_id": cx.a().projects,
        "template_id": "gallery:bug",
        "title": title,
        "fields": { "steps": "open the list", "actual": "nothing happens" },
    })
}

fn create(cx: &Ctx, body: Value) -> RequestSpec {
    RequestSpec::post("/v1/issues").tenant(cx.a().id).json(body)
}

fn patch(cx: &Ctx, id: &str, body: Value) -> RequestSpec {
    RequestSpec::new(Method::PATCH, format!("/v1/issues/{id}"))
        .tenant(cx.a().id)
        .json(body)
}

fn id_of(v: &Value) -> Result<String, Fail> {
    match v.pointer("/issue/node/id").and_then(Value::as_str) {
        Some(s) => Ok(s.to_string()),
        None => Err(Fail::Failed(format!("no issue.node.id in {v}"))),
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "a_commenter_files_but_sets_no_assignee_status_or_links",
            ["createIssue"],
            "createIssue: comment on the folder files; a caller with only comment may not set \
             assignee, status or links (403 permission_denied); decision 0006 answer 7",
            |cx| {
                let v = cx
                    .ok(
                        Who::MemberComment,
                        create(&cx, bug(&cx, "commenter")),
                        &[201],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/source") == Some(&json!("person")),
                    "a user's issue has source person: {v}"
                );
                let member = cx.a().user_id(Who::Member).0;
                for (field, value) in [
                    ("assignee", json!(member)),
                    ("app_id", json!(cx.a().app)),
                    ("status", json!("closed")),
                    ("links", json!({ "app_id": cx.a().app })),
                ] {
                    let mut body = bug(&cx, "with more");
                    body[field] = value;
                    cx.refused(
                        Who::MemberComment,
                        create(&cx, body),
                        403,
                        &["permission_denied"],
                    )
                    .await?;
                }
                // A member (edit) sets the assignee and the app.
                let mut body = bug(&cx, "member's");
                body["assignee"] = json!(member);
                body["app_id"] = json!(cx.a().app);
                let v = cx.ok(Who::Member, create(&cx, body), &[201]).await?;
                check!(
                    v.pointer("/issue/content/assignee/id") == Some(&json!(member)),
                    "the member's assignee is kept: {v}"
                );
                Ok(())
            }
        ),
        case!(
            "the_source_is_taken_from_the_caller",
            ["createIssue"],
            "createIssue: source is person for a user and agent for an agent, never from the \
             body; an agent with scope view cannot file where its user can",
            |cx| {
                let mut body = bug(&cx, "forged source");
                body["source"] = json!("monitoring");
                let v = cx.ok(Who::Owner, create(&cx, body.clone()), &[201]).await?;
                check!(
                    v.pointer("/issue/content/source") == Some(&json!("person")),
                    "the body's source is ignored: {v}"
                );
                cx.ok(Who::Member, create(&cx, bug(&cx, "user can")), &[201])
                    .await?;
                cx.refused(Who::Agent, create(&cx, body), 403, &[]).await?;
                Ok(())
            }
        ),
        case!(
            "filing_is_rate_limited_per_principal",
            ["createIssue"],
            "createIssue: filing is rate limited per principal (429 with Retry-After)",
            |cx| {
                let mut limited = None;
                for n in 0..12 {
                    let res = cx
                        .send(Who::Member, create(&cx, bug(&cx, &format!("spam {n}"))))
                        .await?;
                    if res.status.as_u16() == 429 {
                        limited = Some(res);
                        break;
                    }
                    check!(res.status.as_u16() == 201, "filing {n}: {}", res.text());
                }
                let Some(res) = limited else {
                    return Err(Fail::Failed("12 filings in a row were not limited".into()));
                };
                check!(
                    res.headers.contains_key("retry-after"),
                    "429 without Retry-After"
                );
                // Another principal is not limited.
                cx.ok(Who::Owner, create(&cx, bug(&cx, "owner")), &[201])
                    .await?;
                Ok(())
            }
        ),
        case!(
            "mutes_are_at_most_30_days_and_a_manual_reopen_works",
            ["createIssue", "updateIssue", "getIssue"],
            "updateIssue: muted_until at most 30 days ahead (422), muted true is 7 days; closing \
             and reopening by hand; If-Match",
            |cx| {
                let v = cx
                    .ok(Who::Member, create(&cx, bug(&cx, "noisy")), &[201])
                    .await?;
                let id = id_of(&v)?;
                // Far more than 30 days ahead.
                let far = "2099-01-01T00:00:00Z";
                cx.refused(
                    Who::Member,
                    patch(&cx, &id, json!({ "muted_until": far })),
                    422,
                    &["validation_failed"],
                )
                .await?;
                let v = cx
                    .ok(
                        Who::Member,
                        patch(&cx, &id, json!({ "muted": true })),
                        &[200],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/muted_until")
                        .is_some_and(Value::is_string),
                    "muted true sets muted_until: {v}"
                );
                let v = cx
                    .ok(
                        Who::Member,
                        patch(&cx, &id, json!({ "status": "closed" })),
                        &[200],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/status") == Some(&json!("closed")),
                    "closed: {v}"
                );
                let v = cx
                    .ok(
                        Who::Member,
                        patch(&cx, &id, json!({ "status": "open" })),
                        &[200],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/status") == Some(&json!("open")),
                    "reopened: {v}"
                );
                let res = cx
                    .send(
                        Who::Member,
                        RequestSpec::get(format!("/v1/issues/{id}")).tenant(cx.a().id),
                    )
                    .await?;
                check!(res.status.as_u16() == 200, "getIssue: {}", res.text());
                check!(res.headers.contains_key("etag"), "getIssue has an ETag");
                cx.refused(
                    Who::Member,
                    patch(&cx, &id, json!({ "title": "stale" })).header("if-match", "\"1\""),
                    412,
                    &[],
                )
                .await?;
                cx.refused(
                    Who::MemberComment,
                    patch(&cx, &id, json!({ "status": "closed" })),
                    403,
                    &[],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "listing_issues_goes_over_more_than_one_page",
            ["createIssue", "listIssues"],
            "listIssues: cursor paging over more than one page; filters by status and app",
            |cx| {
                for n in 0..3 {
                    cx.ok(
                        Who::Owner,
                        create(&cx, bug(&cx, &format!("page {n}"))),
                        &[201],
                    )
                    .await?;
                }
                let mut ids = std::collections::BTreeSet::new();
                let mut cursor: Option<String> = None;
                let mut pages = 0;
                loop {
                    let mut uri = "/v1/issues?limit=2".to_string();
                    if let Some(c) = &cursor {
                        uri.push_str(&format!("&cursor={c}"));
                    }
                    let v = cx
                        .ok(Who::Owner, RequestSpec::get(uri).tenant(cx.a().id), &[200])
                        .await?;
                    pages += 1;
                    for i in v["items"].as_array().cloned().unwrap_or_default() {
                        ids.insert(i["node"]["id"].as_str().unwrap_or_default().to_string());
                    }
                    cursor = v["next_cursor"].as_str().map(str::to_string);
                    if cursor.is_none() || pages > 10 {
                        break;
                    }
                }
                check!(pages >= 2, "more than one page: {pages}");
                // Three filed here and the fixture issue I.
                check!(ids.len() >= 4, "every issue is listed once: {ids:?}");
                check!(
                    ids.contains(&cx.a().issue.to_string()),
                    "the fixture issue is listed"
                );
                let v = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get(format!("/v1/issues?app_id={}", cx.a().app))
                            .tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                let items = v["items"].as_array().cloned().unwrap_or_default();
                check!(
                    items.len() == 1 && items[0]["node"]["id"] == json!(cx.a().issue.to_string()),
                    "the app filter finds the fixture issue only: {v}"
                );
                Ok(())
            }
        ),
        case!(
            "an_issue_of_tenant_b_by_id_is_a_missing_node",
            ["getIssue", "updateIssue", "listIssueEvents"],
            "isolation: an issue of tenant B named by its ID in tenant A is 404",
            |cx| {
                let b_issue = cx.w.b.issue;
                for req in [
                    RequestSpec::get(format!("/v1/issues/{b_issue}")).tenant(cx.a().id),
                    patch(&cx, &b_issue.to_string(), json!({ "status": "closed" })),
                    RequestSpec::get(format!("/v1/issues/{b_issue}/events")).tenant(cx.a().id),
                ] {
                    cx.refused(Who::Owner, req, 404, &["not_found"]).await?;
                }
                Ok(())
            }
        ),
        case!(
            "the_report_needs_edit_and_a_copy_carries_none",
            ["getIssue", "copyNode", "listIssueEvents"],
            "getIssue: report attachments only with edit (a seeded report row); copyNode copies \
             the content of an issue, never its report (review R12); listIssueEvents is empty \
             without a fingerprint",
            |cx| {
                let s = &cx.state.services;
                let issue = cx.a().issue;
                s.issues
                    .store()
                    .insert_report(
                        cx.a().id,
                        issue,
                        ruum_core::issues::store::NewReport {
                            visit_id: "0123456789abcdef0123456789abcdef".into(),
                            reporter: "p_8f3a91".into(),
                            reporter_member: true,
                            choices: json!({ "customer": "remove" }),
                            context: json!({ "route": "/plants" }),
                            records: 1,
                        },
                    )
                    .await
                    .map_err(|e| Fail::Failed(format!("seed the report: {e}")))?;
                let get = || RequestSpec::get(format!("/v1/issues/{issue}")).tenant(cx.a().id);
                let v = cx.ok(Who::Member, get(), &[200]).await?;
                check!(
                    v["report"]["records"] == json!(1),
                    "a member with edit sees the report: {v}"
                );
                let v = cx.ok(Who::MemberView, get(), &[200]).await?;
                check!(v["report"].is_null(), "a viewer sees no report: {v}");
                let copy = cx
                    .ok(
                        Who::Member,
                        RequestSpec::post(format!("/v1/nodes/{issue}/copy"))
                            .tenant(cx.a().id)
                            .json(json!({ "parent_id": cx.a().projects, "name": "copied bug" })),
                        &[200, 201],
                    )
                    .await?;
                let copy_id = copy
                    .pointer("/node/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let worker = ruum_core::providers::deliveries::DeliveryWorker::new(
                    s.typed_nodes.clone(),
                    s.providers.clone(),
                    ruum_core::providers::deliveries::Backoff::default(),
                );
                worker
                    .run_once(ruum_core::providers::deliveries::DeliveryWorker::ROUND_LIMIT)
                    .await
                    .map_err(|e| Fail::Failed(format!("the hook deliveries failed: {e}")))?;
                let v = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/issues/{copy_id}")).tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                check!(v["report"].is_null(), "the copy carries no report: {v}");
                let v = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/issues/{issue}/events")).tenant(cx.a().id),
                        &[200],
                    )
                    .await?;
                check!(
                    v["items"] == json!([]) && v["content_trust"] == json!("untrusted"),
                    "no events without a fingerprint: {v}"
                );
                Ok(())
            }
        ),
    ]
}
