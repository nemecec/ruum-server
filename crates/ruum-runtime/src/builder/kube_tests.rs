//! The Kubernetes builder (card I6-13) against a small fake API server: the pod's shape, the
//! build channel's rules (token, address, once, cap), every way a build pod ends, and the
//! cleanup. A test "kubelet" plays the pod: it reads the token and the channel from the pod's
//! environment, as the pod's program does, and calls the channel. The image assembly and push
//! are the Docker builder's (tested in `tests/build.rs`); here the registry is unreachable, so a
//! build whose output arrived ends at the registry.

use super::*;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::{Environment, Limits, MemoryUsage};

const POD_IP: &str = "10.0.0.9";

#[derive(Default)]
struct Fake {
    pods: Mutex<HashMap<String, Value>>,
    deleted: Mutex<Vec<String>>,
    log: Mutex<String>,
    /// The pods created so far: the n-th pod gets the address `10.0.0.(9 + n)`.
    created: std::sync::atomic::AtomicU8,
}

type S = Arc<Fake>;

async fn create(State(f): State<S>, axum::Json(mut pod): axum::Json<Value>) -> impl IntoResponse {
    let name = pod["metadata"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let n = f.created.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let ip = format!("10.0.0.{}", 9 + n);
    pod["status"] = json!({ "phase": "Pending", "podIP": ip });
    pod["metadata"]["creationTimestamp"] = json!("2026-01-01T00:00:00Z");
    f.pods.lock().unwrap().insert(name, pod.clone());
    (StatusCode::CREATED, axum::Json(pod))
}

async fn list(State(f): State<S>) -> impl IntoResponse {
    let items: Vec<Value> = f.pods.lock().unwrap().values().cloned().collect();
    axum::Json(json!({ "items": items }))
}

async fn one(State(f): State<S>, Path(name): Path<String>) -> axum::response::Response {
    match f.pods.lock().unwrap().get(&name) {
        Some(p) => axum::Json(p.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn delete(State(f): State<S>, Path(name): Path<String>) -> impl IntoResponse {
    f.pods.lock().unwrap().remove(&name);
    f.deleted.lock().unwrap().push(name);
    StatusCode::OK
}

async fn log(State(f): State<S>) -> impl IntoResponse {
    f.log.lock().unwrap().clone()
}

async fn fake() -> (Arc<Fake>, String) {
    let f = Arc::new(Fake::default());
    let base = "/api/v1/namespaces/ruum-builds/pods";
    let app = Router::new()
        .route(base, post(create).get(list))
        .route(&format!("{base}/{{name}}"), get(one).delete(delete))
        .route(&format!("{base}/{{name}}/log"), get(log))
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (f, format!("http://{addr}"))
}

fn cfg(api: &str) -> KubeBuilderConfig {
    let mut c = KubeBuilderConfig::new(
        api,
        "registry.ruum.internal:5000",
        // Nothing listens here: a build whose output arrived ends at the registry.
        "http://127.0.0.1:9",
        "10.0.0.2",
        8092,
        ChannelTls {
            cert_der: vec![0x30, 0x03, 0x02, 0x01, 0x01],
            pin: format!("sha256:{}", "1".repeat(64)),
        },
    );
    c.egress_proxy = Some(SharedService {
        address: "10.0.0.3".into(),
        alias: "ruum-egress".into(),
        port: 3128,
    });
    c
}

fn input(archive: Bytes) -> BuildInput {
    BuildInput {
        identity: WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Preview,
        },
        runtime: "node22".into(),
        archive,
        limits: Limits {
            cpu_millis: 1000,
            memory_bytes: 512 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        timeout: Duration::from_secs(20),
    }
}

/// A tar archive with `app.yaml` (node22) and one file.
fn archive(build: Option<&str>) -> Bytes {
    let mut w = oci::TarWriter::new();
    let mut yaml = "runtime: node22\nstart: node server.js\n".to_owned();
    if let Some(b) = build {
        yaml.push_str(&format!("build: {b}\n"));
    }
    w.file(b"app.yaml", 0o644, yaml.as_bytes());
    w.file(b"server.js", 0o644, b"console.log('hi')\n");
    Bytes::from(w.finish())
}

fn env_of(pod: &Value, name: &str) -> Option<String> {
    pod["spec"]["containers"][0]["env"]
        .as_array()?
        .iter()
        .find(|e| e["name"] == name)
        .and_then(|e| e["value"].as_str())
        .map(str::to_owned)
}

/// Waits for the build pod; its build ID and token.
async fn wait_pod(f: &Fake) -> (String, String, Value) {
    for _ in 0..200 {
        if let Some(p) = f.pods.lock().unwrap().values().next().cloned() {
            let build = p["metadata"]["labels"][LABEL_BUILD]
                .as_str()
                .unwrap()
                .to_owned();
            let token = env_of(&p, "RUUM_BUILD_TOKEN").unwrap();
            return (build, token, p);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no build pod");
}

/// Waits for a build pod other than `seen`; its build ID, token and address.
async fn wait_other_pod(f: &Fake, seen: &[&str]) -> (String, String, IpAddr) {
    for _ in 0..200 {
        let found = f
            .pods
            .lock()
            .unwrap()
            .values()
            .find(|p| {
                let b = p["metadata"]["labels"][LABEL_BUILD].as_str().unwrap();
                !seen.contains(&b)
            })
            .cloned();
        if let Some(p) = found {
            let build = p["metadata"]["labels"][LABEL_BUILD]
                .as_str()
                .unwrap()
                .to_owned();
            let token = env_of(&p, "RUUM_BUILD_TOKEN").unwrap();
            let ip = p["status"]["podIP"].as_str().unwrap().parse().unwrap();
            return (build, token, ip);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no other build pod");
}

fn set_status(f: &Fake, status: Value) {
    for p in f.pods.lock().unwrap().values_mut() {
        p["status"] = status.clone();
    }
}

fn ip() -> IpAddr {
    POD_IP.parse().unwrap()
}

fn builder(c: KubeBuilderConfig) -> Arc<KubeBuilder> {
    Arc::new(KubeBuilder::new(c, Arc::new(MemoryUsage::new()), Arc::new(crate::NoEgress)).unwrap())
}

fn chunks(data: Vec<u8>) -> futures::stream::Iter<std::vec::IntoIter<Result<Bytes, String>>> {
    futures::stream::iter(
        data.chunks(1000)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn the_build_pod_is_a_restricted_gvisor_pod_with_a_fixed_environment() {
    let (f, api) = fake().await;
    let b = builder(cfg(&api));
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(Some("npm run build")))).await })
    };
    let (_, token, pod) = wait_pod(&f).await;
    let spec = &pod["spec"];
    assert_eq!(spec["runtimeClassName"], "gvisor");
    assert_eq!(spec["serviceAccountName"], SERVICE_ACCOUNT);
    assert_eq!(spec["automountServiceAccountToken"], false);
    assert_eq!(spec["enableServiceLinks"], false);
    assert_eq!(spec["hostNetwork"], false);
    assert_eq!(spec["restartPolicy"], "Never");
    assert_eq!(spec["activeDeadlineSeconds"], 20);
    assert_eq!(spec["dnsPolicy"], "None");
    assert_eq!(spec["hostAliases"][0]["hostnames"][0], "ruum-egress");
    assert_eq!(spec["hostAliases"][0]["ip"], "10.0.0.3");
    let c = &spec["containers"][0];
    assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
    assert_eq!(c["securityContext"]["allowPrivilegeEscalation"], false);
    assert_eq!(c["securityContext"]["runAsUser"], BUILD_UID);
    assert_eq!(c["securityContext"]["capabilities"]["drop"][0], "ALL");
    assert_eq!(c["resources"]["limits"], c["resources"]["requests"]);
    assert_eq!(c["resources"]["limits"]["cpu"], "1000m");
    // Node.js with the fixed program, under the file size limit (card SBX-2: 64 MiB of disk is
    // 131072 blocks of 512 bytes).
    assert_eq!(
        c["command"],
        json!([
            "sh",
            "-c",
            "ulimit -f 131072 && exec node -e \"$1\"",
            "ruum-build",
            BUILD_SCRIPT
        ])
    );
    assert_eq!(
        c["resources"]["limits"]["ephemeral-storage"],
        (2 * 64 * 1024 * 1024u64 + LOG_ROOM).to_string()
    );
    assert!(
        c["image"]
            .as_str()
            .unwrap()
            .starts_with("registry.ruum.internal:5000/ruum-base/node22@sha256:")
    );
    // Only emptyDir volumes, each with a size limit; no Secret, no projected token.
    for v in spec["volumes"].as_array().unwrap() {
        assert!(v["emptyDir"]["sizeLimit"].is_string(), "{v}");
        assert!(v.get("secret").is_none() && v.get("projected").is_none());
    }
    // The environment: the fixed names only; the build command as a value, never in the
    // program's text; no valueFrom.
    let names: Vec<String> = c["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert!(e.get("valueFrom").is_none());
            e["name"].as_str().unwrap().to_owned()
        })
        .collect();
    for n in &names {
        assert!(
            [
                "HOME",
                "npm_config_cache",
                "npm_config_registry",
                "npm_config_update_notifier",
                "NODE_OPTIONS",
                "RUUM_BUILD_CHANNEL",
                "RUUM_BUILD_TOKEN",
                "RUUM_BUILD_PIN",
                "RUUM_BUILD_CA",
                "RUUM_BUILD_COMMAND",
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "https_proxy",
                "http_proxy",
                "NO_PROXY",
                "no_proxy",
            ]
            .contains(&n.as_str()),
            "{n}"
        );
    }
    assert_eq!(
        env_of(&pod, "RUUM_BUILD_COMMAND").as_deref(),
        Some("npm run build")
    );
    assert!(!BUILD_SCRIPT.contains("npm run build"));
    assert!(
        env_of(&pod, "RUUM_BUILD_CHANNEL")
            .unwrap()
            .starts_with("https://10.0.0.2:8092/v1/builds/")
    );
    assert!(
        env_of(&pod, "RUUM_BUILD_CA")
            .unwrap()
            .starts_with("-----BEGIN CERTIFICATE-----")
    );
    assert_eq!(token.len(), 64);
    assert!(env_of(&pod, "NO_PROXY").unwrap().contains("10.0.0.2"));
    task.abort();
}

#[tokio::test]
async fn the_channel_gives_the_source_once_to_the_pod_with_the_token_only() {
    let (f, api) = fake().await;
    let b = builder(cfg(&api));
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    let (build, token, _) = wait_pod(&f).await;
    let other: IpAddr = "10.0.0.66".parse().unwrap();
    assert_eq!(
        b.channel_source(&build, "wrong", ip()).await.unwrap_err(),
        ChannelRefusal::Forbidden
    );
    assert_eq!(
        b.channel_source(&build, &token, other).await.unwrap_err(),
        ChannelRefusal::Forbidden,
        "another address with the right token"
    );
    assert_eq!(
        b.channel_source(&uuid::Uuid::now_v7().to_string(), &token, ip())
            .await
            .unwrap_err(),
        ChannelRefusal::NotFound
    );
    let src = b.channel_source(&build, &token, ip()).await.unwrap();
    let out = super::super::output::read_output(src, 1 << 20).unwrap();
    let names: Vec<String> = out
        .entries
        .iter()
        .map(|e| String::from_utf8_lossy(&e.path).into_owned())
        .collect();
    assert!(names.iter().any(|n| n.ends_with("server.js")), "{names:?}");
    assert_eq!(
        b.channel_source(&build, &token, ip()).await.unwrap_err(),
        ChannelRefusal::Conflict,
        "the source is given once"
    );
    // The pod fails: the build fails with the end of its log, the pod is deleted, and the
    // channel forgets the build.
    *f.log.lock().unwrap() = "ruum-build: npm ci\nnpm ERR! the canary failure\n".into();
    set_status(
        &f,
        json!({ "phase": "Failed", "podIP": POD_IP, "containerStatuses": [
            { "state": { "terminated": { "exitCode": 1 } } }
        ] }),
    );
    let err = task.await.unwrap().unwrap_err();
    let RuntimeError::BuildFailed { reason } = &err else {
        panic!("{err:?}");
    };
    assert!(
        reason.contains("code 1") && reason.contains("canary failure"),
        "{reason}"
    );
    assert!(f.pods.lock().unwrap().is_empty());
    assert_eq!(f.deleted.lock().unwrap().len(), 1);
    assert_eq!(
        b.channel_source(&build, &token, ip()).await.unwrap_err(),
        ChannelRefusal::NotFound
    );
}

#[tokio::test]
async fn an_output_over_the_cap_fails_the_build() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.output_max = 4096;
    let b = builder(c);
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    let (build, token, _) = wait_pod(&f).await;
    b.channel_source(&build, &token, ip()).await.unwrap();
    assert_eq!(
        b.channel_output(&build, &token, ip(), chunks(vec![0u8; 10_000]))
            .await
            .unwrap_err(),
        ChannelRefusal::TooLarge
    );
    let err = task.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, RuntimeError::BuildFailed { reason } if reason.contains("over the cap")),
        "{err:?}"
    );
    assert!(f.pods.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_output_arrives_once_and_goes_to_the_assembly() {
    let (f, api) = fake().await;
    let b = builder(cfg(&api));
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    let (build, token, _) = wait_pod(&f).await;
    let src = b.channel_source(&build, &token, ip()).await.unwrap();
    // The output: the source as the pod would send it back.
    assert_eq!(
        b.channel_output(&build, "wrong", ip(), chunks(src.to_vec()))
            .await
            .unwrap_err(),
        ChannelRefusal::Forbidden
    );
    b.channel_output(&build, &token, ip(), chunks(src.to_vec()))
        .await
        .unwrap();
    assert_eq!(
        b.channel_output(&build, &token, ip(), chunks(src.to_vec()))
            .await
            .unwrap_err(),
        ChannelRefusal::Conflict,
        "the output is taken once"
    );
    set_status(&f, json!({ "phase": "Succeeded", "podIP": POD_IP }));
    // The output was read and accepted; the build stops at the (unreachable) registry.
    let err = task.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, RuntimeError::Unavailable { reason } if reason.starts_with("the registry")),
        "the build reached the registry step: {err:?}"
    );
    assert!(f.pods.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_pod_that_cannot_pull_or_runs_too_long_ends_the_build() {
    for (status, want_timeout) in [
        (
            json!({ "phase": "Pending", "podIP": POD_IP, "containerStatuses": [
                { "state": { "waiting": { "reason": "ImagePullBackOff" } } }
            ] }),
            false,
        ),
        (
            json!({ "phase": "Failed", "reason": "DeadlineExceeded", "podIP": POD_IP }),
            true,
        ),
    ] {
        let (f, api) = fake().await;
        let b = builder(cfg(&api));
        let task = {
            let b = b.clone();
            tokio::spawn(async move { b.build(input(archive(None))).await })
        };
        wait_pod(&f).await;
        set_status(&f, status);
        let err = task.await.unwrap().unwrap_err();
        if want_timeout {
            assert_eq!(err, RuntimeError::BuildTimedOut);
        } else {
            assert!(
                matches!(&err, RuntimeError::Unavailable { reason } if reason.contains("ImagePullBackOff")),
                "{err:?}"
            );
        }
        assert!(f.pods.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_dropped_build_deletes_its_pod_and_the_sweep_takes_old_leftovers() {
    let (f, api) = fake().await;
    let b = builder(cfg(&api));
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    let (build, token, _) = wait_pod(&f).await;
    task.abort();
    for _ in 0..100 {
        if f.pods.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        f.pods.lock().unwrap().is_empty(),
        "the drop guard deletes the pod"
    );
    assert_eq!(
        b.channel_source(&build, &token, ip()).await.unwrap_err(),
        ChannelRefusal::NotFound
    );
    // A pod another process left: old enough, it is deleted; a young one stays.
    let mk = |name: &str, created: &str| {
        json!({ "metadata": { "name": name, "creationTimestamp": created,
            "labels": { (crate::LABEL_MANAGED): super::super::MANAGED_BY } } })
    };
    f.pods.lock().unwrap().insert(
        "ruum-b-old".into(),
        mk("ruum-b-old", "2020-01-01T00:00:00Z"),
    );
    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    f.pods
        .lock()
        .unwrap()
        .insert("ruum-b-new".into(), mk("ruum-b-new", &now));
    assert_eq!(b.sweep(Duration::from_secs(3600)).await.unwrap(), 1);
    assert!(f.pods.lock().unwrap().contains_key("ruum-b-new"));
}

/// Two builds of two tenants at the same time (review I6-13, 7): one build's token opens
/// nothing of the other build, also not from the other pod's address, and a refused request
/// uses up neither source nor output.
#[tokio::test]
async fn one_build_cannot_reach_the_channel_of_another_tenants_build() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.max_parallel = 2;
    c.per_tenant = 1;
    let b = builder(c);
    let (in_a, in_b) = (input(archive(None)), input(archive(None)));
    assert_ne!(in_a.identity.tenant, in_b.identity.tenant);
    let task_a = {
        let b = b.clone();
        tokio::spawn(async move { b.build(in_a).await })
    };
    let (build_a, token_a, ip_a) = wait_other_pod(&f, &[]).await;
    let task_b = {
        let b = b.clone();
        tokio::spawn(async move { b.build(in_b).await })
    };
    let (build_b, token_b, ip_b) = wait_other_pod(&f, &[&build_a]).await;
    assert_ne!(ip_a, ip_b);
    let refused = ChannelRefusal::Forbidden;
    // A's token on B's source and output, from either pod's address.
    for peer in [ip_a, ip_b] {
        assert_eq!(
            b.channel_source(&build_b, &token_a, peer)
                .await
                .unwrap_err(),
            refused,
            "A's token on B's source from {peer}"
        );
        assert_eq!(
            b.channel_output(&build_b, &token_a, peer, chunks(vec![1u8; 100]))
                .await
                .unwrap_err(),
            refused,
            "A's token on B's output from {peer}"
        );
    }
    // B's token from A's pod address: on B's build (the wrong address) and on A's build.
    assert_eq!(
        b.channel_source(&build_b, &token_b, ip_a)
            .await
            .unwrap_err(),
        refused,
        "B's own token from A's address"
    );
    assert_eq!(
        b.channel_output(&build_b, &token_b, ip_a, chunks(vec![1u8; 100]))
            .await
            .unwrap_err(),
        refused
    );
    for peer in [ip_a, ip_b] {
        assert_eq!(
            b.channel_source(&build_a, &token_b, peer)
                .await
                .unwrap_err(),
            refused,
            "B's token on A's source from {peer}"
        );
        assert_eq!(
            b.channel_output(&build_a, &token_b, peer, chunks(vec![1u8; 100]))
                .await
                .unwrap_err(),
            refused,
            "B's token on A's output from {peer}"
        );
    }
    // A's own token from B's address.
    assert_eq!(
        b.channel_source(&build_a, &token_a, ip_b)
            .await
            .unwrap_err(),
        refused
    );
    // Nothing was used up: each pod still gets its own source, once.
    b.channel_source(&build_a, &token_a, ip_a).await.unwrap();
    b.channel_source(&build_b, &token_b, ip_b).await.unwrap();
    assert_eq!(
        b.channel_source(&build_a, &token_a, ip_a)
            .await
            .unwrap_err(),
        ChannelRefusal::Conflict
    );
    // Both pods fail: both builds end and their pods are deleted.
    set_status(
        &f,
        json!({ "phase": "Failed", "podIP": POD_IP, "containerStatuses": [
            { "state": { "terminated": { "exitCode": 1 } } }
        ] }),
    );
    for task in [task_a, task_b] {
        let err = task.await.unwrap().unwrap_err();
        assert!(matches!(err, RuntimeError::BuildFailed { .. }), "{err:?}");
    }
    assert!(f.pods.lock().unwrap().is_empty());
}

/// A build waits a bounded time for a build slot, then fails as unavailable without a pod
/// (review I6-13, 1; backlog P-84).
#[tokio::test]
async fn a_build_without_a_free_slot_fails_after_the_slot_wait() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.slot_wait = Duration::from_millis(200);
    let b = builder(c);
    assert_eq!(b.config().max_parallel, 1);
    let task_a = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    wait_other_pod(&f, &[]).await;
    let started = Instant::now();
    let err = b.build(input(archive(None))).await.unwrap_err();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(
        matches!(&err, RuntimeError::Unavailable { reason } if reason == BUILD_SLOTS_BUSY),
        "{err:?}"
    );
    assert_eq!(
        f.created.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the refused build made no pod"
    );
    set_status(
        &f,
        json!({ "phase": "Failed", "podIP": POD_IP, "containerStatuses": [
            { "state": { "terminated": { "exitCode": 1 } } }
        ] }),
    );
    assert!(task_a.await.unwrap().is_err());
    // The slot is free again: the next build gets a pod.
    let task_c = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    wait_other_pod(&f, &[]).await;
    assert_eq!(f.created.load(std::sync::atomic::Ordering::SeqCst), 2);
    task_c.abort();
}

/// The build pod asks for the CPU and memory of the build's input (the server's
/// `RUUM_BUILD_CPU_MILLIS` and `RUUM_BUILD_MEMORY_MIB`), requests equal to limits.
#[tokio::test]
async fn the_build_pod_asks_for_the_cpu_and_memory_of_its_input() {
    let (f, api) = fake().await;
    let b = builder(cfg(&api));
    let task = {
        let b = b.clone();
        let mut i = input(archive(None));
        i.limits.cpu_millis = 500;
        i.limits.memory_bytes = 768 * 1024 * 1024;
        tokio::spawn(async move { b.build(i).await })
    };
    let (_, _, pod) = wait_pod(&f).await;
    let r = &pod["spec"]["containers"][0]["resources"];
    assert_eq!(r["limits"]["cpu"], "500m");
    assert_eq!(r["limits"]["memory"], (768u64 * 1024 * 1024).to_string());
    assert_eq!(
        r["requests"], r["limits"],
        "Guaranteed QoS: requests = limits"
    );
    task.abort();
}

fn unschedulable_status() -> Value {
    json!({ "phase": "Pending", "conditions": [{
        "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
        "message": "0/3 nodes are available: 1 Insufficient memory, 3 Insufficient cpu. preemption: 0/3 nodes are available: 3 No preemption victims found for incoming pod.",
    }] })
}

/// A build pod that no node has room for fails the build after the schedule wait, as
/// unavailable with "not enough capacity to build", long before the build's deadline; its pod
/// is deleted. The reason names the short resources, not the scheduler's node counts.
#[tokio::test]
async fn an_unschedulable_build_pod_fails_fast_with_not_enough_capacity() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.schedule_wait = Duration::from_millis(1500);
    let b = builder(c);
    let begun = Instant::now();
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    wait_pod(&f).await;
    set_status(&f, unschedulable_status());
    let err = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the build ends before its 20 s deadline")
        .unwrap()
        .unwrap_err();
    assert!(begun.elapsed() >= Duration::from_millis(1500), "it waited");
    let RuntimeError::Unavailable { reason } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(
        reason,
        "not enough capacity to build: no node has enough free memory and cpu for the build pod now"
    );
    assert!(
        !reason.contains("0/3"),
        "no node count reaches the app's owner"
    );
    assert!(f.pods.lock().unwrap().is_empty(), "the pod is deleted");
}

/// A pod that was unschedulable for a moment and then found a node does not fail: the wait
/// starts again when it is unschedulable again.
#[tokio::test]
async fn a_build_pod_that_finds_a_node_in_time_goes_on() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.schedule_wait = Duration::from_secs(3);
    let b = builder(c);
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(input(archive(None))).await })
    };
    wait_pod(&f).await;
    set_status(&f, unschedulable_status());
    tokio::time::sleep(Duration::from_secs(2)).await;
    set_status(&f, json!({ "phase": "Running", "podIP": POD_IP }));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    set_status(&f, unschedulable_status());
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert!(
        !task.is_finished(),
        "4.5 s unschedulable in all, but never 3 s at once: the build goes on"
    );
    task.abort();
}

#[test]
fn the_capacity_reason_names_the_short_resources_only() {
    assert_eq!(
        capacity_reason("0/3 nodes are available: 3 Insufficient cpu."),
        "not enough capacity to build: no node has enough free cpu for the build pod now"
    );
    assert_eq!(
        capacity_reason(
            "0/2 nodes are available: 1 Insufficient cpu, 1 Insufficient cpu, 2 Insufficient ephemeral-storage."
        ),
        "not enough capacity to build: no node has enough free cpu and ephemeral-storage for the build pod now"
    );
    assert_eq!(
        capacity_reason("0/3 nodes are available: 3 node(s) had untolerated taint."),
        "not enough capacity to build: no node can take the build pod now"
    );
    assert_eq!(
        capacity_reason(""),
        "not enough capacity to build: no node can take the build pod now"
    );
    // Only Pending pods with the condition count.
    let pod = |status: Value| json!({ "status": status });
    assert_eq!(
        unschedulable(&pod(unschedulable_status())).as_deref(),
        Some(
            "0/3 nodes are available: 1 Insufficient memory, 3 Insufficient cpu. preemption: 0/3 nodes are available: 3 No preemption victims found for incoming pod."
        )
    );
    let mut running = unschedulable_status();
    running["phase"] = json!("Running");
    assert_eq!(unschedulable(&pod(running)), None);
    let mut scheduled = unschedulable_status();
    scheduled["conditions"][0]["status"] = json!("True");
    assert_eq!(unschedulable(&pod(scheduled)), None);
}

#[test]
fn the_settings_are_checked() {
    let ok = cfg("https://k");
    assert!(ok.check().is_ok());
    for bad in [
        KubeBuilderConfig {
            per_tenant: 5,
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            node_registry: "http://r/x".into(),
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            registry_url: "r:5000".into(),
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            channel_port: 0,
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            slot_wait: Duration::ZERO,
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            schedule_wait: Duration::ZERO,
            ..cfg("https://k")
        },
        KubeBuilderConfig {
            channel_tls: ChannelTls {
                cert_der: vec![],
                pin: "x".into(),
            },
            ..cfg("https://k")
        },
    ] {
        assert!(bad.check().is_err(), "{bad:?}");
    }
    assert!(
        KubeBuilder::new(
            KubeBuilderConfig {
                base_index: format!("sha256:{}", "2".repeat(64)),
                ..cfg("https://k")
            },
            Arc::new(MemoryUsage::new()),
            Arc::new(crate::NoEgress)
        )
        .is_err(),
        "another base pin is refused"
    );
}

/// The registrations of a build; the first `refuse` of them fail.
#[derive(Default)]
struct Registry {
    seen: Mutex<Vec<EgressNetwork>>,
    gone: Mutex<Vec<(String, Option<TenantId>)>>,
    held: tokio::sync::Notify,
    refuse: AtomicBool,
}

#[async_trait]
impl EgressRegistry for Registry {
    async fn register(&self, n: &EgressNetwork) -> Result<(), RuntimeError> {
        if self.seen.lock().unwrap().is_empty() {
            self.held.notified().await;
        }
        if self.refuse.load(Ordering::SeqCst) {
            return Err(crate::egress::unavailable("is away", "a test"));
        }
        self.seen.lock().unwrap().push(n.clone());
        Ok(())
    }
    async fn unregister(&self, n: &str, t: Option<TenantId>) -> Result<(), RuntimeError> {
        self.gone.lock().unwrap().push((n.to_owned(), t));
        Ok(())
    }
}

/// Card EGRESS-1: a build reaches the npm registry and nothing else, with a credential of its
/// own; it gets its source only once it is registered, so `npm ci` is never refused; and the
/// registration is renewed while the build runs.
#[tokio::test]
async fn a_build_starts_once_its_internet_is_open() {
    let (f, api) = fake().await;
    let mut c = cfg(&api);
    c.egress_renew = Duration::from_millis(300);
    let registry = Arc::new(Registry::default());
    let b = KubeBuilder::new(c, Arc::new(MemoryUsage::new()), registry.clone()).unwrap();
    let b = Arc::new(b);
    let given = input(archive(None));
    let tenant = given.identity.tenant;
    let task = {
        let b = b.clone();
        tokio::spawn(async move { b.build(given).await })
    };
    let (build, token, pod) = wait_pod(&f).await;
    // The pod runs, the proxy has not answered yet.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let early = b.channel_source(&build, &token, ip()).await;
    assert_eq!(early.unwrap_err(), ChannelRefusal::Unavailable);
    registry.held.notify_one();
    let mut source = b.channel_source(&build, &token, ip()).await;
    for _ in 0..100 {
        if source.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        source = b.channel_source(&build, &token, ip()).await;
    }
    source.expect("the source once the build is registered");
    let first = registry.seen.lock().unwrap()[0].clone();
    assert_eq!(first.allow, Some(vec!["registry.npmjs.org".to_owned()]));
    assert_eq!(first.subnet, format!("{POD_IP}/32"));
    let credential = first.credential.clone().unwrap();
    let url = credential.proxy_url("ruum-egress", 3128);
    // The credential comes with the source, never in the pod's object (Kimi review of EGRESS-1,
    // finding 5).
    assert_eq!(b.channel_proxy(&build), Some(url));
    let secret = credential.expose().to_owned();
    assert!(!pod.to_string().contains(&secret), "the pod holds it");
    let plain = Some("http://ruum-egress:3128".to_owned());
    assert_eq!(env_of(&pod, "HTTPS_PROXY"), plain);
    assert!(BUILD_SCRIPT.contains(&format!("res.headers['{PROXY_HEADER}']")));
    // A renewal that fails ends nothing; the next one goes through.
    registry.refuse.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!task.is_finished(), "a failed renewal ended the build");
    registry.refuse.store(false, Ordering::SeqCst);
    let had = registry.seen.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    {
        let seen = registry.seen.lock().unwrap();
        assert!(seen.len() > had, "no renewal");
        assert!(seen.iter().all(|n| *n == first), "the same registration");
    }
    // A script that prints its environment does not put the credential into the messages.
    use base64::Engine;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("ruum:{secret}"));
    *f.log.lock().unwrap() =
        format!("npm error\nHTTPS_PROXY=http://ruum:{secret}@ruum-egress:3128\nBasic {basic}\n");
    set_status(&f, json!({ "phase": "Failed", "podIP": POD_IP }));
    let e = task.await.unwrap().unwrap_err().to_string();
    assert!(
        e.contains("npm error") && e.contains("<hidden secret>"),
        "{e}"
    );
    assert!(!e.contains(&secret) && !e.contains(&basic), "{e}");
    let gone = registry.gone.lock().unwrap().clone();
    assert_eq!(gone, [(first.network.clone(), Some(tenant))]);
}

/// Kimi review of EGRESS-1, finding 2: the kubelet writes the output of a build to the node's log
/// as it is, so no script may get the build's credential. The whole program of a build pod runs
/// here with the local Node.js: a fake channel gives it a source whose install script and build
/// command print their environment and open a tunnel. The tunnel reaches the egress proxy with
/// the credential, and neither the program's output nor what the build leaves holds it.
#[tokio::test]
async fn no_script_of_a_build_gets_its_credential() {
    use base64::Engine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let has_npm = std::process::Command::new("npm").arg("--version").output();
    if !has_npm.is_ok_and(|o| o.status.success()) {
        assert!(std::env::var_os("CI").is_none(), "CI must have npm");
        eprintln!("skipped: no npm here");
        return;
    }
    // The egress proxy: notes each head, accepts it and echoes.
    let heads = Arc::new(Mutex::new(Vec::<String>::new()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = l.local_addr().unwrap();
    let noted = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let noted = noted.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(s.read_u8().await.unwrap());
                }
                noted
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).into_owned());
                s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nhello ")
                    .await
                    .unwrap();
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    let credential = EgressCredential::random();
    let secret = credential.expose().to_owned();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("ruum:{secret}"));
    let url = credential.proxy_url("127.0.0.1", proxy.port());

    let script = r#"
const p = new URL(process.env.HTTPS_PROXY);
console.log(process.argv[2], JSON.stringify(process.env));
const r = require('http').request({ host: p.hostname, port: p.port, method: 'CONNECT', path: 'registry.npmjs.org:443', agent: false });
r.on('connect', (res, s, head) => {
  let got = head.toString();
  s.on('data', (d) => { got += d; });
  s.on('end', () => { console.log(process.argv[2], 'tunnel', res.statusCode, got); });
  s.end('ping');
});
r.on('error', (e) => { console.log(e); process.exit(1); });
r.end();
"#;
    let mut w = oci::TarWriter::new();
    for (name, text) in [
        ("print.js", script),
        (
            "package.json",
            r#"{"name":"x","version":"1.0.0","scripts":{"postinstall":"node print.js install"}}"#,
        ),
        (
            "package-lock.json",
            r#"{"name":"x","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"x","version":"1.0.0","hasInstallScript":true}}}"#,
        ),
    ] {
        w.file(name.as_bytes(), 0o644, text.as_bytes());
    }
    let source = w.finish();
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let taken = output.clone();
    let app = Router::new()
        .route(
            "/b/source",
            get(move || async move { ([(PROXY_HEADER, url)], source) }),
        )
        .route(
            "/b/output",
            axum::routing::put(move |body: Bytes| async move {
                *taken.lock().unwrap() = body.to_vec();
                StatusCode::NO_CONTENT
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::disable());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let channel = format!("http://{}/b", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    // The program itself, but for its fixed folder and the TLS of the channel (tested in
    // `ruum-server`'s `build_channel`).
    let dir = std::env::temp_dir().join(format!("ruum-build-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir(&dir).unwrap();
    let program = BUILD_SCRIPT
        .replace("require('https')", "require('http')")
        .replace("/work/app", &format!("{}/app", dir.display()));
    let ran = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::process::Command::new("node")
            .args(["-e", &program])
            .env("HOME", &dir)
            .env("npm_config_cache", dir.join("npm"))
            .env("npm_config_update_notifier", "false")
            .env("RUUM_BUILD_CHANNEL", channel)
            .env("RUUM_BUILD_TOKEN", "t")
            .env("RUUM_BUILD_COMMAND", "node print.js build")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    let ran = ran.expect("the program ends").unwrap();
    let mut log = String::from_utf8_lossy(&ran.stdout).into_owned();
    log.push_str(&String::from_utf8_lossy(&ran.stderr));
    assert!(ran.status.success(), "{log}");
    for step in ["install", "build"] {
        assert!(log.contains(&format!("{step} {{")), "no environment: {log}");
        let tunnel = format!("{step} tunnel 200 hello ping");
        assert!(log.contains(&tunnel), "no tunnel: {log}");
    }
    let heads = heads.lock().unwrap().clone();
    assert_eq!(heads.len(), 2, "{heads:?}");
    for h in &heads {
        assert!(h.starts_with("CONNECT registry.npmjs.org:443 HTTP/1.1\r\n"));
        assert!(h.contains(&format!("Proxy-Authorization: Basic {basic}\r\n")));
    }
    let output = output.lock().unwrap();
    assert!(!output.is_empty(), "no output");
    for hidden in [&secret, &basic] {
        assert!(!log.contains(hidden.as_str()), "the log holds it");
        let found = output.windows(hidden.len()).any(|w| w == hidden.as_bytes());
        assert!(!found, "the output holds it");
    }
}
