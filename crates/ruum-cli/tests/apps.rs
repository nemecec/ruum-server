//! `ruum app ...` against a real Ruum API server (in-memory services on a local port) as a
//! person (`--token`) and as an agent (`--api-key`), archive round-trip against the server's
//! unpacker, and contract/error/exit-code tests against wiremock.

use ruum_api::AppState;
use ruum_core::actor::{Actor, Context};
use ruum_core::agents::{AgentScope, Budget, NewAgent};
use ruum_core::apps::approvals::{DecideAppApproval, DecisionKind};
use ruum_core::apps::archive;
use ruum_core::authz::Role;
use ruum_core::identity::{VerifiedLogin, issue_user_token};
use ruum_core::privacy::{HiddenValue, Pseudonym};
use ruum_core::runtime::Environment;
use ruum_core::telemetry::{
    ATTR_ORIGIN, ClassifiedBatch, LOG_TRACE_ID, Severity, SourceIdentity, StoredAttribute,
    StoredLog, StoredValue,
};
use ruum_core::{NodeId, TenantId, UserId};
use serde_json::{Value, json};
use std::time::Duration;
use wiremock::matchers::{body_partial_json, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const KEY: &str = "ruum_agent_testkey";

struct Server {
    state: AppState,
    url: String,
    key: String,
    token: String,
    tenant: TenantId,
    user: UserId,
    dir: tempfile::TempDir,
}

async fn server() -> Server {
    let state = AppState::in_memory();
    let s = &state.services;
    let user = s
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
        .unwrap();
    let ctx = Context {
        tenant: user.home_tenant_id,
        actor: Actor::user(user.id),
        scope: None,
        idempotency_key: None,
    };
    let agent = s
        .agents
        .register(
            &ctx,
            NewAgent {
                name: "App bot".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Edit,
                    expires_at: None,
                    budget: Budget::default(),
                },
            },
        )
        .await
        .unwrap();
    let (_k, key) = s
        .agents
        .create_key(&ctx, agent.id, Some("cli".into()), None)
        .await
        .unwrap();
    let token = issue_user_token(s.tokens.as_ref(), user.id, 600).unwrap();
    let app = ruum_api::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Server {
        state,
        url: format!("http://{addr}"),
        key,
        token,
        tenant: user.home_tenant_id,
        user: user.id,
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Server {
    async fn run(&self, auth: [&str; 2], args: &[&str]) -> anyhow::Result<String> {
        let creds = self.dir.path().join("creds.json").display().to_string();
        let mut all = vec![
            "--credentials",
            &creds,
            "--url",
            &self.url,
            auth[0],
            auth[1],
        ];
        all.extend_from_slice(args);
        let mut out = Vec::new();
        ruum_cli::run_args(all, &mut out).await?;
        Ok(String::from_utf8(out).unwrap())
    }

    async fn person(&self, args: &[&str]) -> anyhow::Result<String> {
        self.run(["--token", &self.token], args).await
    }

    async fn agent(&self, args: &[&str]) -> anyhow::Result<String> {
        self.run(["--api-key", &self.key], args).await
    }

    fn user_ctx(&self) -> Context {
        Context {
            tenant: self.tenant,
            actor: Actor::user(self.user),
            scope: None,
            idempotency_key: None,
        }
    }
}

fn ok(r: anyhow::Result<String>) -> String {
    r.unwrap_or_else(|e| panic!("{}", ruum_cli::report(&e)))
}

#[tokio::test]
async fn people_and_agents_create_deploy_publish_and_read_app_logs() {
    let srv = server().await;
    ok(srv.person(&["mkdir", "/Projects"]).await);

    // Create an app with path syntax.
    let out = ok(srv.person(&["app", "create", "/Projects/planner"]).await);
    assert!(
        out.contains("created the app planner in /Projects"),
        "{out}"
    );
    assert!(out.contains("not live yet"), "{out}");
    assert!(out.contains("address: "), "{out}");

    // Also supports two-argument folder + name syntax with --json.
    let created_json = ok(srv
        .person(&["--json", "app", "create", "/Projects", "Notes app"])
        .await);
    let created: Value = serde_json::from_str(&created_json).unwrap();
    assert_eq!(created["app"]["node"]["name"], "Notes app");

    // Status before any deployment.
    let status = ok(srv.person(&["app", "status", "/Projects/planner"]).await);
    assert!(status.contains("app planner"), "{status}");
    assert!(status.contains("live: not live yet"), "{status}");
    assert!(status.contains("you may:"), "{status}");
    let app_json: Value = serde_json::from_str(&ok(srv
        .person(&["--json", "app", "status", "/Projects/planner"])
        .await))
    .unwrap();
    let app_id: uuid::Uuid = app_json["node"]["id"].as_str().unwrap().parse().unwrap();

    // Prepare a local static site folder (with excluded .git and node_modules).
    let site_dir = srv.dir.path().join("site");
    std::fs::create_dir_all(site_dir.join("assets")).unwrap();
    std::fs::create_dir_all(site_dir.join(".git")).unwrap();
    std::fs::create_dir_all(site_dir.join("node_modules/pkg")).unwrap();
    std::fs::write(site_dir.join("app.yaml"), b"runtime: static\n").unwrap();
    std::fs::write(site_dir.join("index.html"), b"<!doctype html><h1>v1</h1>\n").unwrap();
    std::fs::write(site_dir.join("assets/app.css"), b"body{color:green}\n").unwrap();
    std::fs::write(site_dir.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(site_dir.join("node_modules/pkg/index.js"), b"1").unwrap();
    let site_str = site_dir.display().to_string();

    // First deploy: packs folder, creates /Projects/.ruum/planner.tar.gz, waits for ready.
    let dep1_json = ok(srv
        .agent(&[
            "--json",
            "app",
            "deploy",
            "/Projects/planner",
            &site_str,
            "--label",
            "First preview",
            "--draft",
            "main",
            "--wait",
        ])
        .await);
    let dep1: Value = serde_json::from_str(&dep1_json).unwrap();
    assert_eq!(dep1["state"], "ready", "{dep1_json}");
    assert_eq!(dep1["environment"], "preview", "{dep1_json}");
    assert_eq!(dep1["source"]["kind"], "file", "{dep1_json}");
    assert!(dep1["url"].as_str().unwrap().contains("--"), "{dep1_json}");
    let archive_node_1 = dep1["source"]["node_id"].as_str().unwrap().to_string();

    // Second deploy right away: updates the SAME archive file with a NEW version (no coalesce).
    std::fs::write(site_dir.join("index.html"), b"<!doctype html><h1>v2</h1>\n").unwrap();
    let dep2_out = ok(srv
        .agent(&[
            "app",
            "deploy",
            "/Projects/planner",
            &site_str,
            "--label",
            "Second preview",
            "--draft",
            "main",
        ])
        .await);
    assert!(dep2_out.contains("--"), "preview URL on stdout: {dep2_out}");
    assert!(dep2_out.contains("(ready)"), "{dep2_out}");
    assert!(dep2_out.contains("ruum app publish"), "{dep2_out}");

    // Confirm one archive file with two versions in /Projects/.ruum/planner.tar.gz.
    let versions_json = ok(srv
        .person(&["--json", "versions", "/Projects/.ruum/planner.tar.gz"])
        .await);
    let versions: Vec<Value> = serde_json::from_str(&versions_json).unwrap();
    assert_eq!(
        versions.len(),
        2,
        "each deploy must keep its own version (coalesce: false): {versions_json}"
    );
    let archive_meta: Value = serde_json::from_str(&ok(srv
        .person(&["--json", "ls", "/Projects/.ruum/planner.tar.gz"])
        .await))
    .unwrap();
    assert_eq!(archive_meta["id"], archive_node_1);

    // Find the ready preview from `ruum app status --json`.
    let app_after: Value = serde_json::from_str(&ok(srv
        .agent(&["--json", "app", "status", "/Projects/planner"])
        .await))
    .unwrap();
    let previews = app_after["previews"].as_array().unwrap();
    assert_eq!(previews.len(), 1, "draft main superseded the first preview");
    let dep2_id = previews[0]["id"].as_str().unwrap().to_string();

    // Detailed deployment status shows stages and browser check.
    let detail = ok(srv
        .agent(&[
            "app",
            "status",
            "/Projects/planner",
            "--deployment",
            &dep2_id,
        ])
        .await);
    assert!(detail.contains("stages:"), "{detail}");
    assert!(detail.contains("unpack"), "{detail}");
    assert!(detail.contains("browser check: passed"), "{detail}");

    // Agent publish without --wait returns exit code 6 with review_url.
    let err = srv
        .agent(&["app", "publish", "/Projects/planner", &dep2_id])
        .await
        .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 6, "{}", ruum_cli::report(&err));
    let report = ruum_cli::report(&err);
    assert!(
        report.contains("waiting for your user to approve:"),
        "{report}"
    );
    assert!(report.contains("--approval"), "{report}");
    assert!(!report.contains(&srv.key), "never print the API key");

    // Agent publish with --json also returns exit code 6 while writing the approval JSON to stdout.
    let creds = srv.dir.path().join("creds.json").display().to_string();
    let mut json_buf = Vec::new();
    let err = ruum_cli::run_args(
        [
            "--credentials",
            &creds,
            "--url",
            &srv.url,
            "--api-key",
            &srv.key,
            "--json",
            "app",
            "publish",
            "/Projects/planner",
            &dep2_id,
        ],
        &mut json_buf,
    )
    .await
    .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 6);
    let approval_json: Value = serde_json::from_slice(&json_buf).unwrap();
    let approval_id: uuid::Uuid = approval_json["approval"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // Agent publish with --wait: person approves asynchronously, agent completes publish.
    let state_for_decision = srv.state.clone();
    let user_ctx = srv.user_ctx();
    let approver = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        state_for_decision
            .services
            .apps
            .decide_approval(
                &state_for_decision.services,
                &user_ctx,
                NodeId(app_id),
                approval_id,
                DecideAppApproval {
                    decision: DecisionKind::Approve,
                    comment: Some("Looks good".into()),
                    telemetry_fields: None,
                    classes: None,
                    review_rules: Some(ruum_core::apps::approvals::REVIEW_RULES),
                },
                "https://ruum.localhost",
            )
            .await
            .unwrap();
    });
    let published = ok(srv
        .agent(&["app", "publish", "/Projects/planner", &dep2_id, "--wait"])
        .await);
    approver.await.unwrap();
    assert!(
        published.contains("published /Projects/planner"),
        "{published}"
    );
    assert!(published.contains("state live"), "{published}");

    // Status now shows the live deployment.
    let status = ok(srv.person(&["app", "status", "/Projects/planner"]).await);
    assert!(status.contains("live: "), "{status}");
    assert!(!status.contains("not live yet"), "{status}");

    // Deploy from a remote folder (`--from-folder`) and publish directly as a person.
    ok(srv.person(&["mkdir", "/Projects/remote-site"]).await);
    let app_yaml = srv.dir.path().join("app.yaml");
    let index_html = srv.dir.path().join("index.html");
    std::fs::write(&app_yaml, b"runtime: static\n").unwrap();
    std::fs::write(&index_html, b"<h1>from folder</h1>").unwrap();
    ok(srv
        .person(&[
            "upload",
            &app_yaml.display().to_string(),
            "/Projects/remote-site",
        ])
        .await);
    ok(srv
        .person(&[
            "upload",
            &index_html.display().to_string(),
            "/Projects/remote-site",
        ])
        .await);
    let dep3_json = ok(srv
        .person(&[
            "--json",
            "app",
            "deploy",
            "/Projects/planner",
            "--from-folder",
            "/Projects/remote-site",
            "--draft",
            "main",
        ])
        .await);
    let dep3: Value = serde_json::from_str(&dep3_json).unwrap();
    assert_eq!(dep3["source"]["kind"], "folder");
    assert_eq!(dep3["state"], "ready");
    let dep3_id = dep3["id"].as_str().unwrap().to_string();

    // A person's publish goes live at once: in a script (no terminal) it needs --yes.
    let e = srv
        .person(&["app", "publish", "/Projects/planner"])
        .await
        .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&e), 2);
    let msg = ruum_cli::report(&e);
    assert!(msg.contains("needs confirmation"), "{msg}");
    assert!(msg.contains("--yes"), "{msg}");

    // Person publishes with implicit single ready preview (omitting deployment ID).
    let pub3 = ok(srv
        .person(&["app", "publish", "/Projects/planner", "--yes"])
        .await);
    assert!(pub3.contains("published /Projects/planner"), "{pub3}");
    assert!(pub3.contains("state live"), "{pub3}");

    // Write a classified log record into the in-memory telemetry store and read it with `ruum app logs`.
    let dep3_uuid: uuid::Uuid = dep3_id.parse().unwrap();
    let trace_id = "0123456789abcdef0123456789abcdef";
    let identity = SourceIdentity {
        tenant: srv.tenant,
        app: NodeId(app_id),
        deployment: dep3_uuid,
        environment: Environment::Live,
    };
    ruum_core::telemetry::TelemetryStore::write(
        srv.state.services.telemetry.store().as_ref(),
        &identity,
        ClassifiedBatch {
            logs: vec![StoredLog {
                source: identity,
                time: ruum_core::now(),
                severity: Severity::Error,
                template: Some("order {order_id} failed for {customer}".into()),
                text: None,
                fields: vec![
                    StoredAttribute {
                        key: "order_id".into(),
                        value: StoredValue::Int(1832),
                    },
                    StoredAttribute {
                        key: "customer".into(),
                        value: StoredValue::Pseudonym(Pseudonym::parse("p_8f3a91aabbcc").unwrap()),
                    },
                    StoredAttribute {
                        key: "secret_hdr".into(),
                        value: StoredValue::Hidden(HiddenValue::SECRET),
                    },
                ],
                attributes: vec![
                    StoredAttribute::text(ATTR_ORIGIN, "backend"),
                    StoredAttribute::text("http.route", "/orders"),
                    StoredAttribute::text(LOG_TRACE_ID, trace_id),
                ],
            }],
            metrics: Vec::new(),
            spans: Vec::new(),
        },
    )
    .await
    .unwrap();

    let logs_out = ok(srv
        .agent(&[
            "app",
            "logs",
            "/Projects/planner",
            "--level",
            "error",
            "--origin",
            "backend",
            "--query",
            "1832",
        ])
        .await);
    assert!(logs_out.contains("ERROR"), "{logs_out}");
    assert!(
        logs_out.contains("order 1832 failed for <person 8f3a91>"),
        "{logs_out}"
    );
    assert!(
        logs_out.contains("<pseudonym p_8f3a91aabbcc>"),
        "{logs_out}"
    );
    assert!(logs_out.contains("<hidden secret>"), "{logs_out}");
    assert!(logs_out.contains("route=/orders"), "{logs_out}");
    assert!(
        logs_out.contains(&format!("trace={trace_id}")),
        "{logs_out}"
    );
    assert!(!logs_out.contains(&srv.key), "never print the API key");

    let logs_json: Value = serde_json::from_str(&ok(srv
        .agent(&[
            "--json",
            "app",
            "logs",
            "/Projects/planner",
            "--level",
            "error",
        ])
        .await))
    .unwrap();
    assert_eq!(logs_json["content_trust"], "untrusted");
    assert_eq!(logs_json["items"].as_array().unwrap().len(), 1);

    // A folder is not a web app.
    let err = srv
        .person(&["app", "status", "/Projects"])
        .await
        .unwrap_err();
    assert!(ruum_cli::report(&err).contains("not a web app"));
}

#[test]
fn packed_directory_unpacks_cleanly_in_ruum_core() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.yaml"), b"runtime: static\n").unwrap();
    std::fs::create_dir_all(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/main.js"), b"console.log(1);\n").unwrap();

    // Ustar prefix split (> 100 bytes, <= 255 bytes).
    let medium_dir = dir.path().join("a".repeat(60)).join("b".repeat(50));
    std::fs::create_dir_all(&medium_dir).unwrap();
    std::fs::write(medium_dir.join("medium.txt"), b"medium").unwrap();

    // GNU long name ('L') header (> 255 bytes).
    let deep_dir = dir
        .path()
        .join("d".repeat(80))
        .join("e".repeat(80))
        .join("f".repeat(80));
    std::fs::create_dir_all(&deep_dir).unwrap();
    std::fs::write(deep_dir.join("long_name_file.txt"), b"deep").unwrap();

    // Ignored directories and files.
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/config"), b"x").unwrap();
    std::fs::create_dir_all(dir.path().join(".ruum")).unwrap();
    std::fs::write(dir.path().join(".ruum/old.tar.gz"), b"x").unwrap();
    std::fs::create_dir_all(dir.path().join("node_modules/a")).unwrap();
    std::fs::write(dir.path().join("node_modules/a/index.js"), b"x").unwrap();
    std::fs::write(dir.path().join(".DS_Store"), b"x").unwrap();

    let gz = ruum_cli::app::pack_dir_tar_gz(dir.path()).unwrap().bytes;
    let limits = archive::Limits {
        max_total_bytes: 50 * 1024 * 1024,
        max_entry_bytes: 32 * 1024 * 1024,
        max_files: 100,
        max_ratio: 200,
    };
    let unpacked = archive::unpack(&gz, &limits).expect("ruum-core unpacks the CLI archive");
    let names = unpacked.names();
    assert_eq!(names.len(), 4, "unexpected entries: {names:?}");
    assert_eq!(
        &unpacked.get("app.yaml").unwrap().data[..],
        b"runtime: static\n"
    );
    assert_eq!(
        &unpacked.get("assets/main.js").unwrap().data[..],
        b"console.log(1);\n"
    );
    let med_path = format!("{}/{}/medium.txt", "a".repeat(60), "b".repeat(50));
    assert_eq!(&unpacked.get(&med_path).unwrap().data[..], b"medium");
    let long_path = format!(
        "{}/{}/{}/long_name_file.txt",
        "d".repeat(80),
        "e".repeat(80),
        "f".repeat(80)
    );
    assert_eq!(&unpacked.get(&long_path).unwrap().data[..], b"deep");
}

// ---------------------------------------------------------------------------- wiremock contract tests

const APP_ID: &str = "00000000-0000-7000-8000-000000000010";
const FOLDER_ID: &str = "00000000-0000-7000-8000-000000000011";
const DEP_ID: &str = "00000000-0000-7000-8000-000000000012";
const APPROVAL_ID: &str = "00000000-0000-7000-8000-000000000013";

async fn mock_env() -> (MockServer, tempfile::TempDir) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok", "token_type": "Bearer", "expires_in": 900
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/nodes/by-path/Projects/planner"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": APP_ID, "name": "planner", "kind": "typed", "type": "webapp",
            "parent_id": FOLDER_ID
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/nodes/by-path/Projects/site"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": FOLDER_ID, "name": "site", "kind": "folder", "type": null
        })))
        .mount(&server)
        .await;
    (server, tempfile::tempdir().unwrap())
}

async fn run_mock(
    server: &MockServer,
    dir: &tempfile::TempDir,
    args: &[&str],
) -> anyhow::Result<String> {
    let creds = dir.path().join("creds.json").display().to_string();
    let url = server.uri();
    let mut all = vec!["--credentials", &creds, "--url", &url, "--api-key", KEY];
    all.extend_from_slice(args);
    let mut out = Vec::new();
    ruum_cli::run_args(all, &mut out).await?;
    Ok(String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn deploy_stage_failure_reports_code_hint_and_details() {
    let (server, dir) = mock_env().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/apps/{APP_ID}/deployments")))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": DEP_ID, "app_id": APP_ID, "environment": "preview", "state": "running",
            "stages": [
                {"name": "unpack", "state": "done", "message": null, "error": null},
                {"name": "validate", "state": "running", "message": null, "error": null}
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}/deployments/{DEP_ID}")))
        .and(query_param("wait", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DEP_ID, "app_id": APP_ID, "environment": "preview", "state": "failed",
            "stages": [
                {"name": "unpack", "state": "done", "message": null, "error": null},
                {
                    "name": "validate", "state": "failed",
                    "message": "app.yaml: bindings.db.role must be view or edit",
                    "error": {
                        "code": "validation_failed",
                        "hint": "fix app.yaml at /bindings/db/role",
                        "details": {"pointer": "/bindings/db/role"}
                    }
                }
            ]
        })))
        .mount(&server)
        .await;

    let err = run_mock(
        &server,
        &dir,
        &[
            "app",
            "deploy",
            "/Projects/planner",
            "--from-folder",
            "/Projects/site",
        ],
    )
    .await
    .unwrap_err();
    let text = ruum_cli::report(&err);
    assert!(text.contains("validation_failed"), "{text}");
    assert!(
        text.contains("bindings.db.role must be view or edit"),
        "{text}"
    );
    assert!(
        text.contains("hint: fix app.yaml at /bindings/db/role"),
        "{text}"
    );
    assert!(text.contains("/bindings/db/role"), "{text}");
    assert_eq!(ruum_cli::exit_code(&err), 1);
}

#[tokio::test]
async fn deploy_no_wait_returns_without_polling() {
    let (server, dir) = mock_env().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/apps/{APP_ID}/deployments")))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "id": DEP_ID, "app_id": APP_ID, "environment": "preview", "state": "pending",
            "stages": []
        })))
        .mount(&server)
        .await;

    let out = run_mock(
        &server,
        &dir,
        &[
            "app",
            "deploy",
            "/Projects/planner",
            "--from-folder",
            "/Projects/site",
            "--no-wait",
        ],
    )
    .await
    .unwrap();
    assert!(out.contains(DEP_ID), "{out}");
    assert!(out.contains("pending"), "{out}");

    let polls: Vec<Request> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == format!("/v1/apps/{APP_ID}/deployments/{DEP_ID}"))
        .collect();
    assert!(polls.is_empty(), "must not poll with --no-wait");
}

#[tokio::test]
async fn publish_force_and_denied_approval_with_wait() {
    let (server, dir) = mock_env().await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/v1/apps/{APP_ID}/deployments/{DEP_ID}/publish"
        )))
        .and(body_partial_json(json!({"force": true})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DEP_ID, "app_id": APP_ID, "environment": "live", "state": "live",
            "version_id": "00000000-0000-7000-8000-000000000099",
            "url": "https://planner.ws-abc123.ruumapps.localhost"
        })))
        .mount(&server)
        .await;

    let out = run_mock(
        &server,
        &dir,
        &["app", "publish", "/Projects/planner", DEP_ID, "--force"],
    )
    .await
    .unwrap();
    assert!(out.contains("published /Projects/planner"), "{out}");
    assert!(
        out.contains("keeps the database schema"),
        "rollback schema note missing: {out}"
    );

    // Now test a denied approval with --wait.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok", "token_type": "Bearer", "expires_in": 900
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/nodes/by-path/Projects/planner"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": APP_ID, "name": "planner", "kind": "typed", "type": "webapp"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/v1/apps/{APP_ID}/deployments/{DEP_ID}/publish"
        )))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "approval": {
                "id": APPROVAL_ID,
                "app_id": APP_ID,
                "deployment_id": DEP_ID,
                "status": "pending",
                "review_url": "https://ruum.localhost/t/t1/apps/a1/approvals/ap1",
                "expires_at": "2026-12-09T00:00:00Z"
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}/approvals/{APPROVAL_ID}")))
        .and(query_param("wait", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": APPROVAL_ID,
            "app_id": APP_ID,
            "deployment_id": DEP_ID,
            "status": "denied",
            "comment": "check the copy first",
            "review_url": "https://ruum.localhost/t/t1/apps/a1/approvals/ap1",
            "expires_at": "2026-12-09T00:00:00Z"
        })))
        .mount(&server)
        .await;

    let err = run_mock(
        &server,
        &dir,
        &["app", "publish", "/Projects/planner", DEP_ID, "--wait"],
    )
    .await
    .unwrap_err();
    let text = ruum_cli::report(&err);
    assert!(text.contains("denied: check the copy first"), "{text}");
    assert_eq!(ruum_cli::exit_code(&err), 1);
}

#[tokio::test]
async fn logs_forwards_filters_and_escapes_untrusted_ansi() {
    let (server, dir) = mock_env().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}/logs")))
        .and(query_param("q", "timeout"))
        .and(query_param("level", "warn"))
        .and(query_param("origin", "frontend"))
        .and(query_param("deployment_id", DEP_ID))
        .and(query_param("since", "2026-12-08T10:00:00Z"))
        .and(query_param("until", "2026-12-08T12:00:00Z"))
        .and(query_param("limit", "25"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "at": "2026-12-08T11:00:00Z",
                "level": "warn",
                "origin": "frontend",
                "deployment_id": DEP_ID,
                "template": null,
                "message": "timeout\x1b[31mINJECT\nnext",
                "fields": {},
                "trace_id": null,
                "route": "/checkout"
            }],
            "next_cursor": "cur2",
            "content_trust": "untrusted"
        })))
        .mount(&server)
        .await;

    let out = run_mock(
        &server,
        &dir,
        &[
            "app",
            "logs",
            "/Projects/planner",
            "-q",
            "timeout",
            "--level",
            "warn",
            "--origin",
            "frontend",
            "--preview",
            DEP_ID,
            "--since",
            "2026-12-08T10:00:00Z",
            "--until",
            "2026-12-08T12:00:00Z",
            "--limit",
            "25",
        ],
    )
    .await
    .unwrap();
    assert!(
        !out.contains('\x1b'),
        "raw ESC must never reach stdout: {out:?}"
    );
    assert!(out.contains("WARN"), "{out}");
    assert!(out.contains("route=/checkout"), "{out}");
    assert!(out.contains("next cursor cur2"), "{out}");
}

/// A writer whose bytes stay readable after the command future is dropped (`--follow` never ends).
#[derive(Clone, Default)]
struct SharedOut(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs a `--follow` command for the first poll only (the next poll is 5 s later) and returns
/// what it printed.
async fn run_mock_follow(server: &MockServer, dir: &tempfile::TempDir, args: &[&str]) -> String {
    let creds = dir.path().join("creds.json").display().to_string();
    let url = server.uri();
    let mut all = vec!["--credentials", &creds, "--url", &url, "--api-key", KEY];
    all.extend_from_slice(args);
    let shared = SharedOut::default();
    let mut out = shared.clone();
    let res = tokio::time::timeout(Duration::from_secs(2), ruum_cli::run_args(all, &mut out)).await;
    if let Ok(r) = res {
        panic!("--follow must keep polling, it ended with {r:?}");
    }
    let bytes = shared.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

fn log_rec(at: &str, message: &str) -> Value {
    json!({
        "at": at, "level": "error", "origin": "backend", "deployment_id": DEP_ID,
        "template": null, "message": message, "fields": {}, "trace_id": null, "route": null
    })
}

#[tokio::test]
async fn logs_follow_reads_every_page_of_new_records_oldest_first() {
    let (server, dir) = mock_env().await;
    let logs = format!("/v1/apps/{APP_ID}/logs");
    Mock::given(method("GET"))
        .and(path(logs.clone()))
        .and(query_param("since", "2026-12-08T10:00:00Z"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [log_rec("2026-12-08T10:00:03Z", "third"), log_rec("2026-12-08T10:00:02Z", "second")],
            "next_cursor": "page2",
            "content_trust": "untrusted"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(logs.clone()))
        .and(query_param("since", "2026-12-08T10:00:00Z"))
        .and(query_param("cursor", "page2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [log_rec("2026-12-08T10:00:01Z", "first")],
            "next_cursor": null,
            "content_trust": "untrusted"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let out = run_mock_follow(
        &server,
        &dir,
        &[
            "--json",
            "app",
            "logs",
            "/Projects/planner",
            "--since",
            "2026-12-08T10:00:00Z",
            "--limit",
            "2",
            "--follow",
        ],
    )
    .await;
    let messages: Vec<String> = out
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["message"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(messages, ["first", "second", "third"], "{out}");
}

#[tokio::test]
async fn logs_follow_caps_the_pages_of_one_poll() {
    let (server, dir) = mock_env().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}/logs")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [log_rec("2026-12-08T10:00:01Z", "same")],
            "next_cursor": "again",
            "content_trust": "untrusted"
        })))
        .expect(10)
        .mount(&server)
        .await;
    let out = run_mock_follow(
        &server,
        &dir,
        &[
            "app",
            "logs",
            "/Projects/planner",
            "--since",
            "1h",
            "--follow",
        ],
    )
    .await;
    assert_eq!(
        out.lines().count(),
        1,
        "identical records print once: {out}"
    );
}

#[tokio::test]
async fn exit_codes_and_error_reference_match_contract() {
    let (server, dir) = mock_env().await;

    // 403 permission_denied -> exit 4
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}/logs")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {
                "code": "permission_denied",
                "message": "edit access is required",
                "hint": "ask the owner for edit on this app"
            }
        })))
        .mount(&server)
        .await;
    let err = run_mock(&server, &dir, &["app", "logs", "/Projects/planner"])
        .await
        .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 4);

    // 404 not_found -> exit 5
    Mock::given(method("GET"))
        .and(path("/v1/nodes/by-path/Projects/missing"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": {"code": "not_found", "message": "node not found"}
        })))
        .mount(&server)
        .await;
    let err = run_mock(&server, &dir, &["app", "status", "/Projects/missing"])
        .await
        .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 5);

    // 500 internal with ERR-1 reference -> exit 1 and prints reference
    Mock::given(method("GET"))
        .and(path(format!("/v1/apps/{APP_ID}")))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": {
                "code": "internal",
                "message": "something went wrong",
                "reference": "7K3QX9M2AB"
            }
        })))
        .mount(&server)
        .await;
    let err = run_mock(&server, &dir, &["app", "status", "/Projects/planner"])
        .await
        .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 1);
    assert!(
        ruum_cli::report(&err).contains("reference: 7K3QX9M2AB"),
        "{}",
        ruum_cli::report(&err)
    );

    // Not signed in -> exit 3
    let empty_creds = dir.path().join("none.json").display().to_string();
    let mut out = Vec::new();
    let err = ruum_cli::run_args(
        [
            "--credentials",
            &empty_creds,
            "app",
            "status",
            "/Projects/planner",
        ],
        &mut out,
    )
    .await
    .unwrap_err();
    assert_eq!(ruum_cli::exit_code(&err), 3);
}

const SUB_ID: &str = "00000000-0000-7000-8000-000000000020";
const DELIVERY_ID: &str = "00000000-0000-7000-8000-000000000021";

#[tokio::test]
async fn events_are_listed_without_control_characters_and_sent_again() {
    let (server, dir) = mock_env().await;
    let base = format!("/v1/apps/{APP_ID}/event-subscriptions");
    Mock::given(method("GET"))
        .and(path(base.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": SUB_ID, "binding": "shop", "topic": "orders.*", "state": "active",
                "waiting": 2, "dead": 3, "dead_reasons": { "expired": 1, "app_error": 2 },
                "oldest_waiting_at": null, "paused_until": null
            }],
            "next_cursor": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{base}/{SUB_ID}/deliveries")))
        .and(query_param("state", "dead"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": DELIVERY_ID, "event_id": DEP_ID, "topic": "orders.created\u{1b}[31m",
                "state": "dead", "reason": "app_error", "attempts": 10, "last_status": 500,
                "replay": false, "event_at": "2026-12-22T00:00:00Z", "next_try_at": null
            }],
            "next_cursor": "abc"
        })))
        .mount(&server)
        .await;
    for (action, body) in [
        ("redeliver", json!({ "delivery_ids": [DELIVERY_ID] })),
        ("discard", json!({ "all": true })),
        (
            "replay",
            json!({ "from": "2026-12-22T00:00:00Z", "dry_run": true }),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("{base}/{SUB_ID}/{action}")))
            .and(body_partial_json(body))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "count": 1, "more": true })),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let run = async |args: &[&str]| {
        let mut all = vec!["app", "events"];
        all.extend_from_slice(args);
        run_mock(&server, &dir, &all).await
    };
    let app = "/Projects/planner";
    let out = run(&["subscriptions", app]).await.unwrap();
    assert!(
        out.contains("waiting 2  dead 3 (app_error 2, expired 1)"),
        "{out}"
    );
    let out = run(&["deliveries", app, SUB_ID, "--state", "dead"]).await;
    let out = out.unwrap();
    assert!(out.contains("reason app_error  status 500"), "{out}");
    assert!(
        out.contains("next cursor abc") && !out.contains('\u{1b}'),
        "{out}"
    );
    let out = run(&["redeliver", app, SUB_ID, "--delivery", DELIVERY_ID]).await;
    assert!(
        out.unwrap()
            .starts_with("will send 1 event(s)\nthere are more")
    );
    let out = run(&["discard", app, SUB_ID, "--all"]).await.unwrap();
    assert!(out.starts_with("deleted 1 event(s)"), "{out}");
    let from = "2026-12-22T00:00:00Z";
    let out = run(&["replay", app, SUB_ID, "--from", from, "--dry-run"]).await;
    assert!(out.unwrap().starts_with("would send 1 event(s)"));
    // Exactly one of the two ways to name the letters.
    assert!(run(&["discard", app, SUB_ID]).await.is_err());
    let both = ["discard", app, SUB_ID, "--all", "--delivery", DELIVERY_ID];
    assert!(run(&both).await.is_err());
    // An ID that is no ID never becomes another path.
    for id in ["", ".", ".."] {
        let refused = run(&["discard", app, id, "--all"]).await.unwrap_err();
        assert!(refused.to_string().contains("subscription ID"), "{refused}");
    }
}

/// The three actions make the app act again, so a person is asked; a script needs `--yes`. An agent is
/// refused by the server.
#[tokio::test]
async fn sending_events_again_needs_a_yes_and_a_person() {
    let srv = server().await;
    ok(srv.person(&["app", "create", "/listener"]).await);
    let none = ok(srv
        .person(&["app", "events", "subscriptions", "/listener"])
        .await);
    assert!(none.contains("no event subscriptions"), "{none}");
    let replay = ["replay", "/listener", SUB_ID, "--from", "1h"];
    let letters = |action| [action, "/listener", SUB_ID, "--all"];
    for args in [&replay[..], &letters("redeliver"), &letters("discard")] {
        let mut all = vec!["app", "events"];
        all.extend_from_slice(args);
        let asked = srv.person(&all).await.unwrap_err().to_string();
        assert!(asked.contains("needs confirmation"), "{asked}");
        all.push("--yes");
        let unknown = srv.person(&all).await.unwrap_err().to_string();
        assert!(unknown.contains("not_found"), "{unknown}");
        let agent = srv.agent(&all).await.unwrap_err().to_string();
        assert!(agent.contains("user_required"), "{agent}");
    }
}
