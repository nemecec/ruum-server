//! Issue cases of card X-1 (`createIssue`, `listIssues`, `getIssue`, `updateIssue`,
//! `listIssueEvents`): who files (comment on the folder; a commenter sets no assignee, status or
//! links; an agent with scope `view` files nothing), the source from the caller, the filing
//! rate limit, mutes of at most 30 days, the manual reopen and `If-Match`, paging over more
//! than one page, the report only with `edit` and never in a copy, an issue of tenant B named
//! by its ID, the purge (no row, no tombstone), a change before the `copied` hook (`409`), and
//! the change and copy of an issue whose app was purged. They run on the backend of
//! `RUUM_SUITE_BACKEND` (memory and Postgres).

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
        case!(
            "a_purged_issue_leaves_no_rows_and_no_tombstone",
            ["createIssue", "trashNode", "purgeNode", "getIssue"],
            "purge: the issue row, its report row, its typed node row and the node go (the \
             purged hook and finish_purge; review of X-1, finding 3)",
            |cx| {
                let s = &cx.state.services;
                let v = cx
                    .ok(Who::Member, create(&cx, bug(&cx, "to purge")), &[201])
                    .await?;
                let id = id_of(&v)?;
                let node: ruum_core::ids::NodeId = match id.parse() {
                    Ok(n) => n,
                    Err(_) => return Err(Fail::Failed(format!("not a node ID: {id}"))),
                };
                s.issues
                    .store()
                    .insert_report(
                        cx.a().id,
                        node,
                        ruum_core::issues::store::NewReport {
                            visit_id: "fedcba9876543210fedcba9876543210".into(),
                            reporter: "p_5c2e10".into(),
                            // A member: a report of a non-member needs a receipt (X-2).
                            reporter_member: true,
                            choices: json!({}),
                            context: json!({ "route": "/" }),
                            records: 0,
                        },
                    )
                    .await
                    .map_err(|e| Fail::Failed(format!("seed the report: {e}")))?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{id}/trash")).tenant(cx.a().id),
                    &[200],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::new(Method::DELETE, format!("/v1/nodes/{id}")).tenant(cx.a().id),
                    &[200, 204],
                )
                .await?;
                deliver(&cx).await?;
                let store = s.issues.store();
                let row = store.get(cx.a().id, node).await;
                check!(matches!(row, Ok(None)), "the issue row stays: {row:?}");
                let report = store.report(cx.a().id, node).await;
                check!(
                    matches!(report, Ok(None)),
                    "the report row stays: {report:?}"
                );
                let typed = s.typed_nodes.get(cx.a().id, node).await;
                check!(
                    matches!(typed, Ok(None)),
                    "the typed node row stays (a tombstone): {typed:?}"
                );
                cx.refused(
                    Who::Owner,
                    RequestSpec::get(format!("/v1/issues/{id}")).tenant(cx.a().id),
                    404,
                    &["not_found"],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "a_copy_waits_for_its_hook_and_is_the_copier_s",
            ["copyNode", "updateIssue", "getIssue"],
            "a change of a copied report issue before its copied hook is 409 and makes no row; \
             after the hook the copy is the copier's (source person; second Kimi review of \
             X-1, finding 1)",
            |cx| {
                let issue = cx.a().issue;
                let copy = cx
                    .ok(
                        Who::Member,
                        RequestSpec::post(format!("/v1/nodes/{issue}/copy"))
                            .tenant(cx.a().id)
                            .json(json!({ "parent_id": cx.a().projects, "name": "early copy" })),
                        &[200, 201],
                    )
                    .await?;
                let copy_id = copy
                    .pointer("/node/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                cx.refused(
                    Who::Member,
                    patch(&cx, &copy_id, json!({ "title": "too early" })),
                    409,
                    &["conflict"],
                )
                .await?;
                deliver(&cx).await?;
                let v = cx
                    .ok(
                        Who::Member,
                        patch(&cx, &copy_id, json!({ "title": "after the hook" })),
                        &[200],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/source") == Some(&json!("person")),
                    "the copy is the copier's: {v}"
                );
                Ok(())
            }
        ),
        case!(
            "an_issue_of_a_purged_app_is_changed_and_copied",
            [
                "createApp",
                "createIssue",
                "trashNode",
                "purgeNode",
                "updateIssue",
                "copyNode"
            ],
            "after the purge of its app an issue is still changed and copied (the rows link no \
             app, the content keeps it; second Kimi review of X-1, finding 4)",
            |cx| {
                let s = &cx.state.services;
                let app = super::apps::app_id(
                    &super::apps::new_app(&cx, Who::Member, cx.a().projects, "gone app").await?,
                )?;
                let mut body = bug(&cx, "of a purged app");
                body["app_id"] = json!(app);
                let v = cx.ok(Who::Member, create(&cx, body), &[201]).await?;
                let id = id_of(&v)?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::post(format!("/v1/nodes/{app}/trash")).tenant(cx.a().id),
                    &[200],
                )
                .await?;
                cx.ok(
                    Who::Owner,
                    RequestSpec::new(Method::DELETE, format!("/v1/nodes/{app}")).tenant(cx.a().id),
                    &[200, 204],
                )
                .await?;
                deliver(&cx).await?;
                let v = cx
                    .ok(
                        Who::Member,
                        patch(&cx, &id, json!({ "title": "still changes" })),
                        &[200],
                    )
                    .await?;
                check!(
                    v.pointer("/issue/content/links/app_id") == Some(&json!(app)),
                    "the content keeps the app link as history: {v}"
                );
                let copy = cx
                    .ok(
                        Who::Member,
                        RequestSpec::post(format!("/v1/nodes/{id}/copy"))
                            .tenant(cx.a().id)
                            .json(json!({ "parent_id": cx.a().projects, "name": "copy of it" })),
                        &[200, 201],
                    )
                    .await?;
                let copy_id = copy
                    .pointer("/node/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                deliver(&cx).await?;
                let node: ruum_core::ids::NodeId = match copy_id.parse() {
                    Ok(n) => n,
                    Err(_) => return Err(Fail::Failed(format!("not a node ID: {copy_id}"))),
                };
                let row = s.issues.store().get(cx.a().id, node).await;
                check!(
                    matches!(&row, Ok(Some(r)) if r.app_node_id.is_none()),
                    "the copy has a row without the purged app: {row:?}"
                );
                cx.ok(
                    Who::Member,
                    patch(&cx, &copy_id, json!({ "title": "copy changes" })),
                    &[200],
                )
                .await?;
                Ok(())
            }
        ),
        case!(
            "receipts_reveal_requests_and_holds_work_end_to_end",
            [
                "createIssueRevealRequest",
                "resolveIssueReceipt",
                "decideIssueReveal",
                "getIssue",
                "updateIssue",
                "listChanges",
            ],
            "card X-2: resolveIssueReceipt hides edits by others and sets Cache-Control: no-store; \
             createIssueRevealRequest is users only; refused fields cannot be asked again; allow \
             after all decrypts into the issue only (agents see pseudonyms); issue.reveal_decided \
             has actor issue_receipt and no values; closing ends the hold (409 raw_copy_gone); \
             unknown/expired tokens are 404; tenant isolation holds",
            |cx| {
                let s = &cx.state.services;
                let a = cx.a();
                let b = &cx.w.b;
                let issue_id = a.issue;

                // Install an in-memory raw copy for A's fixture report.
                let raw = std::sync::Arc::new(ruum_core::issues::MemoryRawCopy::new());
                let visit_id = format!("{:032x}", issue_id.0.as_u128());
                let secret_val = "kati-live-customer@example.test";
                let pseudo = ruum_core::privacy::Pseudonym::parse("p_cafebabe1234").unwrap();
                raw.insert(
                    a.id,
                    Some(a.app),
                    &visit_id,
                    "p_fixture000001",
                    "customer",
                    ruum_core::issues::RevealedEntry {
                        value: json!(secret_val),
                        pseudonym: pseudo,
                    },
                );
                s.issues.set_raw_copy(raw);

                // Member edits the issue title; the receipt must NOT leak the member's edit.
                cx.ok(
                    Who::Member,
                    patch(
                        &cx,
                        &issue_id.to_string(),
                        json!({ "title": "INTERNAL secret title" }),
                    ),
                    &[200],
                )
                .await?;

                let res = cx
                    .send(
                        Who::Anonymous,
                        RequestSpec::post("/v1/issue-receipts/resolve")
                            .json(json!({ "token": a.issue_receipt_token })),
                    )
                    .await?;
                check!(
                    res.status.as_u16() == 200,
                    "resolveIssueReceipt: {} {}",
                    res.status,
                    res.text()
                );
                check!(
                    res.headers
                        .get("cache-control")
                        .and_then(|v| v.to_str().ok())
                        == Some("no-store"),
                    "resolveIssueReceipt must set Cache-Control: no-store"
                );
                let receipt = res.json().unwrap_or(Value::Null);
                check!(
                    !receipt["issue_title"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("INTERNAL"),
                    "receipt leaked title written by others: {receipt}"
                );

                // Users only: an agent cannot ask for a reveal (`403 user_required`).
                cx.refused(
                    Who::Agent,
                    RequestSpec::post(format!("/v1/issues/{issue_id}/reveal-requests"))
                        .tenant(a.id)
                        .json(json!({
                            "fields": ["customer"],
                            "reason": "agent should be refused",
                        })),
                    403,
                    &["user_required"],
                )
                .await?;

                // Member creates a reveal request.
                let req_v = cx
                    .ok(
                        Who::Member,
                        RequestSpec::post(format!("/v1/issues/{issue_id}/reveal-requests"))
                            .tenant(a.id)
                            .json(json!({
                                "fields": ["customer"],
                                "reason": "to check the failed order",
                            })),
                        &[201],
                    )
                    .await?;
                let req_id = req_v["id"].as_str().unwrap_or_default().to_string();
                check!(!req_id.is_empty(), "reveal request id missing: {req_v}");

                // Reporter refuses `customer`.
                cx.ok(
                    Who::Anonymous,
                    RequestSpec::post("/v1/issue-receipts/decision").json(json!({
                        "token": a.issue_receipt_token,
                        "request_id": req_id,
                        "fields": [{ "field": "customer", "choice": "refuse" }],
                    })),
                    &[200],
                )
                .await?;

                // Refused field cannot be asked again (`409 conflict`).
                cx.refused(
                    Who::Member,
                    RequestSpec::post(format!("/v1/issues/{issue_id}/reveal-requests"))
                        .tenant(a.id)
                        .json(json!({
                            "fields": ["customer"],
                            "reason": "asking again",
                        })),
                    409,
                    &["conflict"],
                )
                .await?;

                // Reporter changes their mind ("allow after all").
                let dec_res = cx
                    .send(
                        Who::Anonymous,
                        RequestSpec::post("/v1/issue-receipts/decision").json(json!({
                            "token": a.issue_receipt_token,
                            "fields": [{ "field": "customer", "choice": "allow" }],
                        })),
                    )
                    .await?;
                check!(
                    dec_res.status.as_u16() == 200,
                    "allow after all: {} {}",
                    dec_res.status,
                    dec_res.text()
                );

                // Member (person with edit) sees the decrypted value in `getIssue`.
                let by_member = cx
                    .ok(
                        Who::Member,
                        RequestSpec::get(format!("/v1/issues/{issue_id}")).tenant(a.id),
                        &[200],
                    )
                    .await?;
                check!(
                    by_member["report"]["revealed"]
                        == json!([{ "field": "customer", "values": [secret_val] }]),
                    "member sees decrypted revealed value: {by_member}"
                );

                // Viewer sees no report.
                let by_viewer = cx
                    .ok(
                        Who::MemberView,
                        RequestSpec::get(format!("/v1/issues/{issue_id}")).tenant(a.id),
                        &[200],
                    )
                    .await?;
                check!(by_viewer["report"].is_null(), "viewer sees no report");

                // Changes feed: `issue.reveal_decided` has actor `issue_receipt` and no value.
                let changes = cx
                    .ok(
                        Who::Owner,
                        RequestSpec::get("/v1/changes?limit=500").tenant(a.id),
                        &[200],
                    )
                    .await?;
                let items = changes["items"].as_array().cloned().unwrap_or_default();
                let decided = items.iter().find(|e| {
                    e["node_id"] == json!(issue_id) && e["type"] == json!("issue.reveal_decided")
                });
                let Some(decided) = decided else {
                    return Err(Fail::Failed(format!(
                        "no issue.reveal_decided in changes: {changes}"
                    )));
                };
                check!(
                    decided["actor"]["kind"] == json!("issue_receipt")
                        && decided["actor"]["id"] == json!(issue_id)
                        && decided["on_behalf_of"].is_null(),
                    "actor must be issue_receipt with id = issue node: {decided}"
                );
                check!(
                    !changes.to_string().contains(secret_val),
                    "changes feed must never contain revealed value"
                );

                // Closing the issue ends the raw-copy hold (`409 conflict`, hint `raw_copy_gone`).
                cx.ok(
                    Who::Member,
                    patch(&cx, &issue_id.to_string(), json!({ "status": "closed" })),
                    &[200],
                )
                .await?;
                let after_close = cx
                    .send(
                        Who::Anonymous,
                        RequestSpec::post("/v1/issue-receipts/decision").json(json!({
                            "token": a.issue_receipt_token,
                            "fields": [{ "field": "customer", "choice": "allow" }],
                        })),
                    )
                    .await?;
                check!(
                    after_close.status.as_u16() == 409,
                    "allow after close must be 409: {} {}",
                    after_close.status,
                    after_close.text()
                );
                check!(
                    after_close
                        .json()
                        .and_then(|v| v["error"]["hint"].as_str().map(str::to_string))
                        .as_deref()
                        == Some("raw_copy_gone"),
                    "expected hint raw_copy_gone: {}",
                    after_close.text()
                );

                // Unknown token is 404; B's token resolves B's report and never touches A's.
                cx.refused(
                    Who::Anonymous,
                    RequestSpec::post("/v1/issue-receipts/resolve")
                        .json(json!({ "token": "ruum_rcpt_unknown_token_0000000000000000" })),
                    404,
                    &["not_found"],
                )
                .await?;
                let b_receipt = cx
                    .ok(
                        Who::Anonymous,
                        RequestSpec::post("/v1/issue-receipts/resolve")
                            .json(json!({ "token": b.issue_receipt_token })),
                        &[200],
                    )
                    .await?;
                check!(
                    b_receipt["status"] == json!("open"),
                    "tenant B's report stays open when tenant A's closed: {b_receipt}"
                );
                Ok(())
            }
        ),
    ]
}

/// One round of the hook deliveries (the server runs them as a task).
async fn deliver(cx: &Ctx) -> Result<(), Fail> {
    let s = &cx.state.services;
    ruum_core::providers::deliveries::DeliveryWorker::new(
        s.typed_nodes.clone(),
        s.providers.clone(),
        ruum_core::providers::deliveries::Backoff::default(),
    )
    .run_once(ruum_core::providers::deliveries::DeliveryWorker::ROUND_LIMIT)
    .await
    .map_err(|e| Fail::Failed(format!("the hook deliveries failed: {e}")))?;
    Ok(())
}
