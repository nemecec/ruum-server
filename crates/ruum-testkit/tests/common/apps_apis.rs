//! App acceptance cases of card B-3a: `listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey`,
//! secret safety, journal events, validation, and agent rules. Runs on both the in-memory and
//! Postgres backends (`RUUM_SUITE_BACKEND`).

use super::apps::*;
use super::{Case, Ctx, Fail};
use crate::{case, check};
use axum::http::Method;
use ruum_testkit::client::RequestSpec;
use ruum_testkit::fixtures::Who;
use serde_json::{Value, json};

fn list_api_keys(cx: &Ctx, app: impl std::fmt::Display, query: &str) -> RequestSpec {
    let rest = if query.is_empty() {
        "/api-keys".to_string()
    } else {
        format!("/api-keys?{query}")
    };
    RequestSpec::get(app_path(app, &rest)).tenant(cx.a().id)
}

fn create_api_key(cx: &Ctx, app: impl std::fmt::Display, body: Value) -> RequestSpec {
    RequestSpec::post(app_path(app, "/api-keys"))
        .tenant(cx.a().id)
        .json(body)
}

fn revoke_api_key(
    cx: &Ctx,
    app: impl std::fmt::Display,
    key_id: impl std::fmt::Display,
) -> RequestSpec {
    RequestSpec::new(
        Method::DELETE,
        app_path(app, &format!("/api-keys/{key_id}")),
    )
    .tenant(cx.a().id)
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(
            "partner_api_key_lifecycle_and_secret_safety",
            [
                "createAppApiKey",
                "listAppApiKeys",
                "revokeAppApiKey",
                "listChanges",
            ],
            "createAppApiKey returns a high-entropy ruum_appkey_ secret once with Cache-Control: \
             no-store; listAppApiKeys never exposes the secret or hash; journal records \
             app.api_key_created and app.api_key_revoked without leaking the secret; revoke is \
             idempotent (card B-3a, decision 0006-19)",
            |cx| {
                let app = cx.a().app;
                let res = cx
                    .send(
                        Who::Member,
                        create_api_key(
                            &cx,
                            app,
                            json!({
                                "name": "ERP partner",
                                "api": "orders",
                                "scopes": ["orders.read", "orders.write"],
                                "rate_limit_per_minute": 120,
                                "expires_in_days": 30,
                            }),
                        ),
                    )
                    .await?;
                check!(
                    res.status.as_u16() == 201,
                    "createAppApiKey: got {}, expected 201: {}",
                    res.status,
                    res.text()
                );
                let cache_control = res
                    .headers
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                check!(
                    cache_control.contains("no-store"),
                    "createAppApiKey must return Cache-Control: no-store, got {cache_control:?}"
                );
                let created = res.json().ok_or_else(|| {
                    Fail::Failed("createAppApiKey did not return JSON".to_string())
                })?;
                let secret = str_at(&created, "/secret")?;
                let key_id = str_at(&created, "/key/id")?;
                let prefix = str_at(&created, "/key/prefix")?;
                check!(
                    secret.starts_with("ruum_appkey_"),
                    "partner key must start with ruum_appkey_"
                );
                // 256 random bits in lower-case base32 = 52 chars (>= 128 bits).
                let suffix = &secret["ruum_appkey_".len()..];
                check!(
                    suffix.len() >= 26 && suffix.bytes().all(|b| b.is_ascii_alphanumeric()),
                    "partner key suffix must carry at least 128 random bits in [A-Za-z0-9]"
                );
                check!(
                    *prefix == secret[.."ruum_appkey_".len() + 6],
                    "prefix must be ruum_appkey_ + first 6 random chars"
                );
                check!(created["key"]["name"] == "ERP partner", "key name");
                check!(created["key"]["api"] == "orders", "key api");
                check!(
                    created["key"]["scopes"] == json!(["orders.read", "orders.write"]),
                    "key scopes"
                );
                check!(created["key"]["rate_limit_per_minute"] == 120, "rate limit");
                check!(created["key"]["revoked_at"].is_null(), "not revoked");
                check!(created["key"]["last_used_at"].is_null(), "not used yet");

                let secrets = vec![secret];
                // listAppApiKeys returns the key without the secret or hash.
                let listed_res = cx.send(Who::Member, list_api_keys(&cx, app, "")).await?;
                check!(listed_res.status.as_u16() == 200, "listAppApiKeys 200");
                let listed_text = listed_res.text();
                check!(
                    leaked(&listed_text, &secrets).is_none(),
                    "listAppApiKeys leaked the secret"
                );
                let listed = listed_res.json().ok_or_else(|| {
                    Fail::Failed("listAppApiKeys did not return JSON".to_string())
                })?;
                let found = items(&listed)
                    .into_iter()
                    .find(|k| k["id"].as_str() == Some(key_id.as_str()))
                    .ok_or_else(|| {
                        Fail::Failed("created key missing from listAppApiKeys".into())
                    })?;
                check!(
                    found.get("secret").is_none(),
                    "list item must not hold secret"
                );
                check!(
                    found.get("key_hash").is_none(),
                    "list item must not hold key_hash"
                );
                check!(found["prefix"] == prefix, "list item prefix");

                // Revoke twice: both 204, only one app.api_key_revoked journal entry.
                cx.ok(Who::Member, revoke_api_key(&cx, app, &key_id), &[204])
                    .await?;
                cx.ok(Who::Member, revoke_api_key(&cx, app, &key_id), &[204])
                    .await?;

                let listed_after = cx
                    .ok(Who::Member, list_api_keys(&cx, app, ""), &[200])
                    .await?;
                let revoked_item = items(&listed_after)
                    .into_iter()
                    .find(|k| k["id"].as_str() == Some(key_id.as_str()))
                    .ok_or_else(|| Fail::Failed("revoked key missing from list".into()))?;
                check!(
                    revoked_item["revoked_at"].is_string(),
                    "revoked_at should be set after revocation"
                );

                // Journal entries: one app.api_key_created, one app.api_key_revoked, no secret.
                let changes_res = cx
                    .send(
                        Who::Member,
                        RequestSpec::get("/v1/changes?limit=500").tenant(cx.a().id),
                    )
                    .await?;
                check!(changes_res.status.as_u16() == 200, "listChanges 200");
                let changes_text = changes_res.text();
                check!(
                    leaked(&changes_text, &secrets).is_none(),
                    "journal leaked the partner API key secret"
                );
                let changes = changes_res
                    .json()
                    .ok_or_else(|| Fail::Failed("listChanges did not return JSON".to_string()))?;
                let created_events: Vec<Value> = items(&changes)
                    .into_iter()
                    .filter(|e| {
                        e["type"] == "app.api_key_created"
                            && e["data"]["credential_id"].as_str() == Some(key_id.as_str())
                    })
                    .collect();
                check!(
                    created_events.len() == 1,
                    "expected 1 app.api_key_created event, got {}",
                    created_events.len()
                );
                check!(created_events[0]["data"]["api"] == "orders", "created api");
                check!(
                    created_events[0]["data"]["scopes"] == json!(["orders.read", "orders.write"]),
                    "created scopes"
                );
                let revoked_events: Vec<Value> = items(&changes)
                    .into_iter()
                    .filter(|e| {
                        e["type"] == "app.api_key_revoked"
                            && e["data"]["credential_id"].as_str() == Some(key_id.as_str())
                    })
                    .collect();
                check!(
                    revoked_events.len() == 1,
                    "expected 1 app.api_key_revoked event even after repeated revoke, got {}",
                    revoked_events.len()
                );
                check!(revoked_events[0]["data"]["api"] == "orders", "revoked api");
                Ok(())
            }
        ),
        case!(
            "partner_api_key_validation_and_agent_rules",
            [
                "updateAgent",
                "createApp",
                "createAppApiKey",
                "listAppApiKeys",
                "revokeAppApiKey",
            ],
            "agents with manage cannot create partner keys (403 user_required) but can list and \
             revoke; unknown APIs, undeclared scopes, out-of-range rate/expiry, and apps without \
             a live deployment are refused (card B-3a)",
            |cx| {
                let app = cx.a().app;
                // The agent acts for `member` with `manage` on Projects (W's folder).
                super::api::set_scope(&cx, Who::Agent, Some(cx.a().projects), "manage").await?;
                // Agents with manage cannot create partner keys.
                cx.refused(
                    Who::Agent,
                    create_api_key(
                        &cx,
                        app,
                        json!({
                            "name": "agent attempt",
                            "api": "orders",
                            "scopes": ["orders.read"],
                        }),
                    ),
                    403,
                    &["user_required"],
                )
                .await?;

                // Agents with manage can list and revoke partner keys.
                let created = cx
                    .ok(
                        Who::Member,
                        create_api_key(
                            &cx,
                            app,
                            json!({
                                "name": "for agent revoke",
                                "api": "orders",
                                "scopes": ["orders.read"],
                            }),
                        ),
                        &[201],
                    )
                    .await?;
                let key_id = str_at(&created, "/key/id")?;
                cx.ok(Who::Agent, list_api_keys(&cx, app, ""), &[200])
                    .await?;
                cx.ok(Who::Agent, revoke_api_key(&cx, app, &key_id), &[204])
                    .await?;

                // Validation refusals.
                let bad_bodies: &[(&str, Value)] = &[
                    (
                        "unknown API",
                        json!({ "name": "k", "api": "invoices", "scopes": ["invoices.read"] }),
                    ),
                    (
                        "undeclared scope",
                        json!({ "name": "k", "api": "orders", "scopes": ["orders.delete"] }),
                    ),
                    (
                        "empty scopes",
                        json!({ "name": "k", "api": "orders", "scopes": [] }),
                    ),
                    (
                        "rate limit 0",
                        json!({ "name": "k", "api": "orders", "scopes": ["orders.read"], "rate_limit_per_minute": 0 }),
                    ),
                    (
                        "rate limit 6001",
                        json!({ "name": "k", "api": "orders", "scopes": ["orders.read"], "rate_limit_per_minute": 6001 }),
                    ),
                    (
                        "expires_in_days 0",
                        json!({ "name": "k", "api": "orders", "scopes": ["orders.read"], "expires_in_days": 0 }),
                    ),
                    (
                        "expires_in_days 366",
                        json!({ "name": "k", "api": "orders", "scopes": ["orders.read"], "expires_in_days": 366 }),
                    ),
                    (
                        "empty name",
                        json!({ "name": "   ", "api": "orders", "scopes": ["orders.read"] }),
                    ),
                ];
                for (what, body) in bad_bodies {
                    let res = cx
                        .send(Who::Member, create_api_key(&cx, app, body.clone()))
                        .await?;
                    check!(
                        matches!(res.status.as_u16(), 400 | 422),
                        "{what}: expected 400/422, got {}: {}",
                        res.status,
                        res.text()
                    );
                }

                // A fresh app without a live deployment refuses partner key creation.
                let fresh = new_app(&cx, Who::Member, cx.a().projects, "no-live-yet").await?;
                let fresh_id = app_id(&fresh)?;
                let res = cx
                    .send(
                        Who::Member,
                        create_api_key(
                            &cx,
                            &fresh_id,
                            json!({
                                "name": "too early",
                                "api": "orders",
                                "scopes": ["orders.read"],
                            }),
                        ),
                    )
                    .await?;
                check!(
                    matches!(res.status.as_u16(), 400 | 422),
                    "app without live deployment must refuse createAppApiKey, got {}",
                    res.status
                );
                Ok(())
            }
        ),
    ]
}
