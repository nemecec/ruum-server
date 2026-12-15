//! The runtime API and the internal gateway (cards R-3 and G-3): every case is in
//! [`super::PENDING`] with its card until a [`super::RuntimeApiWorld`] exists.

use super::token::{
    Expect, TestSigner, decode_unverified, live_aud, user_claims, verify_delegated_token,
    verify_user_token,
};
use super::{Binding, BindingKind, Echo, Env, Fail, Req, RtCtx, RuntimeCase, WorldError};
use crate::{gw_check, gw_fail};
use serde_json::json;

macro_rules! case {
    ($name:expr, $rule:expr, $source:expr, [$($op:expr),* $(,)?], |$cx:ident| $body:block) => {
        RuntimeCase {
            name: $name,
            rule: $rule,
            source: $source,
            ops: &[$($op),*],
            run: |$cx: RtCtx| -> futures::future::BoxFuture<'static, super::CaseResult> {
                Box::pin(async move $body)
            },
        }
    };
}

fn bearer(req: Req, token: &str) -> Req {
    req.header("Authorization", &format!("Bearer {token}"))
}

fn file_binding(name: &str, obo: bool) -> Binding {
    Binding {
        name: name.into(),
        kind: BindingKind::File(b"T6-BOUND-FILE".to_vec()),
        on_behalf_of_user: obo,
        delegate: false,
    }
}

fn node_of(app: &super::RtApp, binding: &str) -> Result<String, Fail> {
    app.bound_nodes
        .iter()
        .find(|(b, _)| b == binding)
        .map(|(_, n)| n.clone())
        .ok_or_else(|| Fail::Failed(format!("the world gave no node for binding {binding}")))
}

/// `POST /v1/token/exchange` with the workload token of the caller.
async fn exchange(cx: &RtCtx, workload: &str, user_token: &str) -> Result<super::Resp, Fail> {
    let req = bearer(
        Req::post(&cx.rt.internal_host, "/v1/token/exchange")
            .json(&json!({ "user_token": user_token })),
        workload,
    );
    cx.send(req).await
}

pub fn cases() -> Vec<RuntimeCase> {
    vec![
        case!(
            "get_app_self_needs_a_workload_token",
            "GET /v1/self answers the app with its workload token and 401 without it",
            "contracts/apps/runtime.openapi.yaml /v1/self",
            ["getAppSelf"],
            |cx| {
                let app = cx.world.seed_app("acme", "garden", &[]).await?;
                let tok = cx.workload_token(&app, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let resp = cx
                    .send(bearer(Req::get(&h, "/v1/self"), tok.expose()))
                    .await?;
                gw_check!(resp.status == 200, "GET /v1/self: {}", resp.status);
                gw_check!(
                    resp.text().contains(&app.id),
                    "GET /v1/self does not name the app"
                );
                let resp = cx.send(Req::get(&h, "/v1/self")).await?;
                gw_check!(
                    resp.status == 401,
                    "GET /v1/self without a token: {}",
                    resp.status
                );
                Ok(())
            }
        ),
        case!(
            "list_app_self_users_names_role_holders",
            "GET /v1/self/users?role= lists holders as pairwise IDs; a role not in the live \
             manifest is 404",
            "contracts/apps/runtime.openapi.yaml /v1/self/users",
            ["listAppSelfUsers"],
            |cx| {
                let app = cx.world.seed_app("acme", "garden", &[]).await?;
                let tok = cx.workload_token(&app, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let resp = cx
                    .send(bearer(
                        Req::get(&h, "/v1/self/users?role=nosuchrole"),
                        tok.expose(),
                    ))
                    .await?;
                gw_check!(resp.status == 404, "an unknown role: {}", resp.status);
                // T6K-4: the person of a user token (a holder of the default role through
                // B-2's rules) is listed as the pairwise ID its token carries; a role the
                // person does not hold does not list it. The world's apps declare at least two
                // roles (one default).
                let u = cx.user_token(&app, Env::Live, "user").await?;
                let Some(sub) = decode_unverified(u.expose())
                    .ok()
                    .and_then(|(_, c)| c["sub"].as_str().map(str::to_string))
                else {
                    gw_fail!("the user token has no sub");
                };
                let me = cx
                    .send(bearer(Req::get(&h, "/v1/self"), tok.expose()))
                    .await?;
                gw_check!(me.status == 200, "GET /v1/self: {}", me.status);
                let roles: Vec<String> = me.json().unwrap_or_default()["roles"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| r.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                gw_check!(
                    roles.len() >= 2,
                    "the world's app declares {} roles; the case needs two",
                    roles.len()
                );
                let mut holding = Vec::new();
                for role in &roles {
                    let mut cursor: Option<String> = None;
                    for _page in 0..50 {
                        let path = match &cursor {
                            None => format!("/v1/self/users?role={role}&limit=200"),
                            Some(c) => format!("/v1/self/users?role={role}&limit=200&cursor={c}"),
                        };
                        let r = cx.send(bearer(Req::get(&h, &path), tok.expose())).await?;
                        gw_check!(r.status == 200, "the holders of {role}: {}", r.status);
                        let v = r.json().unwrap_or_default();
                        for item in v["items"].as_array().cloned().unwrap_or_default() {
                            let s = item["sub"].as_str().unwrap_or("");
                            gw_check!(
                                s.starts_with("pairwise:") || item["everyone"] == true,
                                "a holder of {role} is not a pairwise ID"
                            );
                            if s == sub && !holding.contains(role) {
                                holding.push(role.clone());
                            }
                        }
                        cursor = v["next_cursor"].as_str().map(str::to_string);
                        if cursor.is_none() {
                            break;
                        }
                    }
                }
                gw_check!(
                    !holding.is_empty(),
                    "the user token's person is listed as a holder of no role"
                );
                gw_check!(
                    holding.len() < roles.len(),
                    "the user token's person is listed in every role, also one it does not hold"
                );
                Ok(())
            }
        ),
        case!(
            "exchange_refuses_a_preview_token_for_the_live_app",
            "exchangeAppUserToken refuses (401) a preview's user token sent by the live app, and \
             a live token sent by the preview",
            "contracts/apps/runtime.openapi.yaml /v1/token/exchange; decision 0006-10; STEP3 \
             \"How an app runs\" rule 4",
            ["exchangeAppUserToken"],
            |cx| {
                let app = cx
                    .world
                    .seed_app("acme", "garden", &[file_binding("doc", true)])
                    .await?;
                let live_w = cx.workload_token(&app, Env::Live).await?;
                let prev_w = cx.workload_token(&app, Env::Preview).await?;
                let live_u = cx.user_token(&app, Env::Live, "user").await?;
                let prev_u = cx.user_token(&app, Env::Preview, "user").await?;
                let r = exchange(&cx, live_w.expose(), prev_u.expose()).await?;
                gw_check!(
                    r.status == 401,
                    "the live app exchanged a preview token: {}",
                    r.status
                );
                let r = exchange(&cx, prev_w.expose(), live_u.expose()).await?;
                gw_check!(
                    r.status == 401,
                    "the preview exchanged a live token: {}",
                    r.status
                );
                Ok(())
            }
        ),
        case!(
            "exchange_refuses_a_token_of_another_app",
            "exchangeAppUserToken refuses (401) a user token whose aud is another app, and a \
             token with the right claims signed by a key that is not the gateway's",
            "contracts/apps/runtime.openapi.yaml /v1/token/exchange; decision 0006-10",
            ["exchangeAppUserToken"],
            |cx| {
                let a = cx
                    .world
                    .seed_app("acme", "garden", &[file_binding("doc", true)])
                    .await?;
                let b = cx
                    .world
                    .seed_app("acme", "orchard", &[file_binding("doc", true)])
                    .await?;
                let b_w = cx.workload_token(&b, Env::Live).await?;
                let a_u = cx.user_token(&a, Env::Live, "user").await?;
                let r = exchange(&cx, b_w.expose(), a_u.expose()).await?;
                gw_check!(
                    r.status == 401,
                    "app B exchanged app A's token: {}",
                    r.status
                );
                // Right claims for B, a foreign key.
                let forged = TestSigner::new().sign(&user_claims(
                    &cx.rt.issuer,
                    &live_aud(&b.id),
                    "live",
                    "acme",
                    "user",
                ));
                let r = exchange(&cx, b_w.expose(), &forged).await?;
                gw_check!(
                    r.status == 401,
                    "app B exchanged a token signed by a foreign key: {}",
                    r.status
                );
                Ok(())
            }
        ),
        case!(
            "exchange_refuses_an_actor_without_delegate",
            "exchangeAppUserToken refuses (403) a token whose actor is not user or agent unless \
             the binding has delegate",
            "contracts/apps/runtime.openapi.yaml /v1/token/exchange; decision 0006-10",
            ["exchangeAppUserToken"],
            |cx| {
                let app = cx
                    .world
                    .seed_app("acme", "garden", &[file_binding("doc", true)])
                    .await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                for actor in ["app", "partner", "anonymous"] {
                    let u = cx.user_token(&app, Env::Live, actor).await?;
                    let r = exchange(&cx, w.expose(), u.expose()).await?;
                    gw_check!(r.status == 403, "actor {actor} was exchanged: {}", r.status);
                }
                Ok(())
            }
        ),
        case!(
            "exchange_gives_a_delegated_token",
            "exchangeAppUserToken gives a delegated token that verifies with the delegated key \
             set (EdDSA; typ app_delegated, aud ruum.internal, iss, env live, sub and actor the \
             app, at most 300 s, the bindings with on_behalf_of_user) and matches \
             delegated-token.schema.json",
            "contracts/apps/runtime.openapi.yaml /v1/token/exchange; \
             contracts/apps/delegated-token.schema.json",
            ["exchangeAppUserToken"],
            |cx| {
                let app = cx
                    .world
                    .seed_app(
                        "acme",
                        "garden",
                        &[file_binding("doc", true), file_binding("raw", false)],
                    )
                    .await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                let u = cx.user_token(&app, Env::Live, "user").await?;
                let r = exchange(&cx, w.expose(), u.expose()).await?;
                gw_check!(r.status == 200, "the exchange answered {}", r.status);
                let v = r.json().unwrap_or_default();
                let Some(t) = v["access_token"].as_str() else {
                    gw_fail!("the exchange gave no access_token");
                };
                cx.secret(t);
                let c = verify_delegated_token(
                    t,
                    &cx.rt.delegated_jwks,
                    &cx.rt.issuer,
                    "live",
                    &app.id,
                )
                .map_err(|e| Fail::Failed(format!("the delegated token does not verify: {e}")))?;
                gw_check!(
                    c["bindings"] == json!(["doc"]),
                    "bindings: {}",
                    c["bindings"]
                );
                Ok(())
            }
        ),
        case!(
            "bound_content_only",
            "readBoundContent reads a bound file and refuses a node outside every binding \
             (403 or 404)",
            "contracts/apps/runtime.openapi.yaml /v1/nodes/{node_id}/content; STEP3 \"How an \
             app runs\" rule 5",
            ["readBoundContent"],
            |cx| {
                let app = cx
                    .world
                    .seed_app("acme", "garden", &[file_binding("doc", false)])
                    .await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let n = node_of(&app, "doc")?;
                let r = cx
                    .send(bearer(
                        Req::get(&h, &format!("/v1/nodes/{n}/content")),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(
                    r.status == 200 && r.body == b"T6-BOUND-FILE",
                    "the bound file: {}",
                    r.status
                );
                let other = cx.world.seed_unbound_node("acme").await?;
                let r = cx
                    .send(bearer(
                        Req::get(&h, &format!("/v1/nodes/{other}/content")),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(
                    matches!(r.status, 403 | 404),
                    "an unbound node: {}",
                    r.status
                );
                Ok(())
            }
        ),
        case!(
            "bound_children_only",
            "listBoundChildren lists a bound folder and refuses a folder outside every binding",
            "contracts/apps/runtime.openapi.yaml /v1/nodes/{node_id}/children",
            ["listBoundChildren"],
            |cx| {
                let b = Binding {
                    name: "photos".into(),
                    kind: BindingKind::Folder(vec!["a.jpg".into(), "b.jpg".into()]),
                    on_behalf_of_user: false,
                    delegate: false,
                };
                let app = cx.world.seed_app("acme", "garden", &[b]).await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let n = node_of(&app, "photos")?;
                let r = cx
                    .send(bearer(
                        Req::get(&h, &format!("/v1/nodes/{n}/children")),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(r.status == 200, "the bound folder: {}", r.status);
                let t = r.text();
                gw_check!(
                    t.contains("a.jpg") && t.contains("b.jpg"),
                    "the children are missing"
                );
                let other = cx.world.seed_unbound_node("acme").await?;
                let r = cx
                    .send(bearer(
                        Req::get(&h, &format!("/v1/nodes/{other}/children")),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(
                    matches!(r.status, 403 | 404),
                    "an unbound folder: {}",
                    r.status
                );
                Ok(())
            }
        ),
        case!(
            "publish_app_event_needs_the_topic",
            "publishAppEvent refuses (403) a topic that the live manifest does not declare",
            "contracts/apps/runtime.openapi.yaml /v1/events/{topic}",
            ["publishAppEvent"],
            |cx| {
                let app = cx.world.seed_app("acme", "garden", &[]).await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let r = cx
                    .send(bearer(
                        Req::post(&h, "/v1/events/t6.undeclared").json(&json!({"x": 1})),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(r.status == 403, "an undeclared topic: {}", r.status);
                Ok(())
            }
        ),
        case!(
            "app_tokens_never_work_at_the_rest_api",
            "A workload token and a user token are refused by the REST API (401)",
            "contracts/apps/README.md \"Rules\"; decision 0006-10",
            ["getAppSelf"],
            |cx| {
                let app = cx.world.seed_app("acme", "garden", &[]).await?;
                let w = cx.workload_token(&app, Env::Live).await?;
                let u = cx.user_token(&app, Env::Live, "user").await?;
                for (what, t) in [("workload", &w), ("user", &u)] {
                    let st = cx.world.rest_api_status(t.expose()).await?;
                    gw_check!(st == 401, "the REST API answered {st} to a {what} token");
                }
                Ok(())
            }
        ),
        case!(
            "the_internal_gateway_removes_the_workload_token",
            "An app-to-app call through the internal gateway reaches app B without Authorization \
             and without app A's workload token in any header; B gets one Ruum-User that \
             verifies for B (key set, iss, aud app:<B>, env live) with actor app",
            "contracts/apps/runtime.openapi.yaml \"The app's credential\"; decision 0006-10; \
             STEP3 \"How an app runs\" rule 4; STEP3 card T-6 \"Done when\"",
            [],
            |cx| {
                let echo = Echo::start().await;
                let b = cx.world.seed_app("acme", "orchard", &[]).await?;
                cx.world.set_upstream(&b, &echo.url).await?;
                let a = cx
                    .world
                    .seed_app(
                        "acme",
                        "garden",
                        &[Binding {
                            name: "orders".into(),
                            kind: BindingKind::App {
                                app_slug: "orchard".into(),
                                api: "api".into(),
                                tenant_slug: None,
                            },
                            on_behalf_of_user: false,
                            delegate: false,
                        }],
                    )
                    .await?;
                let w = cx.workload_token(&a, Env::Live).await?;
                let host = format!("orders.api.{}", cx.rt.internal_host);
                let r = cx
                    .send(bearer(Req::get(&host, "/items"), w.expose()))
                    .await?;
                gw_check!(r.status == 200, "the app-to-app call: {}", r.status);
                let seen = echo.seen();
                let Some(last) = seen.last() else {
                    gw_fail!("app B got no request");
                };
                gw_check!(
                    last.header_all("authorization").is_empty(),
                    "app B got an Authorization header"
                );
                for (n, v) in &last.headers {
                    gw_check!(
                        !v.contains(w.expose()),
                        "app B got A's workload token in {n}"
                    );
                }
                let ru = last.header_all("ruum-user");
                gw_check!(
                    ru.len() == 1,
                    "app B got {} Ruum-User headers, expected one",
                    ru.len()
                );
                cx.secret(ru[0]);
                let c = verify_user_token(
                    ru[0],
                    &cx.rt.user_token_jwks,
                    &Expect::live(&cx.rt.issuer, &b.id),
                )
                .map_err(|e| Fail::Failed(format!("app B's Ruum-User does not verify: {e}")))?;
                gw_check!(
                    c["actor"] == "app",
                    "app B should see actor app, got {}",
                    c["actor"]
                );
                Ok(())
            }
        ),
        case!(
            "a_chain_longer_than_three_hops_is_refused",
            "A delegation chain longer than 3 hops is refused",
            "contracts/apps/user-token.schema.json chain (maxItems 3); design 9.10; \
             contracts/apps/runtime.openapi.yaml /v1/token/exchange",
            ["exchangeAppUserToken"],
            |cx| {
                let echo_b = Echo::start().await;
                let echo_c = Echo::start().await;
                let echo_d = Echo::start().await;
                let echo_e = Echo::start().await;

                let link = |slug: &str| Binding {
                    name: "next".into(),
                    kind: BindingKind::App {
                        app_slug: slug.into(),
                        api: "api".into(),
                        tenant_slug: None,
                    },
                    on_behalf_of_user: false,
                    delegate: true,
                };

                let e = cx.world.seed_app("acme", "hop-e", &[]).await?;
                cx.world.set_upstream(&e, &echo_e.url).await?;
                let d = cx.world.seed_app("acme", "hop-d", &[link("hop-e")]).await?;
                cx.world.set_upstream(&d, &echo_d.url).await?;
                let c = cx.world.seed_app("acme", "hop-c", &[link("hop-d")]).await?;
                cx.world.set_upstream(&c, &echo_c.url).await?;
                let b = cx.world.seed_app("acme", "hop-b", &[link("hop-c")]).await?;
                cx.world.set_upstream(&b, &echo_b.url).await?;
                let a = cx.world.seed_app("acme", "hop-a", &[link("hop-b")]).await?;

                let wa = cx.workload_token(&a, Env::Live).await?;
                let wb = cx.workload_token(&b, Env::Live).await?;
                let wc = cx.workload_token(&c, Env::Live).await?;
                let wd = cx.workload_token(&d, Env::Live).await?;
                let ua = cx.user_token(&a, Env::Live, "user").await?;

                let host = format!("next.api.{}", cx.rt.internal_host);
                let mut prev_ru = ua.expose().to_string();
                let mut expected_chain: Vec<String> = Vec::new();
                let mut seen_obo: Vec<String> = Vec::new();

                for (caller_app, caller_w, target_app, target_echo) in [
                    (&a, &wa, &b, &echo_b),
                    (&b, &wb, &c, &echo_c),
                    (&c, &wc, &d, &echo_d),
                ] {
                    let ex = exchange(&cx, caller_w.expose(), &prev_ru).await?;
                    gw_check!(
                        ex.status == 200,
                        "hop from {} exchange failed: {}",
                        caller_app.slug,
                        ex.status
                    );
                    let ex_json = ex.json().unwrap_or_default();
                    let Some(dt) = ex_json["access_token"].as_str() else {
                        gw_fail!("hop exchange returned no access_token");
                    };
                    cx.secret(dt);

                    let call = cx.send(bearer(Req::get(&host, "/step"), dt)).await?;
                    gw_check!(
                        call.status == 200,
                        "hop {} -> {} failed: {}",
                        caller_app.slug,
                        target_app.slug,
                        call.status
                    );
                    let seen = target_echo.seen();
                    let Some(last) = seen.last() else {
                        gw_fail!("{} got no request", target_app.slug);
                    };
                    let ru = last.header_all("ruum-user");
                    gw_check!(
                        ru.len() == 1,
                        "{} got {} Ruum-User headers",
                        target_app.slug,
                        ru.len()
                    );
                    cx.secret(ru[0]);
                    let claims = verify_user_token(
                        ru[0],
                        &cx.rt.user_token_jwks,
                        &Expect::live(&cx.rt.issuer, &target_app.id),
                    )
                    .map_err(|e| {
                        Fail::Failed(format!("{} Ruum-User invalid: {e}", target_app.slug))
                    })?;
                    expected_chain.push(format!("app:{}", caller_app.id));
                    gw_check!(
                        claims["actor"] == "app",
                        "{} expected actor app, got {}",
                        target_app.slug,
                        claims["actor"]
                    );
                    gw_check!(
                        claims["chain"] == json!(expected_chain),
                        "{} expected chain {:?}, got {}",
                        target_app.slug,
                        expected_chain,
                        claims["chain"]
                    );
                    let obo = claims["on_behalf_of"].as_str().unwrap_or("");
                    gw_check!(
                        obo.starts_with("pairwise:"),
                        "{} expected pairwise on_behalf_of, got {obo}",
                        target_app.slug
                    );
                    seen_obo.push(obo.to_string());
                    prev_ru = ru[0].to_string();
                }

                // Pairwise on_behalf_of differs between apps B and C.
                gw_check!(
                    seen_obo[0] != seen_obo[1],
                    "on_behalf_of must be pairwise per called app"
                );

                // Fourth hop (d -> e): chain already has 3 entries, so exchange MUST be refused 403.
                let ex4 = exchange(&cx, wd.expose(), &prev_ru).await?;
                gw_check!(
                    ex4.status == 403,
                    "4th hop exchange should be 403, got {}",
                    ex4.status
                );
                gw_check!(
                    echo_e.hits() == 0,
                    "app E should never be reached on the 4th hop"
                );
                Ok(())
            }
        ),
        case!(
            "issue_binding_token_mints_short_lived_external_token",
            "POST /v1/bindings/{binding}/token mints a 60 s app_binding JWT scoped to the bound \
             external API; wrong scopes or unbound names are refused 403; the minted token is \
             refused by the runtime API and REST API (401)",
            "contracts/apps/runtime.openapi.yaml /v1/bindings/{binding}/token; STEP3 card B-3b",
            ["issueBindingToken"],
            |cx| {
                let b = cx.world.seed_app("acme", "orchard", &[]).await?;
                let a = cx
                    .world
                    .seed_app(
                        "acme",
                        "garden",
                        &[Binding {
                            name: "orders".into(),
                            kind: BindingKind::App {
                                app_slug: "orchard".into(),
                                api: "api".into(),
                                tenant_slug: None,
                            },
                            on_behalf_of_user: false,
                            delegate: false,
                        }],
                    )
                    .await?;
                let w = cx.workload_token(&a, Env::Live).await?;
                let h = cx.rt.internal_host.clone();

                // Missing credential -> 401.
                let no_auth = cx.send(Req::post(&h, "/v1/bindings/orders/token")).await?;
                gw_check!(
                    no_auth.status == 401,
                    "missing auth should be 401, got {}",
                    no_auth.status
                );

                // Valid binding -> 200 with 60 s app_binding JWT.
                let ok = cx
                    .send(bearer(
                        Req::post(&h, "/v1/bindings/orders/token")
                            .json(&json!({ "scopes": ["read"] })),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(ok.status == 200, "issueBindingToken failed: {}", ok.status);
                let v = ok.json().unwrap_or_default();
                let Some(bt) = v["access_token"].as_str() else {
                    gw_fail!("issueBindingToken returned no access_token");
                };
                cx.secret(bt);
                gw_check!(v["expires_in"] == 60, "expires_in: {}", v["expires_in"]);
                gw_check!(v["api"] == "api", "api: {}", v["api"]);
                gw_check!(v["scopes"] == json!(["read"]), "scopes: {}", v["scopes"]);

                let (_, claims) = decode_unverified(bt)
                    .map_err(|e| Fail::Failed(format!("invalid binding JWT: {e}")))?;
                gw_check!(claims["typ"] == "app_binding", "typ: {}", claims["typ"]);
                gw_check!(
                    claims["aud"] == format!("app:{}", b.id),
                    "aud: {}",
                    claims["aud"]
                );
                let iat = claims["iat"].as_i64().unwrap_or(0);
                let exp = claims["exp"].as_i64().unwrap_or(0);
                gw_check!(exp > iat && exp - iat <= 60, "binding token ttl > 60s");

                // A binding token must not work as a workload token or REST API token.
                let self_r = cx.send(bearer(Req::get(&h, "/v1/self"), bt)).await?;
                gw_check!(
                    self_r.status == 401,
                    "GET /v1/self with binding token: {}",
                    self_r.status
                );
                let rest = cx.world.rest_api_status(bt).await?;
                gw_check!(rest == 401, "REST API with binding token: {rest}");

                // Ungranted scope -> 403.
                let bad_scope = cx
                    .send(bearer(
                        Req::post(&h, "/v1/bindings/orders/token")
                            .json(&json!({ "scopes": ["write"] })),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(
                    bad_scope.status == 403,
                    "ungranted scope should be 403, got {}",
                    bad_scope.status
                );

                // Unbound name -> 403.
                let unbound = cx
                    .send(bearer(
                        Req::post(&h, "/v1/bindings/missing/token"),
                        w.expose(),
                    ))
                    .await?;
                gw_check!(
                    unbound.status == 403,
                    "unbound binding should be 403, got {}",
                    unbound.status
                );
                Ok(())
            }
        ),
        case!(
            "runtime_calls_never_cross_tenants",
            "A workload token of a globex app cannot read a node of acme (403 or 404), cannot \
             exchange a user token of an acme app (401), and a binding to an app of another \
             tenant is refused when it is seeded or when it is called",
            "CLAUDE.md (tenant isolation); contracts/apps/runtime.openapi.yaml \
             /v1/nodes/{node_id}/content and /v1/token/exchange; decision 0006-10",
            ["readBoundContent", "exchangeAppUserToken"],
            |cx| {
                let acme = cx
                    .world
                    .seed_app("acme", "garden", &[file_binding("doc", true)])
                    .await?;
                let globex = cx
                    .world
                    .seed_app("globex", "garden", &[file_binding("doc", true)])
                    .await?;
                let g_w = cx.workload_token(&globex, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let acme_bound = node_of(&acme, "doc")?;
                let acme_other = cx.world.seed_unbound_node("acme").await?;
                for n in [acme_bound, acme_other] {
                    let r = cx
                        .send(bearer(
                            Req::get(&h, &format!("/v1/nodes/{n}/content")),
                            g_w.expose(),
                        ))
                        .await?;
                    gw_check!(
                        matches!(r.status, 403 | 404) && r.body != b"T6-BOUND-FILE",
                        "globex's app read a node of acme: {}",
                        r.status
                    );
                }
                let acme_u = cx.user_token(&acme, Env::Live, "user").await?;
                let r = exchange(&cx, g_w.expose(), acme_u.expose()).await?;
                gw_check!(
                    r.status == 401,
                    "globex's app exchanged a user token of acme: {}",
                    r.status
                );
                // A binding of a globex app to an API of acme's app.
                let echo = Echo::start().await;
                cx.world.set_upstream(&acme, &echo.url).await?;
                let cross = Binding {
                    name: "orders".into(),
                    kind: BindingKind::App {
                        app_slug: "garden".into(),
                        api: "api".into(),
                        tenant_slug: Some("acme".into()),
                    },
                    on_behalf_of_user: false,
                    delegate: false,
                };
                match cx.world.seed_app("globex", "shed", &[cross]).await {
                    // S-51 / T6K-2: the world's refusal is the core's own binding answer (B-1),
                    // and the case's own request shows that globex's app reaches nothing of
                    // acme's app.
                    Err(WorldError::Failed(m)) if m.starts_with("refused") => {
                        gw_check!(
                            m.contains("binding_not_allowed") || m.contains("bindings_not_ready"),
                            "the world refused the binding without the core's answer: {m}"
                        );
                        let r = cx
                            .send(bearer(
                                Req::get(&h, &format!("/v1/nodes/{}/content", acme.id)),
                                g_w.expose(),
                            ))
                            .await?;
                        gw_check!(
                            matches!(r.status, 403 | 404) && echo.hits() == 0,
                            "globex's app reached acme's app: {}",
                            r.status
                        );
                    }
                    Err(e) => return Err(e.into()),
                    Ok(shed) => {
                        let w = cx.workload_token(&shed, Env::Live).await?;
                        let host = format!("orders.api.{h}");
                        let r = cx
                            .send(bearer(Req::get(&host, "/items"), w.expose()))
                            .await?;
                        gw_check!(
                            matches!(r.status, 403 | 404) && echo.hits() == 0,
                            "a binding across tenants reached acme's app: {}",
                            r.status
                        );
                    }
                }
                Ok(())
            }
        ),
        case!(
            "a_workload_token_works_only_from_its_own_sandbox",
            "App A's valid workload token is refused (401) from the sandbox of app B of the same \
             tenant, from a sandbox of another tenant and from A's own preview sandbox; it works \
             from A's own live sandbox. Only the TCP peer counts, never a header",
            "contracts/apps/runtime.openapi.yaml (the network identity of the sandbox); card \
             RT-GATE (backlog T-252)",
            ["getAppSelf"],
            |cx| {
                let a = cx.world.seed_app("acme", "garden", &[]).await?;
                let b = cx.world.seed_app("acme", "orchard", &[]).await?;
                let c = cx.world.seed_app("globex", "garden", &[]).await?;
                let ta = cx.workload_token(&a, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let from_a = cx.world.sandbox_address(&a, Env::Live).await?;
                let r = cx
                    .send_from(from_a, bearer(Req::get(&h, "/v1/self"), ta.expose()))
                    .await?;
                gw_check!(
                    r.status == 200,
                    "A's token from A's own sandbox: {}",
                    r.status
                );
                for (what, app, env) in [
                    ("app B of the same tenant", &b, Env::Live),
                    ("an app of another tenant", &c, Env::Live),
                    ("A's own preview", &a, Env::Preview),
                ] {
                    let from = cx.world.sandbox_address(app, env).await?;
                    let req = bearer(Req::get(&h, "/v1/self"), ta.expose())
                        .header("X-Forwarded-For", &from_a.to_string())
                        .header("Forwarded", &format!("for={from_a}"))
                        .header("X-Real-IP", &from_a.to_string());
                    let r = cx.send_from(from, req).await?;
                    gw_check!(
                        r.status == 401,
                        "A's live token from the sandbox of {what}: {}",
                        r.status
                    );
                }
                Ok(())
            }
        ),
        case!(
            "a_delegated_token_works_only_from_its_own_sandbox",
            "A delegated token of app A calls A's bound app API only from A's own sandbox: from \
             the sandbox of app B of the same tenant and from a sandbox of another tenant it is \
             401 and the called app gets nothing; the exchange is refused the same way",
            "contracts/apps/runtime.openapi.yaml /v1/token/exchange and the internal gateway \
             (the network identity of the sandbox); card RT-GATE (backlog T-252)",
            ["exchangeAppUserToken"],
            |cx| {
                let echo = Echo::start().await;
                let called = cx.world.seed_app("acme", "orders", &[]).await?;
                cx.world.set_upstream(&called, &echo.url).await?;
                let link = Binding {
                    name: "next".into(),
                    kind: BindingKind::App {
                        app_slug: "orders".into(),
                        api: "api".into(),
                        tenant_slug: None,
                    },
                    on_behalf_of_user: false,
                    delegate: true,
                };
                let a = cx.world.seed_app("acme", "garden", &[link]).await?;
                let b = cx.world.seed_app("acme", "orchard", &[]).await?;
                let c = cx.world.seed_app("globex", "garden", &[]).await?;
                let wa = cx.workload_token(&a, Env::Live).await?;
                let ua = cx.user_token(&a, Env::Live, "user").await?;
                let from_a = cx.world.sandbox_address(&a, Env::Live).await?;
                let from_b = cx.world.sandbox_address(&b, Env::Live).await?;
                let from_c = cx.world.sandbox_address(&c, Env::Live).await?;
                let h = cx.rt.internal_host.clone();
                let exchange_req = || {
                    bearer(
                        Req::post(&h, "/v1/token/exchange")
                            .json(&json!({ "user_token": ua.expose() })),
                        wa.expose(),
                    )
                };
                for (what, from) in [
                    ("app B of the same tenant", from_b),
                    ("another tenant", from_c),
                ] {
                    let r = cx.send_from(from, exchange_req()).await?;
                    gw_check!(
                        r.status == 401,
                        "A's exchange from the sandbox of {what}: {}",
                        r.status
                    );
                }
                let r = cx.send_from(from_a, exchange_req()).await?;
                gw_check!(
                    r.status == 200,
                    "the exchange from A's sandbox: {}",
                    r.status
                );
                let v = r.json().unwrap_or_default();
                let Some(delegated) = v["access_token"].as_str().map(str::to_owned) else {
                    gw_fail!("the exchange gave no access_token");
                };
                cx.secret(&delegated);
                let host = format!("next.api.{h}");
                let call = || bearer(Req::get(&host, "/items"), &delegated);
                for (what, from) in [
                    ("app B of the same tenant", from_b),
                    ("another tenant", from_c),
                ] {
                    let r = cx.send_from(from, call()).await?;
                    gw_check!(
                        r.status == 401 && echo.hits() == 0,
                        "A's delegated token from the sandbox of {what}: {} ({} calls reached \
                         the called app)",
                        r.status,
                        echo.hits()
                    );
                }
                let r = cx.send_from(from_a, call()).await?;
                gw_check!(
                    r.status == 200 && echo.hits() == 1,
                    "the delegated call from A's own sandbox: {}",
                    r.status
                );
                Ok(())
            }
        ),
    ]
}
