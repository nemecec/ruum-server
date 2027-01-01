//! The security rules of card R-3 beyond the T-6 cases. Every refusal is shown next to the
//! same app getting `200` with the right credential in the same test (decision 0006 G), and a
//! refusal counts only on the runtime API's own answer (status and error code).

use super::support::*;
use ruum_core::NodeId;
use ruum_core::actor::Context;
use ruum_core::apps::store::DeploymentState;
use ruum_core::authz::Role;
use ruum_core::nodes::NodeKind;
use ruum_core::runtime::{InstanceId, MemoryPeerBook, PeerBook, PeerLookup, WorkloadIdentity};
use ruum_runtime_api::Config;
use ruum_runtime_api::caller::{MemoryCallerNetwork, NetworkIdentity};
use ruum_runtime_api::limits::Caps;
use ruum_testkit::gateway::token::{TestSigner, decode_unverified};
use ruum_testkit::gateway::{Binding, BindingKind, Env, Req, Resp, RuntimeApiWorld};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn file(name: &str, obo: bool) -> Binding {
    Binding {
        name: name.into(),
        kind: BindingKind::File(format!("R3-{name}").into_bytes()),
        on_behalf_of_user: obo,
        delegate: false,
    }
}

fn folder(name: &str, files: &[&str], obo: bool) -> Binding {
    Binding {
        name: name.into(),
        kind: BindingKind::Folder(files.iter().map(|f| f.to_string()).collect()),
        on_behalf_of_user: obo,
        delegate: false,
    }
}

fn node(app: &ruum_testkit::gateway::RtApp, binding: &str) -> String {
    app.bound_nodes
        .iter()
        .find(|(b, _)| b == binding)
        .map(|(_, n)| n.clone())
        .expect("a bound node")
}

fn code(r: &Resp) -> String {
    r.json()
        .and_then(|v| v["error"]["code"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The runtime API's own refusal: the status and its error code.
pub(super) fn refused_with(r: &Resp, status: u16, error: &str, what: &str) {
    assert_eq!(r.status, status, "{what}: {}", r.text());
    assert_eq!(code(r), error, "{what}");
}

async fn content(w: &World, n: &str, t: &str) -> Resp {
    w.get(&format!("/v1/nodes/{n}/content"), t).await.unwrap()
}

/// Polls until `f` holds, for at most 6 seconds (the 5 s rule and a margin for the test).
async fn within_5s<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        if f().await {
            assert!(start.elapsed() <= Duration::from_secs(5) + Duration::from_millis(900));
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("{what} did not happen within 5 s");
}

/// A delegated token for `user` of `app` (live).
pub(super) async fn delegated(
    w: &World,
    app: &ruum_testkit::gateway::RtApp,
    user: ruum_core::UserId,
) -> String {
    let seed = w.seed(app).unwrap();
    let wt = w.workload_token(app, Env::Live).await.unwrap();
    let ut = w
        .user_token_of(&seed, Env::Live, user, "user")
        .await
        .unwrap();
    let r = w.exchange(wt.expose(), ut.expose()).await.unwrap();
    assert_eq!(r.status, 200, "the exchange: {}", r.text());
    r.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The user token of an agent of `user` (scope up to `manage`) that acts for `user` in the app.
pub(super) async fn agent_user_token(w: &World, seed: &AppSeed, user: ruum_core::UserId) -> String {
    use ruum_core::agents::{AgentScope, NewAgent};

    let agent = w
        .state
        .services
        .agents
        .register(
            &World::ctx(seed.tenant, user),
            NewAgent {
                name: "b3b agent".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Manage,
                    expires_at: None,
                    budget: Default::default(),
                },
            },
        )
        .await
        .unwrap();
    let key = w
        .state
        .services
        .tenant_keys
        .tenant_key(seed.tenant)
        .await
        .unwrap();
    let agent_sub =
        ruum_core::identity::app_sign_in::pairwise(key.as_bytes(), seed.app, agent.id.0);
    let claims = w.users.claims(
        format!("app:{}", seed.app.0),
        "live",
        &seed.tenant_slug,
        &ruum_gateway::token::TokenSubject {
            sub: agent_sub,
            actor: "agent",
            name: None,
            on_behalf_of: Some(w.subject(seed, user).await.unwrap()),
            chain: None,
            roles: vec![],
            api: None,
            scopes: None,
        },
    );
    w.users.sign(&claims).unwrap()
}

/// Decision 0006-10: an API token at the runtime API, a user token as a workload token, a
/// delegated token at the exchange and at the workload-only operations, a workload token of a
/// foreign key, and the delegated token at the REST API: each `401`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_never_mix() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let doc = node(&app, "doc");
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let v = w.visitor(&seed).await.unwrap();
    w.grant(v, NodeId(doc.parse().unwrap()), Role::View)
        .await
        .unwrap();
    // The right credentials work.
    assert_eq!(w.get("/v1/self", wt.expose()).await.unwrap().status, 200);
    assert_eq!(content(&w, &doc, wt.expose()).await.status, 200);
    let d = delegated(&w, &app, v).await;
    let r = content(&w, &doc, &d).await;
    assert_eq!((r.status, r.body.as_slice()), (200, b"R3-doc".as_slice()));
    // An API token of the REST API, and a user token, at the runtime API.
    let api = w.api_token(seed.tenant, seed.owner).await.unwrap();
    let ut = w.user_token_of(&seed, Env::Live, v, "user").await.unwrap();
    for (what, t) in [
        ("an API token", api.expose()),
        ("a user token", ut.expose()),
    ] {
        for path in ["/v1/self", &format!("/v1/nodes/{doc}/content")] {
            let r = w.get(path, t).await.unwrap();
            refused_with(&r, 401, "unauthenticated", &format!("{what} at {path}"));
        }
    }
    // The delegated token where only the workload token counts.
    refused_with(
        &w.exchange(&d, ut.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "a delegated token at the exchange",
    );
    for path in ["/v1/self", "/v1/self/users?role=member"] {
        refused_with(
            &w.get(path, &d).await.unwrap(),
            401,
            "unauthenticated",
            path,
        );
    }
    let r = w
        .send(
            Req::post(INTERNAL_HOST, "/v1/events/t6.topic")
                .header("Authorization", &format!("Bearer {d}"))
                .json(&json!({"x": 1})),
        )
        .await
        .unwrap();
    refused_with(
        &r,
        401,
        "unauthenticated",
        "a delegated token at publishAppEvent",
    );
    // The right claims with a foreign key.
    let (_, claims) = decode_unverified(wt.expose()).unwrap();
    let forged = TestSigner::new().sign(&claims);
    refused_with(
        &w.get("/v1/self", &forged).await.unwrap(),
        401,
        "unauthenticated",
        "a workload token of a foreign key",
    );
    // App credentials at the REST API (the case covers the workload and the user token).
    assert_eq!(
        w.rest_api_status(&d).await.unwrap(),
        401,
        "a delegated token at REST"
    );
    assert_eq!(
        w.rest_api_status(api.expose()).await.unwrap(),
        200,
        "the API token at REST"
    );
}

/// With a caller network lookup, app A's valid token from app B's network is `401`, an unknown
/// peer is `401`, and `X-Forwarded-For`, `Forwarded`, `X-Real-IP` and `Ruum-*` headers change
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_network_identity_decides_never_a_header() {
    let net = Arc::new(MemoryCallerNetwork::new());
    let w = World::with(Opts {
        network: Some(net.clone()),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    let (sa, sb) = (w.seed(&a).unwrap(), w.seed(&b).unwrap());
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let tb = w.workload_token(&b, Env::Live).await.unwrap();
    let local: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let ident = |s: &AppSeed| NetworkIdentity {
        tenant: s.tenant,
        app: s.app,
        environment: None,
        deployment: None,
    };
    // Unknown peer.
    refused_with(
        &w.get("/v1/self", tb.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "unknown peer",
    );
    net.set(local, ident(&sb));
    assert_eq!(w.get("/v1/self", tb.expose()).await.unwrap().status, 200);
    let spoof = |t: &str| {
        Req::get(INTERNAL_HOST, "/v1/self")
            .header("Authorization", &format!("Bearer {t}"))
            .header("X-Forwarded-For", "10.0.0.7")
            .header("Forwarded", "for=10.0.0.7")
            .header("X-Real-IP", "10.0.0.7")
            .header("Ruum-App", &sa.app.to_string())
            .header("Ruum-Tenant", &sa.tenant.to_string())
    };
    refused_with(
        &w.send(spoof(ta.expose())).await.unwrap(),
        401,
        "unauthenticated",
        "A from B's network",
    );
    net.set(local, ident(&sa));
    assert_eq!(w.send(spoof(ta.expose())).await.unwrap().status, 200);
    let r = w
        .send(
            Req::get(INTERNAL_HOST, "/v1/self")
                .header("Authorization", &format!("Bearer {}", tb.expose()))
                .header("Ruum-App", &sb.app.to_string())
                .header("X-Forwarded-For", "127.0.0.2"),
        )
        .await
        .unwrap();
    refused_with(
        &r,
        401,
        "unauthenticated",
        "B from A's network with B's headers",
    );
    // A network that tells the environment refuses the other one.
    net.set(
        local,
        NetworkIdentity {
            environment: Some(ruum_core::identity::app_sign_in::AppEnv::Live),
            ..ident(&sa)
        },
    );
    let tp = w.workload_token(&a, Env::Preview).await.unwrap();
    refused_with(
        &w.get("/v1/self", tp.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "a preview on the live network",
    );
}

/// Where a test places the sandboxes of the card RT-GATE tests: the core's record of
/// addresses, as the Docker driver keeps it ([`MemoryPeerBook`]) or as the Kubernetes driver
/// reads it (the pods at an address, [`ruum_runtime::kube::peer_of_pods`] over a fake pod list).
enum Book {
    Docker(Arc<MemoryPeerBook>),
    Kube(Arc<FakePods>),
}

/// A fake pod list of the Kubernetes API server: the Kubernetes driver's peer rules answer
/// over it.
#[derive(Default)]
struct FakePods(std::sync::Mutex<Vec<Value>>);

#[async_trait::async_trait]
impl PeerBook for FakePods {
    async fn peer(&self, peer: IpAddr) -> Result<PeerLookup, ruum_core::runtime::RuntimeError> {
        Ok(ruum_runtime::kube::peer_of_pods(
            &self.0.lock().unwrap(),
            peer,
        ))
    }
}

impl Book {
    fn peers(&self) -> Arc<dyn PeerBook> {
        match self {
            Book::Docker(b) => b.clone(),
            Book::Kube(p) => p.clone(),
        }
    }

    /// The sandbox of `seed`'s `env` deployment (a new instance) at `ip`, alone there.
    fn place(&self, ip: IpAddr, seed: &AppSeed, env: Env) -> InstanceId {
        self.place_as(ip, seed, env, InstanceId(Uuid::now_v7()))
    }

    /// [`Book::place`] as the instance `inst`.
    fn place_as(&self, ip: IpAddr, seed: &AppSeed, env: Env, inst: InstanceId) -> InstanceId {
        self.clear(ip);
        let id = World::identity(seed, env);
        match self {
            Book::Docker(b) => b.record(ip, id, inst),
            Book::Kube(p) => p.0.lock().unwrap().push(pod(ip, &id, inst, false)),
        }
        inst
    }

    /// The sandbox `inst` stops: Docker forgets it, Kubernetes marks its pod deleted.
    fn stop(&self, inst: InstanceId) {
        match self {
            Book::Docker(b) => {
                b.forget(inst);
            }
            Book::Kube(p) => {
                for v in p.0.lock().unwrap().iter_mut() {
                    if v["metadata"]["labels"]["ruum.instance"] == json!(inst.0.to_string()) {
                        v["metadata"]["deletionTimestamp"] = json!("2026-12-15T10:00:00Z");
                    }
                }
            }
        }
    }

    fn clear(&self, ip: IpAddr) {
        match self {
            Book::Docker(b) => {
                if let PeerLookup::Sandbox(p) = b.lookup(ip) {
                    b.forget(p.instance);
                }
            }
            Book::Kube(p) => {
                p.0.lock()
                    .unwrap()
                    .retain(|v| v["status"]["podIP"] != json!(ip.to_string()))
            }
        }
    }
}

/// A sandbox pod as the Kubernetes driver makes it.
fn pod(ip: IpAddr, id: &WorkloadIdentity, inst: InstanceId, deleting: bool) -> Value {
    let mut v = json!({
        "metadata": {
            "name": ruum_runtime::kube::pod_name(inst, 1),
            "labels": {
                "ruum.managed": "ruum-runtime",
                "ruum.tenant": id.tenant.0.to_string(),
                "ruum.app": id.app.0.to_string(),
                "ruum.deployment": id.deployment.to_string(),
                "ruum.env": id.environment.as_str(),
                "ruum.instance": inst.0.to_string(),
            },
        },
        "status": { "phase": "Running", "podIP": ip.to_string() },
    });
    if deleting {
        v["metadata"]["deletionTimestamp"] = json!("2026-12-15T10:00:00Z");
    }
    v
}

/// [`the_network_identity_decides_never_a_header`] with the production caller network (card
/// RT-GATE): the core's route `peer` over each driver's record. App A's valid token from app
/// B's sandbox (same tenant), from a sandbox of another tenant, from an unknown or a stopped
/// sandbox's address, or from A's own preview, is `401`; headers change nothing; delegated
/// tokens the same. Every refusal next to the same token's `200` from its own sandbox.
async fn the_driver_record_decides(book: Book) {
    let w = World::with(Opts {
        peers: Some(book.peers()),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    let c = w.seed_app("globex", "garden", &[]).await.unwrap();
    let (sa, sb, sc) = (
        w.seed(&a).unwrap(),
        w.seed(&b).unwrap(),
        w.seed(&c).unwrap(),
    );
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let tp = w.workload_token(&a, Env::Preview).await.unwrap();
    let local: IpAddr = "127.0.0.1".parse().unwrap();
    let self_from = |t: &str| {
        Req::get(INTERNAL_HOST, "/v1/self")
            .header("Authorization", &format!("Bearer {t}"))
            .header("X-Forwarded-For", "10.0.0.7")
            .header("Forwarded", "for=10.0.0.7")
            .header("X-Real-IP", "10.0.0.7")
            .header("Ruum-App", &sa.app.to_string())
            .header("Ruum-Tenant", &sa.tenant.to_string())
    };
    // Nothing at the address.
    refused_with(
        &w.send(self_from(ta.expose())).await.unwrap(),
        401,
        "unauthenticated",
        "unknown peer",
    );
    let ia = book.place(local, &sa, Env::Live);
    assert_eq!(w.send(self_from(ta.expose())).await.unwrap().status, 200);
    // The preview token of A on A's live sandbox: another deployment.
    refused_with(
        &w.get("/v1/self", tp.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "A's preview token from A's live sandbox",
    );
    // A's delegated token works from A's sandbox only.
    let doc = node(&a, "doc");
    let v = w.visitor(&sa).await.unwrap();
    w.grant(v, NodeId(doc.parse().unwrap()), Role::View)
        .await
        .unwrap();
    let d = delegated(&w, &a, v).await;
    assert_eq!(content(&w, &doc, &d).await.status, 200);
    // A stopped sandbox: its address no longer answers.
    book.stop(ia);
    refused_with(
        &w.send(self_from(ta.expose())).await.unwrap(),
        401,
        "unauthenticated",
        "A's token after A's sandbox stopped",
    );
    for (what, seed) in [
        ("app B of the same tenant", &sb),
        ("an app of another tenant", &sc),
    ] {
        book.place(local, seed, Env::Live);
        refused_with(
            &w.send(self_from(ta.expose())).await.unwrap(),
            401,
            "unauthenticated",
            &format!("A's token from the sandbox of {what}"),
        );
        refused_with(
            &content(&w, &doc, &d).await,
            401,
            "unauthenticated",
            &format!("A's delegated token from the sandbox of {what}"),
        );
    }
    // A's preview sandbox takes the token of A's preview only.
    book.place(local, &sa, Env::Preview);
    assert_eq!(w.get("/v1/self", tp.expose()).await.unwrap().status, 200);
    refused_with(
        &w.get("/v1/self", ta.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "A's live token from A's preview sandbox",
    );
    // Back on A's live sandbox (the same instance), both of A's live tokens work again.
    book.place_as(local, &sa, Env::Live, ia);
    assert_eq!(w.get("/v1/self", ta.expose()).await.unwrap().status, 200);
    assert_eq!(content(&w, &doc, &d).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_docker_driver_record_decides_never_a_header() {
    the_driver_record_decides(Book::Docker(Arc::new(MemoryPeerBook::new()))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_kubernetes_driver_record_decides_never_a_header() {
    the_driver_record_decides(Book::Kube(Arc::new(FakePods::default()))).await;
}

/// The Kubernetes driver's record when a pod's address moves to a new pod (card RT-GATE 3):
/// while the old pod is being deleted and the new one already has its address, nobody is
/// admitted from it; once the old pod is gone, only the new pod's app is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reused_pod_address_never_admits_the_old_sandbox() {
    let pods = Arc::new(FakePods::default());
    let w = World::with(Opts {
        peers: Some(pods.clone()),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let b = w.seed_app("globex", "garden", &[]).await.unwrap();
    let (sa, sb) = (w.seed(&a).unwrap(), w.seed(&b).unwrap());
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let tb = w.workload_token(&b, Env::Live).await.unwrap();
    let local: IpAddr = "127.0.0.1".parse().unwrap();
    let (ia, ib) = (InstanceId(Uuid::now_v7()), InstanceId(Uuid::now_v7()));
    let ida = World::identity(&sa, Env::Live);
    let idb = World::identity(&sb, Env::Live);
    *pods.0.lock().unwrap() = vec![pod(local, &ida, ia, false)];
    assert_eq!(w.get("/v1/self", ta.expose()).await.unwrap().status, 200);
    // A's pod is being deleted, and B's new pod already has the address.
    *pods.0.lock().unwrap() = vec![pod(local, &ida, ia, true), pod(local, &idb, ib, false)];
    for (what, t) in [("A", &ta), ("B", &tb)] {
        refused_with(
            &w.get("/v1/self", t.expose()).await.unwrap(),
            401,
            "unauthenticated",
            &format!("{what}'s token while two pods hold the address"),
        );
    }
    // A's pod is gone.
    *pods.0.lock().unwrap() = vec![pod(local, &idb, ib, false)];
    refused_with(
        &w.get("/v1/self", ta.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "A's token from the address that B's pod has now",
    );
    assert_eq!(w.get("/v1/self", tb.expose()).await.unwrap().status, 200);
}

/// Kimi re-check of RT-GATE, finding 1: two replicas (instances) of one deployment. Each one's
/// workload token works from it; a delegated token works only from the instance that
/// exchanged it, never from the other replica (which never held the user's token).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delegated_token_stays_with_the_instance_that_exchanged_it() {
    let book = Arc::new(MemoryPeerBook::new());
    let w = World::with(Opts {
        peers: Some(book.clone()),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let sa = w.seed(&a).unwrap();
    let one: IpAddr = "127.0.0.1".parse().unwrap();
    let two: IpAddr = "127.0.0.3".parse().unwrap();
    book.record(
        one,
        World::identity(&sa, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    book.record(
        two,
        World::identity(&sa, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let self_req = || {
        Req::get(INTERNAL_HOST, "/v1/self")
            .header("Authorization", &format!("Bearer {}", ta.expose()))
    };
    for ip in [one, two] {
        assert_eq!(
            w.send_from(ip, self_req()).await.unwrap().status,
            200,
            "{ip}"
        );
    }
    let doc = node(&a, "doc");
    let v = w.visitor(&sa).await.unwrap();
    w.grant(v, NodeId(doc.parse().unwrap()), Role::View)
        .await
        .unwrap();
    // Exchanged on replica one (`w.exchange` sends from 127.0.0.1).
    let d = delegated(&w, &a, v).await;
    let read = || {
        Req::get(INTERNAL_HOST, &format!("/v1/nodes/{doc}/content"))
            .header("Authorization", &format!("Bearer {d}"))
    };
    assert_eq!(w.send_from(one, read()).await.unwrap().status, 200);
    refused_with(
        &w.send_from(two, read()).await.unwrap(),
        401,
        "unauthenticated",
        "the delegated token from the other replica",
    );
}

/// Card G-3d (backlog T-273 item 4; review of RT-GATE, note 3): the core's exchange binds the
/// delegated token to the sandbox instance at the request's address. An exchange from an
/// address that is not the caller's sandbox (another app's sandbox, or an address the record
/// does not know) gets no token and does not use up the user token. The test asks the core's
/// internal route, below the runtime API's own network check, so it checks the core alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_core_binds_an_exchange_to_the_callers_own_sandbox() {
    let book = Arc::new(MemoryPeerBook::new());
    let w = World::with(Opts {
        peers: Some(book.clone()),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let sa = w.seed(&a).unwrap();
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    let sb = w.seed(&b).unwrap();
    let own: IpAddr = "127.0.0.1".parse().unwrap();
    let other: IpAddr = "127.0.0.5".parse().unwrap();
    let unknown: IpAddr = "127.0.0.9".parse().unwrap();
    let instance = Uuid::now_v7();
    book.record(own, World::identity(&sa, Env::Live), InstanceId(instance));
    book.record(
        other,
        World::identity(&sb, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    let doc = node(&a, "doc");
    let v = w.visitor(&sa).await.unwrap();
    w.grant(v, NodeId(doc.parse().unwrap()), Role::View)
        .await
        .unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();
    let ut = w.user_token_of(&sa, Env::Live, v, "user").await.unwrap();
    let (_, uc) = decode_unverified(ut.expose()).unwrap();
    let caller = json!({
        "tenant_id": sa.tenant,
        "app_id": sa.app,
        "principal": sa.app.0,
        "deployment_id": sa.live,
        "environment": "live",
    });
    let query = |peer: IpAddr| {
        json!({
            "caller": caller,
            "sub": uc["sub"],
            "actor": "user",
            "on_behalf_of": null,
            "chain": [],
            "jti": uc["jti"],
            "peer": peer,
        })
    };
    for (peer, what) in [
        (other, "another app's sandbox"),
        (unknown, "an address the record does not know"),
    ] {
        let (status, body) = w
            .core_route("/exchange", Some(wt.expose()), &query(peer))
            .await;
        assert_eq!(status, 200, "{what}: {body}");
        let answer: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(answer["state"], "gone", "{what}: {body}");
        assert!(answer.get("access_token").is_none(), "{what}: {body}");
    }
    // From the caller's own sandbox: a token (the refusals used nothing up), bound to the
    // instance at that address.
    let (status, body) = w
        .core_route("/exchange", Some(wt.expose()), &query(own))
        .await;
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["state"], "granted", "{body}");
    let (_, dc) = decode_unverified(answer["access_token"].as_str().unwrap()).unwrap();
    assert_eq!(dc["ins"], json!(instance.to_string()), "{dc}");
}

/// Without a record (a core whose runtime driver keeps none), the production lookup refuses
/// every request (fail closed), and a core that cannot be asked is `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_driver_record_refuses_every_peer() {
    struct Broken;
    #[async_trait::async_trait]
    impl PeerBook for Broken {
        async fn peer(&self, _: IpAddr) -> Result<PeerLookup, ruum_core::runtime::RuntimeError> {
            Err(ruum_core::runtime::RuntimeError::Unavailable {
                reason: "the API server".into(),
            })
        }
    }
    let w = World::with(Opts {
        peers: Some(Arc::new(Broken)),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    refused_with(
        &w.get("/v1/self", ta.expose()).await.unwrap(),
        503,
        "unavailable",
        "a record that cannot answer",
    );
    let w = World::new().await.unwrap();
    w.state.services.runtime_peers.as_ref().expect("a book");
    let mut services = w.state.services.clone();
    services.runtime_peers = None;
    let svc = ruum_core::apps::runtime_api::RuntimeApiService::new(&services);
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let seed = w.seed(&a).unwrap();
    let q = ruum_core::apps::runtime_api::wire::PeerQuery {
        caller: ruum_core::apps::runtime_api::wire::Caller {
            tenant_id: seed.tenant,
            app_id: seed.app,
            principal: seed.app.0,
            deployment_id: seed.live,
            environment: ruum_core::identity::app_sign_in::AppEnv::Live,
        },
        peer: "127.0.0.1".parse().unwrap(),
    };
    assert_eq!(
        svc.check_peer(&q).await.unwrap(),
        ruum_core::apps::runtime_api::wire::PeerAnswer::Refused,
        "a core without a record refuses every peer"
    );
}

/// The intersection: a delegated token reads a bound file only while the user has `view` on
/// it, and only through the bindings it names; the app's own token reads while the binding
/// lives. Both halves separately.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_intersection_has_two_halves() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true), file("raw", false)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let (doc, raw) = (node(&app, "doc"), node(&app, "raw"));
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let v = w.visitor(&seed).await.unwrap();
    for n in [&doc, &raw] {
        w.grant(v, NodeId(n.parse().unwrap()), Role::View)
            .await
            .unwrap();
    }
    let d = delegated(&w, &app, v).await;
    let (_, c) = decode_unverified(&d).unwrap();
    assert_eq!(c["bindings"], json!(["doc"]));
    // The token's binding: read; the other binding: refused, though the user may view it.
    assert_eq!(content(&w, &doc, &d).await.status, 200);
    refused_with(
        &content(&w, &raw, &d).await,
        403,
        "permission_denied",
        "a binding the token does not name",
    );
    // The app's own token reads both.
    assert_eq!(content(&w, &raw, wt.expose()).await.status, 200);
    // The user loses view: the delegated read stops, the app's own read goes on.
    w.revoke(v, NodeId(doc.parse().unwrap()), Role::View)
        .await
        .unwrap();
    let r = content(&w, &doc, &d).await;
    assert!(
        matches!(r.status, 403 | 404),
        "after the user lost view: {}",
        r.status
    );
    assert!(matches!(
        code(&r).as_str(),
        "permission_denied" | "not_found"
    ));
    assert_eq!(content(&w, &doc, wt.expose()).await.status, 200);
    // A listing with a delegated token keeps only what the user sees.
    let pics = w
        .seed_app(
            "acme",
            "pics",
            &[folder("photos", &["a.jpg", "b.jpg"], true)],
        )
        .await
        .unwrap();
    let ps = w.seed(&pics).unwrap();
    let f = node(&pics, "photos");
    let pv = w.visitor(&ps).await.unwrap();
    let pw = w.workload_token(&pics, Env::Live).await.unwrap();
    let all = w
        .get(&format!("/v1/nodes/{f}/children"), pw.expose())
        .await
        .unwrap();
    assert_eq!(all.status, 200);
    let items = all.json().unwrap()["items"].as_array().cloned().unwrap();
    assert_eq!(items.len(), 2);
    let a = items.iter().find(|i| i["name"] == "a.jpg").unwrap()["node_id"]
        .as_str()
        .unwrap()
        .to_string();
    w.grant(pv, NodeId(f.parse().unwrap()), Role::View)
        .await
        .unwrap();
    let pd = delegated(&w, &pics, pv).await;
    let r = w
        .get(&format!("/v1/nodes/{f}/children"), &pd)
        .await
        .unwrap();
    assert_eq!(r.json().unwrap()["items"].as_array().unwrap().len(), 2);
    w.revoke(pv, NodeId(f.parse().unwrap()), Role::View)
        .await
        .unwrap();
    w.grant(pv, NodeId(a.parse().unwrap()), Role::View)
        .await
        .unwrap();
    let r = w
        .get(&format!("/v1/nodes/{f}/children"), &pd)
        .await
        .unwrap();
    // The user no longer sees the folder itself: refused.
    assert!(matches!(r.status, 403 | 404), "{}", r.status);
}

/// Bound content only: the parent of a bound folder (`..` by ID), a sibling folder, a node of
/// the tenant outside every binding, a trashed node, a node of a binding that a publish dropped
/// (within 5 s), and a node of another tenant (exactly like a missing node). A node below the
/// bound folder is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bound_content_only_at_every_edge() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[folder("photos", &["a.jpg"], false)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let owner = World::ctx(seed.tenant, seed.owner);
    let photos: NodeId = node(&app, "photos").parse().unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let t = wt.expose();
    // Below the bound folder: read.
    let sub = w
        .node(&owner, photos, "2026", NodeKind::Folder)
        .await
        .unwrap();
    let deep = w.file(&owner, sub, "deep.jpg", b"R3-deep").await.unwrap();
    let r = content(&w, &deep.to_string(), t).await;
    assert_eq!((r.status, r.body.as_slice()), (200, b"R3-deep".as_slice()));
    assert_eq!(r.header("content-length"), Some("7"));
    let r = w
        .get(&format!("/v1/nodes/{sub}/children"), t)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    // The parent (the tenant root), a sibling folder and a file there.
    let root = w.root(seed.tenant).await.unwrap();
    let sibling = w
        .node(&owner, root, "Sibling", NodeKind::Folder)
        .await
        .unwrap();
    let other = w.file(&owner, sibling, "x.txt", b"R3-x").await.unwrap();
    for (what, n) in [
        ("the parent", root),
        ("a sibling", sibling),
        ("a file there", other),
    ] {
        let r = w.get(&format!("/v1/nodes/{n}/children"), t).await.unwrap();
        refused_with(&r, 403, "permission_denied", what);
        refused_with(
            &content(&w, &n.to_string(), t).await,
            403,
            "permission_denied",
            what,
        );
    }
    // A trashed node is not found.
    let gone = w
        .file(&owner, photos, "gone.jpg", b"R3-gone")
        .await
        .unwrap();
    assert_eq!(content(&w, &gone.to_string(), t).await.status, 200);
    w.state
        .services
        .nodes
        .trash(&owner, gone, None)
        .await
        .unwrap();
    refused_with(
        &content(&w, &gone.to_string(), t).await,
        404,
        "not_found",
        "a trashed node",
    );
    // Another tenant's node answers exactly as a missing node.
    let g = w
        .seed_app("globex", "shed", &[file("doc", false)])
        .await
        .unwrap();
    let theirs = node(&g, "doc");
    let missing = Uuid::now_v7().to_string();
    let a = content(&w, &theirs, t).await;
    let b = content(&w, &missing, t).await;
    assert_eq!((a.status, a.body.clone()), (b.status, b.body.clone()));
    refused_with(&a, 404, "not_found", "another tenant's node");
    // A publish drops the binding: refused within 5 s, and the tuple is gone.
    let a_jpg = {
        let r = w
            .get(&format!("/v1/nodes/{photos}/children"), t)
            .await
            .unwrap();
        r.json().unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == "a.jpg")
            .unwrap()["node_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(content(&w, &a_jpg, t).await.status, 200);
    let dep = w
        .deploy(&owner, seed.app, &manifest(&[], ""), None)
        .await
        .unwrap();
    let dep = w.publish(&owner, seed.app, dep).await.unwrap();
    // The new live deployment's token (its instances get one) reads nothing of the dropped
    // binding; the old deployment's token no longer serves at all.
    let nt = w.token_for(&seed, dep, Env::Live);
    let (wr, aj, ntr) = (&w, &a_jpg, &nt);
    within_5s("the dropped binding refused", move || async move {
        content(wr, aj, ntr).await.status == 403
    })
    .await;
    within_5s("the old deployment's token refused", move || async move {
        content(wr, aj, t).await.status == 401
    })
    .await;
    let still = w
        .state
        .services
        .authz
        .check(
            &ruum_core::authz::SubjectRef::object(ruum_core::authz::ObjectRef::new(
                "app", seed.app.0,
            )),
            "view",
            &ruum_core::authz::ObjectRef::node(photos),
            None,
        )
        .await
        .unwrap();
    assert!(!still, "the tuple of the dropped binding stayed");
}

/// Card PREV-START (Kimi review, finding 2): the run tokens that the server now makes before a
/// deployment serves give no access. A preview whose stages run (state `running`) and the start
/// before a release (a live token of a new deployment ID that has no row yet) are refused by
/// the runtime API, also for a bound read; the preview is served once it is ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokens_before_a_deployment_serves_are_refused() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let owner = World::ctx(seed.tenant, seed.owner);
    let doc = node(&app, "doc");
    let tok = |dep: Uuid, environment: ruum_core::runtime::Environment| {
        let id = WorkloadIdentity {
            tenant: seed.tenant,
            app: seed.app,
            deployment: dep,
            environment,
        };
        w.issuer.issue(&id).unwrap().expose().to_string()
    };
    // The start before a release: a live token of a new ID with no row.
    let releasing = tok(Uuid::now_v7(), ruum_core::runtime::Environment::Live);
    let r = w.get("/v1/self", &releasing).await.unwrap();
    refused_with(&r, 401, "unauthenticated", "the start before a release");
    refused_with(
        &content(&w, &doc, &releasing).await,
        401,
        "unauthenticated",
        "the start before a release reads",
    );
    // A preview whose stages run.
    let m = manifest(&[], "");
    let preview = w.deploy(&owner, seed.app, &m, None).await.unwrap();
    let t = tok(preview, ruum_core::runtime::Environment::Preview);
    w.state
        .services
        .apps
        .set_deployment_state(seed.tenant, preview, DeploymentState::Running)
        .await
        .unwrap();
    let (wr, tr) = (&w, &t);
    within_5s("the preview whose stages run refused", move || async move {
        let r = wr.get("/v1/self", tr).await.unwrap();
        r.status == 401 && code(&r) == "unauthenticated"
    })
    .await;
    // Ready: served.
    w.state
        .services
        .apps
        .set_deployment_state(seed.tenant, preview, DeploymentState::Ready)
        .await
        .unwrap();
    within_5s("the ready preview served", move || async move {
        wr.get("/v1/self", tr).await.unwrap().status == 200
    })
    .await;
}

/// No stale principal: a superseded preview, an expired preview and a trashed app are refused
/// within 5 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_principals_are_refused() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let owner = World::ctx(seed.tenant, seed.owner);
    let m = manifest(&[], "");
    // A preview with a draft label, superseded by the next one of that label.
    let first = w.deploy(&owner, seed.app, &m, Some("x")).await.unwrap();
    let tok = |dep: Uuid| {
        let id = ruum_core::runtime::WorkloadIdentity {
            tenant: seed.tenant,
            app: seed.app,
            deployment: dep,
            environment: ruum_core::runtime::Environment::Preview,
        };
        w.issuer.issue(&id).unwrap().expose().to_string()
    };
    let t1 = tok(first);
    assert_eq!(w.get("/v1/self", &t1).await.unwrap().status, 200);
    let second = w.deploy(&owner, seed.app, &m, Some("x")).await.unwrap();
    let t2 = tok(second);
    assert_eq!(w.get("/v1/self", &t2).await.unwrap().status, 200);
    let (wr, t1r, t2r) = (&w, &t1, &t2);
    within_5s("the superseded preview refused", move || async move {
        let r = wr.get("/v1/self", t1r).await.unwrap();
        r.status == 401 && code(&r) == "unauthenticated"
    })
    .await;
    // An expired preview.
    w.state
        .services
        .apps
        .set_deployment_state(seed.tenant, second, DeploymentState::Expired)
        .await
        .unwrap();
    within_5s("the expired preview refused", move || async move {
        wr.get("/v1/self", t2r).await.unwrap().status == 401
    })
    .await;
    // A replaced live deployment (Kimi review 1): the old live token stops, the new one works.
    let old = w.token_for(&seed, seed.live, Env::Live);
    let doc = node(&app, "doc");
    assert_eq!(w.get("/v1/self", &old).await.unwrap().status, 200);
    assert_eq!(content(&w, &doc, &old).await.status, 200);
    let next = w
        .deploy(
            &owner,
            seed.app,
            &manifest(
                &[format!(
                    "  doc:\n    node: \"node:{doc}\"\n    role: view\n"
                )],
                "",
            ),
            None,
        )
        .await
        .unwrap();
    let next = w.publish(&owner, seed.app, next).await.unwrap();
    let new = w.token_for(&seed, next, Env::Live);
    let (oldr, newr) = (&old, &new);
    within_5s("the replaced live deployment refused", move || async move {
        let r = wr.get("/v1/self", oldr).await.unwrap();
        r.status == 401 && code(&r) == "unauthenticated"
    })
    .await;
    refused_with(
        &content(&w, &doc, &old).await,
        401,
        "unauthenticated",
        "the replaced live deployment reads",
    );
    let r = w.get("/v1/self", newr).await.unwrap();
    assert_eq!(r.status, 200, "the new live deployment: {}", r.text());
    assert_eq!(
        r.json().unwrap()["deployment_id"],
        json!(next.to_string()),
        "the new live deployment's self"
    );
    assert_eq!(content(&w, &doc, &new).await.status, 200);
    // A trashed app: refused within 5 s without waiting for the provider hook (no delivery
    // round runs in this test).
    w.state
        .services
        .nodes
        .trash(&owner, seed.app, None)
        .await
        .unwrap();
    within_5s("the trashed app refused", move || async move {
        wr.get("/v1/self", newr).await.unwrap().status == 401
    })
    .await;
    refused_with(
        &content(&w, &doc, &new).await,
        401,
        "unauthenticated",
        "a trashed app reads",
    );
}

/// Review of R-3, required change 1: the core's internal routes for the runtime API trust no
/// caller that a peer sends. Without the app's token, or with a token of another tenant than
/// the body names, each route is `401`; the same request with the right token is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_core_routes_take_the_caller_only_from_the_token() {
    let w = World::new().await.unwrap();
    let acme = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let globex = w
        .seed_app("globex", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let (sa, sg) = (w.seed(&acme).unwrap(), w.seed(&globex).unwrap());
    let at = w.token_for(&sa, sa.live, Env::Live);
    let gt = w.token_for(&sg, sg.live, Env::Live);
    let caller = |s: &AppSeed| {
        json!({
            "tenant_id": s.tenant,
            "app_id": s.app,
            "principal": s.app.0,
            "deployment_id": s.live,
            "environment": "live",
        })
    };
    let acme_caller = caller(&sa);
    // principal: no token, globex's token, a garbage token; then acme's own token.
    assert_eq!(w.core_route("/principal", None, &acme_caller).await.0, 401);
    assert_eq!(
        w.core_route("/principal", Some(&gt), &acme_caller).await.0,
        401,
        "globex's token with acme's caller"
    );
    assert_eq!(
        w.core_route("/principal", Some("not.a.token"), &acme_caller)
            .await
            .0,
        401
    );
    let (status, body) = w.core_route("/principal", Some(&at), &acme_caller).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["state"], "serving");
    assert_eq!(v["app"]["app_id"], json!(sa.app.to_string()));
    // content: acme's bound file asked with globex's token and acme's caller.
    let read = json!({
        "caller": acme_caller,
        "node_id": node(&acme, "doc"),
        "delegation": null,
    });
    assert_eq!(w.core_route("/content", None, &read).await.0, 401);
    assert_eq!(
        w.core_route("/content", Some(&gt), &read).await.0,
        401,
        "globex's token reads acme's file"
    );
    let (status, body) = w.core_route("/content", Some(&at), &read).await;
    assert_eq!((status, body.as_str()), (200, "R3-doc"));
    // A delegation in the body never comes from a workload token: the read is the app's own.
    let forged = json!({
        "caller": acme_caller,
        "node_id": node(&acme, "doc"),
        "delegation": { "bindings": ["doc"], "user": Uuid::now_v7(), "agent": null },
    });
    assert_eq!(w.core_route("/content", Some(&at), &forged).await.0, 200);
    // exchange, holders and topic: no token and a foreign token are refused.
    let ex = json!({
        "caller": acme_caller, "sub": "x", "actor": "user", "on_behalf_of": null,
        "jti": Uuid::now_v7().to_string(),
    });
    let holders = json!({ "caller": acme_caller, "role": "member", "cursor": null, "limit": 10 });
    let topic = json!({ "caller": acme_caller, "topic": "orders" });
    for (route, body) in [
        ("/exchange", &ex),
        ("/holders", &holders),
        ("/topic", &topic),
    ] {
        assert_eq!(w.core_route(route, None, body).await.0, 401, "{route}");
        assert_eq!(w.core_route(route, Some(&gt), body).await.0, 401, "{route}");
        assert_eq!(w.core_route(route, Some(&at), body).await.0, 200, "{route}");
    }
}

/// `getAppSelf` names a binding's role as the manifest does (`view`), not as the graph does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_self_names_roles_as_the_manifest() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let r = w.get("/v1/self", wt.expose()).await.unwrap();
    assert_eq!(r.status, 200);
    let v = r.json().unwrap();
    assert_eq!(v["bindings"][0]["name"], "doc", "{v}");
    assert_eq!(v["bindings"][0]["role"], "view", "{v}");
}

/// Review of R-3, required change 3: a request body that trickles in is cut off with `408`
/// after the body deadline, and its permit is free again; a normal body in the same world is
/// answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_body_is_cut_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let w = World::with(Opts {
        caps: Some(Caps {
            per_app: 1,
            body_timeout: Duration::from_millis(700),
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    // A normal body.
    let user = w.visitor(&seed).await.unwrap();
    let ut = w
        .user_token_of(&seed, Env::Live, user, "user")
        .await
        .unwrap();
    let r = w.exchange(wt.expose(), ut.expose()).await.unwrap();
    assert_eq!(r.status, 200, "a normal exchange: {}", r.text());
    // A body that never arrives in full (from the app's own sandbox).
    let mut s = w.connect_as(wt.expose()).await;
    let head = format!(
        "POST /v1/token/exchange HTTP/1.1\r\nHost: ruum.internal\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nContent-Length: 100\r\n\r\n{{",
        wt.expose()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    // While it trickles, it holds the app's one permit.
    tokio::time::sleep(Duration::from_millis(200)).await;
    refused_with(
        &w.get("/v1/self", wt.expose()).await.unwrap(),
        429,
        "rate_limited",
        "the permit held by the slow body",
    );
    let mut buf = vec![0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
        .await
        .expect("the slow body was not cut off")
        .unwrap();
    let text = String::from_utf8_lossy(&buf[..n]);
    assert!(text.starts_with("HTTP/1.1 408"), "{text}");
    // The permit is free again.
    assert_eq!(w.get("/v1/self", wt.expose()).await.unwrap().status, 200);
}

/// One `GET /v1/self` from the source address `from`, on a fresh connection: the status, or
/// `None` when the server closed the connection without an answer.
async fn raw_self(to: std::net::SocketAddr, from: &str, token: &str) -> Option<u16> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let sock = tokio::net::TcpSocket::new_v4().unwrap();
    sock.bind(format!("{from}:0").parse().unwrap()).unwrap();
    let mut s = sock.connect(to).await.unwrap();
    let req = format!(
        "GET /v1/self HTTP/1.1\r\nHost: ruum.internal\r\nAuthorization: Bearer {token}\r\n\
         Connection: close\r\n\r\n"
    );
    let _ = s.write_all(req.as_bytes()).await;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    text.strip_prefix("HTTP/1.1 ")
        .and_then(|t| t.get(..3))
        .and_then(|c| c.parse().ok())
}

/// An idle connection from the source address `from`: it connects and sends nothing, so the
/// tenant's share must count connections that never send a request (Kimi review 4).
async fn idle_connection(to: std::net::SocketAddr, from: &str) -> tokio::net::TcpStream {
    let sock = tokio::net::TcpSocket::new_v4().unwrap();
    sock.bind(format!("{from}:0").parse().unwrap()).unwrap();
    sock.connect(to).await.unwrap()
}

/// Whether the server still keeps the idle connection `s` open: a refused connection is closed
/// at once (end of stream); an open idle one has nothing to read.
async fn still_open(s: &mut tokio::net::TcpStream) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 64];
    tokio::time::timeout(Duration::from_millis(20), s.read(&mut buf))
        .await
        .is_err()
}

/// Kimi review 4: with a caller network lookup, one tenant's connections stop at its share,
/// and another tenant still gets in; when the first tenant's connections end, it gets in again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenant_cannot_hold_every_connection() {
    one_tenant_share(false).await;
}

/// [`one_tenant_cannot_hold_every_connection`] with the production lookup (card RT-GATE; Kimi
/// review of RT-GATE, finding 4): the core's `peer/tenant` over the driver's record gives the
/// share before the first request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenant_cannot_hold_every_connection_with_the_core_lookup() {
    one_tenant_share(true).await;
}

async fn one_tenant_share(core: bool) {
    let net = Arc::new(MemoryCallerNetwork::new());
    let book = Arc::new(MemoryPeerBook::new());
    let w = World::with(Opts {
        caps: Some(Caps {
            connections_per_tenant: 2,
            ..Caps::default()
        }),
        network: (!core).then(|| net.clone() as Arc<dyn ruum_runtime_api::caller::CallerNetwork>),
        peers: core.then(|| book.clone() as Arc<dyn PeerBook>),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let b = w.seed_app("globex", "garden", &[]).await.unwrap();
    let (sa, sb) = (w.seed(&a).unwrap(), w.seed(&b).unwrap());
    let ident = |s: &AppSeed| NetworkIdentity {
        tenant: s.tenant,
        app: s.app,
        environment: None,
        deployment: None,
    };
    net.set("127.0.0.1".parse().unwrap(), ident(&sa));
    net.set("127.0.0.2".parse().unwrap(), ident(&sb));
    book.record(
        "127.0.0.1".parse().unwrap(),
        World::identity(&sa, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    book.record(
        "127.0.0.2".parse().unwrap(),
        World::identity(&sb, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let tb = w.workload_token(&b, Env::Live).await.unwrap();
    assert_eq!(
        raw_self(w.runtime, "127.0.0.1", ta.expose()).await,
        Some(200)
    );
    // Two idle connections of acme (no request at all) fill its share. Wait on the event, not a
    // fixed time (backlog T-224): poll a third connection until the server refuses it, with
    // only `200` accepted in between (the idle ones were not counted yet). A poll's own slot can
    // make the server refuse an idle connection that came in at the same moment: such a closed
    // idle connection is opened again. A refusal counts once both idle connections are still
    // open and a second poll is refused too. The header timeout (10 s) would close idle
    // connections, so the deadline stays well below it.
    let mut holds = [
        idle_connection(w.runtime, "127.0.0.1").await,
        idle_connection(w.runtime, "127.0.0.1").await,
    ];
    let deadline = Instant::now() + Duration::from_secs(5);
    'refused: loop {
        for confirm in [false, true] {
            match raw_self(w.runtime, "127.0.0.1", ta.expose()).await {
                Some(200) => break,
                None => {
                    let mut open = true;
                    for h in holds.iter_mut() {
                        open &= still_open(h).await;
                    }
                    if !open {
                        break;
                    }
                    if confirm {
                        break 'refused;
                    }
                }
                other => panic!("a third connection of acme: {other:?}"),
            }
        }
        assert!(
            Instant::now() < deadline,
            "acme's two idle connections did not fill its share within 5 s"
        );
        for h in holds.iter_mut() {
            if !still_open(h).await {
                *h = idle_connection(w.runtime, "127.0.0.1").await;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Globex is not touched by acme's share.
    assert_eq!(
        raw_self(w.runtime, "127.0.0.2", tb.expose()).await,
        Some(200)
    );
    drop(holds);
    // The server frees the slots when it sees the connections end: wait for that, up to 10 s.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let got = raw_self(w.runtime, "127.0.0.1", ta.expose()).await;
        if got == Some(200) {
            break;
        }
        assert_eq!(got, None, "acme after its connections ended");
        assert!(
            Instant::now() < deadline,
            "acme did not get in again within 10 s of closing its connections"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A driver's record that takes a moment for each answer, as the Kubernetes one does.
struct SlowBook(MemoryPeerBook);

#[async_trait::async_trait]
impl PeerBook for SlowBook {
    async fn peer(&self, peer: IpAddr) -> Result<PeerLookup, ruum_core::runtime::RuntimeError> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.0.peer(peer).await
    }
}

/// Backlog T-444: a hundred connections of one space arrive at once, before the core has said
/// whose address theirs is. They count in that space's share, and a new connection of another
/// space that comes in the same moment is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_of_one_tenant_does_not_stop_anothers_new_connection() {
    let book = Arc::new(SlowBook(MemoryPeerBook::new()));
    let w = World::with(Opts {
        caps: Some(Caps {
            connections_per_tenant: 2,
            ..Caps::default()
        }),
        peers: Some(book.clone() as Arc<dyn PeerBook>),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let b = w.seed_app("globex", "garden", &[]).await.unwrap();
    for (app, ip) in [(&a, "127.0.0.1"), (&b, "127.0.0.2")] {
        book.0.record(
            ip.parse().unwrap(),
            World::identity(&w.seed(app).unwrap(), Env::Live),
            InstanceId(Uuid::now_v7()),
        );
    }
    let tb = w.workload_token(&b, Env::Live).await.unwrap();
    let mut burst = Vec::new();
    for _ in 0..100 {
        burst.push(idle_connection(w.runtime, "127.0.0.1").await);
    }
    assert_eq!(
        raw_self(w.runtime, "127.0.0.2", tb.expose()).await,
        Some(200),
        "globex during the burst of acme"
    );
    let mut open = 0;
    for c in burst.iter_mut() {
        open += usize::from(still_open(c).await);
    }
    assert_eq!(open, 2, "acme holds its own share and no more");
}

/// A driver's record that takes long for the addresses of `slow`.
#[derive(Default)]
struct SlowFor {
    book: MemoryPeerBook,
    slow: std::sync::Mutex<Vec<IpAddr>>,
}

#[async_trait::async_trait]
impl PeerBook for SlowFor {
    async fn peer(&self, peer: IpAddr) -> Result<PeerLookup, ruum_core::runtime::RuntimeError> {
        if self.slow.lock().unwrap().contains(&peer) {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        self.book.peer(peer).await
    }
}

/// Card SMALL60: the connections of one space that wait until the core says whose they are do not
/// fill the listener, whatever the number of its addresses. More of them than the listener takes
/// in all arrive at once, and a new connection of another space is served meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_that_wait_for_their_space_do_not_fill_the_listener() {
    use ruum_runtime_api::caller::{TENANT_TTL, WAITING_PER_TENANT};
    let total = WAITING_PER_TENANT + 44;
    let book = Arc::new(SlowFor::default());
    let w = World::with(Opts {
        caps: Some(Caps {
            connections: total,
            connections_per_tenant: 4,
            ..Caps::default()
        }),
        peers: Some(book.clone() as Arc<dyn PeerBook>),
        ..Opts::default()
    })
    .await
    .unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let b = w.seed_app("globex", "garden", &[]).await.unwrap();
    let of_a = ["127.0.0.1", "127.0.0.3", "127.0.0.4"];
    for (app, ip) in of_a
        .map(|ip| (&a, ip))
        .into_iter()
        .chain([(&b, "127.0.0.2")])
    {
        book.book.record(
            ip.parse().unwrap(),
            World::identity(&w.seed(app).unwrap(), Env::Live),
            InstanceId(Uuid::now_v7()),
        );
    }
    let ta = w.workload_token(&a, Env::Live).await.unwrap();
    let tb = w.workload_token(&b, Env::Live).await.unwrap();
    // The addresses of acme are known, and their answers are over.
    for ip in of_a {
        assert_eq!(raw_self(w.runtime, ip, ta.expose()).await, Some(200));
    }
    tokio::time::sleep(TENANT_TTL).await;
    *book.slow.lock().unwrap() = of_a.map(|ip| ip.parse().unwrap()).to_vec();
    let mut burst = Vec::new();
    for _ in 0..total.div_ceil(of_a.len()) + 5 {
        for ip in of_a {
            burst.push(idle_connection(w.runtime, ip).await);
        }
    }
    assert!(burst.len() > total);
    assert_eq!(
        raw_self(w.runtime, "127.0.0.2", tb.expose()).await,
        Some(200),
        "globex while the connections of acme wait"
    );
}

/// Kimi review of run 14, R-3 finding 2: a user token is exchanged once across runtime API
/// processes (a rolling deploy runs two; a restart forgets the replay set). The core claims the
/// token's `jti` in its shared store, so the second process gets `401`; a new token of the same
/// user is exchanged there (the positive control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_token_is_exchanged_once_across_runtime_api_processes() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let v = w.visitor(&seed).await.unwrap();
    let ut = w.user_token_of(&seed, Env::Live, v, "user").await.unwrap();
    let other = w.second_runtime().await.unwrap();
    let r = w.exchange(wt.expose(), ut.expose()).await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    refused_with(
        &w.exchange_at(other, wt.expose(), ut.expose())
            .await
            .unwrap(),
        401,
        "unauthenticated",
        "the same user token at a second runtime API process",
    );
    let fresh = w.user_token_of(&seed, Env::Live, v, "user").await.unwrap();
    let r = w
        .exchange_at(other, wt.expose(), fresh.expose())
        .await
        .unwrap();
    assert_eq!(
        r.status,
        200,
        "a new token at the second process: {}",
        r.text()
    );
}

/// The runtime API refuses a `partner`, `anonymous` or unknown actor itself, before it asks the
/// core (hint `actor_not_exchanged`; the core's own refusal has another hint). Cards R-3, B-3b.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_edge_refuses_actors_that_never_exchange() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let v = w.visitor(&seed).await.unwrap();
    for actor in ["partner", "anonymous", "robot"] {
        let ut = w.user_token_of(&seed, Env::Live, v, actor).await.unwrap();
        let r = w.exchange(wt.expose(), ut.expose()).await.unwrap();
        refused_with(&r, 403, "permission_denied", actor);
        assert_eq!(
            r.json().unwrap()["error"]["hint"],
            "actor_not_exchanged",
            "actor {actor}: {}",
            r.text()
        );
    }
}

/// The exchange: once per user token; a token past its `exp`; an app without a binding that
/// acts for the user (`403`); an unknown person.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_exchange_rules() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", true)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let v = w.visitor(&seed).await.unwrap();
    let ut = w.user_token_of(&seed, Env::Live, v, "user").await.unwrap();
    let r = w.exchange(wt.expose(), ut.expose()).await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json().unwrap()["expires_in"], 300);
    refused_with(
        &w.exchange(wt.expose(), ut.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "a replayed user token",
    );
    // Past its exp (the gateway's own claims, signed by its key).
    let sub = w.subject(&seed, v).await.unwrap();
    let mut c = w.users.claims(
        format!("app:{}", seed.app.0),
        "live",
        &seed.tenant_slug,
        &ruum_gateway::token::TokenSubject {
            sub: sub.clone(),
            actor: "user",
            name: None,
            on_behalf_of: None,
            chain: None,
            roles: vec![],
            api: None,
            scopes: None,
        },
    );
    c.iat -= 120;
    c.exp -= 120;
    let old = w.users.sign(&c).unwrap();
    refused_with(
        &w.exchange(wt.expose(), &old).await.unwrap(),
        401,
        "unauthenticated",
        "an expired user token",
    );
    // Another tenant slug in the token.
    let mut c2 = w.users.claims(
        format!("app:{}", seed.app.0),
        "live",
        "globex",
        &ruum_gateway::token::TokenSubject {
            sub,
            actor: "user",
            name: None,
            on_behalf_of: None,
            chain: None,
            roles: vec![],
            api: None,
            scopes: None,
        },
    );
    c2.jti = Uuid::now_v7().to_string();
    refused_with(
        &w.exchange(wt.expose(), &w.users.sign(&c2).unwrap())
            .await
            .unwrap(),
        401,
        "unauthenticated",
        "another tenant",
    );
    // A person who is not in the space.
    let stranger = w.person("stranger").await.unwrap();
    let st = w
        .user_token_of(&seed, Env::Live, stranger, "user")
        .await
        .unwrap();
    refused_with(
        &w.exchange(wt.expose(), st.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "a stranger",
    );
    // An app without a binding that acts for the user.
    let plain = w
        .seed_app("acme", "plain", &[file("raw", false)])
        .await
        .unwrap();
    let ps = w.seed(&plain).unwrap();
    let pw = w.workload_token(&plain, Env::Live).await.unwrap();
    let pv = w.visitor(&ps).await.unwrap();
    let pu = w.user_token_of(&ps, Env::Live, pv, "user").await.unwrap();
    refused_with(
        &w.exchange(pw.expose(), pu.expose()).await.unwrap(),
        403,
        "permission_denied",
        "no on_behalf_of_user binding",
    );
    // A preview exchanges its own token, and its delegated token says preview.
    let prw = w.workload_token(&app, Env::Preview).await.unwrap();
    let pru = w
        .user_token_of(&seed, Env::Preview, v, "user")
        .await
        .unwrap();
    let r = w.exchange(prw.expose(), pru.expose()).await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    let t = r.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, c) = decode_unverified(&t).unwrap();
    assert_eq!(
        (c["env"].as_str(), c["sub"].as_str()),
        (Some("preview"), Some(seed.preview.to_string().as_str()))
    );
    // Another preview of the same app: only the audience differs (the same env, tenant and
    // pairwise subject), and the token is refused.
    let owner = World::ctx(seed.tenant, seed.owner);
    let other = w
        .deploy(&owner, seed.app, &manifest(&[], ""), None)
        .await
        .unwrap();
    let ow = w
        .issuer
        .issue(&ruum_core::runtime::WorkloadIdentity {
            tenant: seed.tenant,
            app: seed.app,
            deployment: other,
            environment: ruum_core::runtime::Environment::Preview,
        })
        .unwrap();
    let pru2 = w
        .user_token_of(&seed, Env::Preview, v, "user")
        .await
        .unwrap();
    refused_with(
        &w.exchange(ow.expose(), pru2.expose()).await.unwrap(),
        401,
        "unauthenticated",
        "a preview's user token at another preview",
    );
    // The live audience with env preview: only the env differs.
    let mut ce = w.users.claims(
        format!("app:{}", seed.app.0),
        "preview",
        &seed.tenant_slug,
        &ruum_gateway::token::TokenSubject {
            sub: w.subject(&seed, v).await.unwrap(),
            actor: "user",
            name: None,
            on_behalf_of: None,
            chain: None,
            roles: vec![],
            api: None,
            scopes: None,
        },
    );
    ce.jti = Uuid::now_v7().to_string();
    refused_with(
        &w.exchange(wt.expose(), &w.users.sign(&ce).unwrap())
            .await
            .unwrap(),
        401,
        "unauthenticated",
        "the live audience with env preview",
    );
    let obo = c["on_behalf_of"].as_str().unwrap();
    assert!(Uuid::parse_str(obo).is_ok());
    assert_ne!(
        obo,
        v.0.to_string(),
        "the delegated token shows the platform user ID"
    );
}

/// `listAppSelfUsers`: pages within the contract's limit, a preview sees its own manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn holders_are_pairwise_and_bounded() {
    let w = World::new().await.unwrap();
    let app = w.seed_app("acme", "garden", &[]).await.unwrap();
    let seed = w.seed(&app).unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    for _ in 0..3 {
        w.visitor(&seed).await.unwrap();
    }
    let r = w
        .get("/v1/self/users?role=member&limit=2", wt.expose())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let v = r.json().unwrap();
    assert!(v["items"].as_array().unwrap().len() <= 2);
    for bad in ["limit=0", "limit=201", "limit=x"] {
        let r = w
            .get(&format!("/v1/self/users?role=member&{bad}"), wt.expose())
            .await
            .unwrap();
        refused_with(&r, 400, "bad_request", bad);
    }
    refused_with(
        &w.get("/v1/self/users?role=Bad", wt.expose()).await.unwrap(),
        400,
        "bad_request",
        "a bad role",
    );
    // A preview whose manifest has a role that the live one has not: listed as empty.
    let owner = World::ctx(seed.tenant, seed.owner);
    let m = manifest(&[], "").replace("approver:", "reviewer:");
    let p = w.deploy(&owner, seed.app, &m, None).await.unwrap();
    let pt = w
        .issuer
        .issue(&ruum_core::runtime::WorkloadIdentity {
            tenant: seed.tenant,
            app: seed.app,
            deployment: p,
            environment: ruum_core::runtime::Environment::Preview,
        })
        .unwrap();
    let r = w
        .get("/v1/self/users?role=reviewer", pt.expose())
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json().unwrap()["items"], json!([]));
    refused_with(
        &w.get("/v1/self/users?role=approver", pt.expose())
            .await
            .unwrap(),
        404,
        "not_found",
        "a role only the live manifest has",
    );
}

/// `publishAppEvent` with the switch of events off, as on every server unless somebody turns it on:
/// a declared topic answers `501`, an undeclared one
/// `403`, a body past 256 KiB `413` while it is read, more than 200 properties `400`, a preview
/// `403`, a bad topic `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_wait_for_delivery() {
    let w = World::new().await.unwrap();
    // Card EVT-A: only with the switch does a manifest with topics go live.
    w.state.services.apps.set_events_enabled(true);
    let extra = "apis:\n  orders:\n    visibility: internal\n    protocol: events\n    spec: events.yaml\n    scopes: [\"read\"]\n    topics:\n      orders.created: { scope: read }\n";
    let app = w
        .seed_with("acme", "garden", &[file("doc", true)], extra)
        .await
        .unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let post = |topic: &str, t: &str, body: Vec<u8>| {
        Req::post(INTERNAL_HOST, &format!("/v1/events/{topic}"))
            .header("Authorization", &format!("Bearer {t}"))
            .header("Content-Type", "application/json")
            .body(body)
    };
    let r = w
        .send(post("orders.created", wt.expose(), b"{\"x\":1}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 501, "not_implemented", "a declared topic");
    assert_eq!(
        r.json().unwrap()["error"]["hint"],
        "event_delivery_not_ready"
    );
    let r = w
        .send(post("shipping.created", wt.expose(), b"{\"x\":1}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "an undeclared topic");
    let mut big = b"{\"x\":\"".to_vec();
    big.extend(std::iter::repeat_n(b'a', 256 * 1024));
    big.extend(b"\"}");
    let r = w
        .send(post("orders.created", wt.expose(), big))
        .await
        .unwrap();
    refused_with(&r, 413, "payload_too_large", "a large event");
    let many: Value = (0..201)
        .map(|i| (format!("k{i}"), json!(i)))
        .collect::<serde_json::Map<_, _>>()
        .into();
    let r = w
        .send(post(
            "orders.created",
            wt.expose(),
            many.to_string().into_bytes(),
        ))
        .await
        .unwrap();
    refused_with(&r, 400, "bad_request", "201 properties");
    let r = w
        .send(post("Orders", wt.expose(), b"{}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 400, "bad_request", "a bad topic");
    let pt = w.workload_token(&app, Env::Preview).await.unwrap();
    let r = w
        .send(post("orders.created", pt.expose(), b"{\"x\":1}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "a preview");
    // Card R-6b3: off, nothing new is looked at. A delegated token is refused, a bad key is not seen,
    // and many calls in a row have no rate.
    let v = w.visitor(&w.seed(&app).unwrap()).await.unwrap();
    let d = delegated(&w, &app, v).await;
    let r = w
        .send(post("orders.created", &d, b"{\"x\":1}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 401, "unauthenticated", "a delegated token");
    for _ in 0..3 {
        let r = w
            .send(
                post("orders.created", wt.expose(), b"{\"x\":1}".to_vec())
                    .header("Idempotency-Key", "not a key"),
            )
            .await
            .unwrap();
        refused_with(&r, 501, "not_implemented", "a key");
    }
    // The core has a switch of its own.
    w.state.services.apps.set_events_enabled(false);
    let mut config = Config::new(ISSUER, INTERNAL_HOST);
    config.app_events = true;
    let on = w.second_runtime_with(config).await.unwrap();
    let r = w
        .send_to(on, post("orders.created", wt.expose(), b"{}".to_vec()))
        .await
        .unwrap();
    refused_with(&r, 501, "not_implemented", "only the runtime API is on");
}

/// A cap answers `429` with `Retry-After`; a host other than `ruum.internal` is `404`; a client
/// that sends its request head too slowly is cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listener_has_limits() {
    let w = World::with(Opts {
        caps: Some(Caps {
            per_app: 0,
            header_timeout: Duration::from_secs(1),
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let app = w.seed_app("acme", "garden", &[]).await.unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let r = w.get("/v1/self", wt.expose()).await.unwrap();
    refused_with(&r, 429, "rate_limited", "the app cap");
    assert_eq!(r.header("retry-after"), Some("1"));
    let r = w
        .send(
            Req::get("ruum.example", "/v1/self")
                .header("Authorization", &format!("Bearer {}", wt.expose())),
        )
        .await
        .unwrap();
    refused_with(&r, 404, "not_found", "another host");
    // A slow request head.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(w.runtime).await.unwrap();
    s.write_all(b"GET /v1/self HTTP/1.1\r\nHost: ruum.internal\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    assert!(
        read.is_ok(),
        "the connection stayed open past the header timeout"
    );
}

/// A world with the default caps answers the same app normally (the positive control of the
/// cap test above).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_caps_let_requests_through() {
    let w = World::new().await.unwrap();
    let app = w.seed_app("acme", "garden", &[]).await.unwrap();
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    assert_eq!(w.get("/v1/self", wt.expose()).await.unwrap().status, 200);
    let _: &Context = &World::ctx(w.seed(&app).unwrap().tenant, w.seed(&app).unwrap().owner);
}

/// Both the binding row and its tuple are needed: a tuple without a row (written by hand) reads
/// nothing, and a row whose tuple is gone reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_and_the_tuple_are_both_needed() {
    let w = World::new().await.unwrap();
    let app = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let seed = w.seed(&app).unwrap();
    let owner = World::ctx(seed.tenant, seed.owner);
    let wt = w.workload_token(&app, Env::Live).await.unwrap();
    let doc = node(&app, "doc");
    assert_eq!(content(&w, &doc, wt.expose()).await.status, 200);
    let root = w.root(seed.tenant).await.unwrap();
    let stray = w
        .file(&owner, root, "stray.txt", b"R3-stray")
        .await
        .unwrap();
    w.app_tuple(seed.app.0, stray, true).await.unwrap();
    refused_with(
        &content(&w, &stray.to_string(), wt.expose()).await,
        403,
        "permission_denied",
        "a tuple without a row",
    );
    w.app_tuple(seed.app.0, NodeId(doc.parse().unwrap()), false)
        .await
        .unwrap();
    refused_with(
        &content(&w, &doc, wt.expose()).await,
        403,
        "permission_denied",
        "a row without its tuple",
    );
}

/// Headers never choose the tenant or the app: a globex app that names acme's tenant and app in
/// `Ruum-*` headers reads acme's bound file exactly as a missing node.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headers_never_choose_the_tenant() {
    let w = World::new().await.unwrap();
    let acme = w
        .seed_app("acme", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let globex = w
        .seed_app("globex", "garden", &[file("doc", false)])
        .await
        .unwrap();
    let (sa, sg) = (w.seed(&acme).unwrap(), w.seed(&globex).unwrap());
    let gt = w.workload_token(&globex, Env::Live).await.unwrap();
    let mine = node(&globex, "doc");
    let theirs = node(&acme, "doc");
    assert_eq!(content(&w, &mine, gt.expose()).await.status, 200);
    let with_headers = |n: &str| {
        Req::get(INTERNAL_HOST, &format!("/v1/nodes/{n}/content"))
            .header("Authorization", &format!("Bearer {}", gt.expose()))
            .header("Ruum-Tenant", &sa.tenant.to_string())
            .header("Ruum-App", &sa.app.to_string())
            .header("X-Forwarded-For", "10.0.0.9")
    };
    let a = w.send(with_headers(&theirs)).await.unwrap();
    let b = content(&w, &Uuid::now_v7().to_string(), gt.expose()).await;
    refused_with(&a, 404, "not_found", "acme's file with acme's headers");
    assert_eq!(a.body, b.body);
    // The headers do not stop globex's own reads either.
    assert_eq!(w.send(with_headers(&mine)).await.unwrap().status, 200);
    let _ = sg;
}

/// Cards B-3b + G-3: internal gateway strips `Authorization` and forged `Ruum-*`/`Ruum_*`
/// headers, logs the call as the calling app in the called app's telemetry, refuses wrong API,
/// unbound host, revoked binding, missing SpiceDB tuple, and expired workload token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_gateway_enforces_binding_revocation_headers_and_logs_telemetry() {
    use ruum_core::telemetry::LogOrigin;
    use ruum_core::telemetry::query::LogQuery;
    use ruum_core::telemetry::{ATTR_ACTOR, ATTR_API, ATTR_CALLER_APP, StoredValue};
    use ruum_testkit::gateway::Echo;

    let w = World::new().await.unwrap();
    let echo = Echo::start().await;
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &echo.url).await.unwrap();
    let a = w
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
        .await
        .unwrap();
    let sa = w.seed(&a).unwrap();
    let sb = w.seed(&b).unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();
    let host = format!("orders.api.{INTERNAL_HOST}");

    // Happy path with forged headers: all forged headers & Authorization stripped, Ruum-User added.
    let resp = w
        .send(
            Req::get(&host, "/orders?limit=5")
                .header("Authorization", &format!("Bearer {}", wt.expose()))
                .header("Ruum-User", "forged-jwt")
                .header("Ruum_User", "forged-underscore")
                .header("X-Forwarded-For", "198.51.100.7")
                .header("X-Custom", "kept"),
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200, "{}", resp.text());
    let seen = echo.seen();
    let last = seen.last().expect("called app received request");
    assert!(last.header_all("authorization").is_empty());
    assert!(last.header_all("ruum_user").is_empty());
    assert!(last.header_all("x-forwarded-for").is_empty());
    assert_eq!(last.header_all("x-custom"), vec!["kept"]);
    let ru = last.header_all("ruum-user");
    assert_eq!(ru.len(), 1);
    let (_, claims) = decode_unverified(ru[0]).unwrap();
    assert_eq!(claims["actor"], "app");
    assert_eq!(claims["sub"], format!("app:{}", sa.app.0));
    assert_eq!(claims["api"], "api");
    assert_eq!(claims["scopes"], json!(["read"]));

    // Called app's telemetry records the call attributed to the calling app.
    let owner_ctx = World::ctx(sb.tenant, sb.owner);
    let logs = w
        .state
        .services
        .telemetry
        .search_logs(&w.state.services, &owner_ctx, sb.app, LogQuery::default())
        .await
        .unwrap();
    let entry = logs
        .items
        .iter()
        .find(|l| {
            l.origin == LogOrigin::Platform
                && l.fields.get(ATTR_ACTOR) == Some(&StoredValue::Text(format!("app:{}", sa.app.0)))
        })
        .expect("expected platform telemetry log attributed to calling app");
    assert_eq!(
        entry.fields.get(ATTR_CALLER_APP),
        Some(&StoredValue::Text(sa.app.0.to_string()))
    );
    assert_eq!(
        entry.fields.get(ATTR_API),
        Some(&StoredValue::Text("api".into()))
    );

    // Wrong API name or unknown binding -> 403, called app gets no hit.
    let hits_before = echo.hits();
    for bad_host in [
        format!("orders.other.{INTERNAL_HOST}"),
        format!("ghost.api.{INTERNAL_HOST}"),
    ] {
        let r = w
            .send(
                Req::get(&bad_host, "/items")
                    .header("Authorization", &format!("Bearer {}", wt.expose())),
            )
            .await
            .unwrap();
        refused_with(&r, 403, "permission_denied", &bad_host);
    }
    assert_eq!(echo.hits(), hits_before);

    // Deleting the SpiceDB app_api_scope#consumer tuple blocks calls immediately.
    w.state
        .services
        .authz
        .write(vec![ruum_core::authz::RelationshipUpdate::Delete(
            ruum_core::apps::bindings::api_scope_consumer_tuple(sb.app, "api", "read", sa.app.0),
        )])
        .await
        .unwrap();
    let r = w
        .send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {}", wt.expose())))
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "missing app_api_scope tuple");
    assert_eq!(echo.hits(), hits_before);

    // Restoring tuple works again; dropping binding on live publish revokes permanently.
    w.state
        .services
        .authz
        .write(vec![ruum_core::authz::RelationshipUpdate::Touch(
            ruum_core::apps::bindings::api_scope_consumer_tuple(sb.app, "api", "read", sa.app.0),
        )])
        .await
        .unwrap();
    let ok = w
        .send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {}", wt.expose())))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);

    let owner = World::ctx(sa.tenant, sa.owner);
    let plain = w
        .deploy(&owner, sa.app, &manifest(&[], ""), None)
        .await
        .unwrap();
    let new_live = w.publish(&owner, sa.app, plain).await.unwrap();
    let new_wt = w.token_for(&sa, new_live, Env::Live);
    let hits_after_revoke = echo.hits();
    let r = w
        .send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {new_wt}")))
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "revoked API binding");
    assert_eq!(echo.hits(), hits_after_revoke);

    // Expired workload token is refused 401.
    let mut expired_claims = w.issuer.claims(&ruum_core::runtime::WorkloadIdentity {
        tenant: sa.tenant,
        app: sa.app,
        deployment: new_live,
        environment: ruum_core::runtime::Environment::Live,
    });
    expired_claims.iat -= 1800;
    expired_claims.nbf -= 1800;
    expired_claims.exp -= 1800;
    let expired = w.issuer.sign(&expired_claims).unwrap();
    let r = w
        .send(
            Req::get(&host, "/items")
                .header("Authorization", &format!("Bearer {}", expired.expose())),
        )
        .await
        .unwrap();
    refused_with(&r, 401, "unauthenticated", "expired workload token");
    assert_eq!(echo.hits(), hits_after_revoke);
}

/// Cards B-3b + G-3: internal gateway refuses a delegated call when the binding lacks
/// `delegate: true` or when the user does not hold `use` on the called app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_gateway_enforces_delegation_flag_and_user_right() {
    use ruum_testkit::gateway::Echo;

    let w = World::new().await.unwrap();
    let echo = Echo::start().await;
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &echo.url).await.unwrap();
    let a = w
        .seed_app(
            "acme",
            "garden",
            &[
                file("doc", true),
                Binding {
                    name: "orders".into(),
                    kind: BindingKind::App {
                        app_slug: "orchard".into(),
                        api: "api".into(),
                        tenant_slug: None,
                    },
                    on_behalf_of_user: false,
                    delegate: false,
                },
                Binding {
                    name: "delegated_orders".into(),
                    kind: BindingKind::App {
                        app_slug: "orchard".into(),
                        api: "api".into(),
                        tenant_slug: None,
                    },
                    on_behalf_of_user: false,
                    delegate: true,
                },
            ],
        )
        .await
        .unwrap();
    let sa = w.seed(&a).unwrap();
    let sb = w.seed(&b).unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();

    // Create a guest who has Edit on A only (NO `use` on B).
    let guest = w.person("a-only").await.unwrap();
    w.state
        .services
        .tenants
        .add_guest_from_email_grant(sa.tenant, guest, json!({ "via": "b3b" }))
        .await
        .unwrap();
    w.grant(guest, sa.app, Role::Edit).await.unwrap();
    let ut = w
        .user_token_of(&sa, Env::Live, guest, "user")
        .await
        .unwrap();
    let ex = w.exchange(wt.expose(), ut.expose()).await.unwrap();
    assert_eq!(ex.status, 200, "{}", ex.text());
    let dt = ex.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Non-delegated binding (`orders`) refuses delegated token (403).
    let r = w
        .send(
            Req::get(&format!("orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {dt}")),
        )
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "non-delegate binding");
    assert_eq!(echo.hits(), 0);

    // Delegated binding (`delegated_orders`) refuses when user lacks `use` on B (403).
    let r = w
        .send(
            Req::get(&format!("delegated_orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {dt}")),
        )
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "user lacks use on called app");
    assert_eq!(echo.hits(), 0);

    // Granting `view` (which gives `use`) on B allows the delegated call with pairwise on_behalf_of.
    w.grant(guest, sb.app, Role::View).await.unwrap();
    let ok = w
        .send(
            Req::get(&format!("delegated_orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {dt}")),
        )
        .await
        .unwrap();
    assert_eq!(ok.status, 200, "{}", ok.text());
    let seen = echo.seen();
    let ru = seen.last().unwrap().header_all("ruum-user");
    let (_, claims) = decode_unverified(ru[0]).unwrap();
    assert_eq!(claims["actor"], "app");
    assert_eq!(claims["on_behalf_of"], w.subject(&sb, guest).await.unwrap());
    assert_eq!(claims["chain"], json!([format!("app:{}", sa.app.0)]));
}

/// The `app:<id>` binding to `orchard`'s API `api` named `name`, with `delegate`.
fn api_binding(name: &str, delegate: bool) -> Binding {
    Binding {
        name: name.into(),
        kind: BindingKind::App {
            app_slug: "orchard".into(),
            api: "api".into(),
            tenant_slug: None,
        },
        on_behalf_of_user: false,
        delegate,
    }
}

/// Review of B-3b, required change 4 (Kimi finding 7): a delegated token that carries an agent
/// never reaches another app, neither through the internal gateway nor as an `app_binding`
/// token, although the agent is the user's own, its scope allows `manage`, and the user may use
/// the called app. The same user without the agent passes (the control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delegation_that_carries_an_agent_never_calls_another_app() {
    use ruum_testkit::gateway::Echo;

    let w = World::new().await.unwrap();
    let echo = Echo::start().await;
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &echo.url).await.unwrap();
    let a = w
        .seed_app(
            "acme",
            "garden",
            &[file("doc", true), api_binding("delegated_orders", true)],
        )
        .await
        .unwrap();
    let sa = w.seed(&a).unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();
    // acme's owner (manage on every app of acme: `use` on orchard). An owner, not a guest: a
    // tenant may refuse guests' agents.
    let v = sa.owner;
    // The DNS form of the address (`-` for `_`), as the app's variable names it.
    let host = format!("delegated-orders.api.{INTERNAL_HOST}");
    let delegated = |ut: String| {
        let w = &w;
        let wt = wt.expose().to_string();
        async move {
            let ex = w.exchange(&wt, &ut).await.unwrap();
            assert_eq!(ex.status, 200, "{}", ex.text());
            ex.json().unwrap()["access_token"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };

    // The control: the user's own delegated token calls orchard and gets a binding token.
    let ut = w.user_token_of(&sa, Env::Live, v, "user").await.unwrap();
    let dt = delegated(ut.expose().to_string()).await;
    let ok = w
        .send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {dt}")))
        .await
        .unwrap();
    assert_eq!(ok.status, 200, "{}", ok.text());
    let ok = w
        .send(
            Req::post(INTERNAL_HOST, "/v1/bindings/delegated_orders/token")
                .header("Authorization", &format!("Bearer {dt}")),
        )
        .await
        .unwrap();
    assert_eq!(ok.status, 200, "{}", ok.text());
    let hits = echo.hits();

    let agent_ut = agent_user_token(&w, &sa, v).await;
    let agent_dt = delegated(agent_ut).await;
    let (_, dclaims) = decode_unverified(&agent_dt).unwrap();
    assert!(
        dclaims.get("agent").is_some_and(|a| !a.is_null()),
        "the delegated token carries no agent: {dclaims}"
    );
    let r = w
        .send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {agent_dt}")))
        .await
        .unwrap();
    refused_with(
        &r,
        403,
        "permission_denied",
        "an internal call with an agent",
    );
    let r = w
        .send(
            Req::post(INTERNAL_HOST, "/v1/bindings/delegated_orders/token")
                .header("Authorization", &format!("Bearer {agent_dt}")),
        )
        .await
        .unwrap();
    refused_with(
        &r,
        403,
        "permission_denied",
        "a binding token with an agent",
    );
    assert_eq!(echo.hits(), hits, "orchard got a call with an agent");
}

/// Review of B-3b, required change 2: the core counts the app-to-app checks of each calling
/// principal. Over the rate, the internal gateway and `issueBindingToken` answer `429` with
/// `Retry-After`, and the called app gets nothing; another caller (the preview) still passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_to_app_checks_are_rate_limited_per_caller() {
    use ruum_testkit::gateway::Echo;

    let w = World::new().await.unwrap();
    let echo = Echo::start().await;
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &echo.url).await.unwrap();
    let a = w
        .seed_app("acme", "garden", &[api_binding("orders", false)])
        .await
        .unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();
    let pt = w.workload_token(&a, Env::Preview).await.unwrap();
    let host = format!("orders.api.{INTERNAL_HOST}");
    w.state.services.app_calls.set_limit(2);
    let call = |t: String| {
        let w = &w;
        let host = host.clone();
        async move {
            w.send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {t}")))
                .await
                .unwrap()
        }
    };
    for i in 0..2 {
        let r = call(wt.expose().to_string()).await;
        assert_eq!(r.status, 200, "call {i}: {}", r.text());
    }
    let hits = echo.hits();
    let r = call(wt.expose().to_string()).await;
    refused_with(&r, 429, "rate_limited", "the third call in a minute");
    let retry: Vec<u64> = r
        .headers_all("retry-after")
        .iter()
        .filter_map(|v| v.parse().ok())
        .collect();
    assert!(
        retry.len() == 1 && (1..=60).contains(&retry[0]),
        "Retry-After: {retry:?}"
    );
    let r = w
        .send(
            Req::post(INTERNAL_HOST, "/v1/bindings/orders/token")
                .header("Authorization", &format!("Bearer {}", wt.expose())),
        )
        .await
        .unwrap();
    refused_with(&r, 429, "rate_limited", "a binding token over the rate");
    assert_eq!(echo.hits(), hits, "a call over the rate reached orchard");
    // The preview is another principal with its own count.
    let r = call(pt.expose().to_string()).await;
    assert_eq!(r.status, 200, "the preview: {}", r.text());
}

/// Kimi review of B-3b, finding 2: a running preview's calls use the called app's live
/// `preview_scopes` at each call. When orchard publishes a manifest that drops `read` from its
/// `preview_scopes` (but keeps it in `scopes`), garden's preview can no longer call orchard or
/// get a binding token for `read`; garden's live app still can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narrowed_preview_scopes_stop_running_previews_at_once() {
    use ruum_testkit::gateway::Echo;

    let w = World::new().await.unwrap();
    let echo = Echo::start().await;
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &echo.url).await.unwrap();
    let sb = w.seed(&b).unwrap();
    let a = w
        .seed_app("acme", "garden", &[api_binding("orders", false)])
        .await
        .unwrap();
    let wt = w.workload_token(&a, Env::Live).await.unwrap();
    let pt = w.workload_token(&a, Env::Preview).await.unwrap();
    let host = format!("orders.api.{INTERNAL_HOST}");
    let call = |t: String| {
        let w = &w;
        let host = host.clone();
        async move {
            w.send(Req::get(&host, "/items").header("Authorization", &format!("Bearer {t}")))
                .await
                .unwrap()
        }
    };
    let token = |t: String| {
        let w = &w;
        async move {
            w.send(
                Req::post(INTERNAL_HOST, "/v1/bindings/orders/token")
                    .header("Authorization", &format!("Bearer {t}"))
                    .json(&json!({ "scopes": ["read"] })),
            )
            .await
            .unwrap()
        }
    };
    let r = call(pt.expose().to_string()).await;
    assert_eq!(r.status, 200, "the preview before: {}", r.text());
    let issued = token(pt.expose().to_string()).await;
    assert_eq!(issued.status, 200, "{}", issued.text());
    let preview_bt = issued.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    // orchard keeps `read` in `scopes` but allows previews only `write`.
    let owner = World::ctx(sb.tenant, sb.owner);
    let narrowed = manifest(
        &[],
        "apis:\n  api:\n    visibility: external\n    protocol: http\n    spec: events.yaml\n    \
         scopes: [\"read\", \"write\"]\n    preview_scopes: [\"write\"]\n",
    );
    let d = w.deploy(&owner, sb.app, &narrowed, None).await.unwrap();
    w.publish(&owner, sb.app, d).await.unwrap();

    let hits = echo.hits();
    let r = call(pt.expose().to_string()).await;
    refused_with(
        &r,
        403,
        "permission_denied",
        "the preview after the narrowing",
    );
    let r = token(pt.expose().to_string()).await;
    refused_with(&r, 403, "permission_denied", "a preview binding token");
    assert_eq!(echo.hits(), hits, "orchard got a preview call");
    // A token issued to the preview before the narrowing stops at the app gateway's check too.
    let checked = ruum_core::apps::runtime_api::RuntimeApiService::new(&w.state.services)
        .verify_gateway_binding_token(sb.tenant, sb.app, &preview_bt, false)
        .await
        .unwrap();
    assert_eq!(
        checked,
        ruum_core::identity::app_sign_in::wire::AppBindingAnswer::Forbidden,
        "a preview token issued before the narrowing"
    );
    let r = call(wt.expose().to_string()).await;
    assert_eq!(r.status, 200, "the live app after: {}", r.text());
    assert_eq!(token(wt.expose().to_string()).await.status, 200);
}

/// Card RT-SEC (backlog T-275): `peer/tenant`, the one internal route without a token, is on the
/// core's listener of its own, not on the internal listener that the edge and the gateway reach.
/// The runtime API asks it there, and falls back to the internal listener of a core of the
/// release before (a deploy or a rollback), so the per-tenant connection share keeps working.
#[tokio::test]
async fn peer_tenant_is_only_on_its_own_listener() {
    use ruum_core::apps::runtime_api::wire::{PREFIX, PeerTenantQuery};
    use ruum_runtime_api::core_api::{CoreApi, HttpCore};
    let w = World::new().await.unwrap();
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let sa = w.seed(&a).unwrap();
    let peer: IpAddr = "10.9.8.7".parse().unwrap();
    w.book.record(
        peer,
        World::identity(&sa, Env::Live),
        InstanceId(Uuid::now_v7()),
    );
    let q = PeerTenantQuery { peer };
    // Whoever reaches the internal listener (the edge, the gateway) finds no such route.
    let r = w
        .http
        .post(format!("http://{}{PREFIX}/peer/tenant", w.internal))
        .json(&q)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        404,
        "peer/tenant on the internal listener"
    );
    // The runtime API asks the listener of its own.
    let core = HttpCore::new(&format!("http://{}", w.internal))
        .unwrap()
        .with_peer_tenant_url(&format!("http://{}", w.peer_tenant));
    assert_eq!(core.peer_tenant(&q).await.unwrap().tenant, Some(sa.tenant));
    // Without it, the internal listener does not answer the route.
    let only_internal = HttpCore::new(&format!("http://{}", w.internal)).unwrap();
    assert!(only_internal.peer_tenant(&q).await.is_err());
    // A core of the release before serves the route on its internal listener only: the runtime
    // API's own listener address does not answer, and it asks the internal one.
    let old_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old = old_l.local_addr().unwrap();
    let old_router = ruum_api::internal::router(
        w.state.clone(),
        ruum_api::internal::TlsAskConfig::for_content_url("https://content.ruumapps.net", 20),
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(old_l, old_router.into_make_service()).await;
    });
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nobody = closed.local_addr().unwrap();
    drop(closed);
    let fallback = HttpCore::new(&format!("http://{old}"))
        .unwrap()
        .with_peer_tenant_url(&format!("http://{nobody}"));
    assert_eq!(
        fallback.peer_tenant(&q).await.unwrap().tenant,
        Some(sa.tenant)
    );
    task.abort();
}

/// Card RT-SEC (backlog T-276): in a key rotation the core that answers can sign with another
/// key than the one that made the app's token. With the published key set a whole request passes
/// (the runtime API's check, the core's `/peer` and its content routes), also with a delegated
/// token; a core with its own key only refuses the same token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_that_signs_with_another_key_accepts_the_published_keys() {
    use ruum_core::apps::key_files::SharedKeys;
    use ruum_core::apps::runtime_tokens::KeySet;
    use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
    for published in [true, false] {
        // The world's tokens come from the first key; the core gets another one.
        let tweak: Tweak = Arc::new(move |s: &mut ruum_core::Services| {
            let old = s.workload_tokens.clone().expect("the world's issuer");
            let mut core = WorkloadTokenIssuer::generate(old.issuer());
            if published {
                let set = KeySet::from_jwks(&old.jwks()).unwrap();
                core = core.with_published(Arc::new(SharedKeys::new(set)));
            }
            s.workload_tokens = Some(Arc::new(core));
        });
        let w = World::with_services(Opts::default(), Some(tweak))
            .await
            .unwrap();
        let app = w
            .seed_app("acme", "garden", &[file("doc", false)])
            .await
            .unwrap();
        let wt = w.workload_token(&app, Env::Live).await.unwrap();
        let r = content(&w, &node(&app, "doc"), wt.expose()).await;
        if published {
            assert_eq!(r.status, 200, "published: {}", r.text());
        } else {
            // The core refuses the token at `/peer`; the runtime API then answers `503`.
            refused_with(&r, 503, "unavailable", "the own key only");
        }
    }
}

/// Card RT-SEC (Kimi review of RT-SEC, finding 1): while a runtime API from before the
/// `peer/tenant` listener runs next to a new core, the deploy keeps the route on the core's
/// internal listener (`RUUM_PEER_TENANT_ALSO_INTERNAL`, `ruum_api::internal::router`). The old
/// runtime API (one that knows the internal listener only) then finds each sandbox's tenant, so
/// one tenant's connections never use up another tenant's share.
#[tokio::test]
async fn an_older_runtime_api_keeps_the_tenant_shares_during_a_deploy() {
    use ruum_core::apps::runtime_api::wire::PeerTenantQuery;
    use ruum_runtime_api::core_api::{CoreApi, HttpCore};
    let w = World::new().await.unwrap();
    let mut seen = Vec::new();
    for (tenant, peer) in [("acme", "10.9.8.7"), ("globex", "10.9.8.8")] {
        let a = w.seed_app(tenant, "garden", &[]).await.unwrap();
        let s = w.seed(&a).unwrap();
        let peer: IpAddr = peer.parse().unwrap();
        w.book.record(
            peer,
            World::identity(&s, Env::Live),
            InstanceId(Uuid::now_v7()),
        );
        seen.push((peer, s.tenant));
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let both = l.local_addr().unwrap();
    let router = ruum_api::internal::router(
        w.state.clone(),
        ruum_api::internal::TlsAskConfig::for_content_url("https://content.ruumapps.net", 20),
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(l, router.into_make_service()).await;
    });
    let older = HttpCore::new(&format!("http://{both}")).unwrap();
    for (peer, tenant) in seen {
        assert_eq!(
            older
                .peer_tenant(&PeerTenantQuery { peer })
                .await
                .unwrap()
                .tenant,
            Some(tenant),
            "each sandbox counts in its own tenant's share"
        );
    }
    task.abort();
}
