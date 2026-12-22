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
//! `RUUM_RUNTIME_DRIVER=runsc` runs it under gVisor. Needs a Docker engine.

mod common;

use common::{Harness, LABEL, docker, engine_or_skip, new_usage};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::program::{self, Step};
use ruum_core::runtime::{
    AppKeys, EnvVar, Environment, Health, HealthCheck, InstanceId, InstanceState, Limits,
    RuntimeDriver, SecretValue, ServiceSpec, WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use ruum_gateway::token::{TokenSubject, UserTokenSigner, live_aud};
use ruum_runtime::{DockerDriver, NoEgress};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ISSUER: &str = "https://ruum.test";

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

/// The image of the gallery app: its files as they are, and `npm ci` of its one vendored
/// dependency done by hand (no registry in a test).
fn gallery_image() -> String {
    let app = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../gallery/internal-tool/app"
    );
    let file = std::env::temp_dir().join(format!("ruum-appkeys-{}", uuid::Uuid::now_v7()));
    std::fs::write(
        &file,
        "FROM ruum-r2a-fixture:test\nWORKDIR /srv/app\nCOPY . .\n\
         RUN mkdir -p node_modules/@ruum && cp -R vendor/ruum-app node_modules/@ruum/app\n\
         ENTRYPOINT [\"node\", \"server.js\"]\n",
    )
    .unwrap();
    let tag = "ruum-appkeys-internal-tool:test".to_owned();
    let f = file.display().to_string();
    docker(&["build", "-q", "--label", LABEL, "-f", &f, "-t", &tag, app]).expect("the app's image");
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
            EnvVar::plain("RUUM_ISSUER", ISSUER),
            EnvVar::plain("RUUM_AUDIENCE", live_aud(id.app)),
            EnvVar::plain("RUUM_ENV", "live"),
            EnvVar::plain("RUUM_BINDING_FILES", uuid::Uuid::now_v7().to_string()),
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
    const JS: &str = "const h=process.argv[1]?{'ruum-user':process.argv[1]}:{};\
        require('http').get({host:'127.0.0.1',port:8080,path:'/me',headers:h},r=>{let b='';\
        r.on('data',d=>b+=d);r.on('end',()=>console.log(r.statusCode+' '+b.replace(/\\s+/g,' ')))})";
    let mut args = vec!["exec", container, "node", "-e", JS];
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
    let harness = Harness::start();
    let d = DockerDriver::connect(harness.config(), new_usage(), Arc::new(NoEgress))
        .await
        .expect("the Docker driver");
    let (old, new) = (
        UserTokenSigner::generate(ISSUER),
        UserTokenSigner::generate(ISSUER),
    );
    let keys = Arc::new(AppKeys::new(&[old.jwks()]).unwrap());
    assert!(d.set_app_keys(keys.clone()));

    let id = identity();
    let image = harness.push_image(&id, &gallery_image()).expect("push");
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
