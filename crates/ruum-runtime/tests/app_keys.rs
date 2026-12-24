//! Card APP-KEYS (backlog P-97, S-74): an app in a real sandbox checks its visitor. The app is
//! the gallery template "Internal tool" with its vendored SDK, run by the Docker driver with no
//! route out; the tokens are the app gateway's own ([`UserTokenSigner`]). The driver puts the
//! gateway's public key set into the sandbox (`RUUM_APP_JWKS_FILE`):
//!
//! - a visitor with a real token is signed in (`/me` shows the name); a request without a token,
//!   with a token of another app, of a key that is not in the set, or with an actor that the SDK
//!   does not know gets `401`;
//! - a rotation reaches the running app without a restart: the new key works next to the old
//!   one, then the old key stops when it leaves the set;
//! - an instance that scaled to zero over a rotation wakes with the set of now;
//! - the app cannot write the file.
//!
//! Card APP-ENV: no test here sets what the platform promises to set (`RUUM_ISSUER`,
//! `RUUM_AUDIENCE`, `RUUM_ENV`, the key file). An app with the real SDK (`testdata/sdk-app`)
//! accepts a visitor, its own scheduled job and the call of another app, live and as a preview,
//! and refuses the other environment's token: with the Docker driver, and with the launch data of
//! the Kubernetes driver in a container that runs the real supervisor as the pod would.
//!
//! `RUUM_RUNTIME_DRIVER=runsc` runs it under gVisor. Needs a Docker engine.

mod common;
#[path = "kube_fake/mod.rs"]
mod kube_fake;

use common::{Harness, LABEL, docker, engine_or_skip, new_usage, runtime_kind, supervisor_bin};
use ruum_core::apps::workload_tokens::Ed25519Key;
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::program::{self, Step};
use ruum_core::runtime::{
    AppKeys, EnvVar, Environment, Health, HealthCheck, InstanceId, InstanceState, Limits,
    RuntimeDriver, SecretValue, ServiceSpec, WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use ruum_gateway::token::{TokenSubject, UserTokenSigner, live_aud, preview_aud};
use ruum_runtime::{DockerDriver, NoEgress};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ISSUER: &str = "https://ruum.test";

/// One test at a time: the start and the end of a [`Harness`] remove the containers of every test
/// of the run. Taken before the harness, so it is given back after it.
static ONE_HARNESS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn identity() -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
        environment: Environment::Live,
    }
}

/// A user token of `signer` for the live app `app`, as the gateway makes it for each request.
fn token(signer: &UserTokenSigner, app: NodeId, actor: &str) -> String {
    let subject = TokenSubject {
        sub: "pairwise:visitor1".into(),
        actor: "user",
        name: Some("Mari Tamm".into()),
        on_behalf_of: None,
        chain: None,
        roles: vec!["member".into()],
        api: None,
        scopes: None,
    };
    let mut claims = signer.claims(live_aud(app), "live", "acme", &subject);
    claims.actor = actor.to_owned();
    signer.sign(&claims).expect("a user token")
}

/// The image of an app of the gallery template `template`: its files as they are, and `npm ci` of
/// its vendored SDK done by hand (no registry in a test). `server` replaces its `server.js`, and
/// `pg` is a stand-in without a database that finds no rows.
fn gallery_image(template: &str, server: Option<&str>) -> String {
    let app = format!(
        "{}/../../gallery/{template}/app",
        env!("CARGO_MANIFEST_DIR")
    );
    let file = std::env::temp_dir().join(format!("ruum-appkeys-{}", uuid::Uuid::now_v7()));
    let server_js = server.map_or(String::new(), |text| {
        format!("COPY <<'RUUM_SERVER_JS' server.js\n{text}\nRUUM_SERVER_JS\n")
    });
    std::fs::write(
        &file,
        format!(
            "FROM ruum-r2a-fixture:test\nWORKDIR /srv/app\nCOPY . .\n{server_js}\
             RUN mkdir -p node_modules/@ruum node_modules/pg && \
             cp -R vendor/ruum-app node_modules/@ruum/app && \
             echo 'exports.Pool = class {{ on() {{}} async query() {{ return {{ rows: [] }}; }} }};' \
             > node_modules/pg/index.js\n\
             ENTRYPOINT [\"node\", \"server.js\"]\n"
        ),
    )
    .unwrap();
    let name = if server.is_some() {
        "sdk-app"
    } else {
        template
    };
    let tag = format!("ruum-appkeys-{name}:test");
    let f = file.display().to_string();
    docker(&["build", "-q", "--label", LABEL, "-f", &f, "-t", &tag, &app])
        .expect("the app's image");
    let _ = std::fs::remove_file(&file);
    tag
}

fn spec(
    image: ruum_core::runtime::ImageRef,
    id: WorkloadIdentity,
    command: Vec<String>,
) -> WorkloadSpec {
    WorkloadSpec {
        identity: id,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: Some(HealthCheck {
                path: "/healthz".into(),
                interval: Duration::from_secs(1),
                failure_threshold: 30,
            }),
            idle_timeout: None,
        }),
        image,
        command,
        env: vec![
            EnvVar::plain("PORT", "8080"),
            // What the gallery apps bind; the values of the platform come from the driver only.
            EnvVar::plain("RUUM_BINDING_FILES", uuid::Uuid::now_v7().to_string()),
            EnvVar::plain("RUUM_BINDING_DB", "postgres://db.invalid/app"),
        ],
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(format!("wt-{}", uuid::Uuid::now_v7().simple())),
        limits: Limits {
            cpu_millis: 1000,
            memory_bytes: 256 * 1024 * 1024,
            disk_bytes: 16 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

async fn wait_for(
    d: &DockerDriver,
    tenant: TenantId,
    id: InstanceId,
    what: &str,
    ok: impl Fn(&ruum_core::runtime::InstanceStatus) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let s = d.status(tenant, id).await.expect("status");
        if ok(&s) {
            return;
        }
        if Instant::now() > deadline {
            let logs = d.logs(tenant, id, None, 1000).await.expect("logs");
            panic!("not {what}: {s:?}, logs {logs:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `GET /me` of the app from inside its container (no route leads there), with a `Ruum-User`:
/// the status and the body.
fn me(container: &str, token: Option<&str>) -> (u16, String) {
    get(container, "/me", token)
}

/// `GET path` of the app, as [`me`].
fn get(container: &str, path: &str, token: Option<&str>) -> (u16, String) {
    const JS: &str = "const h=process.argv[2]?{'ruum-user':process.argv[2]}:{};\
        require('http').get({host:'127.0.0.1',port:8080,path:process.argv[1],headers:h},r=>{let b='';\
        r.on('data',d=>b+=d);r.on('end',()=>console.log(r.statusCode+' '+b.replace(/\\s+/g,' ')))})";
    let mut args = vec!["exec", container, "node", "-e", JS, path];
    args.extend(token);
    let out = docker(&args).expect("a request inside the sandbox");
    let (status, body) = out.split_once(' ').unwrap_or((&out, ""));
    (status.parse().expect("a status"), body.to_owned())
}

/// Asks until the answer to `token` has the status `want`.
async fn becomes(container: &str, token: impl Fn() -> String, want: u16, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (status, body) = me(container, Some(&token()));
        if status == want {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {status} {body}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_in_a_sandbox_checks_its_visitor_over_a_key_rotation() {
    if !engine_or_skip("app keys") {
        return;
    }
    let _one = ONE_HARNESS.lock().await;
    let harness = Harness::start();
    let d = DockerDriver::connect(harness.config(), new_usage(), Arc::new(NoEgress))
        .await
        .expect("the Docker driver");
    let (old, new) = (
        UserTokenSigner::generate(ISSUER),
        UserTokenSigner::generate(ISSUER),
    );
    let keys = Arc::new(AppKeys::new(ISSUER, &[old.jwks()]).unwrap());
    assert!(d.set_app_keys(keys.clone()));

    let id = identity();
    let image = harness
        .push_image(&id, &gallery_image("internal-tool", None))
        .expect("push");
    let app = d.start(spec(image, id, Vec::new())).await.expect("start");
    wait_for(&d, id.tenant, app.id, "healthy", |s| {
        s.health == Health::Healthy
    })
    .await;
    let c = d.container_of(app.id).expect("container");
    let started = docker(&["inspect", "-f", "{{.State.StartedAt}}", &c]).unwrap();

    // Signed in: the page names the visitor.
    let (status, body) = me(&c, Some(&token(&old, id.app, "user")));
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("Signed in as Mari Tamm") && body.contains("member"),
        "{body}"
    );
    for (what, t, reason) in [
        ("no token", None, "missing"),
        (
            "a token of another app",
            Some(token(&old, NodeId::new(), "user")),
            "wrong_audience",
        ),
        (
            "a key that is not in the set",
            Some(token(&new, id.app, "user")),
            "unknown_kid",
        ),
        (
            "an actor the SDK does not know",
            Some(token(&old, id.app, "robot")),
            "unknown_actor",
        ),
    ] {
        let (status, body) = me(&c, t.as_deref());
        assert_eq!(status, 401, "{what}: {body}");
        assert!(body.contains(reason), "{what}: {body}");
        assert!(!body.contains("Signed in"), "{what}: {body}");
    }
    // The file is read-only for the app.
    let write = docker(&[
        "exec",
        &c,
        "sh",
        "-c",
        "echo x > \"$RUUM_APP_JWKS_FILE\" && echo written || echo refused",
    ])
    .unwrap();
    assert!(write.ends_with("refused"), "{write}");

    // A rotation: the new key next to the old one, then alone (a shorter file).
    keys.set(&[new.jwks(), old.jwks()]).unwrap();
    let by = |s| move || token(s, id.app, "user");
    becomes(&c, by(&new), 200, "the new key").await;
    assert_eq!(me(&c, Some(&token(&old, id.app, "user"))).0, 200);
    keys.set(&[new.jwks()]).unwrap();
    becomes(&c, by(&old), 401, "the key that left the set").await;
    assert_eq!(me(&c, Some(&token(&new, id.app, "user"))).0, 200);
    assert_eq!(
        docker(&["inspect", "-f", "{{.State.StartedAt}}", &c]).unwrap(),
        started,
        "the app did not start again"
    );
    d.stop(id.tenant, app.id).await.expect("stop");

    // Asleep over a rotation: the wake has the set of now.
    let id = identity();
    let image = harness.push(&id).expect("push");
    let mut sleeper = spec(image, id, program::command(&[Step::Serve]));
    if let WorkloadKind::Service(s) = &mut sleeper.kind {
        s.health = None;
        s.idle_timeout = Some(Duration::from_secs(1));
    }
    let s = d.start(sleeper).await.expect("start");
    wait_for(&d, id.tenant, s.id, "asleep", |s| {
        s.state == InstanceState::ScaledToZero
    })
    .await;
    keys.set(&[old.jwks(), new.jwks()]).unwrap();
    d.wake(id.tenant, s.id).await.expect("wake");
    let c = d.container_of(s.id).expect("container");
    let inside = docker(&["exec", &c, "cat", ruum_core::runtime::APP_JWKS_FILE]).unwrap();
    assert_eq!(inside.trim_end(), &*keys.text());
    d.stop(id.tenant, s.id).await.expect("stop");
}

/// The tokens of the platform for one app: the gateway signs a visitor's, the core signs a
/// scheduled job's and an app-to-app call's with its own key (the same claims as
/// `ruum_core::apps::jobs` and `runtime_api`).
struct Tokens {
    gateway: UserTokenSigner,
    core: Ed25519Key,
    app: NodeId,
    deployment: uuid::Uuid,
}

impl Tokens {
    fn new(app: NodeId, deployment: uuid::Uuid) -> Self {
        Self {
            gateway: UserTokenSigner::generate(ISSUER),
            core: Ed25519Key::generate(),
            app,
            deployment,
        }
    }

    /// As the server makes them: the gateway's published set and the core's own key.
    fn keys(&self) -> Arc<AppKeys> {
        Arc::new(AppKeys::new(ISSUER, &[self.gateway.jwks(), self.core.jwks()]).unwrap())
    }

    fn visitor(&self, environment: Environment) -> String {
        let (aud, env) = match environment {
            Environment::Live => (live_aud(self.app), "live"),
            Environment::Preview => (preview_aud(self.app, self.deployment), "preview"),
        };
        let subject = TokenSubject {
            sub: "pairwise:visitor1".into(),
            actor: "user",
            name: Some("Mari Tamm".into()),
            on_behalf_of: None,
            chain: None,
            roles: vec!["member".into()],
            api: None,
            scopes: None,
        };
        let claims = self.gateway.claims(aud, env, "acme", &subject);
        self.gateway.sign(&claims).expect("a user token")
    }

    /// The core's token to the live app: of the app itself (a job), or of another app through an
    /// API binding.
    fn of_app(&self, caller: NodeId, api: Option<&str>) -> String {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut claims = serde_json::json!({
            "iss": ISSUER, "aud": live_aud(self.app), "typ": "app_user", "env": "live",
            "sub": format!("app:{}", caller.0), "tenant": "acme", "roles": [], "node_roles": {},
            "actor": "app", "iat": now, "exp": now + 60, "jti": uuid::Uuid::now_v7().to_string(),
        });
        if let Some(api) = api {
            claims["api"] = api.into();
            claims["scopes"] = serde_json::json!(["read"]);
        }
        self.core.sign(&claims).expect("an app's token")
    }

    /// The app of `testdata/sdk-app` in `container` accepts the tokens of its environment only.
    fn check(&self, container: &str, environment: Environment) {
        let other = match environment {
            Environment::Live => Environment::Preview,
            Environment::Preview => Environment::Live,
        };
        let ask = |token: &str| get(container, "/", Some(token));
        let (status, body) = ask(&self.visitor(environment));
        assert_eq!(status, 200, "a visitor, {environment:?}: {body}");
        assert!(body.contains("pairwise:visitor1"), "{body}");
        let (status, body) = ask(&self.visitor(other));
        assert_eq!(status, 401, "a {other:?} token, {environment:?}: {body}");
        assert!(body.contains("wrong_audience"), "{body}");
        let (job, caller) = (self.of_app(self.app, None), NodeId::new());
        let call = self.of_app(caller, Some("orders"));
        if environment == Environment::Preview {
            // No job runs in a preview, and no app calls one.
            assert_eq!((ask(&job).0, ask(&call).0), (401, 401));
            return;
        }
        let (status, body) = ask(&job);
        assert_eq!(status, 200, "a scheduled job: {body}");
        assert!(body.contains("\"own_job\":true"), "{body}");
        let (status, body) = ask(&call);
        assert_eq!(status, 200, "another app's call: {body}");
        assert!(
            body.contains(&caller.0.to_string()) && body.contains("\"own_job\":false"),
            "{body}"
        );
    }
}

const SDK_APP: &str = include_str!("../testdata/sdk-app/server.js");

/// The Docker driver: the app that sets nothing itself, live and as a preview, and the gallery
/// template with a database.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_with_the_sdk_needs_no_setting_of_its_own() {
    if !engine_or_skip("app env") {
        return;
    }
    let _one = ONE_HARNESS.lock().await;
    let harness = Harness::start();
    let d = DockerDriver::connect(harness.config(), new_usage(), Arc::new(NoEgress))
        .await
        .expect("the Docker driver");
    let live = identity();
    let preview = WorkloadIdentity {
        environment: Environment::Preview,
        ..live
    };
    let tokens = Tokens::new(live.app, live.deployment);
    assert!(d.set_app_keys(tokens.keys()));
    let sdk = gallery_image("internal-tool", Some(SDK_APP));
    let start = async |id: WorkloadIdentity, tag: &str| {
        let image = harness.push_image(&id, tag).expect("push");
        let app = d.start(spec(image, id, Vec::new())).await.expect("start");
        wait_for(&d, id.tenant, app.id, "healthy", |s| {
            s.health == Health::Healthy
        })
        .await;
        (app.id, d.container_of(app.id).expect("container"))
    };
    for id in [live, preview] {
        let (instance, c) = start(id, &sdk).await;
        tokens.check(&c, id.environment);
        d.stop(id.tenant, instance).await.expect("stop");
    }
    let (instance, c) = start(live, &gallery_image("web-app-postgres", None)).await;
    let (status, body) = get(&c, "/", Some(&tokens.visitor(Environment::Live)));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Signed in as Mari Tamm"), "{body}");
    assert_eq!(get(&c, "/", None).0, 401);
    d.stop(live.tenant, instance).await.expect("stop");
}

/// The Kubernetes driver: a fake API server and kubelet take the pod, and a container of the test
/// runs the pod's own command, environment and user with the real supervisor, which gets its
/// launch data from the driver over HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_with_the_sdk_needs_no_setting_in_a_pod() {
    use ruum_runtime::kube::RecordKey;
    use ruum_runtime::{KubeConfig, KubeDriver, RuntimeKind};
    use std::sync::atomic::Ordering;
    const NS: &str = "ruum-apps";
    if !engine_or_skip("app env in a pod") {
        return;
    }
    let Some(supervisor) = supervisor_bin() else {
        eprintln!("not run: no musl supervisor");
        return;
    };
    // It cleans up what the test makes, and builds the fixture image.
    let _one = ONE_HARNESS.lock().await;
    let _harness = Harness::start();
    let sdk = gallery_image("internal-tool", Some(SDK_APP));
    let runtime = match runtime_kind() {
        RuntimeKind::Runsc => "runsc",
        RuntimeKind::Runc => "runc",
    };

    // The network of the "pod", and the server's supervisor listener at its gateway address.
    let run = uuid::Uuid::now_v7().simple().to_string();
    let net = format!("ruum-appenv-{run}");
    docker(&["network", "create", "--label", LABEL, &net]).expect("network");
    let gateway = docker(&[
        "network",
        "inspect",
        "-f",
        "{{(index .IPAM.Config 0).Gateway}}",
        &net,
    ])
    .unwrap();
    let listener = tokio::net::TcpListener::bind(format!("{gateway}:0"))
        .await
        .expect("the listener");

    let (fake, url) = kube_fake::Fake::start(NS).await;
    let dir = std::env::temp_dir().join(format!("ruum-appenv-{run}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("api-token"), kube_fake::TOKEN).unwrap();
    let mut cfg = KubeConfig::new(url.clone(), NS, "gvisor");
    cfg.runtime_class_overhead = kube_fake::staging_runtime_class_overhead();
    cfg.token_file = Some(dir.join("api-token"));
    cfg.registry = Some("registry.test:5000".into());
    cfg.registry_url = Some(url);
    cfg.sweep_every = Duration::from_secs(3600);
    cfg.record_key = Some(RecordKey::new(rand::random()));
    cfg.supervisor_image = format!("registry.test:5000/sup@sha256:{}", "5".repeat(64));
    cfg.network_encrypted = true;
    cfg.supervisor_address = gateway.clone();
    cfg.supervisor_port = listener.local_addr().unwrap().port();
    let d = Arc::new(KubeDriver::new(cfg, Arc::new(NoEgress), new_usage()).unwrap());

    let live = identity();
    let tokens = Tokens::new(live.app, live.deployment);
    assert!(d.set_app_keys(tokens.keys()));
    // The address the fake kubelet gave the pod: the driver holds the launch to it.
    let peer = Arc::new(std::sync::Mutex::new(std::net::IpAddr::from([0, 0, 0, 0])));
    let router = {
        use axum::http::{HeaderMap, StatusCode, Uri};
        let (d, peer) = (d.clone(), peer.clone());
        axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| async move {
            let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            let bearer = text("authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
                .unwrap_or_default();
            let ip = *peer.lock().unwrap();
            let answer = if uri.path() == "/v1/launch" {
                d.supervisor_launch(bearer, ip).await
            } else {
                let key = text(ruum_supervisor::protocol::TOKEN_KEY_HEADER);
                d.supervisor_token(bearer, ip, key).await
            };
            answer.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        })
    };
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    for environment in [Environment::Live, Environment::Preview] {
        let id = WorkloadIdentity {
            environment,
            ..live
        };
        let config = serde_json::json!({
            "architecture": "amd64", "os": "linux",
            "config": { "Entrypoint": ["node", "server.js"], "Cmd": [] },
            "rootfs": { "type": "layers", "diff_ids": [] },
        })
        .to_string();
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": ruum_core::runtime::OciDigest::of(config.as_bytes()).as_str(),
                "size": config.len() },
            "layers": [],
        })
        .to_string();
        let digest = fake.push_image(
            &ruum_runtime::repository(&id),
            manifest.as_bytes(),
            config.as_bytes(),
        );
        let image = ruum_core::runtime::ImageRef::Oci(
            ruum_core::runtime::OciDigest::parse(&digest).unwrap(),
        );
        // The fake kubelet leaves the launch to the real supervisor below.
        fake.skip_launch_once.store(true, Ordering::SeqCst);
        let s = d.start(spec(image, id, Vec::new())).await.expect("start");
        let pod_name = ruum_runtime::kube::pod_name(s.id, 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        let pod = loop {
            match fake.pod(NS, &pod_name) {
                Some(p) if p["status"]["podIP"].is_string() => break p,
                _ => assert!(Instant::now() < deadline, "the pod did not run"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        *peer.lock().unwrap() = pod["status"]["podIP"].as_str().unwrap().parse().unwrap();
        let identity_dir = dir.join(environment.as_str());
        std::fs::create_dir_all(&identity_dir).unwrap();
        let bearer = fake.issue(kube_fake::Issued {
            audience: "ruum-supervisor".into(),
            namespace: NS.into(),
            service_account: "ruum-sandbox".into(),
            pod: pod_name,
            pod_uid: pod["metadata"]["uid"].as_str().unwrap().into(),
            exp: time::OffsetDateTime::now_utc().unix_timestamp() + 600,
        });
        std::fs::write(identity_dir.join("token"), bearer).unwrap();

        let app = &pod["spec"]["containers"][0];
        // The supervisor waits until its pod's node answers nothing (card SBX-3). No policy agent runs
        // here, so the "node" of this pod is an address of the network that nobody has: a container
        // that keeps the network namespace, as a pod's first one does, points the default route there.
        // Each pod has its own: gVisor takes the address out of the namespace it joins.
        let (subnet, _) = gateway.rsplit_once('.').expect("an IPv4 gateway");
        let node = format!("{subnet}.250");
        let netns = format!("ruum-appenv-net-{}-{run}", environment.as_str());
        let script = format!(
            "arp -s {node} 02:00:00:00:00:fa && ip route replace default via {node} \
         && echo routed && exec sleep 900"
        );
        docker(&[
            "run",
            "-d",
            "--name",
            &netns,
            "--label",
            LABEL,
            "--network",
            &net,
            "--cap-add",
            "NET_ADMIN",
            "--user",
            "0",
            "--entrypoint",
            "sh",
            &sdk,
            "-c",
            &script,
        ])
        .expect("the pod's network");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !docker(&["logs", &netns])
            .unwrap_or_default()
            .contains("routed")
        {
            assert!(Instant::now() < deadline, "the pod's network has no route");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let name = format!("ruum-appenv-{}-{run}", environment.as_str());
        let pod_net = format!("container:{netns}");
        let mut args: Vec<String> = ["run", "-d", "--name", &name, "--label", LABEL]
            .into_iter()
            .chain(["--runtime", runtime, "--network", &pod_net, "--read-only"])
            .chain(["--cap-drop", "ALL", "--security-opt", "no-new-privileges"])
            .chain(["--user", "10001:10001", "--tmpfs", "/tmp"])
            .chain(["--tmpfs", "/var/run/ruum:rw,uid=10001,gid=10001,mode=0700"])
            .map(str::to_owned)
            .collect();
        for (from, to) in [
            (
                supervisor.display().to_string(),
                ruum_supervisor::protocol::SUPERVISOR_PATH,
            ),
            (
                identity_dir.join("token").display().to_string(),
                ruum_supervisor::protocol::IDENTITY_FILE,
            ),
        ] {
            args.extend(["-v".to_owned(), format!("{from}:{to}:ro")]);
        }
        for var in app["env"].as_array().unwrap() {
            let (name, value) = (var["name"].as_str(), var["value"].as_str());
            args.push("-e".to_owned());
            args.push(format!("{}={}", name.unwrap(), value.unwrap()));
        }
        let command: Vec<&str> = app["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        args.extend(["--entrypoint", command[0], &sdk].map(str::to_owned));
        args.extend(command[1..].iter().map(|a| (*a).to_owned()));
        docker(&args.iter().map(String::as_str).collect::<Vec<_>>()).expect("the sandbox");

        let logs = || docker(&["logs", &name]).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(90);
        while docker(&[
            "exec",
            &name,
            "wget",
            "-qO-",
            "http://127.0.0.1:8080/healthz",
        ])
        .is_err()
        {
            assert!(
                Instant::now() < deadline,
                "{} is not healthy: {}",
                environment.as_str(),
                logs()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert!(
            logs().contains("the network policies hold after"),
            "{}",
            logs()
        );
        tokens.check(&name, environment);
        assert_eq!(get(&name, "/log", None).0, 200);
        assert!(
            logs().contains("this app is live, not preview"),
            "{}",
            logs()
        );
        docker(&["rm", "-f", "-v", &name, &netns]).expect("remove");
        d.stop(id.tenant, s.id).await.expect("stop");
    }
    let _ = docker(&["network", "rm", &net]);
    let _ = std::fs::remove_dir_all(&dir);
}
