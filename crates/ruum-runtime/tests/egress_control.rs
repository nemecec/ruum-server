//! The server's side of the egress control port (card EGRESS-1) against real proxies
//! (`ruum_egress::start`) with the certificates of `deploy/staging/egress-control-certs.sh`
//! (needs `openssl`). Two proxies stand for the two of a rollout.

use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::{Environment, SecretValue, WorkloadIdentity};
use ruum_core::usage::runtime::EgressProxies;
use ruum_egress::config::{Config, ControlAddr};
use ruum_egress::policy::EgressPolicy;
use ruum_egress::proxy::TracingLog;
use ruum_egress::resolver::SystemResolver;
use ruum_egress::{Options, Running, start};
use ruum_runtime::{EgressNetwork, EgressRegistry, TlsEgressRegistry};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOKEN: &str = "egress-control-test-token-0123456789abcdef";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        let d = std::env::temp_dir().join(format!("ruum-egc-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&d).unwrap();
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/staging/egress-control-certs.sh"
        );
        let done = std::process::Command::new("bash")
            .arg(script)
            .arg(&d)
            .status();
        assert!(done.unwrap().success(), "egress-control-certs.sh");
        std::fs::write(d.join("token"), TOKEN).unwrap();
        Dir(d)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.0.join(name)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn proxy(dir: &Path, control: SocketAddr) -> std::io::Result<Running> {
    let file = |n: &str| dir.join(n).display().to_string();
    let mut config = Config::from_vars(|n| {
        Some(match n {
            "RUUM_EGRESS_LISTEN" => "127.0.0.1:1".to_owned(),
            "RUUM_EGRESS_CONTROL" => "tls://127.0.0.1:2".to_owned(),
            "RUUM_EGRESS_CONTROL_TOKEN_FILE" => file("token"),
            "RUUM_EGRESS_CONTROL_CERT_FILE" | "RUUM_EGRESS_CONTROL_KEY_FILE" => file("proxy.pem"),
            "RUUM_EGRESS_CONTROL_CLIENT_CA_FILE" => file("ca.pem"),
            "RUUM_EGRESS_DEV" => "1".to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    config.listen.set_port(0);
    config.control = ControlAddr::Tls(control);
    let opts = Options::new(Arc::new(SystemResolver), Arc::new(TracingLog));
    start(config, opts).await
}

fn control(p: &Running) -> SocketAddr {
    match p.control {
        ControlAddr::Tls(at) => at,
        _ => panic!("not TLS"),
    }
}

fn registry(dir: &Dir, at: String) -> TlsEgressRegistry {
    let token = SecretValue::new(TOKEN);
    TlsEgressRegistry::new(&at, token, &dir.read("ca.pem"), &dir.read("client.pem")).unwrap()
}

fn network(pod: &str, address: &str) -> EgressNetwork {
    EgressNetwork {
        network: pod.to_owned(),
        subnet: format!("{address}/32"),
        identity: WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Live,
        },
        allow: Some(vec!["registry.npmjs.org".into()]),
        credential: Some(ruum_runtime::EgressCredential::random()),
    }
}

/// Every proxy behind the name gets every registration, a removal keeps to the tenant, and a
/// proxy that starts is noticed once.
#[tokio::test]
async fn every_proxy_has_every_registration() {
    let dir = Dir::new();
    let any = || "127.0.0.1:0".parse().unwrap();
    let (a, b) = (
        proxy(&dir.0, any()).await.unwrap(),
        proxy(&dir.0, any()).await.unwrap(),
    );
    let r = registry(&dir, format!("{},{}", control(&a), control(&b)));
    assert!(r.restarted().await, "the first look");
    assert!(!r.restarted().await, "the same proxies");
    let n = network("pod-1", "10.9.0.1");
    r.register(&n).await.unwrap();
    let source: IpAddr = "10.9.0.1".parse().unwrap();
    for (p, name) in [(&a, "a"), (&b, "b")] {
        let who = p
            .policy
            .identify(source)
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(who.identity.tenant, n.identity.tenant.0);
        let digest: String = who
            .credential
            .expect("a credential")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(Some(digest), n.credential.as_ref().map(|c| c.sha256()));
    }
    // Another tenant's removal: nothing of it is there, and nothing goes.
    r.unregister("pod-1", Some(TenantId::new())).await.unwrap();
    assert_eq!((a.policy.registered(), b.policy.registered()), (1, 1));

    // One proxy ends: the other goes on, and the one that takes its place is noticed.
    let place = control(&b);
    b.abort();
    drop(b);
    let again = loop {
        match proxy(&dir.0, place).await {
            Ok(p) => break p,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    };
    assert!(r.restarted().await, "a new proxy");
    r.register(&n).await.unwrap();
    assert_eq!(again.policy.registered(), 1);
    r.unregister("pod-1", Some(n.identity.tenant))
        .await
        .unwrap();
    assert_eq!((a.policy.registered(), again.policy.registered()), (0, 0));

    again.abort();
    a.abort();
}

/// Each proxy gives its own batches of byte counters, and a batch is confirmed only there
/// (cards I-8 and EGRESS-1).
#[tokio::test]
async fn every_proxy_gives_its_own_counters() {
    let dir = Dir::new();
    let any = || "127.0.0.1:0".parse().unwrap();
    let (a, b) = (
        proxy(&dir.0, any()).await.unwrap(),
        proxy(&dir.0, any()).await.unwrap(),
    );
    let r = registry(&dir, format!("{},{}", control(&a), control(&b)));
    let id = network("pod-1", "10.9.0.1").identity;
    let at_proxy = ruum_egress::api::WorkloadIdentity {
        tenant: id.tenant.0,
        app: id.app.0,
        deployment: id.deployment,
        environment: ruum_egress::api::Environment::Live,
    };
    a.usage.add_bytes(&at_proxy, 1, 2);
    b.usage.add_bytes(&at_proxy, 30, 10);
    let mut sums = Vec::new();
    for p in r.proxies().await.unwrap() {
        let batch = p.next(None).await.unwrap();
        assert_eq!(p.next(None).await.unwrap(), batch, "until it is confirmed");
        assert!(batch.hours.iter().all(|h| h.identity == id));
        sums.push(batch.hours.iter().map(|h| h.bytes).sum::<i64>());
        let after = p.next(Some(batch.id)).await.unwrap();
        assert!(after.hours.is_empty());
    }
    sums.sort_unstable();
    assert_eq!(sums, [3, 40]);
    a.abort();
    b.abort();
}

/// A proxy that stops says so, and its last counters are taken before it ends.
#[tokio::test]
async fn the_last_counters_of_a_proxy_that_stops_are_taken() {
    let dir = Dir::new();
    let any = || "127.0.0.1:0".parse().unwrap();
    let (a, mut b) = (
        proxy(&dir.0, any()).await.unwrap(),
        proxy(&dir.0, any()).await.unwrap(),
    );
    let r = registry(&dir, format!("{},{}", control(&a), control(&b)));
    assert!(r.stopping().await.unwrap().is_empty());
    let id = network("pod-1", "10.9.0.1").identity;
    let at_proxy = ruum_egress::api::WorkloadIdentity {
        tenant: id.tenant.0,
        app: id.app.0,
        deployment: id.deployment,
        environment: ruum_egress::api::Environment::Live,
    };
    a.usage.add_bytes(&at_proxy, 1, 2);
    b.usage.add_bytes(&at_proxy, 30, 10);
    let stopping = tokio::spawn(async move {
        let taken = b.stop(std::time::Duration::from_secs(20)).await;
        b.abort();
        taken
    });
    let last = loop {
        if let Some(p) = r.stopping().await.unwrap().pop() {
            break p;
        }
    };
    let batch = last.next(None).await.unwrap();
    assert_eq!(batch.hours.iter().map(|h| h.bytes).sum::<i64>(), 40);
    assert!(!stopping.is_finished(), "nobody has confirmed the batch");
    last.next(Some(batch.id)).await.unwrap();
    assert!(stopping.await.unwrap(), "every counter is taken");
    a.abort();
}

/// A proxy that is away: the call says so when nobody took it, and in time.
#[tokio::test]
async fn a_missing_proxy_is_an_error() {
    let dir = Dir::new();
    let r = registry(&dir, "127.0.0.1:9".to_owned());
    let e = r.register(&network("p", "10.9.0.2")).await.unwrap_err();
    assert_eq!(e.code(), "runtime_unavailable");
    let e = r.unregister("p", Some(TenantId::new())).await.unwrap_err();
    assert_eq!(e.code(), "runtime_unavailable");
    assert!(!r.restarted().await);
}

/// A proxy with certificates of another authority is not the proxy.
#[tokio::test]
async fn a_foreign_proxy_gets_nothing() {
    let (dir, other) = (Dir::new(), Dir::new());
    let p = proxy(&other.0, "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let r = registry(&dir, control(&p).to_string());
    let e = r.register(&network("p", "10.9.0.3")).await.unwrap_err();
    assert_eq!(e.code(), "runtime_unavailable");
    assert_eq!(p.policy.registered(), 0);
    p.abort();
}
