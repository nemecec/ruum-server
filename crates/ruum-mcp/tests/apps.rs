//! The web app tools over MCP (card M-2a: M1 smoke test), against the in-memory services
//! (following the pattern of `databases.rs` and `mcp_server.rs`):
//!
//! - every `[apps]` tool in `tools/list` appears exactly when its operation is no longer
//!   `x-ruum-status: planned` in `contracts/openapi.yaml`, and no `x-ruum-user-only` app
//!   operation is exposed as an MCP tool;
//! - the M1 static-site smoke test as an agent: write `app.yaml` and three HTML files into a
//!   folder with `create_node` + `write_file`, create a web app with `create_app`, deploy a
//!   preview with `deploy_app_preview` (`source.kind: folder`), wait for `ready` with
//!   `get_app_deployment` (`wait: 30`), request a publish with `publish_app_deployment`
//!   (verifying nothing goes live without a person's approval), have the person approve, and
//!   publish live with `approval_id`;
//! - a bad `app.yaml` fails immediately with `validation_failed` and `error.details.pointer`,
//!   and `search_app_logs` carries `content_trust: untrusted`.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use ruum_api::AppState;
use ruum_core::actor::{Actor, Context};
use ruum_core::agents::{AgentScope, Budget, NewAgent};
use ruum_core::apps::approvals::{DecideAppApproval, DecisionKind};
use ruum_core::authz::Role;
use ruum_core::identity::{VerifiedLogin, issue_user_token};
use ruum_core::{NodeId, TenantId, UserId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tower::ServiceExt as _;

const OPENAPI: &str = include_str!("../../../contracts/openapi.yaml");
const METHODS: &[&str] = &["get", "put", "post", "delete", "patch", "head", "options"];

// ------------------------------------------------------------------------------ the contract

#[derive(Debug)]
struct Operation {
    tags: String,
    planned: bool,
    user_only: bool,
}

/// The operations of `openapi.yaml` by `operationId` (a line scanner, like `databases.rs`).
fn operations() -> BTreeMap<String, Operation> {
    let mut ops = BTreeMap::new();
    let mut in_paths = false;
    let mut tags = String::new();
    let mut current: Option<String> = None;
    for line in OPENAPI.lines() {
        if line == "paths:" {
            in_paths = true;
            continue;
        }
        if in_paths && !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#') {
            in_paths = false;
        }
        if !in_paths {
            continue;
        }
        if line.starts_with("  /") {
            current = None;
            tags.clear();
        } else if let Some(m) = line.strip_prefix("    ").and_then(|l| l.strip_suffix(':')) {
            if METHODS.contains(&m) {
                current = None;
                tags.clear();
            }
        } else if let Some(t) = line.strip_prefix("      tags: ") {
            tags = t.trim().to_string();
        } else if let Some(id) = line.strip_prefix("      operationId: ") {
            let id = id.trim().to_string();
            ops.insert(
                id.clone(),
                Operation {
                    tags: tags.clone(),
                    planned: false,
                    user_only: false,
                },
            );
            current = Some(id);
        } else if line == "      x-ruum-status: planned" {
            let id = current
                .as_ref()
                .expect("x-ruum-status after the operationId");
            ops.get_mut(id).unwrap().planned = true;
        } else if line == "      x-ruum-user-only: true" {
            let id = current
                .as_ref()
                .expect("x-ruum-user-only after the operationId");
            ops.get_mut(id).unwrap().user_only = true;
        }
    }
    assert_eq!(
        ops.len(),
        OPENAPI.matches("operationId: ").count(),
        "the scanner missed operations"
    );
    ops
}

fn app_operations() -> BTreeMap<String, Operation> {
    let ops: BTreeMap<String, Operation> = operations()
        .into_iter()
        .filter(|(_, o)| o.tags == "[apps]")
        .collect();
    assert!(
        ops.contains_key("createApp")
            && ops.contains_key("createAppDeployment")
            && ops.contains_key("publishAppDeployment")
            && ops.contains_key("searchAppLogs"),
        "the scanner missed app operations: {ops:?}"
    );
    ops
}

// ------------------------------------------------------------------------------ the world

struct World {
    app: Router,
    state: AppState,
    tenant: TenantId,
    user: UserId,
    folder: String,
    agent_token: String,
}

async fn world() -> World {
    let state = AppState::in_memory();
    let s = &state.services;
    let u = s
        .identity
        .upsert_from_login(&VerifiedLogin {
            issuer: "https://idp.ruum.test".into(),
            subject: format!("mari-{}", uuid::Uuid::now_v7()),
            email: Some(format!("mari-{}@example.test", uuid::Uuid::now_v7())),
            email_verified: true,
            name: Some("Mari".into()),
            id_token: None,
        })
        .await
        .expect("user");
    let ctx = Context {
        tenant: u.home_tenant_id,
        actor: Actor::user(u.id),
        scope: None,
        idempotency_key: None,
    };
    let user_token = issue_user_token(s.tokens.as_ref(), u.id, 600).expect("user token");
    let app = ruum_mcp::router(state.clone());
    let tenant = u.home_tenant_id.0.to_string();

    let root = call_with(
        &app,
        &user_token,
        &[("ruum-tenant", tenant.as_str())],
        "get_root",
        json!({}),
    )
    .await;
    assert_eq!(root["isError"], json!(false), "{root}");
    let folder = call_with(
        &app,
        &user_token,
        &[("ruum-tenant", tenant.as_str())],
        "create_node",
        json!({"body": {"parent_id": root["structuredContent"]["id"], "name": "Projects",
                        "kind": "folder"}}),
    )
    .await;
    assert_eq!(folder["isError"], json!(false), "{folder}");
    let folder = folder["structuredContent"]["node"]["id"]
        .as_str()
        .expect("folder id")
        .to_string();

    let agent = s
        .agents
        .register(
            &ctx,
            NewAgent {
                name: "Site builder".into(),
                description: None,
                scope: AgentScope {
                    subtree: Some(NodeId(folder.parse().unwrap())),
                    max_role: Role::Edit,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .expect("agent");
    let (_key, secret) = s
        .agents
        .create_key(&ctx, agent.id, Some("test".into()), None)
        .await
        .expect("key");
    let token = s.agents.exchange_key(&secret).await.expect("exchange");
    World {
        app,
        state,
        tenant: u.home_tenant_id,
        user: u.id,
        folder,
        agent_token: token.access_token,
    }
}

impl World {
    async fn agent(&self, name: &str, args: Value) -> Value {
        call_with(&self.app, &self.agent_token, &[], name, args).await
    }

    fn user_ctx(&self) -> Context {
        Context {
            tenant: self.tenant,
            actor: Actor::user(self.user),
            scope: None,
            idempotency_key: None,
        }
    }

    async fn create_folder(&self, parent: &str, name: &str) -> String {
        let r = self
            .agent(
                "create_node",
                json!({"body": {"parent_id": parent, "name": name, "kind": "folder"}}),
            )
            .await;
        assert_eq!(r["isError"], json!(false), "create_node {name}: {r}");
        r["structuredContent"]["node"]["id"]
            .as_str()
            .expect("folder id")
            .to_string()
    }

    async fn write_text_file(&self, parent: &str, name: &str, content: &str) -> String {
        let created = self
            .agent(
                "create_node",
                json!({"body": {"parent_id": parent, "name": name, "kind": "file"}}),
            )
            .await;
        assert_eq!(
            created["isError"],
            json!(false),
            "create_node {name}: {created}"
        );
        let id = created["structuredContent"]["node"]["id"]
            .as_str()
            .expect("file id")
            .to_string();
        let written = self
            .agent(
                "write_file",
                json!({"node_id": id, "content": content, "encoding": "utf8"}),
            )
            .await;
        assert_eq!(
            written["isError"],
            json!(false),
            "write_file {name}: {written}"
        );
        id
    }
}

// ------------------------------------------------------------------------------ MCP calls

async fn call_with(
    app: &Router,
    token: &str,
    extra: &[(&str, &str)],
    name: &str,
    args: Value,
) -> Value {
    let (status, v) = rpc(
        app,
        token,
        extra,
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
               "params": {"name": name, "arguments": args}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["result"].clone()
}

async fn rpc(
    app: &Router,
    token: &str,
    extra: &[(&str, &str)],
    body: Value,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, parse_body(&text))
}

fn parse_body(text: &str) -> Value {
    if let Ok(v) = serde_json::from_str(text) {
        return v;
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .next_back()
        .unwrap_or(Value::Null)
}

fn error_code(result: &Value) -> &str {
    assert_eq!(
        result["isError"],
        json!(true),
        "expected a tool error: {result}"
    );
    result["structuredContent"]["error"]["code"]
        .as_str()
        .unwrap_or_default()
}

// ------------------------------------------------------------------------------ the tests

/// Every `[apps]` tool in `tools/list` belongs to an operation that is not planned and not
/// user-only, and every built `[apps]` tool is listed. Derived from `contracts/openapi.yaml`
/// with no hardcoded counts so later cards keep it true.
#[tokio::test]
async fn an_app_tool_is_listed_exactly_when_its_operation_is_built() {
    let w = world().await;
    let (status, v) = rpc(
        &w.app,
        &w.agent_token,
        &[],
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let listed: BTreeSet<String> = v["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();

    let ops = app_operations();
    let catalog = ruum_mcp::Catalog::load();
    let mut app_tools = 0;
    for tool in &catalog.tools {
        let Some(op) = ops.get(&tool.operation) else {
            continue;
        };
        app_tools += 1;
        assert!(
            !op.user_only,
            "{} maps to user-only operation {}",
            tool.name, tool.operation
        );
        assert_eq!(
            tool.planned, op.planned,
            "{}: the planned flag of tools.json differs from openapi.yaml (regenerate it)",
            tool.name
        );
        assert_eq!(
            listed.contains(&tool.name),
            !op.planned,
            "{} ({}): listed must equal not planned",
            tool.name,
            tool.operation
        );
    }
    assert!(app_tools > 0, "no app tool in the catalog");

    // Planned app tools cannot be called.
    for tool in catalog.tools.iter().filter(|t| t.planned) {
        if ops.contains_key(&tool.operation) {
            let (_, v) = rpc(
                &w.app,
                &w.agent_token,
                &[],
                json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                       "params": {"name": tool.name, "arguments": {}}}),
            )
            .await;
            assert!(
                v["error"].is_object() || v["result"]["isError"] == json!(true),
                "{} is planned and must not be callable: {v}",
                tool.name
            );
        }
    }

    // User-only app operations are never exposed.
    for name in [
        "decide_app_approval",
        "set_app_secret",
        "delete_app_secret",
        "confirm_app_telemetry_fields",
        "compute_app_pseudonym",
    ] {
        assert!(!listed.contains(name), "{name} must not be listed");
        let (_, v) = rpc(
            &w.app,
            &w.agent_token,
            &[],
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                   "params": {"name": name, "arguments": {}}}),
        )
        .await;
        assert!(v["error"].is_object(), "{name} must be refused: {v}");
    }
}

/// M1 benchmark smoke test over MCP: an agent creates a static site folder with three HTML files
/// and `app.yaml`, creates a web app, deploys a preview with `source.kind: folder`, waits with
/// `wait: 30`, requests a publish (receiving a pending approval with `review_url` while nothing
/// goes live yet), and publishes live once the person approves.
#[tokio::test]
async fn m1_agent_deploys_static_site_from_folder_and_requests_publish() {
    let w = world().await;

    // 1. Write the static site (three HTML files + app.yaml) into Projects/Site.
    let site_folder = w.create_folder(&w.folder, "Site").await;
    w.write_text_file(&site_folder, "app.yaml", "runtime: static\n")
        .await;
    w.write_text_file(
        &site_folder,
        "index.html",
        "<!doctype html><h1>Welcome</h1><a href=\"/about.html\">About</a>\n",
    )
    .await;
    w.write_text_file(
        &site_folder,
        "about.html",
        "<!doctype html><h1>About</h1>\n",
    )
    .await;
    w.write_text_file(
        &site_folder,
        "contact.html",
        "<!doctype html><h1>Contact</h1>\n",
    )
    .await;

    // 2. Create the web app node in Projects.
    let created = w
        .agent(
            "create_app",
            json!({"body": {"parent_id": w.folder, "name": "Site app"}}),
        )
        .await;
    assert_eq!(created["isError"], json!(false), "{created}");
    let app_id = created["structuredContent"]["app"]["node"]["id"]
        .as_str()
        .expect("app node id")
        .to_string();

    // 3. Deploy a preview directly from the folder (`source.kind: folder`).
    let started = w
        .agent(
            "deploy_app_preview",
            json!({
                "node_id": app_id,
                "body": {
                    "source": {"kind": "folder", "node_id": site_folder},
                    "label": "Initial static site"
                }
            }),
        )
        .await;
    assert_eq!(started["isError"], json!(false), "{started}");
    let dep_id = started["structuredContent"]["id"]
        .as_str()
        .expect("deployment id")
        .to_string();
    assert_eq!(started["structuredContent"]["source"]["kind"], "folder");

    // 4. Wait with `wait: 30` until the preview settles to `ready`.
    let mut dep = started["structuredContent"].clone();
    for _ in 0..40 {
        if !matches!(dep["state"].as_str(), Some("pending" | "running")) {
            break;
        }
        let r = w
            .agent(
                "get_app_deployment",
                json!({"node_id": app_id, "deployment_id": dep_id, "wait": 30}),
            )
            .await;
        assert_eq!(r["isError"], json!(false), "{r}");
        dep = r["structuredContent"].clone();
    }
    assert_eq!(dep["state"], "ready", "{dep}");
    assert_eq!(dep["environment"], "preview", "{dep}");
    assert!(
        dep["url"].as_str().is_some_and(|u| u.contains("--")),
        "expected a preview URL: {dep}"
    );
    assert_eq!(dep["check"]["passed"], json!(true), "{dep}");
    let mut paths: Vec<&str> = dep["source"]["files"]
        .as_array()
        .expect("source.files")
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["about.html", "app.yaml", "contact.html", "index.html"]
    );

    // 5. Agent asks to publish: gets a pending approval with `review_url`, nothing goes live yet.
    let req = w
        .agent(
            "publish_app_deployment",
            json!({"node_id": app_id, "deployment_id": dep_id}),
        )
        .await;
    assert_eq!(req["isError"], json!(false), "{req}");
    let approval = &req["structuredContent"]["approval"];
    assert_eq!(approval["status"], "pending", "{req}");
    let approval_id = approval["id"].as_str().expect("approval id").to_string();
    assert!(
        approval["review_url"]
            .as_str()
            .is_some_and(|u| u.contains(&approval_id)),
        "expected review_url for the user: {req}"
    );

    let app_before = w.agent("get_app", json!({"node_id": app_id})).await;
    assert_eq!(app_before["isError"], json!(false), "{app_before}");
    assert!(
        app_before["structuredContent"]["live_deployment"].is_null(),
        "must not be live before approval: {app_before}"
    );

    let approvals = w
        .agent(
            "list_app_approvals",
            json!({"node_id": app_id, "status": "pending"}),
        )
        .await;
    assert_eq!(approvals["isError"], json!(false), "{approvals}");
    assert_eq!(
        approvals["structuredContent"]["items"][0]["id"],
        approval_id.as_str()
    );

    // 6. The person approves the publish request (users only).
    w.state
        .services
        .apps
        .decide_approval(
            &w.state.services,
            &w.user_ctx(),
            NodeId(app_id.parse().unwrap()),
            approval_id.parse().unwrap(),
            DecideAppApproval {
                decision: DecisionKind::Approve,
                comment: Some("Ship it".into()),
                telemetry_fields: None,
                classes: None,
                review_rules: Some(ruum_core::apps::approvals::REVIEW_RULES),
            },
            "https://ruum.localhost",
        )
        .await
        .expect("person approves");

    let approved = w
        .agent(
            "get_app_approval",
            json!({"node_id": app_id, "approval_id": approval_id}),
        )
        .await;
    assert_eq!(approved["isError"], json!(false), "{approved}");
    assert_eq!(approved["structuredContent"]["status"], "approved");

    // 7. Agent publishes with `approval_id`: the site goes live.
    let live = w
        .agent(
            "publish_app_deployment",
            json!({
                "node_id": app_id,
                "deployment_id": dep_id,
                "body": {"approval_id": approval_id}
            }),
        )
        .await;
    assert_eq!(live["isError"], json!(false), "{live}");
    assert_eq!(live["structuredContent"]["state"], "live", "{live}");
    assert!(
        live["structuredContent"]["version_id"].is_string(),
        "{live}"
    );
    let live_id = live["structuredContent"]["id"]
        .as_str()
        .expect("live deployment id");

    let app_after = w.agent("get_app", json!({"node_id": app_id})).await;
    assert_eq!(app_after["isError"], json!(false), "{app_after}");
    assert_eq!(
        app_after["structuredContent"]["live_deployment"]["id"],
        live_id
    );
    assert_eq!(app_after["structuredContent"]["status"]["state"], "ready");

    // 8. Logs answer keeps `content_trust: untrusted`.
    let logs = w.agent("search_app_logs", json!({"node_id": app_id})).await;
    assert_eq!(logs["isError"], json!(false), "{logs}");
    assert_eq!(logs["structuredContent"]["content_trust"], "untrusted");

    // 9. A bad app.yaml fails immediately with `validation_failed` and a JSON pointer.
    let bad_folder = w.create_folder(&w.folder, "BadSite").await;
    w.write_text_file(&bad_folder, "app.yaml", "runtime: bogus\n")
        .await;
    let bad = w
        .agent(
            "deploy_app_preview",
            json!({
                "node_id": app_id,
                "body": {"source": {"kind": "folder", "node_id": bad_folder}}
            }),
        )
        .await;
    assert_eq!(error_code(&bad), "validation_failed", "{bad}");
    assert!(
        bad["structuredContent"]["error"]["details"]["pointer"].is_string(),
        "expected error.details.pointer: {bad}"
    );
}
