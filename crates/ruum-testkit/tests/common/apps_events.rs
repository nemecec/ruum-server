//! App acceptance cases of card R-6d1: what a person sees of the events that an app receives, and sends
//! again. The fixture app has a dead letter and an event that waits. The rules of the queue and of the
//! delivery are in the tests of `ruum-core` (`apps/events/conformance/resend.rs`,
//! `apps/bindings/tests/resend.rs`).

use super::apps::*;
use super::{Case, Ctx, Fail};
use crate::{case, check};
use ruum_testkit::client::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};

fn path(cx: &Ctx, rest: &str) -> String {
    let a = cx.a();
    let sub = a.app_subscription;
    app_path(a.app, &format!("/event-subscriptions/{sub}/{rest}"))
}

fn act(cx: &Ctx, action: &str, body: Value) -> RequestSpec {
    RequestSpec::post(path(cx, action))
        .tenant(cx.a().id)
        .json(body)
}

fn read(cx: &Ctx, path: String) -> RequestSpec {
    RequestSpec::get(path).tenant(cx.a().id)
}

/// The state of the delivery that the fixture left as a dead letter; `None` when it is gone.
async fn state(cx: &Ctx) -> Result<Option<String>, Fail> {
    let all = cx
        .ok(Who::Member, read(cx, path(cx, "deliveries")), &[200])
        .await?;
    let id = cx.a().app_delivery.to_string();
    let found = items(&all).into_iter().find(|d| d["id"] == id.as_str());
    Ok(found.and_then(|d| d["state"].as_str().map(str::to_owned)))
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "undelivered_events_are_seen_and_sent_again",
            [
                "listAppEventSubscriptions",
                "listAppEventDeliveries",
                "redeliverAppEvents",
                "discardAppEvents",
                "listChanges",
                "listAudit",
            ],
            "the lists name the dead letter with its reason and never the content of the event; \
             redeliver puts it back into the queue once, whoever asks again gets count 0; the \
             journal and the audit log name the person (card R-6d1)",
            |cx| {
                let a = cx.a();
                let content = a.app_event_content();
                let app = a.app;
                let subs = read(&cx, app_path(app, "/event-subscriptions"));
                let subs = cx.ok(Who::Member, subs, &[200]).await?;
                let sub = items(&subs).into_iter().next().unwrap_or_default();
                check!(sub["id"] == a.app_subscription.to_string(), "{sub}");
                check!(sub["state"] == "active", "state: {sub}");
                check!(sub["waiting"] == 1 && sub["dead"] == 1, "counts: {sub}");
                check!(
                    sub["dead_reasons"] == json!({ "backlog_full": 1 }),
                    "reasons: {sub}"
                );
                let dead = read(&cx, path(&cx, "deliveries?state=dead"));
                let dead = cx.ok(Who::Member, dead, &[200]).await?;
                check!(items(&dead).len() == 1, "one dead letter: {dead}");
                let letter = &items(&dead)[0];
                check!(
                    letter["event_id"] == a.app_event.to_string(),
                    "event: {letter}"
                );
                check!(letter["reason"] == "backlog_full", "reason: {letter}");
                check!(letter["removed_at"].is_string(), "removed_at: {letter}");

                // An ID of nobody changes nothing and says nothing.
                let nobody = json!({ "delivery_ids": [uuid::Uuid::now_v7()] });
                for action in ["redeliver", "discard"] {
                    let spec = act(&cx, action, nobody.clone());
                    let none = cx.ok(Who::Member, spec, &[200]).await?;
                    check!(none == json!({ "count": 0, "more": false }), "{none}");
                }
                let one = json!({ "delivery_ids": [a.app_delivery] });
                for count in [1, 0] {
                    let spec = act(&cx, "redeliver", one.clone());
                    let done = cx.ok(Who::Member, spec, &[200]).await?;
                    check!(done["count"] == count, "redeliver: {done}");
                }
                check!(state(&cx).await?.as_deref() == Some("waiting"), "it waits");

                for log in [
                    "/v1/changes?limit=500".to_owned(),
                    format!("/v1/tenants/{}/audit?action=app.events&limit=200", a.id),
                ] {
                    let res = cx.send(Who::Owner, read(&cx, log.clone())).await?;
                    check!(res.status.as_u16() == 200, "{log}: {}", res.status);
                    check!(!res.text().contains(&content), "{log} holds the content");
                    let all = res.json().unwrap_or_default();
                    let ours: Vec<Value> = items(&all)
                        .into_iter()
                        .filter(|e| {
                            e["type"] == "app.events_redelivered"
                                || e["action"] == "app.events_redelivered"
                        })
                        .collect();
                    check!(ours.len() == 1, "{log}: one entry, got {ours:?}");
                    let who = ours[0].pointer("/actor/id").and_then(Value::as_str);
                    let member = a.user_id(Who::Member).to_string();
                    check!(who == Some(member.as_str()), "{log}: {}", ours[0]);
                }
                for shown in [&subs, &dead] {
                    check!(!shown.to_string().contains(&content), "content: {shown}");
                }
                Ok(())
            }
        ),
        case!(
            "who_sends_events_again_and_with_what",
            [
                "listAppEventDeliveries",
                "redeliverAppEvents",
                "replayAppEvents",
                "discardAppEvents",
                "updateAgent",
            ],
            "an agent with manage reads the lists and gets 403 user_required for the three \
             actions; a wrong body is refused and changes nothing; a dry run of a replay only \
             counts; discard deletes the dead letter (card R-6d1)",
            |cx| {
                let a = cx.a();
                super::api::set_scope(&cx, Who::Agent, Some(a.projects), "manage").await?;
                let list = read(&cx, path(&cx, "deliveries?state=dead"));
                cx.ok(Who::Agent, list, &[200]).await?;
                let (from, to) = ("2026-12-01T00:00:00Z", "2100-01-01T00:00:00Z");
                let range = json!({ "from": from, "to": to, "dry_run": true });
                for (action, body) in [
                    ("redeliver", json!({ "all": true })),
                    ("discard", json!({ "all": true })),
                    ("replay", range.clone()),
                ] {
                    let spec = act(&cx, action, body);
                    cx.refused(Who::Agent, spec, 403, &["user_required"])
                        .await?;
                }
                let id = a.app_delivery;
                for (action, body) in [
                    ("redeliver", json!({})),
                    ("redeliver", json!({ "all": false })),
                    ("redeliver", json!({ "all": true, "delivery_ids": [id] })),
                    ("redeliver", json!({ "delivery_ids": [] })),
                    ("redeliver", json!({ "delivery_ids": [id, id] })),
                    ("discard", json!({ "all": true, "delivery_id": [id] })),
                    ("replay", json!({ "from": to, "to": from })),
                    ("replay", json!({ "from": from })),
                ] {
                    let what = format!("{action} {body}");
                    let res = cx.send(Who::Member, act(&cx, action, body)).await?;
                    check!(
                        matches!(res.status.as_u16(), 400 | 422),
                        "{what}: got {}: {}",
                        res.status,
                        res.text()
                    );
                }
                check!(state(&cx).await?.as_deref() == Some("dead"), "unchanged");
                let counted = cx
                    .ok(Who::Member, act(&cx, "replay", range), &[200])
                    .await?;
                // Nothing was delivered yet, so there is nothing to replay.
                check!(counted == json!({ "count": 0, "more": false }), "{counted}");
                let spec = act(&cx, "discard", json!({ "all": true }));
                let gone = cx.ok(Who::Member, spec, &[200]).await?;
                check!(gone["count"] == 1, "discard: {gone}");
                check!(state(&cx).await?.is_none(), "deleted");
                Ok(())
            }
        ),
    ]
}
