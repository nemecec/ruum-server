//! The Kubernetes runtime driver (backlog I6-1): [`KubeDriver`] implements
//! [`ruum_core::runtime::RuntimeDriver`] with pods of the runtime class `gvisor` in one namespace
//! (`ruum-apps` on staging), beside the Docker driver of the laptop. Same trait, same spec, same
//! limits; the crate README ("Kubernetes driver") lists every API call and the Role it needs.
//!
//! - **The sandbox** (STEP3 "How an app runs" rule 1): a restricted pod in gVisor
//!   (`runtimeClassName`), no service account token, no host namespace, user `10001`, read-only
//!   root, `drop: [ALL]`, no privilege escalation, `RuntimeDefault` seccomp, CPU and memory
//!   limits (requests = limits), a memory-backed `/tmp` of the spec's disk limit, no DNS,
//!   `restartPolicy: Never`. The driver reads the pod back and refuses it when the API server
//!   stored anything else ([`pod::verify`]).
//! - **Network** (rule 2): the namespace's network policies (charts/platform
//!   `networkpolicies.yaml`) let a sandbox reach only the egress proxy and be reached only by the
//!   app gateway; the driver sets the proxy variables and `/etc/hosts` lines for the spec's
//!   routes and registers the pod's address at the egress proxy ([`EgressRegistry`]).
//! - **Secrets** (rule 7; backlog S-89 and I6-20, `docs/STEP3.md` "The sandbox supervisor"): no
//!   Kubernetes Secret. The token and the secret values are sealed into the instance's record
//!   under the record key ([`seal`]); the sandbox supervisor, the pod's first process, fetches
//!   them once from the server's supervisor listener ([`KubeDriver::supervisor_launch`]) with the
//!   pod's projected service account token, and redacts the app's output before the kubelet
//!   writes it. The driver redacts what it reads again (`ruum-core`'s redactor).
//! - **State in the API**: the record of each instance is a ConfigMap, so every server process
//!   answers for every instance, and a restarted server adopts what runs ([`pod`]).
//! - **Readiness** is an exec probe inside the sandbox (decision 0006 G point 1: never from the
//!   node's network); the gateway reaches a ready pod at its address ([`KubeDriver::upstream`]).

pub(crate) mod api;
pub mod ledger;
mod loader_env;
mod places;
pub mod pod;
mod seal;
pub mod tls;

use crate::driver::{RESERVED_ENV, repository};
use crate::egress::{EgressCredential, EgressNetwork, EgressRegistry};
use crate::logs::{LogBudget, Redactors, Ring};
use api::{Api, Kind, LogAnswer, Write};
use async_trait::async_trait;
use futures::StreamExt;
use ledger::{MemoryLedger, RecordRef, SealLedger};
use places::{LaunchPlaces, Place};
use pod::{HostAlias, KindRec, PodView, Record};
use ruum_core::ids::TenantId;
use ruum_core::runtime::redact::{MAX_KEPT_TOKENS, check_secret_set, check_secret_value};
use ruum_core::runtime::run_tokens::{RENEW_AFTER, RunTokens, is_fresh, renewal_due};
use ruum_core::runtime::{
    AppKeys, Applied, EnvValue, ExitReason, ExitStatus, Health, ImageRef, InstanceId,
    InstanceState, InstanceStatus, Limits, LogLine, LogStream, NetworkId, OciDigest, Route,
    RuntimeDriver, RuntimeError, RuntimeUsage, RuntimeUsageSink, SecretValue, WorkloadIdentity,
    WorkloadKind, WorkloadSpec,
};
/// The header of a token request that carries the run's token key (card RT-TOKEN).
pub use ruum_supervisor::protocol::TOKEN_KEY_HEADER;
use ruum_supervisor::protocol::{LAUNCH_VERSION, Launch, TOKEN_KEY_LEN, TokenAnswer, token_key_ok};
use seal::{MAX_LAUNCHED, Sealed};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use tokio::task::JoinHandle;

pub use pod::{
    LABEL_RUN, SUPERVISOR_IN_IMAGE, check_stored_sample, object_name, pod_name, sample_pod,
};
pub use seal::RecordKey;

/// The label that marks every object of the driver, and its value.
pub const LABEL_MANAGED: &str = crate::driver::LABEL_MANAGED;
pub const MANAGED: &str = "ruum-runtime";
/// The most log bytes kept per instance.
const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
/// The tries of one egress unregistration in a state change; the sweep tries again later.
const UNREGISTER_TRIES: u32 = 3;
/// The longest a launch waits for the egress proxy. A run whose registration failed starts all
/// the same: it stays `starting` until an observation registered it.
const LAUNCH_REGISTER_WITHIN: Duration = Duration::from_secs(3);
/// The room in a launch's values to redact for the proxy address and its credential
/// ([`add_proxy_env`]).
const PROXY_REDACT_BYTES: usize = 1024;
/// The records that one sweep looks at together (RUNTIME-5).
const SWEEP_AT_ONCE: usize = 16;

tokio::task_local! {
    /// Set inside a round of the sweep: whether an egress call of this round failed. The rest of
    /// the round makes no more, so a listener that hangs costs one wait and not one per pod
    /// (RUNTIME-5). Outside the sweep it is not set.
    static ROUND_EGRESS_FAILED: AtomicBool;
}

fn in_sweep() -> bool {
    ROUND_EGRESS_FAILED.try_with(|_| ()).is_ok()
}

/// Whether this is a round of the sweep that already had a failed egress call.
fn egress_given_up() -> bool {
    ROUND_EGRESS_FAILED
        .try_with(|f| f.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// Notes a call to the egress control listener that got no answer. A refusal is an answer: a
/// registration that the proxy will not take must not stop those of the other tenants.
fn egress_answered(r: &Result<(), RuntimeError>) {
    if matches!(r, Err(RuntimeError::Unavailable { .. })) {
        let _ = ROUND_EGRESS_FAILED.try_with(|f| f.store(true, Ordering::Relaxed));
    }
}

/// `items` in an order that takes one of every group in turn, so that a tenant with many records
/// does not hold up the others.
fn in_turns<T, K: std::hash::Hash + Eq + Clone>(items: Vec<T>, key: impl Fn(&T) -> K) -> Vec<T> {
    let mut seen: HashMap<K, usize> = HashMap::new();
    let mut ranked: Vec<(usize, T)> = items
        .into_iter()
        .map(|i| {
            let n = seen.entry(key(&i)).or_insert(0);
            *n += 1;
            (*n, i)
        })
        .collect();
    ranked.sort_by_key(|(n, _)| *n);
    ranked.into_iter().map(|(_, i)| i).collect()
}
/// A job that the API server did not end this long after its timeout is ended by the driver.
const JOB_DEADLINE_SLACK: Duration = Duration::from_secs(5);
/// How long a run may have a record that says starting and no pod yet (the pod is made right
/// after the record).
const START_GRACE: Duration = Duration::from_secs(60);
/// How long a state change to exited waits for this process's log followers to read the end.
const FOLLOWER_DRAIN: Duration = Duration::from_secs(3);
/// How long after the time at which a pod being deleted should be gone
/// (`metadata.deletionTimestamp`: the delete plus its grace) its run ends without it (card
/// SANDBOX-2, RUNTIME-2): the node does not answer, so nobody confirms the end. Provisional.
const TERMINATING_GRACE: Duration = Duration::from_secs(60);
/// The first pause of a log follower whose container has not started, and the longest one it
/// grows to (RUNTIME-4). The longest stays below [`FOLLOWER_DRAIN`], so the log of a short run is
/// still read before its end is reported.
const LOG_PAUSE: Duration = Duration::from_millis(100);
const LOG_PAUSE_MAX: Duration = Duration::from_secs(2);
/// How many times in all a log follower takes "no such pod" for an answer that is too early
/// (backlog T-106) before it stops.
const LOG_MISSES: u32 = 4;
/// The time limits of a launch, from the start of the request (RUNTIME-3). They fit into the
/// listener's request limit (20 s), which is below the time the supervisor waits for one launch
/// request (25 s): the launch is claimed at most this long after the start ...
pub const LAUNCH_CLAIM_WITHIN: Duration = Duration::from_secs(12);
/// ... and its seal is written at most this long after the start.
pub const LAUNCH_WRITE_WITHIN: Duration = Duration::from_secs(18);
/// The time for each of the two clean-ups after a launch that surely did not happen, one after the
/// other: a look at its egress registration, then its claim goes back to the ledger. In this order,
/// so the first cannot meet the registration of a next try that already has the claim.
const LAUNCH_RELEASE_WITHIN: Duration = Duration::from_secs(5);
/// How long after its claim a launch can still be in work: the claim comes after the start of
/// the request, and the write and both clean-ups end within these times (28 s). A claim that is
/// older and whose launch is not in the seal is never answered.
const LAUNCH_CLAIM_IN_WORK: Duration =
    Duration::from_secs(LAUNCH_WRITE_WITHIN.as_secs() + 2 * LAUNCH_RELEASE_WITHIN.as_secs());
/// How long the pod of an exited run stays, so the log followers read its end.
const EXITED_POD_KEEP: Duration = Duration::from_secs(60);
/// The tries of a sealed record write that loses a race.
const SEAL_TRIES: u32 = 6;
/// How often the supervisor asks for the current workload token.
const TOKEN_POLL_SECS: u64 = 30;
/// How long the driver waits for its token source (card RT-TOKEN) before it gives up.
const MINT_TIMEOUT: Duration = Duration::from_secs(10);
/// How soon a renewal whose source failed or gave no token asks the source again
/// (milliseconds; review of RT-TOKEN, required change 2): token requests in between answer the
/// sealed token without asking the source.
const RENEW_RETRY_MS: i64 = 30_000;
/// How long a positive `TokenReview` is kept at most (never past the token's `exp`), and how many.
const REVIEW_TTL: Duration = Duration::from_secs(60);
const REVIEW_CACHE_MAX: usize = 4096;
/// The supervisor requests one peer address may make per window.
const PEER_REQUESTS: u32 = 30;
const PEER_WINDOW: Duration = Duration::from_secs(10);
/// The window of [`KubeConfig::peer_reviews_per_minute`].
const PEER_REVIEW_WINDOW: Duration = Duration::from_secs(60);
/// How long an address whose pre-check failed (its token claimed a pod that does not exist,
/// has another uid, is elsewhere or names no tenant) gets `429` at once, with no pod read and
/// no request share spent (Kimi, run 17, third re-check finding 1). A real supervisor's claims
/// never fail the pre-check.
const PEER_QUARANTINE: Duration = Duration::from_secs(30);
/// How long after the app container's start its supervisor may take the launch data (it tries
/// for 60 s while the seal of its run is written).
const LAUNCH_WINDOW_SECS: i64 = 120;

/// The most bytes of an instance record's text after a write that grows its seal (backlog
/// I620-14): the API server refuses a ConfigMap whose data takes more than 1 MiB, and the record
/// shares its ConfigMap with its seal. A kibibyte stays free for the key name and four for the
/// plain writes that follow without a check (a state change, `ended_ms`, a registration's pod
/// name), so a record that took its seal can always be ended (Kimi re-check of I620-R).
const MAX_RECORD_BYTES: usize = 1024 * 1024 - 1024 - 4096;

/// Checks the size of a record whose seal grows (the first seal, a rotation, a launch).
fn check_record_size(rec: &Record) -> Result<(), RuntimeError> {
    let bytes = serde_json::to_string(rec).map_or(usize::MAX, |t| t.len());
    if bytes > MAX_RECORD_BYTES {
        return Err(record_too_large(bytes));
    }
    Ok(())
}

/// The error of a record that does not fit its ConfigMap (backlog I620-14).
fn record_too_large(bytes: usize) -> RuntimeError {
    RuntimeError::invalid(
        "env",
        format!(
            "the instance record would take {bytes} bytes once its values are escaped and sealed, more than the {MAX_RECORD_BYTES} a Kubernetes ConfigMap holds; use fewer or shorter secret values, previous values or environment values"
        ),
    )
}

/// Whether `reg` is the pod name of one of the runs of `id` (the only egress registration keys
/// this driver makes for that instance).
fn own_registration(id: InstanceId, reg: &str) -> bool {
    reg.strip_prefix(object_name(id).as_str())
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.parse::<u32>().ok())
        .is_some_and(|run| pod_name(id, run) == reg)
}

/// The tenant in a pod's labels, for the unregistration of a pod whose record is gone. Labels
/// that name none give a tenant that nobody is, so the proxy keeps whatever the key holds.
fn pod_tenant(pod: &Value) -> TenantId {
    let label = pod
        .pointer("/metadata/labels")
        .and_then(|l| l.get(crate::LABEL_TENANT))
        .and_then(Value::as_str);
    TenantId(label.and_then(|t| t.parse().ok()).unwrap_or_default())
}

/// A shared service of a route (the egress proxy, the internal gateway, the pooler), as the
/// platform deploys it. The spec cannot name one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedService {
    /// An IP address or a DNS name that the driver resolves (in its own pod) when it makes a pod,
    /// such as `ruum-egress.ruum.svc.cluster.local`.
    pub address: String,
    /// The name the sandbox reaches it by (an `/etc/hosts` line), such as `ruum-egress`.
    pub alias: String,
    pub port: u16,
}

/// The platform's PriorityClass of the sandbox pods (backlog I620-10): its name, its value and
/// its preemption policy, exactly as the class has them. Needed where the cluster has a
/// cluster-wide default class (`globalDefault: true`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodPriority {
    pub class: String,
    pub value: i32,
    /// `PreemptLowerPriority` or `Never`.
    pub preemption: String,
}

/// The settings of [`KubeDriver`]. The crate reads no environment: the server's wiring builds it.
#[derive(Clone, Debug)]
pub struct KubeConfig {
    /// The API server (`https://kubernetes.default.svc`).
    pub api_url: String,
    /// The bearer token file (a projected service account token), read for every request.
    pub token_file: Option<PathBuf>,
    /// The CA of the API server.
    pub ca_file: Option<PathBuf>,
    /// The namespace of the sandboxes (`ruum-apps`).
    pub namespace: String,
    /// The runtime class of every pod (`gvisor`). Required: the admission policy of the
    /// namespace refuses a pod without it (backlog S-83).
    pub runtime_class: String,
    /// The `overhead.podFixed` of the runtime class (resource name to quantity, such as `cpu` to
    /// `50m`); empty when the class has none. The driver sends it as `spec.overhead`: the
    /// RuntimeClass admission plugin refuses a pod whose overhead differs from the class's and
    /// writes the class's into a pod without one, so the exhaustive read-back
    /// (`pod::verify`) then holds the stored pod to exactly this value (review of I6-20,
    /// required change 1).
    pub runtime_class_overhead: BTreeMap<String, String>,
    /// The registry (`host:port`) the nodes pull app images from; `None`: no registry yet, so
    /// every OCI image is `image_not_found` (fails closed).
    pub registry: Option<String>,
    /// The URL the driver checks a digest at (`http://` + registry by default).
    pub registry_url: Option<String>,
    /// The user and password the driver reads the registry with (HTTP basic auth; card I6-13:
    /// the cluster registry has no anonymous access). `None`: no credential.
    pub registry_credential: Option<(String, ruum_core::runtime::SecretValue)>,
    pub routes: BTreeMap<Route, SharedService>,
    /// The public CA certificate (PEM) of the database pooler (card DATA-STG): a sandbox with the
    /// pooler route gets it as the file `ruum_core::runtime::DB_CA_FILE`.
    pub pooler_ca: Option<String>,
    /// The pod's termination grace (at most 30 s).
    pub stop_timeout: Duration,
    pub log_lines: usize,
    pub max_line_bytes: usize,
    /// The readiness command inside the sandbox; the URL is appended. Busybox `wget` without the
    /// proxy, as the Docker driver's health check.
    pub health_command: Vec<String>,
    /// How long a failing readiness probe may take before the instance is unhealthy, on top of
    /// the probe's own interval times its threshold.
    pub start_period: Duration,
    /// How long a run may stay `starting` with its pod (backlog I6-21): an image that does not
    /// pull (`ImagePullBackOff`), a pod that is never scheduled, or an egress registration that
    /// keeps failing. Past it the run ends as killed and its pod is deleted, so it gives back its
    /// resources. At least a minute.
    pub start_deadline: Duration,
    /// How old a run's workload token is when a token request of its supervisor gets a new
    /// one (card RT-TOKEN; [`KubeDriver::set_run_tokens`]). The default is
    /// `ruum_core::runtime::run_tokens::RENEW_AFTER` (5 minutes); tests set less.
    pub token_renew_after: Duration,
    /// Extra labels on every object (tests set `ruum.test`; the server sets none); the sweep
    /// selects on them too. After a change the running sandboxes get no new token and nothing
    /// ends their pods: stop them first.
    pub extra_labels: BTreeMap<String, String>,
    /// Pods only on these nodes (none on staging).
    pub node_selector: Option<BTreeMap<String, String>>,
    /// The PriorityClass every pod names (backlog I620-10); `None` (staging): no class, and the
    /// read-back holds the pod to priority 0, so a cluster-wide default class refuses every pod
    /// (fails closed).
    pub priority_class: Option<PodPriority>,
    /// One API call at most (not a followed log stream).
    pub api_timeout: Duration,
    /// How often the sweep looks at every instance (exits, idle services, cleanup).
    pub sweep_every: Duration,
    /// How long an ended instance and its logs are kept.
    pub ended_retention: Duration,
    /// How often every running pod is registered at the egress proxy again (a proxy restart
    /// forgets every registration).
    pub reregister_every: Duration,
    /// Read standard output and standard error apart (`stream=Stdout|Stderr` of the pod log;
    /// the API server needs the feature gate `PodLogsQuerySplitStreams`). Off: both come
    /// together and are reported as standard output.
    pub split_log_streams: bool,
    /// The most instances this process keeps the logs of (running, scaled to zero and ended); a
    /// start beyond it forgets an ended one first (of the tenant that keeps the most) or is
    /// `unavailable`.
    pub max_instances: usize,
    /// The most instances of one tenant that are not ended (running or scaled to zero) this
    /// process keeps: a start beyond it is `unavailable`, so one tenant never takes every slot
    /// of `max_instances` (Kimi run 15, I6-1 finding 5; backlog R2A-9).
    pub max_tenant_instances: usize,
    /// The most ended instances whose logs this process keeps, and their log bytes in all; past
    /// either, the oldest ended instance of the tenant with the largest share is forgotten
    /// (as the Docker driver, backlog S-61). The logs of instances scaled to zero count to the
    /// byte cap too: past it, the oldest of them (of the tenant with the most bytes) loses its
    /// log lines and keeps the rest (its redaction values, for a wake and a token rotation).
    pub max_ended_instances: usize,
    pub max_ended_log_bytes: usize,
    /// The byte budget of the running instances' log rings in this process, and each tenant's
    /// share of it (backlog S-91; `crate::logs::LogBudget`).
    pub max_live_log_bytes: usize,
    pub max_tenant_live_log_bytes: usize,
    /// The record key (backlog S-89): seals the values in each instance record. Required.
    pub record_key: Option<RecordKey>,
    /// The sandbox supervisor's image, by digest (the init container copies the binary from
    /// [`SUPERVISOR_IN_IMAGE`]). Required.
    pub supervisor_image: String,
    /// The server's supervisor listener as the sandboxes reach it: an IP address or a DNS name
    /// that the driver resolves (the sandbox has no DNS), and its port.
    pub supervisor_address: String,
    pub supervisor_port: u16,
    /// The ServiceAccount of the sandbox pods (no rights) and the audience of their projected
    /// token.
    pub sandbox_service_account: String,
    pub supervisor_audience: String,
    /// `RLIMIT_NPROC` the supervisor sets for the app (gVisor counts per sandbox); `None`: none.
    pub pids_limit: Option<u64>,
    /// The pods say `ephemeral-storage` requests and limits (`RUUM_KUBE_EPHEMERAL_STORAGE`, card
    /// SBX-2; [`pod::SANDBOX_EPHEMERAL_BYTES`]). Off by default: a server of the release before
    /// this setting refuses such a pod its launch data, so it is turned on one release later
    /// (design 12.7). The read-back takes pods of both kinds, whatever the setting.
    pub ephemeral_storage: bool,
    /// Node-to-node traffic is encrypted and authenticated (`RUUM_KUBE_SUPERVISOR_NETWORK=
    /// encrypted`): the launch channel may then be plain HTTP.
    pub network_encrypted: bool,
    /// The launch channel is TLS 1.3 with the listener's key derived from the record key, which
    /// the supervisor pins (`RUUM_KUBE_SUPERVISOR_NETWORK=tls`, backlog I620-2, [`tls`]). The
    /// driver refuses to start unless this or `network_encrypted` is set.
    pub supervisor_tls: bool,
    /// The CPU architecture of the nodes (`amd64`): the platform of a multi-arch image index.
    pub node_arch: String,
    /// The bounds of the `TokenReview`s the supervisor listener makes (backlog I620-12): per
    /// peer address in a minute (a supervisor needs about one: a review is kept 60 s), and for
    /// all peers together per second with a burst. Past the first a peer gets `429`, past the
    /// second every peer gets `503` and asks again.
    pub peer_reviews_per_minute: u32,
    pub review_rate_per_sec: u32,
    pub review_burst: u32,
    /// The share of one tenant's sandboxes in those reviews, per second with a burst (the tenant
    /// is the label of the pod at the peer's address, which the driver wrote): past it the
    /// tenant's peers get `503`, so one tenant cannot keep the bound of all peers spent (review
    /// of I620-G, required change 3). At most the bound of all peers.
    pub tenant_review_rate_per_sec: u32,
    pub tenant_review_burst: u32,
    /// The bound of whole supervisor requests (each reads the pod and the record from the API
    /// server and the generation mark from the platform database), per tenant and for every
    /// tenant together, per second with a burst; past either the peer gets `503` and asks again
    /// (Kimi, run 17, re-check finding 1, backlog I620-17). The tenant is the one of the token's
    /// cached review, or of the pod at the peer's address (learnt by the pre-check). A tenant's
    /// share is at most the bound of all.
    pub tenant_request_rate_per_sec: u32,
    pub tenant_request_burst: u32,
    pub request_rate_per_sec: u32,
    pub request_burst: u32,
    /// The share of requests from addresses whose tenant is not known yet (no pod of the
    /// sweep's list or of an earlier pre-check is at the address, or another pod than the
    /// claimed one): apart from the bound of all, so requests that never reveal a tenant cannot
    /// spend known tenants' capacity (Kimi, run 17, second re-check finding 1, third re-check
    /// finding 2). It pays for the pre-check's pod read only.
    pub unknown_request_rate_per_sec: u32,
    pub unknown_request_burst: u32,
    /// The most launches in work at once in this process, with or without a caller: a launch in
    /// its own task no longer ends with its connection, so the listener's connection cap (the
    /// same number) does not bound it (card SANDBOX-2, Kimi review, finding 3). Past it `429`.
    pub launches_at_once: usize,
    /// One tenant's share of them, so that its slow launches never take every place, and the
    /// share of the requests whose tenant is not known yet (independent Kimi review of
    /// SANDBOX-2, finding 1). Each is at most `launches_at_once`.
    pub tenant_launches_at_once: usize,
    pub unknown_launches_at_once: usize,
}

impl KubeConfig {
    /// The defaults for everything but the API server, the namespace and the runtime class.
    pub fn new(
        api_url: impl Into<String>,
        namespace: impl Into<String>,
        runtime_class: impl Into<String>,
    ) -> Self {
        Self {
            api_url: api_url.into(),
            token_file: None,
            ca_file: None,
            namespace: namespace.into(),
            runtime_class: runtime_class.into(),
            runtime_class_overhead: BTreeMap::new(),
            registry: None,
            registry_url: None,
            registry_credential: None,
            routes: BTreeMap::new(),
            pooler_ca: None,
            stop_timeout: Duration::from_secs(10),
            log_lines: 10_000,
            max_line_bytes: 16 * 1024,
            health_command: crate::config::DEFAULT_HEALTH_COMMAND[1..]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            start_period: Duration::from_secs(10),
            start_deadline: Duration::from_secs(10 * 60),
            token_renew_after: RENEW_AFTER,
            extra_labels: BTreeMap::new(),
            node_selector: None,
            priority_class: None,
            api_timeout: Duration::from_secs(30),
            sweep_every: Duration::from_secs(5),
            ended_retention: Duration::from_secs(15 * 60),
            reregister_every: Duration::from_secs(60),
            split_log_streams: false,
            max_instances: 4096,
            max_tenant_instances: 512,
            max_ended_instances: 1024,
            max_ended_log_bytes: 128 * 1024 * 1024,
            max_live_log_bytes: 64 * 1024 * 1024,
            max_tenant_live_log_bytes: 16 * 1024 * 1024,
            record_key: None,
            supervisor_image: String::new(),
            supervisor_address: String::new(),
            supervisor_port: 8091,
            sandbox_service_account: "ruum-sandbox".to_owned(),
            supervisor_audience: "ruum-supervisor".to_owned(),
            pids_limit: Some(512),
            ephemeral_storage: false,
            network_encrypted: false,
            supervisor_tls: false,
            node_arch: "amd64".to_owned(),
            peer_reviews_per_minute: 6,
            review_rate_per_sec: 128,
            review_burst: 256,
            tenant_review_rate_per_sec: 16,
            tenant_review_burst: 32,
            tenant_request_rate_per_sec: 40,
            tenant_request_burst: 120,
            request_rate_per_sec: 400,
            request_burst: 800,
            unknown_request_rate_per_sec: 100,
            unknown_request_burst: 200,
            launches_at_once: 1024,
            tenant_launches_at_once: 256,
            unknown_launches_at_once: 512,
        }
    }

    /// The PriorityClass setting: a DNS-1123 name, a value a user class may have (at most one
    /// billion) and a preemption policy Kubernetes knows.
    pub(crate) fn check_priority(&self) -> Result<(), RuntimeError> {
        let Some(p) = &self.priority_class else {
            return Ok(());
        };
        let name_ok = !p.class.is_empty()
            && p.class.len() <= 253
            && p.class
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            && p.class
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && p.class
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric());
        if !name_ok
            || p.value > 1_000_000_000
            || !matches!(p.preemption.as_str(), "PreemptLowerPriority" | "Never")
        {
            return Err(RuntimeError::Internal {
                reason: "the priority class is a DNS name with a value of at most 1000000000 and the preemption policy PreemptLowerPriority or Never".to_owned(),
            });
        }
        Ok(())
    }

    fn check(&self) -> Result<(), RuntimeError> {
        self.check_priority()?;
        let bad = |reason: &str| {
            Err(RuntimeError::Internal {
                reason: reason.to_owned(),
            })
        };
        if self.token_renew_after.is_zero() || self.token_renew_after > RENEW_AFTER {
            return bad("the token renewal interval is above zero and at most 5 minutes");
        }
        if self.namespace.is_empty() || self.runtime_class.is_empty() {
            return bad("the Kubernetes driver needs a namespace and a runtime class");
        }
        for (r, q) in &self.runtime_class_overhead {
            let parses = match r.as_str() {
                "cpu" => pod::quantity(q.strip_suffix('m').unwrap_or(q)).is_some(),
                "memory" => pod::quantity(q).is_some(),
                _ => false,
            };
            if !parses {
                return bad("the runtime class overhead names cpu or memory with a quantity");
            }
        }
        if self.stop_timeout > Duration::from_secs(30) {
            return bad("the stop timeout is at most 30 s");
        }
        if self.log_lines == 0
            || self.max_line_bytes == 0
            || self.max_line_bytes > ruum_core::runtime::redact::MAX_LINE_BYTES
        {
            return bad(
                "the log ring and the line cap must be above zero and within the redactor's",
            );
        }
        if self.max_instances == 0 || self.max_tenant_instances == 0 {
            return bad("the instance caps must be above zero");
        }
        if self.max_tenant_instances > self.max_instances {
            return bad("a tenant's instance cap is at most the instance cap");
        }
        if self.health_command.is_empty() || self.sweep_every.is_zero() {
            return bad("the health command and the sweep interval must be set");
        }
        if self.start_deadline < START_GRACE {
            return bad("the start deadline is at least a minute");
        }
        if self.max_tenant_live_log_bytes == 0
            || self.max_tenant_live_log_bytes > self.max_live_log_bytes
        {
            return bad("a tenant's live log share is above zero and at most the live log budget");
        }
        if self.record_key.is_none() {
            return bad("the Kubernetes driver needs the record key (backlog S-89)");
        }
        if !self.supervisor_image.contains("@sha256:") {
            return bad("the supervisor image is pinned by digest (name@sha256:...)");
        }
        if self.supervisor_address.is_empty() || self.supervisor_port == 0 {
            return bad("the Kubernetes driver needs the supervisor listener's address and port");
        }
        if self.sandbox_service_account.is_empty() || self.supervisor_audience.is_empty() {
            return bad("the sandbox ServiceAccount and the supervisor audience must be set");
        }
        if !self.network_encrypted && !self.supervisor_tls {
            return bad(
                "the launch channel must be TLS (RUUM_KUBE_SUPERVISOR_NETWORK=tls, backlog I620-2) or node-to-node traffic encrypted (RUUM_KUBE_SUPERVISOR_NETWORK=encrypted, decision 0006 I point 4)",
            );
        }
        if self.supervisor_tls
            && let Some(k) = &self.record_key
            && tls::SupervisorTls::derive(k).is_err()
        {
            return bad("the supervisor listener's TLS key cannot be derived");
        }
        if self.peer_reviews_per_minute == 0
            || self.review_rate_per_sec == 0
            || self.review_burst == 0
            || self.tenant_review_rate_per_sec == 0
            || self.tenant_review_burst == 0
        {
            return bad("the token review bounds must be above zero");
        }
        if self.tenant_review_rate_per_sec > self.review_rate_per_sec
            || self.tenant_review_burst > self.review_burst
        {
            return bad("a tenant's share of the token reviews is at most the bound of all peers");
        }
        if self.tenant_request_rate_per_sec == 0
            || self.tenant_request_burst == 0
            || self.request_rate_per_sec == 0
            || self.request_burst == 0
        {
            return bad("the supervisor request bounds must be above zero");
        }
        if self.tenant_request_rate_per_sec > self.request_rate_per_sec
            || self.tenant_request_burst > self.request_burst
            || self.unknown_request_rate_per_sec == 0
            || self.unknown_request_burst == 0
            || self.unknown_request_rate_per_sec > self.request_rate_per_sec
            || self.unknown_request_burst > self.request_burst
        {
            return bad(
                "a tenant's share and the unknown addresses' share of the supervisor requests are above zero and at most the bound of all",
            );
        }
        if self.tenant_launches_at_once == 0
            || self.unknown_launches_at_once == 0
            || self.tenant_launches_at_once > self.launches_at_once
            || self.unknown_launches_at_once > self.launches_at_once
        {
            return bad(
                "a tenant's share and the unknown addresses' share of the launches at once are above zero and at most the bound of all",
            );
        }
        // The bounds carry the instances they serve, with half again as headroom (Kimi, run 17,
        // second re-check finding 3): each sandbox needs a review per REVIEW_TTL (its cached
        // review expires) and a request per token poll (30 s), so a tenant at its instance cap,
        // and all instances, are served in steady state; a tenant's cap of new sandboxes gets
        // its reviews within the supervisor's 60 s launch window.
        // In u128 and rounded up (third re-check finding 3): instances * 3/2 / per.
        let need =
            |instances: usize, per: u64| (instances as u128 * 3).div_ceil(u128::from(per) * 2);
        let ttl = REVIEW_TTL.as_secs();
        if u128::from(self.tenant_review_rate_per_sec) < need(self.max_tenant_instances, ttl)
            || u128::from(self.review_rate_per_sec) < need(self.max_instances, ttl)
            || u128::from(self.tenant_request_rate_per_sec) < need(self.max_tenant_instances, 30)
            || u128::from(self.request_rate_per_sec) < need(self.max_instances, 30)
        {
            return bad(
                "the token review and supervisor request bounds are too low for max_tenant_instances and max_instances",
            );
        }
        if self.pids_limit.is_some_and(|p| p < 64) {
            return bad("the PID limit is at least 64");
        }
        for (r, s) in &self.routes {
            if s.address.is_empty() || s.alias.is_empty() || s.port == 0 {
                return Err(RuntimeError::Internal {
                    reason: format!("the shared service of {} is incomplete", r.as_str()),
                });
            }
        }
        Ok(())
    }
}

/// `RLIMIT_FSIZE` of an app (card SBX-2, S-1): its disk limit, so one file may fill `/tmp` and
/// no file is larger.
fn file_size_limit(limits: &ruum_core::runtime::Limits) -> u64 {
    limits
        .disk_bytes
        .max(ruum_supervisor::protocol::MIN_FILE_SIZE_LIMIT)
}

/// What this process keeps of an instance it started or woke: the log ring and the redaction
/// values of the log followers.
struct Local {
    id: InstanceId,
    identity: WorkloadIdentity,
    /// When this process made it (a start in progress has a record only after this).
    made: Instant,
    /// One token rotation at a time.
    rotating: tokio::sync::Mutex<()>,
    redactors: Mutex<Option<Arc<Mutex<Redactors>>>>,
    st: Mutex<LocalSt>,
}

struct LocalSt {
    ring: Ring,
    base: Vec<String>,
    tokens: VecDeque<String>,
    followed_run: u32,
    followers: Vec<JoinHandle<()>>,
    /// The last request (`touch`) this process saw.
    touched_ms: i64,
    ended_at: Option<Instant>,
    /// Since when the instance is scaled to zero (`None` while a run is live or after its end).
    parked_at: Option<Instant>,
}

impl LocalSt {
    fn values(&self) -> Vec<String> {
        let mut v = self.base.clone();
        v.extend(self.tokens.iter().cloned());
        v
    }

    /// The instance ended: its logs leave the live budget (S-91) and start their retention.
    fn set_ended(&mut self) {
        self.parked_at = None;
        if self.ended_at.is_none() {
            self.ended_at = Some(Instant::now());
        }
        self.ring.leave_budget();
    }

    /// The instance scaled to zero: its logs leave the live budget and count to the ended cap.
    fn set_parked(&mut self) {
        if self.parked_at.is_none() {
            self.parked_at = Some(Instant::now());
        }
        self.ring.leave_budget();
    }
}

struct StaticInst {
    identity: WorkloadIdentity,
    kind: &'static str,
    limits: Limits,
    started_at: OffsetDateTime,
    state: InstanceState,
}

struct Inner {
    cfg: KubeConfig,
    api: Api,
    registry_http: reqwest::Client,
    egress: Arc<dyn EgressRegistry>,
    usage: Arc<dyn RuntimeUsageSink>,
    statics: Mutex<HashMap<InstanceId, StaticInst>>,
    locals: Mutex<HashMap<InstanceId, Arc<Local>>>,
    /// The address of each running instance this process saw (for the gateway), with the run
    /// it belongs to: an observation of another run or state forgets it, so the gateway never
    /// gets the address of an earlier run (which can be another pod by now).
    addrs: Mutex<HashMap<InstanceId, (u32, String, u16)>>,
    last_register: Mutex<HashMap<String, Instant>>,
    /// The byte budget of the running instances' log rings (S-91).
    live: Arc<LogBudget>,
    /// Positive `TokenReview`s: the token's SHA-256, the pod name and uid, and until when.
    reviews: Mutex<HashMap<[u8; 32], CachedReview>>,
    /// The places of the launches in work ([`KubeConfig::launches_at_once`]).
    launches: Arc<LaunchPlaces>,
    /// The highest seal generation this process saw per record (instance and record uid): the
    /// cheap first check; the shared authority is `ledger` (backlog I620-9).
    gens: Mutex<HashMap<(InstanceId, String), u64>>,
    /// The generation marks and launches shared by every server process (backlog I620-9).
    ledger: Arc<dyn SealLedger>,
    /// Supervisor requests per peer address in the current window.
    peers: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    /// `TokenReview`s per peer address in the current window, and the token bucket of all
    /// peers together (last refill, tokens): backlog I620-12.
    peer_reviews: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    review_bucket: Mutex<(Instant, f64)>,
    /// The token bucket of each tenant's share (last refill, tokens).
    tenant_reviews: Mutex<HashMap<TenantId, (Instant, f64)>>,
    /// The bound of whole supervisor requests: each tenant's bucket and the bucket of all
    /// (Kimi, run 17, re-check finding 1).
    tenant_requests: Mutex<HashMap<TenantId, (Instant, f64)>>,
    request_bucket: Mutex<(Instant, f64)>,
    /// The share of requests from addresses of no known tenant.
    unknown_requests: Mutex<(Instant, f64)>,
    /// The tenant and the uid of the pod at a peer address (the sweep's list, and the
    /// pre-check), and when it was noted.
    peer_tenants: Mutex<HashMap<IpAddr, PeerPod>>,
    /// The addresses whose pre-check failed, and since when ([`PEER_QUARANTINE`]).
    refused_peers: Mutex<HashMap<IpAddr, Instant>>,
    /// The seal checks this process found true, per live instance (backlog I620-8): the seal
    /// is opened once per run, not at every observation.
    sealed_runs: Mutex<HashMap<InstanceId, SealedRun>>,
    /// Where runs get their workload tokens (card RT-TOKEN, [`KubeDriver::set_run_tokens`]):
    /// a fresh token at each launch, a new one at a token request once the current one is
    /// [`RENEW_AFTER`] old. Unset: the token of the spec and of rotations only.
    run_tokens: std::sync::OnceLock<Arc<dyn RunTokens>>,
    /// The gateway's public app-token keys (card APP-KEYS, [`KubeDriver::set_app_keys`]): in
    /// every launch and token answer; the supervisor writes the file. Unset: no key file.
    app_keys: std::sync::OnceLock<Arc<AppKeys>>,
    /// The clock of the tokens' ages (milliseconds since the Unix epoch); the tests move it.
    token_clock: Mutex<Option<TokenClock>>,
    /// Per instance, the time (of [`Inner::token_now`]) before which a token request does not
    /// ask the source again, after a renewal whose source failed or gave no token (review of
    /// RT-TOKEN, required change 2). The sweep drops the entries that passed.
    mint_after: Mutex<HashMap<InstanceId, i64>>,
    /// How many token requests reached the rotation lock of their instance (tests).
    renewal_lock_waits: std::sync::atomic::AtomicUsize,
}

/// A clock of milliseconds since the Unix epoch.
type TokenClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// A seal check found true (backlog I620-8): the record (its uid and the digest of its fixed
/// fields) whose seal names the pod of `uid` for `run`. A hit needs all four to match the record
/// read now, so a record changed or made again after the check is opened again (independent Kimi
/// review of I620-R, finding 1).
#[derive(PartialEq, Eq)]
struct SealedRun {
    run: u32,
    pod_uid: String,
    record_uid: String,
    digest: String,
}

/// The pod at a peer address: its tenant, its uid and when it was noted.
type PeerPod = (TenantId, String, Instant);

/// A positive `TokenReview` kept: the pod name and uid, its tenant (the pod's label, read by the
/// pre-check), and until when.
type CachedReview = (String, String, TenantId, Instant);

/// The first seal of a new instance (backlog I620-16): the sealed values as `start` made them
/// (their digest is of the record as made, from memory) and the uid of the record's ConfigMap
/// from the API server's answer to the create.
#[derive(Clone, Copy)]
struct Fresh<'a> {
    sealed: &'a Sealed,
    record_uid: &'a str,
}

/// The Kubernetes driver (see the module docs).
pub struct KubeDriver {
    inner: Arc<Inner>,
    sweeper: Option<JoinHandle<()>>,
}

impl Drop for KubeDriver {
    fn drop(&mut self) {
        if let Some(s) = self.sweeper.take() {
            s.abort();
        }
    }
}

fn not_found(instance: InstanceId) -> RuntimeError {
    RuntimeError::NotFound { instance }
}

fn state_err(operation: &str, state: &InstanceState) -> RuntimeError {
    RuntimeError::InvalidState {
        operation: operation.to_owned(),
        state: state.name().to_owned(),
    }
}

fn ms(d: Duration) -> i64 {
    d.as_millis().min(i64::MAX as u128) as i64
}

impl KubeDriver {
    /// A driver over the API of `cfg`. It makes no API call here; a sweep task starts on the
    /// current Tokio runtime.
    pub fn new(
        cfg: KubeConfig,
        egress: Arc<dyn EgressRegistry>,
        usage: Arc<dyn RuntimeUsageSink>,
    ) -> Result<Self, RuntimeError> {
        Self::with_ledger(cfg, egress, usage, Arc::new(MemoryLedger::new()))
    }

    /// [`KubeDriver::new`] with the anti-rollback ledger that every server process shares
    /// (backlog I620-9): `ruum-server` passes the platform database's. With
    /// [`KubeDriver::new`] the ledger is this process's own ([`MemoryLedger`]).
    pub fn with_ledger(
        cfg: KubeConfig,
        egress: Arc<dyn EgressRegistry>,
        usage: Arc<dyn RuntimeUsageSink>,
        ledger: Arc<dyn SealLedger>,
    ) -> Result<Self, RuntimeError> {
        let mut driver = Self::unswept(cfg, egress, usage, ledger)?;
        driver.sweeper = tokio::runtime::Handle::try_current()
            .ok()
            .map(|h| h.spawn(driver.sweeps()));
        Ok(driver)
    }

    /// [`KubeDriver::with_ledger`] without the sweep task: the caller runs [`Self::sweeps`], or a
    /// process that lives for one command never sweeps.
    pub fn unswept(
        cfg: KubeConfig,
        egress: Arc<dyn EgressRegistry>,
        usage: Arc<dyn RuntimeUsageSink>,
        ledger: Arc<dyn SealLedger>,
    ) -> Result<Self, RuntimeError> {
        cfg.check()?;
        let api = Api::new(
            &cfg.api_url,
            &cfg.namespace,
            cfg.token_file.clone(),
            cfg.ca_file.as_deref(),
            cfg.api_timeout,
        )?;
        let registry_http = reqwest::Client::builder()
            .no_proxy()
            .timeout(cfg.api_timeout)
            .build()
            .map_err(|e| RuntimeError::Internal {
                reason: format!("the registry client: {e}"),
            })?;
        let live = LogBudget::new(cfg.max_live_log_bytes, cfg.max_tenant_live_log_bytes);
        let launches = LaunchPlaces::new(
            cfg.launches_at_once,
            cfg.tenant_launches_at_once,
            cfg.unknown_launches_at_once,
        );
        let review_burst = cfg.review_burst;
        let request_burst = cfg.request_burst;
        let unknown_burst = cfg.unknown_request_burst;
        let inner = Arc::new(Inner {
            cfg,
            api,
            registry_http,
            egress,
            usage,
            statics: Mutex::new(HashMap::new()),
            locals: Mutex::new(HashMap::new()),
            addrs: Mutex::new(HashMap::new()),
            last_register: Mutex::new(HashMap::new()),
            live,
            reviews: Mutex::new(HashMap::new()),
            launches,
            gens: Mutex::new(HashMap::new()),
            ledger,
            peers: Mutex::new(HashMap::new()),
            peer_reviews: Mutex::new(HashMap::new()),
            review_bucket: Mutex::new((Instant::now(), f64::from(review_burst))),
            tenant_reviews: Mutex::new(HashMap::new()),
            tenant_requests: Mutex::new(HashMap::new()),
            request_bucket: Mutex::new((Instant::now(), f64::from(request_burst))),
            unknown_requests: Mutex::new((Instant::now(), f64::from(unknown_burst))),
            peer_tenants: Mutex::new(HashMap::new()),
            refused_peers: Mutex::new(HashMap::new()),
            sealed_runs: Mutex::new(HashMap::new()),
            run_tokens: std::sync::OnceLock::new(),
            app_keys: std::sync::OnceLock::new(),
            token_clock: Mutex::new(None),
            mint_after: Mutex::new(HashMap::new()),
            renewal_lock_waits: std::sync::atomic::AtomicUsize::new(0),
        });
        Ok(Self {
            inner,
            sweeper: None,
        })
    }

    /// The sweeps of this driver, one every `sweep_every`, until the driver is dropped.
    pub fn sweeps(&self) -> impl Future<Output = ()> + Send + use<> {
        sweep_loop(Arc::downgrade(&self.inner))
    }

    /// Where the gateway reaches a running instance: the pod's address and the service port
    /// that the last `status` of this process saw. The core's sandbox directory calls `status`
    /// before it asks (its locator).
    pub fn upstream(&self, instance: InstanceId) -> Option<(String, u16)> {
        self.inner
            .addrs
            .lock()
            .expect("addrs lock")
            .get(&instance)
            .map(|(_, ip, port)| (ip.clone(), *port))
    }

    /// How many instances this process keeps the logs of (the tests).
    #[doc(hidden)]
    pub fn kept_instances(&self) -> usize {
        self.inner.locals.lock().expect("locals lock").len()
    }

    /// One sweep now (the tests; the task runs it every `sweep_every`).
    pub async fn sweep(&self) {
        self.inner.sweep().await;
    }

    /// The bytes of the running instances' log rings, in all or of one tenant (the tests).
    #[doc(hidden)]
    pub fn live_log_bytes(&self, tenant: Option<TenantId>) -> usize {
        self.inner.live.used(tenant)
    }

    /// How many runs' seal checks this process remembers (backlog I620-8), for the tests.
    #[doc(hidden)]
    pub fn remembered_seal_checks(&self) -> usize {
        self.inner
            .sealed_runs
            .lock()
            .expect("sealed runs lock")
            .len()
    }

    /// Sets where runs get their workload tokens (card RT-TOKEN; `ruum_core::runtime::run_tokens`):
    /// each launch answers a freshly minted token, and a token request a new one once the
    /// current one is [`KubeConfig::token_renew_after`] old, on the process that follows the
    /// run's log (on another process only once it is twice that old). Once per driver: `false`
    /// when it was set before.
    pub fn set_run_tokens(&self, tokens: Arc<dyn RunTokens>) -> bool {
        self.inner.run_tokens.set(tokens).is_ok()
    }

    /// Sets the public app-token keys that every sandbox gets as a file (card APP-KEYS;
    /// `ruum_core::runtime::app_keys`): each launch answers the set of now, and each token
    /// request of a running sandbox (every 30 s) too, so a new key reaches a run that lives. Once
    /// per driver: `false` when it was set before.
    pub fn set_app_keys(&self, keys: Arc<AppKeys>) -> bool {
        self.inner.app_keys.set(keys).is_ok()
    }

    /// Replaces the clock of the tokens' ages (milliseconds since the Unix epoch), for the
    /// tests of the renewal.
    #[doc(hidden)]
    pub fn set_token_clock(&self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.inner.token_clock.lock().expect("token clock lock") = Some(clock);
    }

    /// How many token requests reached the rotation lock of their instance to renew (tests of
    /// the renewal order).
    #[doc(hidden)]
    pub fn renewal_lock_waits(&self) -> usize {
        self.inner
            .renewal_lock_waits
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many instances wait out a renewal retry (tests: the sweep drops the entries that
    /// passed).
    #[doc(hidden)]
    pub fn renewal_backoffs(&self) -> usize {
        self.inner.mint_after.lock().expect("mint_after lock").len()
    }

    /// `POST /v1/launch` of the supervisor listener (backlog S-89; `docs/STEP3.md` "The sandbox
    /// supervisor" 4): the launch data, as JSON, for the pod whose projected token is `bearer`,
    /// from the connection's peer address `peer`, once per pod. Every refusal names no value.
    ///
    /// The launch runs in a task of its own (card SANDBOX-2, RUNTIME-3): a caller that goes away
    /// (the supervisor closed its connection, the listener's time limit) does not stop it half
    /// way, so a claim in the ledger whose launch surely did not happen is always released. Each
    /// step has a time limit, and the launches at once are bounded, for all and for each tenant
    /// ([`KubeConfig::launches_at_once`]).
    pub async fn supervisor_launch(
        &self,
        bearer: &str,
        peer: IpAddr,
    ) -> Result<Vec<u8>, LaunchRefusal> {
        let started = tokio::time::Instant::now();
        let Some(mut place) = self.inner.launches.take(canonical(peer)) else {
            tracing::warn!(target: "ruum::runtime", "too many launches at once");
            return Err(LaunchRefusal::TooMany);
        };
        let (inner, bearer) = (self.inner.clone(), bearer.to_owned());
        tokio::spawn(async move {
            inner
                .supervisor(&bearer, peer, Some(&mut place), None, started)
                .await
        })
        .await
        .unwrap_or(Err(LaunchRefusal::NotReady))
    }

    /// `POST /v1/token` of the supervisor listener: the current workload token, as JSON, for a
    /// pod that took its launch data. `token_key` is the request's
    /// `ruum_supervisor::protocol::TOKEN_KEY_HEADER`: a run launched with a token key gets a
    /// token only with that key (card RT-TOKEN), so the app, which can present the pod's
    /// projected token too, never gets a token its supervisor did not redact first.
    pub async fn supervisor_token(
        &self,
        bearer: &str,
        peer: IpAddr,
        token_key: Option<&str>,
    ) -> Result<Vec<u8>, LaunchRefusal> {
        let started = tokio::time::Instant::now();
        self.inner
            .supervisor(bearer, peer, None, token_key, started)
            .await
    }
}

/// The Kubernetes driver's record of its sandboxes' addresses (card RT-GATE;
/// [`ruum_core::runtime::peers`]): the sandbox pod at the peer's address, read from the API
/// server at each lookup (no cache, so every server replica answers the same, and a pod that
/// another replica deleted is gone at once). See [`peer_of_pods`] for the rules on the pods;
/// then the pod must be the one its instance record's seal names and launched
/// ([`Inner::launched_pod`]), so a pod that a writer of pods made with a sandbox's name and
/// labels never answers (Kimi review of RT-GATE, finding 1).
#[async_trait]
impl ruum_core::runtime::PeerBook for KubeDriver {
    async fn peer(&self, peer: IpAddr) -> Result<ruum_core::runtime::PeerLookup, RuntimeError> {
        use ruum_core::runtime::PeerLookup;
        let peer = canonical(peer);
        let inner = &self.inner;
        let mut sel: Vec<(&str, &str)> = vec![(LABEL_MANAGED, MANAGED)];
        for (k, v) in &inner.cfg.extra_labels {
            sel.push((k.as_str(), v.as_str()));
        }
        // The field selector narrows the list on the server; the rules below check the
        // addresses of each pod again.
        let pods = inner
            .api
            .list_where(Kind::Pod, &sel, Some(&format!("status.podIP={peer}")))
            .await?;
        match sandbox_pod_at(&pods, peer) {
            PodAt::One(sandbox, pod) => {
                if let Err(why) = inner.launched_pod(&sandbox, pod).await? {
                    tracing::warn!(
                        target: "ruum::security",
                        event = "runtime_peer_pod_refused",
                        instance = %sandbox.instance.0,
                        %peer,
                        reason = why,
                        "a sandbox pod at a caller's address is not the one its record launched"
                    );
                    return Ok(PeerLookup::Unknown);
                }
                Ok(PeerLookup::Sandbox(sandbox))
            }
            PodAt::None => Ok(PeerLookup::Unknown),
            PodAt::Many => Ok(PeerLookup::Ambiguous),
        }
    }
}

impl Inner {
    /// Whether `pod` is the pod its instance record launched (card RT-GATE): the record (not
    /// being deleted) is of that instance and identity, runs, and its seal (which only the
    /// driver can write) names this pod's uid for this pod's run and lists the uid as launched.
    /// `Ok(Err(why))`: not that pod; `Err`: the record cannot be read now (the check fails
    /// closed).
    async fn launched_pod(
        &self,
        sandbox: &ruum_core::runtime::SandboxPeer,
        pod: &Value,
    ) -> Result<Result<(), &'static str>, RuntimeError> {
        let Some((id, run)) = pod
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .and_then(sandbox_pod)
        else {
            return Ok(Err("not a sandbox pod name"));
        };
        let Some(pod_uid) = pod.pointer("/metadata/uid").and_then(Value::as_str) else {
            return Ok(Err("the pod has no uid"));
        };
        let cm = match self.reload(id).await {
            Ok(cm) => cm,
            Err(RuntimeError::NotFound { .. }) => return Ok(Err("the instance has no record")),
            Err(e) => return Err(e),
        };
        if cm
            .pointer("/metadata/deletionTimestamp")
            .is_some_and(|t| !t.is_null())
        {
            return Ok(Err("the instance record is being deleted"));
        }
        let Ok((rec, _, rec_uid)) = record_parts(&cm) else {
            return Ok(Err("the record does not read"));
        };
        if rec.instance != id || rec.identity != sandbox.identity {
            return Ok(Err("the record is of another instance or identity"));
        }
        if !matches!(rec.state, InstanceState::Starting | InstanceState::Running) || rec.run != run
        {
            return Ok(Err("the record does not run this pod's run"));
        }
        let Some(s) = self.unsealed(&rec, &rec_uid) else {
            return Ok(Err("the seal does not open or does not match the record"));
        };
        if s.run != run || s.pod_uid.as_deref() != Some(pod_uid) {
            return Ok(Err("the seal names another pod"));
        }
        if !s.launched.iter().any(|u| u == pod_uid) {
            return Ok(Err("the pod was never launched"));
        }
        Ok(Ok(()))
    }
}

/// The sandbox at `peer` among `pods` (card RT-GATE). A pod counts only when it is one of the
/// driver's sandbox pods (its name is `ruum-i-<instance>-<run>` and its labels name that
/// instance, a tenant, an app, a deployment and an environment), lists `peer` among its status
/// addresses, runs (`phase: Running`) and is not being deleted (no `deletionTimestamp`: a pod
/// the driver stopped, scaled to zero or replaced has one from the moment of the delete, before
/// its address can be given to another pod). Exactly one such pod: its sandbox. None:
/// `unknown`. More than one, or one beside another pod at that address that has not ended
/// (`Pending`, `Unknown`, or being deleted): `ambiguous`, never a guess.
pub fn peer_of_pods(pods: &[Value], peer: IpAddr) -> ruum_core::runtime::PeerLookup {
    use ruum_core::runtime::PeerLookup;
    match sandbox_pod_at(pods, peer) {
        PodAt::One(s, _) => PeerLookup::Sandbox(s),
        PodAt::None => PeerLookup::Unknown,
        PodAt::Many => PeerLookup::Ambiguous,
    }
}

/// What [`sandbox_pod_at`] found.
enum PodAt<'a> {
    One(ruum_core::runtime::SandboxPeer, &'a Value),
    None,
    Many,
}

/// The rules of [`peer_of_pods`], with the pod.
fn sandbox_pod_at(pods: &[Value], peer: IpAddr) -> PodAt<'_> {
    use crate::driver::{LABEL_APP, LABEL_DEPLOYMENT, LABEL_ENV, LABEL_INSTANCE, LABEL_TENANT};
    use ruum_core::runtime::{Environment, SandboxPeer};
    let peer = canonical(peer);
    let mut found: Vec<(SandboxPeer, &Value)> = Vec::new();
    let mut others = 0usize;
    for p in pods {
        if !pod_ips(p).into_iter().any(|ip| canonical(ip) == peer) {
            continue;
        }
        let phase = p.pointer("/status/phase").and_then(Value::as_str);
        if matches!(phase, Some("Succeeded" | "Failed")) {
            // Ended: its containers are gone and so is its hold on the address.
            continue;
        }
        let deleting = p.pointer("/metadata/deletionTimestamp").is_some();
        let label = |k: &str| {
            p.pointer(&format!("/metadata/labels/{}", k.replace('/', "~1")))
                .and_then(Value::as_str)
        };
        let uuid_of = |k: &str| label(k).and_then(|v| uuid::Uuid::parse_str(v).ok());
        let named = p
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .and_then(sandbox_pod);
        let env = match label(LABEL_ENV) {
            Some("live") => Some(Environment::Live),
            Some("preview") => Some(Environment::Preview),
            _ => None,
        };
        let sandbox = match (
            named,
            uuid_of(LABEL_INSTANCE),
            uuid_of(LABEL_TENANT),
            uuid_of(LABEL_APP),
            uuid_of(LABEL_DEPLOYMENT),
            env,
        ) {
            (Some((id, _)), Some(inst), Some(t), Some(a), Some(d), Some(e)) if id.0 == inst => {
                Some(SandboxPeer {
                    identity: WorkloadIdentity {
                        tenant: TenantId(t),
                        app: ruum_core::ids::NodeId(a),
                        deployment: d,
                        environment: e,
                    },
                    instance: id,
                })
            }
            _ => None,
        };
        match sandbox {
            Some(s) if !deleting && phase == Some("Running") => found.push((s, p)),
            _ => others += 1,
        }
    }
    match (found.as_slice(), others) {
        ([], _) => PodAt::None,
        ([(one, p)], 0) => PodAt::One(*one, p),
        _ => PodAt::Many,
    }
}

/// Why the supervisor listener refuses a request. The server answers `403`, `503` or `429`
/// without a detail; the driver logs the reason (never a value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchRefusal {
    /// Not this pod's, not now, not again: `403`.
    Forbidden,
    /// The pod's run is not sealed yet, or the API server cannot be asked: `503` (the supervisor
    /// tries again).
    NotReady,
    /// Too many requests from the peer address: `429`.
    TooMany,
}

impl Inner {
    fn local(&self, id: InstanceId) -> Option<Arc<Local>> {
        self.locals.lock().expect("locals lock").get(&id).cloned()
    }

    /// The time of the tokens' ages: milliseconds since the Unix epoch.
    fn token_now(&self) -> i64 {
        let clock = self.token_clock.lock().expect("token clock lock").clone();
        clock.map_or_else(pod::now_ms, |c| c())
    }

    /// Adds workload tokens to the values that `local`'s log followers redact (the current
    /// run's redactors too), each once; the oldest kept token goes past [`MAX_KEPT_TOKENS`].
    /// A token of a launch or a renewal of another server process, or of a wake there, reaches
    /// the process that follows the log this way (card RT-TOKEN): at once in this process, at
    /// its next sweep in another one. The sandbox supervisor redacts it before the app reads it.
    fn learn_tokens<'a>(&self, local: &Local, tokens: impl IntoIterator<Item = &'a str>) {
        let all = {
            let mut st = local.st.lock().expect("local lock");
            let mut changed = false;
            for t in tokens {
                if t.is_empty() || st.tokens.iter().any(|k| k == t) {
                    continue;
                }
                st.tokens.push_back(t.to_owned());
                changed = true;
            }
            if !changed {
                return;
            }
            while st.tokens.len() > MAX_KEPT_TOKENS {
                st.tokens.pop_front();
            }
            st.values()
        };
        if let Some(r) = local.redactors.lock().expect("redactors lock").as_ref() {
            r.lock().unwrap_or_else(|p| p.into_inner()).set(&all);
        }
    }

    /// A new workload token of a run of `identity` (card RT-TOKEN): `Ok(None)` without a
    /// source, or when the source gives none (the deployment no longer serves). A token that
    /// fails the driver's checks is an error.
    async fn mint_token(
        &self,
        identity: &WorkloadIdentity,
    ) -> Result<Option<String>, RuntimeError> {
        let Some(source) = self.run_tokens.get() else {
            return Ok(None);
        };
        let minted = tokio::time::timeout(MINT_TIMEOUT, source.mint(identity))
            .await
            .map_err(|_| RuntimeError::Unavailable {
                reason: "the workload token source did not answer in time".to_owned(),
            })?;
        let Some(t) = minted? else {
            return Ok(None);
        };
        let t = t.expose().to_owned();
        if t.is_empty() {
            return Err(RuntimeError::invalid("workload_token", "must not be empty"));
        }
        check_secret_value("workload_token", &t)?;
        Ok(Some(t))
    }

    fn check_spec(&self, spec: &WorkloadSpec) -> Result<(), RuntimeError> {
        for v in &spec.env {
            if RESERVED_ENV.contains(&v.name.as_str()) {
                return Err(RuntimeError::invalid(
                    "env",
                    format!("{} is set by the platform", v.name),
                ));
            }
            if let EnvValue::Secret(s) = &v.value {
                check_secret_value("env", s.expose())?;
            }
        }
        for s in &spec.previous_secrets {
            check_secret_value("previous_secrets", s.expose())?;
        }
        check_secret_value("workload_token", spec.workload_token.expose())?;
        check_secret_set(&spec.redacted_values())?;
        for (field, v) in [
            ("limits.memory_bytes", spec.limits.memory_bytes),
            ("limits.disk_bytes", spec.limits.disk_bytes),
        ] {
            if i64::try_from(v).is_err() {
                return Err(RuntimeError::invalid(field, "too large"));
            }
        }
        match &spec.kind {
            WorkloadKind::Service(_) | WorkloadKind::Job(_) => {}
            other => {
                return Err(RuntimeError::UnsupportedKind {
                    kind: other.name().to_owned(),
                });
            }
        }
        for r in &spec.routes {
            if !self.cfg.routes.contains_key(r) {
                return Err(RuntimeError::Unavailable {
                    reason: format!("the driver has no shared service for {}", r.as_str()),
                });
            }
        }
        Ok(())
    }

    /// The image reference after the digest was found in the repository of the spec's tenant
    /// and app, at the registry itself.
    async fn image(
        &self,
        identity: &WorkloadIdentity,
        digest: &OciDigest,
    ) -> Result<String, RuntimeError> {
        let Some(registry) = &self.cfg.registry else {
            return Err(RuntimeError::ImageNotFound {
                image: digest.to_string(),
            });
        };
        let base = self
            .cfg
            .registry_url
            .clone()
            .unwrap_or_else(|| format!("http://{registry}"));
        let url = format!(
            "{}/v2/{}/manifests/{}",
            base.trim_end_matches('/'),
            repository(identity),
            digest
        );
        let accept = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";
        let r = self
            .registry_auth(self.registry_http.head(&url))
            .header(reqwest::header::ACCEPT, accept)
            .send()
            .await
            .map_err(|e| RuntimeError::Unavailable {
                reason: format!("the registry: {}", e.without_url()),
            })?;
        match r.status() {
            s if s.is_success() => Ok(format!("{registry}/{}@{digest}", repository(identity))),
            reqwest::StatusCode::NOT_FOUND => Err(RuntimeError::ImageNotFound {
                image: digest.to_string(),
            }),
            s => Err(RuntimeError::Unavailable {
                reason: format!("the registry answered {s}"),
            }),
        }
    }

    /// A registry request with the driver's credential, when it has one (card I6-13).
    fn registry_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.cfg.registry_credential {
            Some((user, password)) => req.basic_auth(user, Some(password.expose())),
            None => req,
        }
    }

    /// `GET` a registry object under a cap, checked against its digest (`sha256:<hex>`).
    async fn registry_get(
        &self,
        url: &str,
        accept: &str,
        digest: &str,
    ) -> Result<Vec<u8>, RuntimeError> {
        const MAX: usize = 4 * 1024 * 1024;
        let mut r = self
            .registry_auth(self.registry_http.get(url))
            .header(reqwest::header::ACCEPT, accept)
            .send()
            .await
            .map_err(|e| RuntimeError::Unavailable {
                reason: format!("the registry: {}", e.without_url()),
            })?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(RuntimeError::ImageNotFound {
                image: digest.to_owned(),
            });
        }
        if !r.status().is_success() {
            return Err(RuntimeError::Unavailable {
                reason: format!("the registry answered {}", r.status()),
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|e| RuntimeError::Unavailable {
            reason: format!("the registry: {}", e.without_url()),
        })? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX {
                return Err(RuntimeError::UnsupportedImage {
                    reason: "an image manifest or config is over 4 MiB".to_owned(),
                });
            }
        }
        if OciDigest::of(&body).as_str() != digest {
            return Err(RuntimeError::UnsupportedImage {
                reason: "an image object does not match its digest".to_owned(),
            });
        }
        Ok(body)
    }

    /// The image's `Entrypoint` and `Cmd` (from its config at the registry, each object checked
    /// against its digest; for a multi-arch index the nodes' platform), for the supervisor's
    /// launch data (I6-20).
    async fn image_command(
        &self,
        identity: &WorkloadIdentity,
        digest: &OciDigest,
    ) -> Result<(Vec<String>, Vec<String>), RuntimeError> {
        let Some(registry) = &self.cfg.registry else {
            return Err(RuntimeError::ImageNotFound {
                image: digest.to_string(),
            });
        };
        let base = self
            .cfg
            .registry_url
            .clone()
            .unwrap_or_else(|| format!("http://{registry}"));
        let base = base.trim_end_matches('/');
        let repo = repository(identity);
        let accept = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";
        let bad = |what: &str| RuntimeError::UnsupportedImage {
            reason: format!("the image {what}"),
        };
        let raw = self
            .registry_get(
                &format!("{base}/v2/{repo}/manifests/{digest}"),
                accept,
                digest.as_str(),
            )
            .await?;
        let mut manifest: Value =
            serde_json::from_slice(&raw).map_err(|_| bad("manifest is not JSON"))?;
        if let Some(list) = manifest.get("manifests").and_then(Value::as_array) {
            let pick = list
                .iter()
                .find(|m| {
                    m.pointer("/platform/os").and_then(Value::as_str) == Some("linux")
                        && m.pointer("/platform/architecture").and_then(Value::as_str)
                            == Some(self.cfg.node_arch.as_str())
                })
                .and_then(|m| m.get("digest").and_then(Value::as_str))
                .ok_or_else(|| bad("has no manifest for the nodes' platform"))?
                .to_owned();
            let raw = self
                .registry_get(&format!("{base}/v2/{repo}/manifests/{pick}"), accept, &pick)
                .await?;
            manifest = serde_json::from_slice(&raw).map_err(|_| bad("manifest is not JSON"))?;
        }
        let config = manifest
            .pointer("/config/digest")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("manifest names no config"))?
            .to_owned();
        let raw = self
            .registry_get(&format!("{base}/v2/{repo}/blobs/{config}"), "*/*", &config)
            .await?;
        let cfg: Value = serde_json::from_slice(&raw).map_err(|_| bad("config is not JSON"))?;
        let strings = |p: &str| -> Vec<String> {
            cfg.pointer(p)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok((strings("/config/Entrypoint"), strings("/config/Cmd")))
    }

    /// The `/etc/hosts` lines of the record's routes: each shared service's address, resolved
    /// in this process.
    async fn hosts(&self, rec: &Record) -> Result<Vec<HostAlias>, RuntimeError> {
        let mut out = Vec::new();
        for r in &rec.routes {
            let s = self
                .cfg
                .routes
                .get(r)
                .ok_or_else(|| RuntimeError::Unavailable {
                    reason: format!("the driver has no shared service for {}", r.as_str()),
                })?;
            let ip = match s.address.parse::<std::net::IpAddr>() {
                Ok(ip) => ip,
                Err(_) => tokio::net::lookup_host((s.address.as_str(), s.port))
                    .await
                    .ok()
                    .and_then(|mut a| a.next())
                    .map(|a| a.ip())
                    .ok_or_else(|| RuntimeError::Unavailable {
                        reason: format!("the shared service of {} does not resolve", r.as_str()),
                    })?,
            };
            out.push(HostAlias {
                ip: ip.to_string(),
                alias: s.alias.clone(),
            });
            // The API binding addresses of the record get the internal gateway's address too:
            // the pod has no DNS (Kimi review of B-3b, finding 4).
            if *r == Route::InternalGateway {
                let values = rec.env.iter().filter_map(|e| e.value.as_deref());
                for name in ruum_core::runtime::internal_binding_hosts(&s.alias, values) {
                    out.push(HostAlias {
                        ip: ip.to_string(),
                        alias: name,
                    });
                }
            }
        }
        Ok(out)
    }

    fn network(&self, id: &WorkloadIdentity) -> NetworkId {
        // Every pod is its own network (no pod reaches another); the ID names the app and
        // environment, so two apps, or the live and the preview of one app, never share one.
        NetworkId(format!(
            "{}/{}/{}/{}",
            self.cfg.namespace,
            id.tenant.0.simple(),
            id.app.0.simple(),
            id.environment.as_str()
        ))
    }

    /// The app-token key set of now, for a launch or token answer (card APP-KEYS).
    fn app_jwks(&self) -> Option<String> {
        self.app_keys.get().map(|k| k.text().to_string())
    }

    /// What a visitor's token must hold for a run of `id` (card APP-ENV). In the launch answer and
    /// not in the pod or the record, so a wake of an instance of any release gets it.
    fn visitor_env(&self, id: &WorkloadIdentity) -> Vec<(String, String)> {
        self.app_keys
            .get()
            .iter()
            .flat_map(|k| k.visitor_env(id))
            .map(|(name, value)| (name.to_owned(), value))
            .collect()
    }

    /// The CA of the database pooler for the launch answer of a sandbox with that route.
    fn db_ca(&self, routes: &[Route]) -> Option<String> {
        routes
            .contains(&Route::Pooler)
            .then(|| self.cfg.pooler_ca.clone())
            .flatten()
    }

    fn status_of(&self, rec: &Record, health: Health) -> InstanceStatus {
        InstanceStatus {
            id: rec.instance,
            identity: rec.identity,
            kind: rec.kind.name(),
            state: rec.state,
            health,
            warming: false,
            applied: Applied {
                routes: rec.routes.clone(),
                network: Some(self.network(&rec.identity)),
                limits: rec.limits,
            },
            started_at: pod::from_ms(rec.started_at_ms),
        }
    }

    /// The record of an instance of `tenant`: `NotFound` for a missing one or one of another
    /// tenant.
    async fn record(
        &self,
        tenant: TenantId,
        id: InstanceId,
    ) -> Result<(Record, String), RuntimeError> {
        let cm = self
            .api
            .get(Kind::ConfigMap, &object_name(id))
            .await?
            .ok_or_else(|| not_found(id))?;
        match pod::read_record(&cm) {
            Some((rec, rv)) if rec.identity.tenant == tenant && rec.instance == id => Ok((rec, rv)),
            _ => Err(not_found(id)),
        }
    }

    /// Replaces the record if nobody changed it since `rv`. `Ok(false)`: somebody did.
    async fn put(&self, rec: &Record, rv: &str) -> Result<bool, RuntimeError> {
        match self
            .api
            .replace(
                Kind::ConfigMap,
                &object_name(rec.instance),
                &pod::record_body(&self.cfg, rec, Some(rv)),
            )
            .await?
        {
            Write::Done(_) => Ok(true),
            Write::Conflict => Ok(false),
            Write::Gone => Err(not_found(rec.instance)),
        }
    }

    async fn unregister(&self, pod: &str, tenant: TenantId) -> bool {
        if egress_given_up() {
            return false;
        }
        for _ in 0..if in_sweep() { 1 } else { UNREGISTER_TRIES } {
            let r = self.egress.unregister(pod, Some(tenant)).await;
            egress_answered(&r);
            if r.is_ok() {
                self.last_register
                    .lock()
                    .expect("register lock")
                    .remove(pod);
                return true;
            }
        }
        tracing::warn!(target: "ruum::runtime", pod, "the egress unregistration failed; the sweep tries again");
        false
    }

    /// The unregistration of `reg`, a registration key read from the record of `id` at its run
    /// `run`. A record can be written by a writer of ConfigMaps, and the egress proxy deletes a
    /// key without a tenant check, so only a key that is the pod name of one of this instance's
    /// runs is unregistered. Another key is left alone. The key of the run's own pod always goes
    /// too (the record may have named it before the change; an unregistration is idempotent).
    /// Independent Kimi review of I620-R, finding 4, and its re-check.
    async fn unregister_recorded(&self, rec: &Record, reg: &str) -> bool {
        self.unregister_earlier(rec, reg).await
            && self
                .unregister(&pod_name(rec.instance, rec.run), rec.identity.tenant)
                .await
    }

    /// The unregistration of `reg` when it is the pod of another run of this instance. The key
    /// of the run's own pod stays: another process may have registered it a moment ago, and the
    /// record read here may be older (backlog S-103).
    async fn unregister_earlier(&self, rec: &Record, reg: &str) -> bool {
        if reg == pod_name(rec.instance, rec.run) {
            return true;
        }
        if !own_registration(rec.instance, reg) {
            tracing::warn!(target: "ruum::runtime", instance = %rec.instance.0, "an instance record names an egress registration of another pod; that one is not unregistered");
            return true;
        }
        self.unregister(reg, rec.identity.tenant).await
    }

    fn record_usage(&self, rec: &Record) {
        self.usage.record(RuntimeUsage::Instance {
            identity: rec.identity,
            instance: rec.instance,
            run_started: pod::from_ms(rec.run_started_ms),
            ran: Self::ran(rec),
            memory_bytes: rec.limits.memory_bytes,
        });
    }

    /// The time of a run so far (card I-8): the sweep of every process sees each running
    /// sandbox, and the meter counts each second once.
    fn record_running(&self, rec: &Record) {
        self.usage.record(RuntimeUsage::Running {
            identity: rec.identity,
            instance: rec.instance,
            run_started: pod::from_ms(rec.run_started_ms),
            ran: Self::ran(rec),
            memory_bytes: rec.limits.memory_bytes,
        });
    }

    fn ran(rec: &Record) -> Duration {
        let ms = pod::now_ms().saturating_sub(rec.run_started_ms).max(1);
        Duration::from_millis(ms as u64)
    }

    /// Ends the current run: the record moves to `to` (only if nobody changed it), and the
    /// process that made the change does the rest: usage, the unregistration, then the pod.
    /// `Ok(None)`: another process was first.
    async fn end_run(
        &self,
        rec: Record,
        rv: &str,
        to: InstanceState,
    ) -> Result<Option<Record>, RuntimeError> {
        Ok(self.end_run_left(rec, rv, to).await?.map(|(rec, _)| rec))
    }

    /// [`Self::end_run`], with what its cleanup left ([`Self::finish_cleanup`]).
    async fn end_run_left(
        &self,
        mut rec: Record,
        rv: &str,
        to: InstanceState,
    ) -> Result<Option<(Record, Left)>, RuntimeError> {
        let was_running = matches!(rec.state, InstanceState::Starting | InstanceState::Running);
        let pod = pod_name(rec.instance, rec.run);
        let registered = rec.registered.clone();
        rec.state = to;
        if matches!(to, InstanceState::Stopped | InstanceState::Exited(_)) {
            rec.ended_ms = Some(pod::now_ms());
        }
        if !self.put(&rec, rv).await? {
            return Ok(None);
        }
        if was_running {
            self.record_usage(&rec);
        }
        self.addrs.lock().expect("addrs lock").remove(&rec.instance);
        // An exited pod holds no address and no resources; it stays until the logs are read
        // (the sweep removes it after `EXITED_POD_KEEP`).
        let delete_pod = !matches!(to, InstanceState::Exited(_));
        // The record returned names no registration once the unregistration is done (or there
        // was none), so the caller may delete the pod.
        let left = self
            .finish_cleanup(rec.clone(), registered, delete_pod.then_some(pod.as_str()))
            .await;
        if left != Left::Registration {
            rec.registered = None;
        }
        if let Some(l) = self.local(rec.instance) {
            let mut st = l.st.lock().expect("local lock");
            match to {
                InstanceState::Stopped | InstanceState::Exited(_) => st.set_ended(),
                InstanceState::ScaledToZero => st.set_parked(),
                _ => {}
            }
        }
        Ok(Some((rec, left)))
    }

    /// The record of `id` with its ConfigMap's uid (the seal's associated data).
    async fn record_with_uid(
        &self,
        id: InstanceId,
    ) -> Result<(Record, String, String), RuntimeError> {
        let cm = self.reload(id).await?;
        record_parts(&cm)
    }

    /// Forgets the ledger rows of a record whose `DELETE` the API server accepted, once a read
    /// shows that record (its uid) gone. A finalizer keeps a deleted ConfigMap readable and
    /// writable under the same uid, and a writer of ConfigMaps can add one: its rows must stay,
    /// or a seal put back into it would get a second launch (Kimi, run 17, finding 1). A record
    /// that stays keeps its rows; once it goes without this process seeing it, they are left
    /// behind (ids only, for a uid that never comes back).
    async fn forget_deleted(&self, tenant: TenantId, id: InstanceId, record_uid: &str) {
        match self.api.get(Kind::ConfigMap, &object_name(id)).await {
            Ok(Some(cm))
                if cm.pointer("/metadata/uid").and_then(Value::as_str) == Some(record_uid) =>
            {
                tracing::warn!(target: "ruum::runtime", instance = %id.0, "a deleted instance record is still there (a finalizer): its seal ledger rows stay");
                return;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(target: "ruum::runtime", code = e.code(), "a deleted instance record cannot be read again: its seal ledger rows stay");
                return;
            }
        }
        let r = RecordRef {
            tenant,
            instance: id,
            record_uid: record_uid.to_owned(),
        };
        if let Err(e) = self.ledger.forget(&r).await {
            tracing::warn!(target: "ruum::runtime", code = e.code(), "the seal ledger kept the marks of a deleted record");
        }
    }

    fn key(&self) -> &RecordKey {
        // `KubeConfig::check` refuses a configuration without it.
        self.cfg.record_key.as_ref().expect("the record key")
    }

    /// The sealed part of a record, opened and checked against the record's fixed fields.
    /// `None`: no seal yet, or one that does not open or does not match (a writer without the
    /// record key changed the record).
    fn unsealed(&self, rec: &Record, record_uid: &str) -> Option<Sealed> {
        let s = seal::unseal(
            self.key(),
            &object_name(rec.instance),
            record_uid,
            rec.sealed.as_deref()?,
        )?;
        (s.digest == pod::fixed_digest(rec)).then_some(s)
    }

    /// Notes the generation of a seal this process read or wrote, at the shared ledger too
    /// (backlog I620-9); `Ok(false)` for a generation below the highest any server process saw
    /// for this record (a seal put back, or a read from before another write: read again).
    async fn fresh_gen(
        &self,
        rec: &Record,
        record_uid: &str,
        generation: u64,
    ) -> Result<bool, RuntimeError> {
        let key = (rec.instance, record_uid.to_owned());
        if self
            .gens
            .lock()
            .expect("gens lock")
            .get(&key)
            .is_some_and(|seen| generation < *seen)
        {
            return Ok(false);
        }
        let r = RecordRef {
            tenant: rec.identity.tenant,
            instance: rec.instance,
            record_uid: record_uid.to_owned(),
        };
        if !self.ledger.observe(&r, generation).await? {
            return Ok(false);
        }
        let mut g = self.gens.lock().expect("gens lock");
        let seen = g.entry(key).or_insert(0);
        *seen = (*seen).max(generation);
        Ok(true)
    }

    /// Seals `s` into `rec`, whose ConfigMap has `uid`, and checks that the record fits it
    /// ([`check_record_size`], an `invalid` error). The copy of the pod ([`Sealed::sent_pod`])
    /// repeats the plain environment, so an instance with a large one can fit only without it:
    /// then the seal has no copy and the pod is held to the settings of the process that
    /// checks, as in the release before (independent Kimi review of SANDBOX-2, finding 6). So
    /// the copy never keeps an instance from its start, its wake or a new token.
    fn seal_into(&self, rec: &mut Record, uid: &str, s: &mut Sealed) -> Result<(), RuntimeError> {
        let name = object_name(rec.instance);
        let put = |rec: &mut Record, s: &Sealed| {
            rec.sealed = Some(
                seal::seal(self.key(), &name, uid, s)
                    .map_err(|reason| RuntimeError::Internal { reason })?,
            );
            check_record_size(rec)
        };
        match put(rec, s) {
            Err(RuntimeError::InvalidSpec { .. }) if s.sent_pod.is_some() => {
                tracing::warn!(target: "ruum::runtime", instance = %rec.instance.0, "an instance record has no room for the copy of its pod; a release with other settings refuses this pod");
                s.sent_pod = None;
                put(rec, s)
            }
            r => r,
        }
    }

    /// Changes the sealed part of the record of `id` with `change` (given the opened seal, or
    /// `fresh` for a record without one), one generation up, and writes it with the record's
    /// `resourceVersion`; a lost race reads the record again. `change` returns `false` to stop
    /// (the record moved on).
    ///
    /// The first seal binds the record this process made, not the one it reads back (backlog
    /// I620-16): `fresh` carries the digest of the fixed fields of the record as made (from
    /// memory) and the uid the API server gave its ConfigMap at the create. A record read back
    /// under another uid (deleted and made again) or with other fixed fields (a writer of
    /// ConfigMaps changed it between the create and this seal) is refused, never sealed.
    async fn reseal(
        &self,
        id: InstanceId,
        fresh: Option<Fresh<'_>>,
        change: impl Fn(&Record, &mut Sealed) -> bool,
    ) -> Result<(), RuntimeError> {
        let mut stale = false;
        for _ in 0..SEAL_TRIES {
            stale = false;
            let (mut rec, rv, uid) = self.record_with_uid(id).await?;
            let mut s = match (rec.sealed.is_some(), fresh) {
                (true, _) => self
                    .unsealed(&rec, &uid)
                    .ok_or_else(|| RuntimeError::Internal {
                        reason: "an instance record's seal does not open or does not match it"
                            .to_owned(),
                    })?,
                (false, Some(f)) => {
                    if uid != f.record_uid || pod::fixed_digest(&rec) != f.sealed.digest {
                        return Err(RuntimeError::Internal {
                            reason:
                                "the instance record changed between its create and its first seal"
                                    .to_owned(),
                        });
                    }
                    f.sealed.clone()
                }
                (false, None) => {
                    return Err(RuntimeError::Internal {
                        reason: "an instance record has no seal".to_owned(),
                    });
                }
            };
            // A seal older than one this process saw: never build on it (Kimi review of I6-20,
            // finding 2). It can be a read from before another write of this process (a launch,
            // a rotation, a new run) that the generation check saw first: read again (T-85).
            // Only a seal that stays older over every try was put back.
            if rec.sealed.is_some() && !self.fresh_gen(&rec, &uid, s.generation).await? {
                stale = true;
                continue;
            }
            if !change(&rec, &mut s) {
                return Err(RuntimeError::Unavailable {
                    reason: "the instance changed while its seal was written".to_owned(),
                });
            }
            s.generation += 1;
            s.digest = pod::fixed_digest(&rec);
            // A clear error before the API server's (backlog I620-14).
            self.seal_into(&mut rec, &uid, &mut s)?;
            if self.put(&rec, &rv).await? {
                // The new mark at the ledger; a higher one there means another process wrote
                // after this write, which is fine (this seal is no longer the newest). The
                // write is done: a ledger error only delays the mark to the next read.
                if let Err(e) = self.fresh_gen(&rec, &uid, s.generation).await {
                    tracing::warn!(target: "ruum::runtime", code = e.code(), "the seal ledger did not take a new generation");
                }
                return Ok(());
            }
        }
        if stale {
            return Err(RuntimeError::Internal {
                reason: "an older seal of the instance record was put back".to_owned(),
            });
        }
        Err(RuntimeError::Unavailable {
            reason: "the instance record changes too often".to_owned(),
        })
    }

    /// The unregistration, then the pod. With a failed unregistration the pod stays (so its
    /// address is not reused while the proxy still names this app for it) and the record keeps
    /// `registered`, for the sweep. Says what is left: [`Left::Registration`] (the pod stays
    /// too), [`Left::Pod`] (its delete failed; the sweep tries again), or [`Left::Nothing`] (no
    /// registration is left: none, done, or a key that is not this instance's).
    async fn finish_cleanup(
        &self,
        rec: Record,
        registered: Option<String>,
        pod: Option<&str>,
    ) -> Left {
        if let Some(reg) = registered {
            if !self.unregister_recorded(&rec, &reg).await {
                return Left::Registration;
            }
            // Clear `registered` (best effort: a lost race leaves it for the sweep, and an
            // unregistration is idempotent).
            if let Ok((mut now, rv)) = self.record(rec.identity.tenant, rec.instance).await
                && now.registered.as_deref() == Some(reg.as_str())
            {
                now.registered = None;
                let _ = self.put(&now, &rv).await;
            }
        }
        let Some(pod) = pod else { return Left::Nothing };
        let grace = self.cfg.stop_timeout.as_secs();
        if let Err(e) = self.api.delete(Kind::Pod, pod, Some(grace)).await {
            tracing::warn!(target: "ruum::runtime", code = e.code(), "deleting a sandbox pod failed; the sweep tries again");
            return Left::Pod;
        }
        Left::Nothing
    }

    /// Keeps the gateway's address of an instance only when it belongs to `run` (`None`: forgets
    /// it).
    fn keep_addr(&self, id: InstanceId, run: Option<u32>) {
        let mut addrs = self.addrs.lock().expect("addrs lock");
        if addrs.get(&id).is_some_and(|(r, _, _)| Some(*r) != run) {
            addrs.remove(&id);
        }
    }

    /// Whether the seal of the record `cm` names `pod` (its uid) for the record's run (backlog
    /// I620-8). Remembered per instance once true; a seal that does not open is `false`.
    fn run_sealed(&self, cm: &Value, rec: &Record, pod: &Value) -> bool {
        let Some(pod_uid) = pod.pointer("/metadata/uid").and_then(Value::as_str) else {
            return false;
        };
        let record_uid = cm
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let now = SealedRun {
            run: rec.run,
            pod_uid: pod_uid.to_owned(),
            record_uid: record_uid.to_owned(),
            digest: pod::fixed_digest(rec),
        };
        if self
            .sealed_runs
            .lock()
            .expect("sealed runs lock")
            .get(&rec.instance)
            == Some(&now)
        {
            return true;
        }
        let sealed = self
            .unsealed(rec, record_uid)
            .is_some_and(|s| s.run == rec.run && s.pod_uid.as_deref() == Some(pod_uid));
        let mut runs = self.sealed_runs.lock().expect("sealed runs lock");
        if sealed {
            runs.insert(rec.instance, now);
        } else {
            runs.remove(&rec.instance);
        }
        sealed
    }

    /// The exit of an ended pod as the platform reports it (card SANDBOX-2, RUNTIME-2): a pod
    /// that never took its launch data never ran the app, so an exit code is its supervisor's
    /// (125) and the end is the platform's (`Killed`), not a crash of the app; so is the end of a
    /// supervisor that ran out of memory before the launch. No automatic rollback counts it and
    /// the next request starts the app again. The seal decides, not the code, which an app can
    /// choose too. A record read from before the launch was written gives
    /// `Killed` here for a launched pod, but its write then loses to the newer record, and the
    /// caller looks again.
    ///
    /// A service whose pod Kubernetes removed while its record says that it runs was ended by the
    /// platform too (a node drain, an eviction, a delete by hand): its app ends on the `SIGTERM`
    /// with a code of its own (often 143), and the pod shows that code for a while.
    /// [`pod::view_for_run`] gives `Killed` for it. An app that ended before the delete keeps its
    /// exit ([`ended_before_its_delete`]). The driver's own stops change the record first, and an app
    /// cannot delete its pod. A job keeps its exit: its code is its result.
    fn exit_of_the_app(
        &self,
        cm: &Value,
        rec: &Record,
        pod: Option<&Value>,
        exit: ExitStatus,
    ) -> ExitStatus {
        if !matches!(exit.reason, ExitReason::Completed | ExitReason::OutOfMemory) {
            return exit;
        }
        let uid = |v: &Value| {
            v.pointer("/metadata/uid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let pod_uid = pod.map(uid).unwrap_or_default();
        let app_ran = self
            .unsealed(rec, &uid(cm))
            .is_some_and(|s| s.launched.contains(&pod_uid));
        if app_ran {
            return exit;
        }
        tracing::warn!(target: "ruum::runtime", instance = %rec.instance.0, run = rec.run, "a sandbox pod ended before it took its launch data");
        ExitStatus::of(ExitReason::Killed)
    }

    /// The status of an instance from its record and its pod, making the state changes the pod
    /// shows (exit, idle, registration). Every process may run it; the record's
    /// resourceVersion lets only one make each change.
    async fn observe(&self, mut cm: Value) -> Result<InstanceStatus, RuntimeError> {
        for _ in 0..4 {
            let Some((mut rec, mut rv)) = pod::read_record(&cm) else {
                return Err(RuntimeError::Internal {
                    reason: "an instance record does not read".to_owned(),
                });
            };
            let id = rec.instance;
            let live = matches!(rec.state, InstanceState::Starting | InstanceState::Running);
            self.keep_addr(id, live.then_some(rec.run));
            if !live {
                self.sealed_runs
                    .lock()
                    .expect("sealed runs lock")
                    .remove(&id);
                return Ok(self.status_of(&rec, Health::Unknown));
            }
            let pod_n = pod_name(id, rec.run);
            let pod = self.api.get(Kind::Pod, &pod_n).await?;
            let view = pod
                .as_ref()
                .map(|p| pod::view_for_run(p, matches!(rec.kind, KindRec::Service { .. })));
            if !matches!(view, Some(PodView::Running { .. })) {
                self.keep_addr(id, None);
            }
            let now = pod::now_ms();
            // The age of the run by its record. A record start time in the future (beyond a
            // minute of clock skew) was set by a writer of ConfigMaps: the run counts as old.
            let rec_age = if rec.run_started_ms > now.saturating_add(ms(START_GRACE)) {
                i64::MAX
            } else {
                now.saturating_sub(rec.run_started_ms)
            };
            // A pod that is not ended, past the start grace, whose run the seal does not name
            // with this pod's uid: a crash between its create and its seal, or a pod made again
            // by hand (backlog I620-8). No launch ever comes for it. And a run that stays
            // starting past the start deadline (backlog I6-21). Both end as killed, the pod goes.
            // A pod being deleted counts too: a writer of pods can delete a copy with a long
            // grace time (independent Kimi review of I620-R, finding 2); the driver's own delete
            // shortens it to `stop_timeout`.
            if let Some(p) = &pod
                && matches!(
                    view,
                    Some(PodView::Pending { broken: false })
                        | Some(PodView::Running { .. })
                        | Some(PodView::Terminating)
                )
            {
                // The age of the pod: its `creationTimestamp`, which the API server sets and no
                // writer of ConfigMaps or pods can choose (Kimi re-checks of I620-R).
                let pod_age = p
                    .pointer("/metadata/creationTimestamp")
                    .and_then(Value::as_str)
                    .and_then(|t| {
                        OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
                            .ok()
                    })
                    .map_or(i64::MIN, |t| {
                        now.saturating_sub((t.unix_timestamp_nanos() / 1_000_000) as i64)
                    });
                // The seal check takes the larger age (a pod the seal does not name gets no
                // launch, so ending it early harms nothing). The start deadline, which ends
                // sealed runs too, takes the record's own age, so a lagging API server clock
                // cannot end a legitimate start early (Kimi re-check 3 of I620-R); and the pod's
                // age against twice the deadline, so a writer of ConfigMaps who keeps the
                // record's start time fresh holds a starting run at most that long (independent
                // Kimi review of I620-R, finding 3). A pod is made after its run's start, so an
                // honest pod reaches that bound first only with an API server clock behind by
                // more than the deadline.
                let age = rec_age.max(pod_age);
                let why = if age > ms(START_GRACE) && !self.run_sealed(&cm, &rec, p) {
                    Some(
                        "a sandbox pod that its run's seal does not name (a crash between its create and its seal, or a pod made again) is ended (backlog I620-8)",
                    )
                } else if rec.state == InstanceState::Starting
                    && (rec_age > ms(self.cfg.start_deadline)
                        || pod_age > ms(self.cfg.start_deadline).saturating_mul(2))
                {
                    Some(
                        "a run that stayed starting past the start deadline is ended (backlog I6-21)",
                    )
                } else if matches!(view, Some(PodView::Terminating)) && deletion_overdue(p, now) {
                    // The pod of a node that is gone or does not answer stays in the API until
                    // the node comes back or is removed. The old process may still run there
                    // without a way in: its egress registration goes first (`end_run`), and the
                    // gateway has no address of it.
                    Some(
                        "a pod being deleted did not go (its node does not answer); its run is ended (RUNTIME-2)",
                    )
                } else {
                    None
                };
                if let Some(why) = why {
                    tracing::warn!(target: "ruum::runtime", instance = %id.0, run = rec.run, "{why}");
                    let killed = InstanceState::Exited(ExitStatus::of(ExitReason::Killed));
                    // With an egress registration the pod stays until the unregistration is
                    // done (its address must not be reused while the proxy names this app for
                    // it): `end_run` returns a record without `registered` once it is done;
                    // otherwise the sweep unregisters, then deletes the pod.
                    match self.end_run(rec, &rv, killed).await? {
                        Some(rec) => {
                            let grace = self.cfg.stop_timeout.as_secs();
                            if rec.registered.is_none()
                                && let Err(e) =
                                    self.api.delete(Kind::Pod, &pod_n, Some(grace)).await
                            {
                                tracing::warn!(target: "ruum::runtime", code = e.code(), "deleting a sandbox pod failed; the sweep tries again");
                            }
                            return Ok(self.status_of(&rec, Health::Unknown));
                        }
                        None => {
                            cm = self.reload(id).await?;
                            continue;
                        }
                    }
                }
            }
            let changed = match view {
                // A run that is still being made (the record is written before its pod, by this
                // or another process).
                // A start time far in the future counts as old (`rec_age`), so a writer of
                // ConfigMaps cannot keep a run without a pod here (independent Kimi review of
                // I620-R, finding 3).
                None if rec.state == InstanceState::Starting && rec_age < ms(START_GRACE) => {
                    return Ok(self.status_of(&rec, Health::Unknown));
                }
                None => {
                    // The pod is gone (an eviction, a node loss, a delete by hand).
                    self.end_run(
                        rec,
                        &rv,
                        InstanceState::Exited(ExitStatus::of(ExitReason::Killed)),
                    )
                    .await?
                }
                Some(PodView::Pending { broken: true }) => {
                    self.end_run(
                        rec,
                        &rv,
                        InstanceState::Exited(ExitStatus::of(ExitReason::Killed)),
                    )
                    .await?
                }
                Some(PodView::Ended(exit)) => {
                    let exit = self.exit_of_the_app(&cm, &rec, pod.as_ref(), exit);
                    // The log of the run is read to its end first (by this process's followers).
                    self.drain(id, FOLLOWER_DRAIN).await;
                    self.end_run(rec, &rv, InstanceState::Exited(exit)).await?
                }
                // Not running yet, or being deleted (by another process's state change, or by
                // hand: once it is gone the run ends as killed).
                Some(PodView::Pending { broken: false }) | Some(PodView::Terminating) => {
                    return Ok(self.status_of(&rec, Health::Unknown));
                }
                Some(PodView::Running { ip, ready, started }) => {
                    if let KindRec::Job { timeout_ms } = rec.kind
                        && now - rec.run_started_ms > timeout_ms as i64 + ms(JOB_DEADLINE_SLACK)
                    {
                        self.end_run(
                            rec,
                            &rv,
                            InstanceState::Exited(ExitStatus::of(ExitReason::TimedOut)),
                        )
                        .await?
                    } else if self.idle(&rec, now) {
                        self.end_run(rec, &rv, InstanceState::ScaledToZero).await?
                    } else {
                        let Some(ip) = ip else {
                            return Ok(self.status_of(&rec, Health::Unknown));
                        };
                        if rec.routes.contains(&Route::EgressProxy)
                            && (rec.registered.as_deref() != Some(pod_n.as_str())
                                || rec.state == InstanceState::Starting)
                        {
                            // Registered before the instance counts as running; until then it is
                            // starting (the proxy refuses it anyway: fails closed). The record
                            // names the registration first, so a process that ends the run
                            // meanwhile always unregisters it (an unregistration is idempotent).
                            // Only for a record that the run's seal vouches for, with this pod:
                            // a writer of ConfigMaps must not register the pod for another app or
                            // with a wider list (Kimi review of EGRESS-1, finding 3). A run whose
                            // seal is not written yet waits as starting.
                            if !pod.as_ref().is_some_and(|p| self.run_sealed(&cm, &rec, p)) {
                                return Ok(self.status_of(&rec, Health::Unknown));
                            }
                            if rec.registered.as_deref() != Some(pod_n.as_str()) {
                                if let Some(old) = rec.registered.clone()
                                    && !self.unregister_earlier(&rec, &old).await
                                {
                                    return Ok(self.status_of(&rec, Health::Unknown));
                                }
                                rec.registered = Some(pod_n.clone());
                                if !self.put(&rec, &rv).await? {
                                    cm = self.reload(id).await?;
                                    continue;
                                }
                            }
                            if let Err(e) = self.register(&rec, &pod_n, pod.as_ref(), &ip).await {
                                tracing::warn!(target: "ruum::runtime", code = e.code(), "registering a sandbox at the egress proxy failed");
                                return Ok(self.status_of(&rec, Health::Unknown));
                            }
                            // The run may have ended while the proxy was asked: then the
                            // registration goes again.
                            match self.confirm(&rec, &pod_n).await? {
                                Some((now_rec, now_rv)) => {
                                    rec = now_rec;
                                    rv = now_rv;
                                }
                                None => {
                                    cm = self.reload(id).await?;
                                    continue;
                                }
                            }
                        }
                        if rec.state == InstanceState::Starting {
                            rec.state = InstanceState::Running;
                            if !self.put(&rec, &rv).await? {
                                cm = self.reload(id).await?;
                                continue;
                            }
                        }
                        if let KindRec::Service { port, .. } = rec.kind {
                            self.addrs
                                .lock()
                                .expect("addrs lock")
                                .insert(id, (rec.run, ip.clone(), port));
                        }
                        self.record_running(&rec);
                        let health = self.health(&rec, ready, started);
                        // Unknown with a health check: `health` gives it only for the time in
                        // which the check must have a result (backlog P-91).
                        let checked = matches!(&rec.kind, KindRec::Service { health, .. } if health.is_some());
                        return Ok(InstanceStatus {
                            warming: checked && health == Health::Unknown,
                            ..self.status_of(&rec, health)
                        });
                    }
                }
            };
            match changed {
                Some(rec) => return Ok(self.status_of(&rec, Health::Unknown)),
                None => cm = self.reload(id).await?,
            }
        }
        Err(RuntimeError::Unavailable {
            reason: "the instance record changes too often".to_owned(),
        })
    }

    /// After a registration of `pod` (the run of `rec`): the record read again. `Some` when it
    /// still names that registration for a live run of the same run number; otherwise the run
    /// ended meanwhile (its process may have unregistered before this registration), so this
    /// unregisters it, and when that fails puts the name back on the ended record for the sweep.
    async fn confirm(
        &self,
        rec: &Record,
        pod: &str,
    ) -> Result<Option<(Record, String)>, RuntimeError> {
        let now = match self.record(rec.identity.tenant, rec.instance).await {
            Ok(r) => Some(r),
            Err(RuntimeError::NotFound { .. }) => None,
            Err(e) => {
                // Unknown: take the registration back, the next observation registers again.
                self.unregister(pod, rec.identity.tenant).await;
                return Err(e);
            }
        };
        if let Some((r, rv)) = &now
            && matches!(r.state, InstanceState::Starting | InstanceState::Running)
            && r.run == rec.run
            && r.registered.as_deref() == Some(pod)
        {
            return Ok(Some((r.clone(), rv.clone())));
        }
        if !self.unregister(pod, rec.identity.tenant).await
            && let Some((mut r, rv)) = now
            && r.registered.is_none()
            && !matches!(r.state, InstanceState::Starting | InstanceState::Running)
        {
            r.registered = Some(pod.to_owned());
            let _ = self.put(&r, &rv).await;
        }
        Ok(None)
    }

    /// After a launch that registered `pod` (the run of `rec`) and then failed: when the run is not
    /// live any more, its end may have unregistered the pod before that registration, so it goes
    /// again. A live run keeps it: its supervisor asks again, or its end unregisters the pod.
    async fn take_back(&self, rec: &Record, pod: &str) {
        let now = self.record(rec.identity.tenant, rec.instance).await;
        let live = now.is_ok_and(|(r, _)| {
            matches!(r.state, InstanceState::Starting | InstanceState::Running) && r.run == rec.run
        });
        if !live {
            self.unregister(pod, rec.identity.tenant).await;
        }
    }

    /// Waits at most `bound` until the log followers of this process for the instance ended.
    async fn drain(&self, id: InstanceId, bound: Duration) {
        let Some(local) = self.local(id) else { return };
        let deadline = Instant::now() + bound;
        loop {
            let done = local
                .st
                .lock()
                .expect("local lock")
                .followers
                .iter()
                .all(JoinHandle::is_finished);
            if done || Instant::now() > deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn reload(&self, id: InstanceId) -> Result<Value, RuntimeError> {
        self.api
            .get(Kind::ConfigMap, &object_name(id))
            .await?
            .ok_or_else(|| not_found(id))
    }

    /// Whether a service is past its idle timeout (by the newest touch of the record and of
    /// this process).
    fn idle(&self, rec: &Record, now: i64) -> bool {
        let KindRec::Service {
            idle_timeout_ms: Some(idle),
            ..
        } = rec.kind
        else {
            return false;
        };
        let local = self
            .local(rec.instance)
            .map(|l| l.st.lock().expect("local lock").touched_ms)
            .unwrap_or(0);
        let touched = rec.last_touch_ms.max(local).max(rec.run_started_ms);
        now - touched > idle as i64
    }

    fn health(&self, rec: &Record, ready: bool, started: Option<OffsetDateTime>) -> Health {
        let KindRec::Service {
            health: Some(h), ..
        } = &rec.kind
        else {
            return Health::Unknown;
        };
        if ready {
            return Health::Healthy;
        }
        let period = h.interval_ms.div_ceil(1000).max(1) * 1000;
        let allowed = ms(self.cfg.start_period) + (period * u64::from(h.failure_threshold)) as i64;
        let since = started
            .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
            .unwrap_or(rec.run_started_ms);
        if pod::now_ms() - since > allowed {
            Health::Unhealthy
        } else {
            Health::Unknown
        }
    }

    /// What the pod with the uid `pod_uid` shows the egress proxy (backlog I6-17): derived from
    /// the record key, so every server process knows it and no record holds it. Only the pod
    /// itself gets it, with its launch data. A pod's uid never comes back.
    fn egress_credential(&self, pod: &str, pod_uid: &str) -> EgressCredential {
        let label = format!("ruum-egress-credential-v1\0{pod}\0{pod_uid}");
        EgressCredential::new(self.key().derive(&label))
    }

    /// Registers the address `ip` of `pod` (its object as the API server has it) at the egress
    /// proxy.
    async fn register(
        &self,
        rec: &Record,
        pod: &str,
        object: Option<&Value>,
        ip: &str,
    ) -> Result<(), RuntimeError> {
        let uid = object
            .and_then(|p| p.pointer("/metadata/uid"))
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .ok_or_else(|| RuntimeError::Internal {
                reason: "a pod without a uid is not registered".to_owned(),
            })?;
        self.register_uid(rec, pod, uid, ip).await
    }

    async fn register_uid(
        &self,
        rec: &Record,
        pod: &str,
        pod_uid: &str,
        ip: &str,
    ) -> Result<(), RuntimeError> {
        if egress_given_up() {
            return Err(RuntimeError::Unavailable {
                reason: "the egress proxy did not answer in this round of the sweep".to_owned(),
            });
        }
        let subnet = if ip.contains(':') {
            format!("{ip}/128")
        } else {
            format!("{ip}/32")
        };
        let r = self
            .egress
            .register(&EgressNetwork {
                network: pod.to_owned(),
                subnet,
                identity: rec.identity,
                allow: rec.egress_allow.clone(),
                credential: Some(self.egress_credential(pod, pod_uid)),
            })
            .await;
        egress_answered(&r);
        r?;
        self.last_register
            .lock()
            .expect("register lock")
            .insert(pod.to_owned(), Instant::now());
        Ok(())
    }

    /// The supervisor listener as the sandboxes reach it: `http://<ip>:<port>` (the address is
    /// resolved in this process; the sandbox has no DNS).
    async fn launch_url(&self) -> Result<String, RuntimeError> {
        let a = &self.cfg.supervisor_address;
        let ip = match a.parse::<IpAddr>() {
            Ok(ip) => ip,
            Err(_) => tokio::net::lookup_host((a.as_str(), self.cfg.supervisor_port))
                .await
                .ok()
                .and_then(|mut x| x.next())
                .map(|x| x.ip())
                .ok_or_else(|| RuntimeError::Unavailable {
                    reason: "the supervisor listener's address does not resolve".to_owned(),
                })?,
        };
        Ok(format!(
            "{}://{}",
            if self.cfg.supervisor_tls {
                "https"
            } else {
                "http"
            },
            std::net::SocketAddr::new(ip, self.cfg.supervisor_port)
        ))
    }

    /// The pod the driver makes for the record's run with the settings of this process. The
    /// seal of the run keeps it ([`Sealed::sent_pod`]).
    async fn expected_pod(&self, rec: &Record) -> Result<Value, RuntimeError> {
        let hosts = self.hosts(rec).await?;
        let url = self.launch_url().await?;
        Ok(pod::pod_body(&self.cfg, rec, &hosts, &url))
    }

    /// Creates the pod of the record's run (`body`, from [`Self::expected_pod`]), checks what
    /// the API server stored, seals the pod as it was sent and its uid as the one that may take
    /// the run's launch data (`fresh`: the first seal of a new instance), and starts the log
    /// followers of this process.
    async fn begin_run(
        self: &Arc<Self>,
        rec: &Record,
        body: Value,
        fresh: Option<Fresh<'_>>,
    ) -> Result<(), RuntimeError> {
        let name = pod_name(rec.instance, rec.run);
        let stored = match self.api.create(Kind::Pod, &body).await? {
            Write::Done(v) => v,
            Write::Conflict | Write::Gone => {
                return Err(RuntimeError::Internal {
                    reason: format!("the pod {name} exists already"),
                });
            }
        };
        if let Err(what) = pod::verify(&self.cfg, &body, &stored) {
            let _ = self.api.delete(Kind::Pod, &name, Some(0)).await;
            return Err(RuntimeError::Internal {
                reason: format!("the API server did not keep the sandbox: {what}"),
            });
        }
        let Some(pod_uid) = stored
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
        else {
            let _ = self.api.delete(Kind::Pod, &name, Some(0)).await;
            return Err(RuntimeError::Internal {
                reason: format!("the API server gave the pod {name} no uid"),
            });
        };
        // The provenance of the pod (S-89): only a server process can write the seal, and a
        // pod's uid is never reused. The supervisor's launch waits for it (503 until then).
        let run = rec.run;
        let sealed = self
            .reseal(rec.instance, fresh, |now, s| {
                if now.run != run
                    || !matches!(now.state, InstanceState::Starting | InstanceState::Running)
                {
                    return false;
                }
                s.run = run;
                s.pod_uid = Some(pod_uid.clone());
                s.sent_pod = Some(body.clone());
                true
            })
            .await;
        if let Err(e) = sealed {
            let _ = self.api.delete(Kind::Pod, &name, Some(0)).await;
            return Err(e);
        }
        if let Some(local) = self.local(rec.instance) {
            self.follow(&local, rec.run);
        }
        Ok(())
    }

    /// Starts the followers of a run's log (one per stream, or one for both).
    fn follow(self: &Arc<Self>, local: &Arc<Local>, run: u32) {
        let mut st = local.st.lock().expect("local lock");
        if st.followed_run >= run {
            return;
        }
        st.followed_run = run;
        st.parked_at = None;
        st.ring.join_budget();
        let redactors = Arc::new(Mutex::new(Redactors::new(
            &st.values(),
            self.cfg.max_line_bytes,
        )));
        *local.redactors.lock().expect("redactors lock") = Some(redactors.clone());
        let pod = pod_name(local.id, run);
        let streams: Vec<(Option<&'static str>, LogStream)> = if self.cfg.split_log_streams {
            vec![
                (Some("Stdout"), LogStream::Stdout),
                (Some("Stderr"), LogStream::Stderr),
            ]
        } else {
            vec![(None, LogStream::Stdout)]
        };
        for (q, stream) in streams {
            let task = tokio::spawn(follow_log(
                self.clone(),
                local.clone(),
                redactors.clone(),
                pod.clone(),
                q,
                stream,
            ));
            st.followers.push(task);
        }
        st.followers.retain(|t| !t.is_finished());
    }

    /// One round: every instance of this driver (by its labels), the state changes their pods
    /// show, cleanup of what a failed step or a crash left, and the retention.
    async fn sweep(self: &Arc<Self>) {
        ROUND_EGRESS_FAILED
            .scope(AtomicBool::new(false), self.sweep_round())
            .await;
    }

    async fn sweep_round(self: &Arc<Self>) {
        self.drop_passed_backoffs();
        let mut sel: Vec<(&str, &str)> = vec![(LABEL_MANAGED, MANAGED)];
        for (k, v) in &self.cfg.extra_labels {
            sel.push((k.as_str(), v.as_str()));
        }
        let records = match self.api.list(Kind::ConfigMap, &sel).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(target: "ruum::runtime", code = e.code(), error = %e, "the sweep cannot list the instance records");
                return;
            }
        };
        let now = pod::now_ms();
        let records: Vec<(Record, Value)> = records
            .into_iter()
            .filter_map(|cm| pod::read_record(&cm).map(|(rec, _)| (rec, cm)))
            .collect();
        let seen: std::collections::HashSet<InstanceId> =
            records.iter().map(|(rec, _)| rec.instance).collect();
        // The tokens that a launch, a renewal or a wake of another server process sealed: this
        // process follows the log, so it redacts them too (card RT-TOKEN). For all records
        // before the first slow call, and before a new run's followers start (RUNTIME-5).
        for (rec, cm) in &records {
            if matches!(rec.state, InstanceState::Starting | InstanceState::Running)
                && let Some(l) = self.local(rec.instance)
                && let Ok((r, _, uid)) = record_parts(cm)
                && let Some(s) = self.unsealed(&r, &uid)
            {
                self.learn_tokens(
                    &l,
                    s.earlier_tokens
                        .iter()
                        .map(String::as_str)
                        .chain(std::iter::once(s.token.as_str())),
                );
            }
        }
        // A proxy that started again knows nobody: everything that runs is registered again now,
        // not after `reregister_every`.
        if self.egress.restarted().await {
            self.last_register.lock().expect("register lock").clear();
        }
        // Several records at once, one of each tenant in turn (RUNTIME-5): neither a slow call
        // nor a tenant with many sandboxes holds up the scale to zero and the exits of the rest.
        let records = in_turns(records, |(rec, _)| rec.identity.tenant);
        let live_pods: std::collections::HashSet<String> = futures::stream::iter(records)
            .map(|(rec, cm)| self.sweep_record(rec, cm, now))
            .buffer_unordered(SWEEP_AT_ONCE)
            .flat_map(futures::stream::iter)
            .collect()
            .await;
        // Pods without a running record (a crash between the record and the delete).
        let listed = Instant::now();
        if let Ok(pods) = self.api.list(Kind::Pod, &sel).await {
            self.set_peer_tenants(&pods, listed);
            for p in pods {
                let Some(name) = p.pointer("/metadata/name").and_then(Value::as_str) else {
                    continue;
                };
                // The unregistration first (idempotent; the pod of an earlier run may still be
                // registered when its record moved on): a failure keeps the pod, so its address
                // is not reused while the proxy may still name this app for it.
                if !live_pods.contains(name)
                    && self.orphan(name).await
                    && self.unregister(name, pod_tenant(&p)).await
                {
                    let grace = self.cfg.stop_timeout.as_secs();
                    let _ = self.api.delete(Kind::Pod, name, Some(grace)).await;
                }
            }
        }
        // The logs of instances whose record is gone (another process removed it after the
        // retention). The record is read again: a start since the list made it after the list.
        let unseen: Vec<Arc<Local>> = self
            .locals
            .lock()
            .expect("locals lock")
            .values()
            .filter(|l| !seen.contains(&l.id) && l.made.elapsed() >= START_GRACE)
            .cloned()
            .collect();
        for l in unseen {
            if let Ok(None) = self.api.get(Kind::ConfigMap, &object_name(l.id)).await {
                self.drop_local(l.id);
            }
        }
        // The seal checks this process remembers, only for records the list still named (Kimi
        // review of I620-R, finding 1): a record deleted while live, by a writer of ConfigMaps or
        // another process, leaves no entry behind. A start since the list is checked again.
        self.sealed_runs
            .lock()
            .expect("sealed runs lock")
            .retain(|id, _| seen.contains(id));
        // Logs of ended instances after the retention, and within the caps.
        let _ = self.trim_locals(None);
        self.shed_live();
    }

    /// The part of a sweep for one record: the names of the pods that belong to it still.
    async fn sweep_record(self: &Arc<Self>, rec: Record, cm: Value, now: i64) -> Vec<String> {
        let mut live_pods = Vec::new();
        let id = rec.instance;
        let record_uid = cm
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match rec.state {
            InstanceState::Starting | InstanceState::Running => {
                live_pods.push(pod_name(id, rec.run));
                let listed = cm.clone();
                match self.observe(cm).await {
                    Ok(st) => {
                        if let Some(l) = self.local(id)
                            && matches!(st.state, InstanceState::Starting | InstanceState::Running)
                        {
                            let run = self
                                .record(rec.identity.tenant, id)
                                .await
                                .map(|(r, _)| r.run)
                                .unwrap_or(rec.run);
                            self.follow(&l, run);
                        }
                        if st.state == InstanceState::Running {
                            self.reregister(&listed, &rec).await;
                        }
                    }
                    Err(e) => {
                        tracing::debug!(target: "ruum::runtime", code = e.code(), "the sweep could not observe an instance")
                    }
                }
            }
            _ => {
                // Another process may have ended it: its logs here start their retention. Or
                // scaled it to zero: its logs here count to the byte cap.
                if let Some(l) = self.local(id) {
                    let mut st = l.st.lock().expect("local lock");
                    if matches!(rec.state, InstanceState::Stopped | InstanceState::Exited(_)) {
                        st.set_ended();
                    } else if rec.state == InstanceState::ScaledToZero {
                        st.set_parked();
                    }
                }
                // A registration or a pod that a failed step left.
                if let Some(reg) = rec.registered.clone() {
                    live_pods.push(reg.clone());
                    let pod = pod_name(id, rec.run);
                    let _ = self
                        .finish_cleanup(rec.clone(), Some(reg), Some(&pod))
                        .await;
                }
                // An exited pod stays a short time, for the log followers.
                if matches!(rec.state, InstanceState::Exited(_))
                    && rec.ended_ms.is_some_and(|t| now - t < ms(EXITED_POD_KEEP))
                {
                    live_pods.push(pod_name(id, rec.run));
                }
                let expired = rec
                    .ended_ms
                    .is_some_and(|t| now - t > ms(self.cfg.ended_retention));
                if expired && rec.registered.is_none() {
                    let deleted = self
                        .api
                        .delete(Kind::ConfigMap, &object_name(id), None)
                        .await;
                    // The record's uid never comes back, so its marks in the shared ledger
                    // go with it once it is gone (backlog I620-9). A failure leaves rows that
                    // no seal opens.
                    if deleted.is_ok() && !record_uid.is_empty() {
                        self.forget_deleted(rec.identity.tenant, id, &record_uid)
                            .await;
                    }
                    self.drop_local(id);
                }
            }
        }
        live_pods
    }

    /// Brings the live log budget back under its bound (S-91): the oldest lines of the tenant
    /// with the most live log bytes go first, from its largest ring.
    fn shed_live(&self) {
        let locals: Vec<Arc<Local>> = self
            .locals
            .lock()
            .expect("locals lock")
            .values()
            .cloned()
            .collect();
        for _ in 0..locals.len().max(1) {
            let Some((excess, top)) = self.live.over_total() else {
                return;
            };
            let largest = locals
                .iter()
                .filter(|l| l.identity.tenant == top)
                .map(|l| {
                    let st = l.st.lock().expect("local lock");
                    (
                        if st.ring.counted() {
                            st.ring.memory()
                        } else {
                            0
                        },
                        l.clone(),
                    )
                })
                .max_by_key(|(b, _)| *b);
            match largest {
                Some((b, l)) if b > 0 => {
                    l.st.lock().expect("local lock").ring.shed(excess);
                }
                _ => return,
            }
        }
    }

    /// One more supervisor request of `peer` in the current window; `false` past the limit.
    fn peer_ok(&self, peer: IpAddr) -> bool {
        let mut m = self.peers.lock().expect("peers lock");
        if m.len() > 65_536 {
            m.retain(|_, (at, _)| at.elapsed() < PEER_WINDOW);
        }
        let e = m.entry(peer).or_insert((Instant::now(), 0));
        if e.0.elapsed() >= PEER_WINDOW {
            *e = (Instant::now(), 0);
        }
        e.1 += 1;
        e.1 <= PEER_REQUESTS
    }

    /// One more `TokenReview` for `peer` (a pod of `tenant`), within the bounds of backlog
    /// I620-12: per peer address ([`KubeConfig::peer_reviews_per_minute`], else `TooMany`), per
    /// tenant ([`KubeConfig::tenant_review_rate_per_sec`] with a burst of
    /// [`KubeConfig::tenant_review_burst`]) and for every peer together
    /// ([`KubeConfig::review_rate_per_sec`] with a burst of [`KubeConfig::review_burst`]); past
    /// either bucket `NotReady` (the supervisor asks again). A refused request spends nothing:
    /// the peer's allowance and both buckets count only a review that is made (review of
    /// I620-G, required change 3).
    fn review_budget(&self, peer: IpAddr, tenant: TenantId) -> Result<(), LaunchRefusal> {
        // One order of the locks: the peers, the tenants, all peers.
        let mut m = self.peer_reviews.lock().expect("peer reviews lock");
        if m.len() > 65_536 {
            m.retain(|_, (at, _)| at.elapsed() < PEER_REVIEW_WINDOW);
        }
        let e = m.entry(peer).or_insert((Instant::now(), 0));
        if e.0.elapsed() >= PEER_REVIEW_WINDOW {
            *e = (Instant::now(), 0);
        }
        if e.1 >= self.cfg.peer_reviews_per_minute {
            tracing::warn!(target: "ruum::runtime", %peer, "too many token reviews for one address");
            return Err(LaunchRefusal::TooMany);
        }
        let mut t = self.tenant_reviews.lock().expect("tenant reviews lock");
        if t.len() > 65_536 {
            let (rate, burst) = (
                self.cfg.tenant_review_rate_per_sec,
                self.cfg.tenant_review_burst,
            );
            t.retain(|_, b| {
                refill(b, rate, burst);
                b.1 < f64::from(burst)
            });
        }
        let tb = t
            .entry(tenant)
            .or_insert((Instant::now(), f64::from(self.cfg.tenant_review_burst)));
        refill(
            tb,
            self.cfg.tenant_review_rate_per_sec,
            self.cfg.tenant_review_burst,
        );
        if tb.1 < 1.0 {
            tracing::warn!(target: "ruum::runtime", tenant = %tenant.0, "the token reviews of one tenant's sandboxes are at their share");
            return Err(LaunchRefusal::NotReady);
        }
        let mut b = self.review_bucket.lock().expect("review bucket lock");
        refill(&mut b, self.cfg.review_rate_per_sec, self.cfg.review_burst);
        if b.1 < 1.0 {
            tracing::warn!(target: "ruum::runtime", "the token reviews of all sandboxes are at their bound");
            return Err(LaunchRefusal::NotReady);
        }
        b.1 -= 1.0;
        tb.1 -= 1.0;
        e.1 += 1;
        Ok(())
    }

    /// One more whole supervisor request, within its bounds (Kimi, run 17, re-check finding 1):
    /// of `tenant`'s share when known, and of all tenants together when `all`; with `all` and
    /// no tenant, of the unknown addresses' share instead of the bound of all, so unknown
    /// addresses never spend known tenants' capacity (second re-check finding 1, third re-check
    /// finding 2). Past any `NotReady` (the supervisor asks again). A refused request spends
    /// nothing.
    fn request_budget(&self, all: bool, tenant: Option<TenantId>) -> Result<(), LaunchRefusal> {
        // One order of the locks: the tenants, the unknown addresses, all.
        let (rate, burst) = (
            self.cfg.tenant_request_rate_per_sec,
            self.cfg.tenant_request_burst,
        );
        let mut t = self.tenant_requests.lock().expect("tenant requests lock");
        if t.len() > 65_536 {
            t.retain(|_, b| {
                refill(b, rate, burst);
                b.1 < f64::from(burst)
            });
        }
        let tb = tenant.map(|id| {
            let b = t.entry(id).or_insert((Instant::now(), f64::from(burst)));
            refill(b, rate, burst);
            b
        });
        if let (Some(b), Some(id)) = (tb.as_deref(), tenant)
            && b.1 < 1.0
        {
            tracing::warn!(target: "ruum::runtime", tenant = %id.0, "the supervisor requests of one tenant's sandboxes are at their share");
            return Err(LaunchRefusal::NotReady);
        }
        let mut unknown = (all && tenant.is_none()).then(|| {
            let mut u = self.unknown_requests.lock().expect("unknown requests lock");
            refill(
                &mut u,
                self.cfg.unknown_request_rate_per_sec,
                self.cfg.unknown_request_burst,
            );
            u
        });
        if unknown.as_ref().is_some_and(|u| u.1 < 1.0) {
            tracing::warn!(target: "ruum::runtime", "the supervisor requests from addresses of no known tenant are at their share");
            return Err(LaunchRefusal::NotReady);
        }
        if all && tenant.is_some() {
            let mut g = self.request_bucket.lock().expect("request bucket lock");
            refill(
                &mut g,
                self.cfg.request_rate_per_sec,
                self.cfg.request_burst,
            );
            if g.1 < 1.0 {
                tracing::warn!(target: "ruum::runtime", "the supervisor requests of all sandboxes are at their bound");
                return Err(LaunchRefusal::NotReady);
            }
            g.1 -= 1.0;
        }
        if let Some(u) = unknown.as_mut() {
            u.1 -= 1.0;
        }
        if let Some(b) = tb {
            b.1 -= 1.0;
        }
        Ok(())
    }

    /// The tenants of the addresses of the sandbox pods the sweep listed (their tenant label,
    /// which the driver wrote, and their status addresses; a pod being deleted is left out).
    /// The map is made again from them, keeping only the pre-check's entries made since
    /// `since`: an address another pod took over is mapped to its new tenant by the next sweep
    /// (Kimi, run 17, second re-check findings 1 and 2).
    fn set_peer_tenants(&self, pods: &[Value], since: Instant) {
        let label = format!(
            "/metadata/labels/{}",
            crate::driver::LABEL_TENANT.replace('/', "~1")
        );
        let now = Instant::now();
        let mut fresh: HashMap<IpAddr, PeerPod> = HashMap::new();
        for p in pods {
            if p.pointer("/metadata/deletionTimestamp").is_some() {
                continue;
            }
            let Some(tenant) = p
                .pointer(&label)
                .and_then(Value::as_str)
                .and_then(|t| uuid::Uuid::parse_str(t).ok())
                .map(TenantId)
            else {
                continue;
            };
            let Some(uid) = p.pointer("/metadata/uid").and_then(Value::as_str) else {
                continue;
            };
            for ip in pod_ips(p) {
                fresh.insert(canonical(ip), (tenant, uid.to_owned(), now));
            }
        }
        let mut m = self.peer_tenants.lock().expect("peer tenants lock");
        for (ip, e) in m.iter() {
            if e.2 >= since {
                fresh.insert(*ip, e.clone());
            }
        }
        *m = fresh;
    }

    /// The tenant of the pod known at `peer` when that pod is the one the token claims
    /// (`pod_uid`). An entry of another pod (the address was reused, and the sweep has not seen
    /// it yet) gives none: its former tenant is not charged (third re-check finding 1). Entries
    /// stay until a sweep's list makes the map again, so a list that fails does not make every
    /// address unknown.
    fn peer_tenant(&self, peer: IpAddr, pod_uid: &str) -> Option<TenantId> {
        self.peer_tenants
            .lock()
            .expect("peer tenants lock")
            .get(&peer)
            .filter(|(_, uid, _)| uid == pod_uid)
            .map(|(t, _, _)| *t)
    }

    fn note_peer_tenant(&self, peer: IpAddr, tenant: TenantId, pod_uid: &str) {
        let mut m = self.peer_tenants.lock().expect("peer tenants lock");
        if m.len() > 65_536 {
            // Bounded: the oldest half goes (the next sweep lists the live pods again).
            let mut ats: Vec<Instant> = m.values().map(|e| e.2).collect();
            ats.sort();
            let cut = ats[ats.len() / 2];
            m.retain(|_, e| e.2 >= cut);
        }
        m.insert(peer, (tenant, pod_uid.to_owned(), Instant::now()));
    }

    /// Whether `peer` is in its quarantine after a failed pre-check.
    fn quarantined(&self, peer: IpAddr) -> bool {
        self.refused_peers
            .lock()
            .expect("refused peers lock")
            .get(&peer)
            .is_some_and(|at| at.elapsed() < PEER_QUARANTINE)
    }

    fn quarantine(&self, peer: IpAddr) {
        let mut m = self.refused_peers.lock().expect("refused peers lock");
        if m.len() > 65_536 {
            m.retain(|_, at| at.elapsed() < PEER_QUARANTINE);
        }
        m.insert(peer, Instant::now());
    }

    /// The pod (name, uid) of a projected token, by a `TokenReview` (kept a short time), with
    /// every field of the answer checked (`docs/STEP3.md` "The sandbox supervisor" 4). Before
    /// the review (backlog I620-12), at no cost to the API server: the token must read as a
    /// projected token of the sandbox account for this audience, unexpired, whose (unverified)
    /// pod is named; the pod of that name must exist with that uid at the peer's address; and
    /// the review must be within its bounds ([`Inner::review_budget`]). Only then does the API server
    /// verify the token, and the pod it names must be the same. Only the review itself counts to
    /// the bounds (a supervisor that waits for its pod's address costs none).
    async fn review(
        &self,
        bearer: &str,
        peer: IpAddr,
        mut place: Option<&mut Place>,
    ) -> Result<(String, String, TenantId), LaunchRefusal> {
        use sha2::{Digest, Sha256};
        let refuse = |why: &str| {
            tracing::warn!(target: "ruum::runtime", reason = why, "a supervisor token was refused");
            LaunchRefusal::Forbidden
        };
        // A launch counts to the share of its tenant, as its requests do.
        let mut charge = |tenant: Option<TenantId>| {
            if place.as_deref_mut().is_none_or(|p| p.charge(tenant)) {
                return Ok(());
            }
            tracing::warn!(target: "ruum::runtime", tenant = ?tenant.map(|t| t.0), "the launches at once of one share are at their bound");
            Err(LaunchRefusal::TooMany)
        };
        if bearer.is_empty() || bearer.len() > 16 * 1024 {
            return Err(refuse("no token or an oversized one"));
        }
        let hash: [u8; 32] = Sha256::digest(bearer.as_bytes()).into();
        let cached = self
            .reviews
            .lock()
            .expect("reviews lock")
            .get(&hash)
            .filter(|(_, _, _, until)| Instant::now() < *until)
            .map(|(name, uid, tenant, _)| (name.clone(), uid.clone(), *tenant));
        if let Some((name, uid, tenant)) = cached {
            charge(Some(tenant))?;
            // A whole request of that tenant (re-check finding 1).
            self.request_budget(true, Some(tenant))?;
            return Ok((name, uid, tenant));
        }
        let user = format!(
            "system:serviceaccount:{}:{}",
            self.cfg.namespace, self.cfg.sandbox_service_account
        );
        let Some(claimed) = projected_claims(
            bearer,
            &self.cfg.namespace,
            &user,
            &self.cfg.supervisor_audience,
            pod::now_ms() / 1000,
        ) else {
            return Err(refuse("not a projected token of a sandbox pod"));
        };
        // An address whose pre-check failed waits, at no cost (third re-check finding 1).
        if self.quarantined(peer) {
            return Err(LaunchRefusal::TooMany);
        }
        // A pre-check that fails puts the address in its quarantine.
        let refuse_peer = |why: &str| {
            self.quarantine(peer);
            refuse(why)
        };
        // The pod read below is a request too: of the tenant of the pod known at this address
        // when it is the claimed pod (a sandbox that forges tokens of its own pod pays from its
        // own tenant's share), else of the unknown addresses' share.
        let known = self.peer_tenant(peer, &claimed.1);
        charge(known)?;
        self.request_budget(true, known)?;
        // The pod the token claims, at the peer's address, before the API server verifies it.
        let pod = self
            .api
            .get(Kind::Pod, &claimed.0)
            .await
            .map_err(|_| LaunchRefusal::NotReady)?
            .ok_or_else(|| refuse_peer("the token's pod does not exist"))?;
        if pod.pointer("/metadata/uid").and_then(Value::as_str) != Some(claimed.1.as_str()) {
            return Err(refuse_peer("the token's pod has another uid"));
        }
        let ips = pod_ips(&pod);
        if ips.is_empty() {
            return Err(LaunchRefusal::NotReady);
        }
        if !ips.iter().any(|ip| canonical(*ip) == peer) {
            return Err(refuse_peer("the token's pod is not at the peer's address"));
        }
        // The driver wrote the pod's labels (an app cannot write its pod).
        let tenant = pod
            .pointer(&format!(
                "/metadata/labels/{}",
                crate::driver::LABEL_TENANT.replace('/', "~1")
            ))
            .and_then(Value::as_str)
            .and_then(|t| uuid::Uuid::parse_str(t).ok())
            .map(TenantId)
            .ok_or_else(|| refuse_peer("the token's pod names no tenant"))?;
        self.note_peer_tenant(peer, tenant, &claimed.1);
        charge(Some(tenant))?;
        // The rest of the request (the review, the pod and record reads, the ledger) is the
        // tenant's, now known: its share and the bound of all.
        if known.is_none() {
            self.request_budget(true, Some(tenant))?;
        }
        self.review_budget(peer, tenant)?;
        let status = self
            .api
            .token_review(bearer, &self.cfg.supervisor_audience)
            .await
            .map_err(|e| {
                tracing::warn!(target: "ruum::runtime", code = e.code(), "a TokenReview failed");
                LaunchRefusal::NotReady
            })?;
        if status.get("authenticated") != Some(&Value::Bool(true)) {
            return Err(refuse("not authenticated"));
        }
        if status
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|e| !e.is_empty())
        {
            return Err(refuse("the review has an error"));
        }
        let aud_ok = status
            .get("audiences")
            .and_then(Value::as_array)
            .is_some_and(|a| {
                a.iter()
                    .any(|x| x.as_str() == Some(self.cfg.supervisor_audience.as_str()))
            });
        if !aud_ok {
            return Err(refuse("the audience was not granted"));
        }
        if status.pointer("/user/username").and_then(Value::as_str) != Some(user.as_str()) {
            return Err(refuse("not the sandbox ServiceAccount"));
        }
        let one = |k: &str| -> Option<String> {
            let a = status.pointer("/user/extra")?.get(k)?.as_array()?;
            match a.as_slice() {
                [Value::String(v)] if !v.is_empty() => Some(v.clone()),
                _ => None,
            }
        };
        let (Some(name), Some(uid)) = (
            one("authentication.kubernetes.io/pod-name"),
            one("authentication.kubernetes.io/pod-uid"),
        ) else {
            return Err(refuse("not exactly one pod name and pod uid"));
        };
        if (name.as_str(), uid.as_str()) != (claimed.0.as_str(), claimed.1.as_str()) {
            return Err(refuse("the review names another pod than the token"));
        }
        // Kept at most REVIEW_TTL and never past the token's own expiry.
        let left = jwt_exp(bearer)
            .map(|exp| exp - pod::now_ms() / 1000)
            .unwrap_or(0);
        if left <= 0 {
            return Err(refuse("the token has no future expiry"));
        }
        let keep = REVIEW_TTL.min(Duration::from_secs(left as u64));
        let mut cache = self.reviews.lock().expect("reviews lock");
        if cache.len() >= REVIEW_CACHE_MAX {
            let now = Instant::now();
            cache.retain(|_, (_, _, _, until)| *until > now);
            if cache.len() >= REVIEW_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(
            hash,
            (name.clone(), uid.clone(), tenant, Instant::now() + keep),
        );
        Ok((name, uid, tenant))
    }

    /// The checks of one supervisor request after the token review: the pod exists now with
    /// that uid, is not being deleted and has the peer address; its record unseals and matches;
    /// the sealed run and pod uid are this pod's; the generation is not old; and the stored pod
    /// is exactly the pod the driver sent for the sealed run ([`Sealed::sent_pod`]). Returns the
    /// opened seal and the record.
    async fn authorize(
        &self,
        pod_n: &str,
        pod_uid: &str,
        peer: IpAddr,
        launch: bool,
    ) -> Result<(Sealed, Record, String, String), LaunchRefusal> {
        let refuse = |why: &str| {
            tracing::warn!(target: "ruum::runtime", pod = pod_n, reason = why, "a supervisor request was refused");
            LaunchRefusal::Forbidden
        };
        let not_ready = |why: &str| {
            tracing::info!(target: "ruum::runtime", pod = pod_n, reason = why, "a supervisor request must wait");
            LaunchRefusal::NotReady
        };
        let (id, run) = sandbox_pod(pod_n).ok_or_else(|| refuse("not a sandbox pod name"))?;
        let pod = self
            .api
            .get(Kind::Pod, pod_n)
            .await
            .map_err(|_| not_ready("the pod cannot be read"))?
            .ok_or_else(|| refuse("the pod does not exist"))?;
        if pod.pointer("/metadata/uid").and_then(Value::as_str) != Some(pod_uid) {
            return Err(refuse("the pod has another uid"));
        }
        if pod.pointer("/metadata/deletionTimestamp").is_some() {
            return Err(refuse("the pod is being deleted"));
        }
        // The launch comes from the supervisor right after the app container started (the
        // kubelet writes `startedAt`; the pod's creator cannot). Past the window it can only be
        // the app asking again: refused also when a seal put back on another replica hides the
        // first launch (Kimi review of I6-20, finding 2; the authority of the launched list is
        // per process until backlog I620-9).
        // The kubelet writes the status after the container started, on its own schedule: while
        // the app container has no `startedAt` and has not ended, the supervisor asks again
        // (503), never a final refusal (Kimi re-check of I6-20, finding 2).
        if launch {
            let app = pod
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .and_then(|a| {
                    a.iter()
                        .find(|c| c["name"] == serde_json::json!(pod::CONTAINER))
                });
            if app.is_some_and(|c| c.pointer("/state/terminated").is_some()) {
                return Err(refuse("the app container ended"));
            }
            let Some(started) = app.and_then(|c| c.pointer("/state/running/startedAt")) else {
                return Err(not_ready(
                    "the app container's start is not in the status yet",
                ));
            };
            let fresh = started
                .as_str()
                .and_then(|t| {
                    OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
                })
                .is_some_and(|t| {
                    (OffsetDateTime::now_utc() - t) < time::Duration::seconds(LAUNCH_WINDOW_SECS)
                });
            if !fresh {
                return Err(refuse("the app container did not start just now"));
            }
        }
        let ips = pod_ips(&pod);
        // No address in the status yet (the kubelet writes it on its own schedule): ask again.
        if ips.is_empty() {
            return Err(not_ready("the pod's address is not in the status yet"));
        }
        if !ips.iter().any(|ip| canonical(*ip) == peer) {
            return Err(refuse("the request does not come from the pod's address"));
        }
        // A seal older than one this process saw can be a read from before another write of
        // this process (a rotation, a new run): read again (T-85). Only a seal that stays older
        // over every try was put back.
        let mut tries = 0;
        let (rec, rv, rec_uid, s) = loop {
            let cm = match self.reload(id).await {
                Ok(cm) => cm,
                Err(RuntimeError::NotFound { .. }) => {
                    return Err(refuse("the instance has no record"));
                }
                Err(_) => return Err(not_ready("the record cannot be read")),
            };
            // A record the API server is deleting (a finalizer holds it) launches nothing: the
            // sweep may have forgotten its ledger rows (Kimi, run 17, finding 1).
            if cm
                .pointer("/metadata/deletionTimestamp")
                .is_some_and(|t| !t.is_null())
            {
                return Err(refuse("the instance record is being deleted"));
            }
            let Ok((rec, rv, rec_uid)) = record_parts(&cm) else {
                return Err(not_ready("the record cannot be read"));
            };
            if rec.instance != id {
                return Err(refuse("the record is another instance's"));
            }
            if rec.sealed.is_none() {
                return Err(not_ready("the record is not sealed yet"));
            }
            let s = self
                .unsealed(&rec, &rec_uid)
                .ok_or_else(|| refuse("the seal does not open or does not match the record"))?;
            match self.fresh_gen(&rec, &rec_uid, s.generation).await {
                Ok(true) => break (rec, rv, rec_uid, s),
                Ok(false) => {}
                Err(_) => return Err(not_ready("the seal ledger cannot be asked")),
            }
            tries += 1;
            if tries >= SEAL_TRIES {
                return Err(refuse("an older seal was put back"));
            }
        };
        if s.pod_uid.as_deref() != Some(pod_uid) {
            // The record's run counter names this pod's run, whose seal comes right after the
            // pod: wait. (A writer of the record can make that so for a pod of its own; it then
            // waits for nothing.)
            let pending = rec.run == run && (s.run < run || s.pod_uid.is_none());
            return Err(if pending {
                not_ready("the pod's run is not sealed yet")
            } else {
                refuse("the seal names another pod")
            });
        }
        if s.run != run {
            return Err(refuse("the seal names another run"));
        }
        if !matches!(rec.state, InstanceState::Starting | InstanceState::Running) {
            return Err(refuse("the instance does not run"));
        }
        // What the driver sent, from the seal (card SANDBOX-2, RUNTIME-1): this process can be of
        // another release than the one that made the pod, with another supervisor image or other
        // settings. A seal of the release before has none: this process's settings, as before.
        let want = match s.sent_pod.as_ref() {
            Some(sent) => sent.clone(),
            None => {
                let mut sealed_rec = rec.clone();
                sealed_rec.run = s.run;
                self.expected_pod(&sealed_rec)
                    .await
                    .map_err(|_| not_ready("the expected pod cannot be made"))?
            }
        };
        // The sweep and `instances_of` find a pod by this process's extra labels. One without
        // them would run on with new tokens and nobody would end it (independent Kimi review of
        // SANDBOX-2, finding 5): refused, as before the seal held the pod.
        if !pod::has_extra_labels(&self.cfg, &pod) {
            return Err(refuse("the pod has other extra labels than this process"));
        }
        if let Err(what) = pod::verify(&self.cfg, &want, &pod) {
            tracing::warn!(target: "ruum::runtime", pod = pod_n, differs = %what, "a supervisor request was refused: the pod is not the driver's");
            return Err(LaunchRefusal::Forbidden);
        }
        Ok((s, rec, rv, rec_uid))
    }

    /// The supervisor listener (`place`: `/v1/launch`, which has a place of the launches in
    /// work; else `/v1/token` with the request's token key).
    async fn supervisor(
        &self,
        bearer: &str,
        peer: IpAddr,
        place: Option<&mut Place>,
        token_key: Option<&str>,
        started: tokio::time::Instant,
    ) -> Result<Vec<u8>, LaunchRefusal> {
        let peer = canonical(peer);
        if !self.peer_ok(peer) {
            tracing::warn!(target: "ruum::runtime", %peer, "too many supervisor requests from one address");
            return Err(LaunchRefusal::TooMany);
        }
        let launch = place.is_some();
        let review = self.review(bearer, peer, place);
        let (pod_n, pod_uid, _) = tokio::time::timeout_at(started + LAUNCH_CLAIM_WITHIN, review)
            .await
            .map_err(|_| LaunchRefusal::NotReady)??;
        // The ledger claim of this request, and whether a seal that lists the launch may have
        // been written. A claim whose launch surely did not happen (nothing written, no answer)
        // is released, so the supervisor's next ask can take it (review of I620-G, required
        // change 2); one whose write may have gone through is kept: the run then ends rather
        // than risk a second launch.
        let mut claim: Option<RecordRef> = None;
        let mut maybe_written = false;
        let mut registered: Option<Record> = None;
        let out = self
            .launch_once(
                &pod_n,
                &pod_uid,
                peer,
                if launch {
                    Ask::Launch
                } else {
                    Ask::Token(token_key)
                },
                started,
                &mut claim,
                &mut maybe_written,
                &mut registered,
            )
            .await;
        // A launch that was written proves that the run was live after its registration. One that
        // failed may have registered the pod after the end of its run.
        if out.is_err()
            && let Some(rec) = registered
        {
            let back = self.take_back(&rec, &pod_n);
            if tokio::time::timeout(LAUNCH_RELEASE_WITHIN, back)
                .await
                .is_err()
            {
                tracing::warn!(target: "ruum::runtime", pod = %pod_n, "the egress registration of a launch that did not happen was not checked; it ends with its lease");
            }
        }
        if out.is_err() && maybe_written {
            // This pod never gets its launch data (its claim stays), so it ends now: with "ask
            // again" it would wait until the claim is too old to be in work.
            return Err(LaunchRefusal::Forbidden);
        }
        if out.is_err()
            && let Some(r) = claim
        {
            let release = self.ledger.release(&r, &pod_uid);
            match tokio::time::timeout(LAUNCH_RELEASE_WITHIN, release).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "the seal ledger did not release a launch that did not happen");
                }
                Err(_) => {
                    tracing::warn!(target: "ruum::runtime", pod = %pod_n, "the seal ledger took too long to release a launch that did not happen");
                }
            }
        }
        out
    }

    /// The answer of a token request (card RT-TOKEN): the sealed token, or a new one when runs
    /// get their tokens from a source ([`KubeDriver::set_run_tokens`]) and the sealed one is
    /// [`KubeConfig::token_renew_after`] old. Only the launched pod of the record's live run
    /// gets here (the checks of [`Inner::authorize`], again before the answer and the reseal);
    /// the source gives no token for a deployment that no longer serves.
    ///
    /// - **Only the supervisor gets a token** (independent Kimi review, finding 1). The app can
    ///   present the pod's projected token too, so a run launched with a token key gets a token
    ///   only for a request with that key (`403` without it). The supervisor holds the key in
    ///   its own non-dumpable memory and redacts a new token before it writes the token file,
    ///   so the app can never print a token its supervisor does not know. A run launched by a
    ///   release before (no key in its seal) keeps its sealed token: it is never renewed.
    /// - **Redacted here too before the answer.** As a rotation, the renewal runs on the
    ///   process that follows the run's log: it redacts the new token before the answer.
    ///   Another process renews only once the token is two intervals old, when no follower
    ///   renewed it (after a release no process follows the log of a run that started before
    ///   it); the follower, if any, learns the token at its next sweep.
    /// - **One renewal per token.** The renewal reads the seal again (under the instance's
    ///   rotation lock on the follower) and seals its token only while the sealed token is
    ///   still the one it found due; a request that lost answers the token that won, once the
    ///   record read again still names this pod's live run (independent Kimi review, finding
    ///   5).
    /// - **A failure answers the sealed token**, which stays valid for at least one more
    ///   interval; requests in the next 30 s do not ask the source again (review of RT-TOKEN,
    ///   required change 2).
    async fn current_token(
        &self,
        pod_n: &str,
        pod_uid: &str,
        s: Sealed,
        rec: &Record,
        token_key: Option<&str>,
    ) -> Result<String, LaunchRefusal> {
        let Some(sealed_key) = s.token_key_sha256.as_deref() else {
            // Launched by a release before: no key, so no renewal (the app could ask too).
            return Ok(s.token);
        };
        if !token_key_matches(sealed_key, token_key) {
            tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a token request without the run's token key was refused");
            return Err(LaunchRefusal::Forbidden);
        }
        if self.run_tokens.get().is_none() {
            return Ok(s.token);
        }
        let after = self.cfg.token_renew_after;
        let now = self.token_now();
        if !renewal_due(s.token_made_ms, now, after) {
            return Ok(s.token);
        }
        if self
            .mint_after
            .lock()
            .expect("mint_after lock")
            .get(&rec.instance)
            .is_some_and(|t| now < *t)
        {
            return Ok(s.token);
        }
        let local = self.local(rec.instance);
        let _one = match &local {
            Some(l) => {
                self.renewal_lock_waits
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(l.rotating.lock().await)
            }
            None if renewal_due(s.token_made_ms, now, after * 2) => None,
            None => return Ok(s.token),
        };
        // Again, now that this request may renew: the run, its pod and the due token.
        let run = s.run;
        let current = match self.record_with_uid(rec.instance).await {
            Ok((r, _, uid)) => match self.unsealed(&r, &uid) {
                Some(c) if matches!(self.fresh_gen(&r, &uid, c.generation).await, Ok(true)) => {
                    Some((r, c))
                }
                _ => None,
            },
            Err(_) => None,
        };
        let Some((now_rec, current)) = current else {
            return Ok(s.token);
        };
        if now_rec.run != run
            || current.run != run
            || current.pod_uid.as_deref() != Some(pod_uid)
            || !current.launched.iter().any(|u| u == pod_uid)
            || !matches!(
                now_rec.state,
                InstanceState::Starting | InstanceState::Running
            )
        {
            // Stopped, ended or replaced meanwhile: no token for this pod.
            return Err(LaunchRefusal::Forbidden);
        }
        if current.token != s.token {
            // Another request renewed it meanwhile.
            return Ok(current.token);
        }
        let new = match self.mint_token(&rec.identity).await {
            Ok(Some(t)) => t,
            Ok(None) => {
                self.mint_later(rec.instance);
                return Ok(s.token);
            }
            Err(e) => {
                tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "a workload token could not be renewed; the supervisor asks again");
                self.mint_later(rec.instance);
                return Ok(s.token);
            }
        };
        self.mint_after
            .lock()
            .expect("mint_after lock")
            .remove(&rec.instance);
        if let Some(l) = &local {
            self.learn_tokens(l, [new.as_str()]);
        }
        let due = s.token.clone();
        let made = self.token_now();
        let written = self
            .reseal(rec.instance, None, |now_rec, sealed| {
                if sealed.token != due
                    || now_rec.run != run
                    || sealed.run != run
                    || sealed.pod_uid.as_deref() != Some(pod_uid)
                    || !sealed.launched.iter().any(|u| u == pod_uid)
                    || !matches!(
                        now_rec.state,
                        InstanceState::Starting | InstanceState::Running
                    )
                {
                    return false;
                }
                swap_token(sealed, &new, made);
                true
            })
            .await;
        match written {
            Ok(()) => Ok(new),
            Err(e) => {
                tracing::info!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "a renewed workload token was not sealed (another request renewed it, or the run changed); the supervisor asks again");
                Ok(s.token)
            }
        }
    }

    /// No new token of the source for `instance` before [`RENEW_RETRY_MS`] from now, the end of
    /// a renewal that failed or got no token (the deployment no longer serves). The sweep drops
    /// the entries that passed ([`Inner::drop_passed_backoffs`]).
    fn mint_later(&self, instance: InstanceId) {
        let until = self.token_now().saturating_add(RENEW_RETRY_MS);
        self.mint_after
            .lock()
            .expect("mint_after lock")
            .insert(instance, until);
    }

    /// Drops the renewal retries that passed (each sweep): the map holds at most the instances
    /// whose renewal failed in the last 30 s.
    fn drop_passed_backoffs(&self) {
        let now = self.token_now();
        self.mint_after
            .lock()
            .expect("mint_after lock")
            .retain(|_, t| *t > now);
    }

    /// The body of [`Inner::supervisor`] after the review: `claim` is set once this request
    /// claimed the launch in the ledger, `maybe_written` once a seal that lists it may be stored,
    /// `registered` (the record it read) once it asked the egress proxy.
    /// `started`: when the request came ([`LAUNCH_CLAIM_WITHIN`], [`LAUNCH_WRITE_WITHIN`]).
    #[allow(clippy::too_many_arguments)]
    async fn launch_once(
        &self,
        pod_n: &str,
        pod_uid: &str,
        peer: IpAddr,
        ask: Ask<'_>,
        started: tokio::time::Instant,
        claim: &mut Option<RecordRef>,
        maybe_written: &mut bool,
        registered: &mut Option<Record>,
    ) -> Result<Vec<u8>, LaunchRefusal> {
        let (launch, token_key) = match ask {
            Ask::Launch => (true, None),
            Ask::Token(key) => (false, key),
        };
        // The fresh token of this run (card RT-TOKEN), made once for all tries: `Some(None)`
        // when there is no source.
        let mut fresh: Option<(Option<String>, i64)> = None;
        // The run's token key (card RT-TOKEN, independent Kimi review finding 1): only the
        // supervisor gets it, in the launch answer; the seal keeps its SHA-256.
        let key = hex::encode(rand::random::<[u8; 32]>());
        // A launch that is too slow stops before its claim, or before a write (its claim is then
        // released), so the supervisor is still there for the answer (RUNTIME-3).
        let (claim_by, write_by) = (started + LAUNCH_CLAIM_WITHIN, started + LAUNCH_WRITE_WITHIN);
        let late = |by: tokio::time::Instant| tokio::time::Instant::now() >= by;
        let too_slow = || {
            tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a supervisor request took too long; the supervisor asks again");
            LaunchRefusal::NotReady
        };
        for _ in 0..SEAL_TRIES {
            let (s, mut rec, rv, rec_uid) =
                tokio::time::timeout_at(claim_by, self.authorize(pod_n, pod_uid, peer, launch))
                    .await
                    .map_err(|_| too_slow())??;
            let launched = s.launched.iter().any(|u| u == pod_uid);
            if !launch {
                if !launched {
                    tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a token request before the launch was refused");
                    return Err(LaunchRefusal::Forbidden);
                }
                let token = self
                    .current_token(pod_n, pod_uid, s, &rec, token_key)
                    .await?;
                return serde_json::to_vec(&TokenAnswer {
                    v: LAUNCH_VERSION,
                    token,
                    app_jwks: self.app_jwks(),
                })
                .map_err(|_| LaunchRefusal::NotReady);
            }
            if launched {
                tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a second launch of a pod was refused");
                return Err(LaunchRefusal::Forbidden);
            }
            // Every run starts with a token made now, never only the one stored with the
            // instance (card RT-TOKEN): a wake can come long after the spec's token expired.
            // Made before the ledger claim, so a source that fails claims nothing, and a
            // deployment that no longer serves starts no run (independent Kimi review, finding
            // 4): its supervisor gets `403` and the run ends.
            if fresh.is_none() {
                match self.mint_token(&rec.identity).await {
                    Ok(Some(t)) => fresh = Some((Some(t), self.token_now())),
                    Ok(None) if self.run_tokens.get().is_none() => fresh = Some((None, 0)),
                    Ok(None) => {
                        tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a launch was refused: the deployment no longer serves");
                        return Err(LaunchRefusal::Forbidden);
                    }
                    Err(e) => {
                        tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "the workload token of a launch could not be made; the supervisor asks again");
                        return Err(LaunchRefusal::NotReady);
                    }
                }
            }
            // The internet is open before the app runs, so its first request is not refused.
            // Before the claim: a proxy that does not answer uses up no launch.
            if rec.routes.contains(&Route::EgressProxy) && registered.is_none() {
                *registered = Some(rec.clone());
                let ip = canonical(peer).to_string();
                let call = self.register_uid(&rec, pod_n, pod_uid, &ip);
                match tokio::time::timeout(LAUNCH_REGISTER_WITHIN, call).await {
                    Ok(Ok(())) => {}
                    _ => {
                        tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a sandbox starts before its egress registration; the next observation registers it");
                    }
                }
            }
            // The shared claim first (backlog I620-9): whatever seal a replica reads (also one
            // put back that hides an earlier launch), the ledger answers each pod once. A ledger
            // that cannot be asked claims nothing: the supervisor asks again.
            if claim.is_none() {
                if late(claim_by) {
                    return Err(too_slow());
                }
                let r = RecordRef {
                    tenant: rec.identity.tenant,
                    instance: rec.instance,
                    record_uid: rec_uid.clone(),
                };
                // An answer that comes too late is not known: nothing is released, because the
                // claim can be another request's. If it was taken, the run ends, as after any
                // lost answer.
                let claimed =
                    tokio::time::timeout_at(claim_by, self.ledger.claim_launch(&r, pod_uid)).await;
                match claimed.map_err(|_| too_slow())? {
                    Ok(true) => *claim = Some(r),
                    Ok(false) => {
                        // Claimed, but not launched by the seal read above: a request before
                        // this one can still be in work, here or at another replica, and may
                        // give its claim back (its caller stops waiting before its release
                        // ends). The supervisor asks again until that time has passed
                        // (independent Kimi review of SANDBOX-2, finding 3).
                        let age =
                            tokio::time::timeout_at(claim_by, self.ledger.claim_age(&r, pod_uid))
                                .await
                                .map_err(|_| too_slow())?;
                        return Err(match age {
                            Ok(Some(age)) if age >= LAUNCH_CLAIM_IN_WORK => {
                                tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a second launch of a pod was refused (the seal ledger)");
                                LaunchRefusal::Forbidden
                            }
                            Ok(_) => {
                                tracing::info!(target: "ruum::runtime", pod = %pod_n, "a launch of this pod is in work; the supervisor asks again");
                                LaunchRefusal::NotReady
                            }
                            Err(e) => {
                                tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "the seal ledger cannot be asked");
                                LaunchRefusal::NotReady
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.code(), "the seal ledger cannot be asked");
                        return Err(LaunchRefusal::NotReady);
                    }
                }
            } else if claim.as_ref().is_some_and(|c| c.record_uid != rec_uid) {
                // The record was made again between two tries: the claim is of the old one.
                return Err(LaunchRefusal::NotReady);
            }
            // Once per pod in the record too (the cache): the pod's uid is sealed into the
            // launched list before the answer.
            let mut next = s.clone();
            // A token made by a launch or renewal less than `FRESH_FOR` ago stays (independent
            // Kimi review, finding 2): quick wakes then make at most one token per `FRESH_FOR`,
            // so every token that is still valid stays among the kept tokens to redact.
            if let Some((Some(t), made)) = &fresh
                && !is_fresh(s.token_made_ms, *made, self.cfg.token_renew_after)
            {
                // Redacted here before the answer can carry it (another process that follows
                // the log learns it at its next sweep).
                if let Some(l) = self.local(rec.instance) {
                    self.learn_tokens(&l, [t.as_str()]);
                }
                swap_token(&mut next, t, *made);
            }
            next.token_key_sha256 = Some(key_digest(&key));
            next.launched.push(pod_uid.to_owned());
            // The record names the registration made above, so the end of the run removes it.
            if registered.is_some() && rec.registered.is_none() {
                rec.registered = Some(pod_n.to_owned());
            }
            while next.launched.len() > MAX_LAUNCHED {
                next.launched.remove(0);
            }
            next.generation += 1;
            // The size check of every record write (backlog I620-14; Kimi review of I620-R,
            // finding 3): refused before the write, so the claim is released.
            match self.seal_into(&mut rec, &rec_uid, &mut next) {
                Ok(()) => {}
                Err(RuntimeError::InvalidSpec { .. }) => {
                    tracing::warn!(target: "ruum::runtime", pod = %pod_n, "a launch would make the instance record larger than its ConfigMap holds; refused");
                    return Err(LaunchRefusal::Forbidden);
                }
                Err(_) => return Err(LaunchRefusal::NotReady),
            }
            let body = pod::record_body(&self.cfg, &rec, Some(rv.as_str()));
            if late(write_by) {
                return Err(too_slow());
            }
            let write = tokio::time::timeout_at(
                write_by,
                self.api
                    .replace_checked(Kind::ConfigMap, &object_name(rec.instance), &body),
            )
            .await;
            let Ok(write) = write else {
                // Not known whether it was written: the claim stays, as after any such answer.
                *maybe_written = true;
                return Err(too_slow());
            };
            match write {
                Ok(Write::Done(_)) => {
                    *maybe_written = true;
                    // Bounded too: the launch is written and answered once only, so a ledger
                    // that hangs must not hold its answer past the listener's limit. The next
                    // read of the seal sets the mark, as after a ledger error.
                    let mark = self.fresh_gen(&rec, &rec_uid, next.generation);
                    match tokio::time::timeout_at(write_by, mark).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(target: "ruum::runtime", code = e.code(), "the seal ledger did not take a new generation");
                        }
                        Err(_) => {
                            tracing::warn!(target: "ruum::runtime", "the seal ledger took too long for a new generation");
                        }
                    }
                    // Backlog P-148: one line per launch, with ids only.
                    tracing::info!(target: "ruum::runtime", pod = %pod_n, instance = %rec.instance.0, run = rec.run, "a sandbox run took its launch data");
                    let mut redact = launch_redact(&next);
                    let mut env = next.env;
                    if rec.routes.contains(&Route::EgressProxy)
                        && let Some(proxy) = self.cfg.routes.get(&Route::EgressProxy)
                    {
                        let credential = self.egress_credential(pod_n, pod_uid);
                        add_proxy_env(proxy, &credential, &mut env, &mut redact);
                    }
                    let answer = Launch {
                        v: LAUNCH_VERSION,
                        argv: next.argv,
                        env,
                        redact,
                        token: Some(next.token),
                        pids_limit: self.cfg.pids_limit,
                        file_size_limit: Some(file_size_limit(&rec.limits)),
                        token_poll_secs: Some(TOKEN_POLL_SECS),
                        token_key: Some(key),
                        app_jwks: self.app_jwks(),
                        visitor_env: self.visitor_env(&rec.identity),
                        db_ca: self.db_ca(&rec.routes),
                    };
                    return serde_json::to_vec(&answer).map_err(|_| LaunchRefusal::NotReady);
                }
                Ok(Write::Conflict) => continue,
                Ok(Write::Gone) => return Err(LaunchRefusal::NotReady),
                Err(e) => {
                    if !e.not_written {
                        *maybe_written = true;
                    }
                    tracing::warn!(target: "ruum::runtime", pod = %pod_n, code = e.error.code(), not_written = e.not_written, "the launch seal was not written");
                    return Err(LaunchRefusal::NotReady);
                }
            }
        }
        Err(LaunchRefusal::NotReady)
    }

    /// Forgets the logs of ended instances past the retention; then, while more than
    /// `max_ended_instances` are kept or the logs of ended and scaled-to-zero instances take more
    /// than `max_ended_log_bytes`, the oldest of the tenant with the largest share (bytes when
    /// the byte cap is over, else ended instances): an ended one is forgotten, one scaled to zero
    /// loses its log lines only (it keeps its values for a wake and a token rotation). With
    /// `room` (a tenant that starts an instance): `unavailable` when the tenant keeps
    /// `max_tenant_instances` that are not ended (Kimi run 15, I6-1 finding 5); with
    /// `max_instances` kept, the oldest ended instance of the tenant that keeps the most (the new
    /// one counted for the starter), else one of the starter's own, else `unavailable`. So one
    /// tenant's load evicts its own ended instances first (as the Docker driver, S-61, S-67), and
    /// no tenant takes every slot.
    ///
    /// With `room`, the new instance's `Local` is added under the same lock when there is room,
    /// so two starts at once cannot both pass the caps (Kimi review of this fix).
    fn trim_locals(&self, room: Option<&Arc<Local>>) -> Result<(), RuntimeError> {
        let mut map = self.locals.lock().expect("locals lock");
        let r = self.trim_in(&mut map, room.map(|l| l.identity.tenant));
        if r.is_ok()
            && let Some(l) = room
        {
            map.insert(l.id, l.clone());
        }
        r
    }

    fn trim_in(
        &self,
        map: &mut HashMap<InstanceId, Arc<Local>>,
        room: Option<TenantId>,
    ) -> Result<(), RuntimeError> {
        type Group = (usize, Vec<(Instant, InstanceId)>);
        let retention = self.cfg.ended_retention;
        map.retain(|_, l| {
            l.st.lock()
                .expect("local lock")
                .ended_at
                .is_none_or(|t| t.elapsed() < retention)
        });
        if let Some(starter) = room {
            let live = map
                .values()
                .filter(|l| {
                    l.identity.tenant == starter
                        && l.st.lock().expect("local lock").ended_at.is_none()
                })
                .count();
            if live >= self.cfg.max_tenant_instances {
                return Err(RuntimeError::Unavailable {
                    reason: format!(
                        "the tenant keeps its maximum of {} instances on this server process",
                        self.cfg.max_tenant_instances
                    ),
                });
            }
        }
        loop {
            let mut ended: HashMap<TenantId, Group> = HashMap::new();
            let mut parked: HashMap<TenantId, Group> = HashMap::new();
            let mut totals: HashMap<TenantId, usize> = HashMap::new();
            if let Some(t) = room {
                totals.insert(t, 0);
            }
            for (id, l) in map.iter() {
                *totals.entry(l.identity.tenant).or_default() += 1;
                let st = l.st.lock().expect("local lock");
                if let Some(at) = st.ended_at {
                    let e = ended.entry(l.identity.tenant).or_default();
                    e.0 += st.ring.memory();
                    e.1.push((at, *id));
                } else if let Some(at) = st.parked_at
                    && st.ring.memory() > 0
                {
                    let e = parked.entry(l.identity.tenant).or_default();
                    e.0 += st.ring.memory();
                    e.1.push((at, *id));
                }
            }
            let count: usize = ended.values().map(|e| e.1.len()).sum();
            let bytes: usize = ended.values().chain(parked.values()).map(|e| e.0).sum();
            let oldest = |e: &Group| e.1.iter().map(|(at, _)| std::cmp::Reverse(*at)).max();
            let bytes_of =
                |t: &TenantId| ended.get(t).map_or(0, |e| e.0) + parked.get(t).map_or(0, |e| e.0);
            if bytes > self.cfg.max_ended_log_bytes {
                let Some(t) = ended
                    .keys()
                    .chain(parked.keys())
                    .max_by_key(|t| bytes_of(t))
                    .copied()
                else {
                    return Ok(());
                };
                let first = |g: Option<&Group>| {
                    g.and_then(|e| e.1.iter().min_by_key(|(at, _)| *at).copied())
                };
                let (e, p) = (first(ended.get(&t)), first(parked.get(&t)));
                match (e, p) {
                    (Some((ea, eid)), Some((pa, _))) if ea <= pa => {
                        Self::forget(map, eid);
                    }
                    (_, Some((_, pid))) => {
                        if let Some(l) = map.get(&pid) {
                            l.st.lock().expect("local lock").ring.clear();
                        }
                    }
                    (Some((_, eid)), None) => Self::forget(map, eid),
                    (None, None) => return Ok(()),
                }
                continue;
            }
            let victim = if count > self.cfg.max_ended_instances {
                ended
                    .iter()
                    .max_by_key(|(_, e)| (e.1.len(), oldest(e)))
                    .map(|(t, _)| *t)
            } else if let Some(starter) = room
                && map.len() >= self.cfg.max_instances
            {
                let top = totals
                    .iter()
                    .max_by_key(|(t, n)| {
                        (
                            **n + usize::from(**t == starter),
                            ended.contains_key(*t),
                            ended.get(*t).and_then(oldest),
                        )
                    })
                    .map(|(t, _)| *t);
                match top {
                    Some(t) if ended.contains_key(&t) => Some(t),
                    _ if ended.contains_key(&starter) => Some(starter),
                    _ => {
                        return Err(RuntimeError::Unavailable {
                            reason: format!(
                                "the driver keeps its maximum of {} instances",
                                self.cfg.max_instances
                            ),
                        });
                    }
                }
            } else {
                return Ok(());
            };
            let Some(id) = victim
                .and_then(|t| ended.get(&t))
                .and_then(|e| e.1.iter().min_by_key(|(at, _)| *at).map(|(_, id)| *id))
            else {
                return Ok(());
            };
            Self::forget(map, id);
        }
    }

    /// Forgets the logs of one instance (the caller holds the map).
    fn forget(map: &mut HashMap<InstanceId, Arc<Local>>, id: InstanceId) {
        if let Some(l) = map.remove(&id) {
            for t in l.st.lock().expect("local lock").followers.drain(..) {
                t.abort();
            }
        }
    }

    /// Whether a pod that the sweep's first list did not name is really left over. The record is
    /// read again: a start or a wake since that list made both after it. A pod is left over when
    /// its record is gone, or names another run or a state without a pod (an exited pod stays
    /// `EXITED_POD_KEEP`). An error keeps the pod (the next sweep looks again).
    async fn orphan(&self, pod: &str) -> bool {
        let Some((object, run)) = pod.rsplit_once('-') else {
            return false;
        };
        let Ok(run) = run.parse::<u32>() else {
            return false;
        };
        let rec = match self.api.get(Kind::ConfigMap, object).await {
            Ok(Some(cm)) => match pod::read_record(&cm) {
                Some((rec, _)) => rec,
                None => return false,
            },
            Ok(None) => return true,
            Err(_) => return false,
        };
        // The pod of another run is left over even when the record names it as registered: the
        // sweep unregisters it by its own name before the delete. A record whose `registered` a
        // writer of ConfigMaps pointed at an earlier run's pod does not keep that pod (Kimi
        // re-check of the I620-R fixes).
        if rec.run != run {
            return true;
        }
        if rec.registered.as_deref() == Some(pod) {
            return false;
        }
        match rec.state {
            InstanceState::Starting | InstanceState::Running => false,
            InstanceState::Exited(_) => rec
                .ended_ms
                .is_none_or(|t| pod::now_ms() - t >= ms(EXITED_POD_KEEP)),
            _ => true,
        }
    }

    /// Registers a running pod again. `cm` is the object that `rec` was read from.
    async fn reregister(&self, cm: &Value, rec: &Record) {
        let Some(pod) = rec.registered.clone() else {
            return;
        };
        // Only this run's own pod is registered again: a record can name another key (a writer
        // of ConfigMaps), and its identity must never be registered for another pod's address
        // (independent Kimi review of I620-R, finding 4).
        if pod != pod_name(rec.instance, rec.run) {
            return;
        }
        let due = self
            .last_register
            .lock()
            .expect("register lock")
            .get(&pod)
            .is_none_or(|t| t.elapsed() >= self.cfg.reregister_every);
        if !due {
            return;
        }
        // A pod being deleted (`Terminating`) is not registered again.
        let Ok(Some(object)) = self.api.get(Kind::Pod, &pod).await else {
            return;
        };
        let PodView::Running { ip: Some(ip), .. } = pod::view(&object) else {
            return;
        };
        if !self.run_sealed(cm, rec, &object) {
            return;
        }
        if let Err(e) = self.register(rec, &pod, Some(&object), &ip).await {
            tracing::warn!(target: "ruum::runtime", code = e.code(), "registering a sandbox at the egress proxy again failed");
            return;
        }
        // The list of this sweep may be old: a stop since then may have unregistered the pod
        // before this registration. Then it goes again.
        if let Err(e) = self.confirm(rec, &pod).await {
            tracing::debug!(target: "ruum::runtime", code = e.code(), "a registration could not be confirmed; it was taken back");
        }
    }

    fn drop_local(&self, id: InstanceId) {
        if let Some(l) = self.locals.lock().expect("locals lock").remove(&id) {
            for t in l.st.lock().expect("local lock").followers.drain(..) {
                t.abort();
            }
        }
        self.addrs.lock().expect("addrs lock").remove(&id);
        self.sealed_runs
            .lock()
            .expect("sealed runs lock")
            .remove(&id);
    }
}

async fn sweep_loop(inner: Weak<Inner>) {
    loop {
        let every = match inner.upgrade() {
            Some(i) => i.cfg.sweep_every,
            None => return,
        };
        tokio::time::sleep(every).await;
        let Some(i) = inner.upgrade() else { return };
        i.sweep().await;
    }
}

/// The pause of a log follower now; the next one is twice as long, up to [`LOG_PAUSE_MAX`]
/// (RUNTIME-4): a pod that waits long for its node or its image costs the API server little.
fn next_pause(pause: &mut Duration) -> Duration {
    let now = *pause;
    *pause = (now * 2).min(LOG_PAUSE_MAX);
    now
}

/// Whether the pod `p`, which is being deleted, should have been gone [`TERMINATING_GRACE`] ago:
/// its `deletionTimestamp` is the time of the delete plus its grace, set by the API server.
fn deletion_overdue(p: &Value, now: i64) -> bool {
    p.pointer("/metadata/deletionTimestamp")
        .and_then(Value::as_str)
        .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|t| {
            now.saturating_sub((t.unix_timestamp_nanos() / 1_000_000) as i64)
                > ms(TERMINATING_GRACE)
        })
}

/// Whether the app container of the pod `p`, which is being deleted, ended before the delete
/// came (independent Kimi review of SANDBOX-2, finding 2): the delete came at
/// `deletionTimestamp` minus `deletionGracePeriodSeconds`, both set by the API server, and the
/// kubelet writes `finishedAt`. These times count whole seconds, so an end in the second of the
/// delete, or one without a time, is not before it.
fn ended_before_its_delete(p: &Value) -> bool {
    let time = |v: Option<&Value>| {
        v.and_then(Value::as_str).and_then(|t| {
            OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    let finished = p
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("name").and_then(Value::as_str) == Some(pod::CONTAINER))
        })
        .and_then(|c| c.pointer("/state/terminated/finishedAt"));
    let grace = p
        .pointer("/metadata/deletionGracePeriodSeconds")
        .and_then(Value::as_i64);
    match (
        time(finished),
        time(p.pointer("/metadata/deletionTimestamp")),
        grace,
    ) {
        (Some(end), Some(gone), Some(grace)) => {
            end.unix_timestamp() < gone.unix_timestamp().saturating_sub(grace)
        }
        _ => false,
    }
}

/// Follows one stream of a run's log into the ring, through the run's redactor. Ends when the
/// container ended and its log is read, or the pod is gone.
async fn follow_log(
    inner: Arc<Inner>,
    local: Arc<Local>,
    redactors: Arc<Mutex<Redactors>>,
    pod: String,
    query: Option<&'static str>,
    stream: LogStream,
) {
    let id = local.id;
    let mut reconnect = false;
    let mut ended_once = false;
    let mut pause = LOG_PAUSE;
    let mut misses = 0;
    loop {
        match inner.api.follow_log(&pod, query, reconnect).await {
            Ok(LogAnswer::Stream(r)) => {
                let mut body = r.bytes_stream();
                while let Some(chunk) = body.next().await {
                    let Ok(bytes) = chunk else { break };
                    let now = OffsetDateTime::now_utc();
                    let lines = {
                        let mut red = redactors.lock().unwrap_or_else(|p| p.into_inner());
                        match stream {
                            LogStream::Stdout => red.out.push_bytes(&bytes, now),
                            LogStream::Stderr => red.err.push_bytes(&bytes, now),
                        }
                    };
                    push_lines(&local, id, stream, lines);
                }
                match inner.api.get(Kind::Pod, &pod).await {
                    Ok(Some(p)) if matches!(pod::view(&p), PodView::Running { .. }) => {
                        // The stream broke while the container runs: go on from now (lines of
                        // the gap are lost, none is read twice).
                        reconnect = true;
                    }
                    Ok(_) => break,
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
            Ok(LogAnswer::NotReady) => match inner.api.get(Kind::Pod, &pod).await {
                Ok(Some(p)) if !matches!(pod::view(&p), PodView::Ended(_)) => {
                    tokio::time::sleep(next_pause(&mut pause)).await;
                }
                // The container ran and ended between the log request and this look (a short
                // job): its log is still there, so ask once more before giving up.
                Ok(Some(_)) if !ended_once => ended_once = true,
                Ok(_) => break,
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            },
            // Too early (the pod is not visible yet), or gone: asked again a few times, so one
            // early "not found" does not leave the run without a log (backlog T-106).
            Ok(LogAnswer::Gone) if misses < LOG_MISSES => {
                misses += 1;
                tokio::time::sleep(next_pause(&mut pause)).await;
            }
            Ok(LogAnswer::Gone) => break,
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    let now = OffsetDateTime::now_utc();
    let rest = {
        let mut red = redactors.lock().unwrap_or_else(|p| p.into_inner());
        match stream {
            LogStream::Stdout => red.out.finish(now),
            LogStream::Stderr => red.err.finish(now),
        }
    };
    push_lines(&local, id, stream, rest);
}

fn push_lines(
    local: &Local,
    id: InstanceId,
    stream: LogStream,
    lines: Vec<(OffsetDateTime, String)>,
) {
    if lines.is_empty() {
        return;
    }
    let mut st = local.st.lock().expect("local lock");
    for (at, text) in lines {
        st.ring.push(id, local.identity, stream, at, text);
    }
}

#[async_trait]
impl RuntimeDriver for KubeDriver {
    fn name(&self) -> &str {
        "kubernetes"
    }

    /// The list goes to the proxy with each registration. Without a proxy connection the driver
    /// still takes a spec with a list (nothing reaches the internet then), but no new app should
    /// count on it.
    fn narrows_egress(&self) -> bool {
        self.inner.egress.connected()
    }

    async fn start(&self, spec: WorkloadSpec) -> Result<InstanceStatus, RuntimeError> {
        self.start_as(spec, InstanceId::new()).await
    }

    /// The ID names the record and the pods (card I6-15): the API server refuses a second
    /// record of the same name, so two starts with one ID never make two instances.
    async fn start_as(
        &self,
        spec: WorkloadSpec,
        id: InstanceId,
    ) -> Result<InstanceStatus, RuntimeError> {
        spec.validate()?;
        let inner = &self.inner;
        inner.check_spec(&spec)?;
        if inner
            .statics
            .lock()
            .expect("statics lock")
            .contains_key(&id)
            || inner.local(id).is_some()
        {
            return Err(RuntimeError::invalid(
                "instance",
                "the instance exists already",
            ));
        }
        let digest = match &spec.image {
            ImageRef::Static(_) => {
                // No code runs: the gateway serves the files. Nothing in the API.
                let st = StaticInst {
                    identity: spec.identity,
                    kind: spec.kind.name(),
                    limits: spec.limits,
                    started_at: OffsetDateTime::now_utc(),
                    state: InstanceState::Running,
                };
                let status = static_status(id, &st);
                inner.statics.lock().expect("statics lock").insert(id, st);
                return Ok(status);
            }
            ImageRef::Oci(d) => d.clone(),
            other => {
                return Err(RuntimeError::UnsupportedImage {
                    reason: format!("the Kubernetes driver does not run {} images", other.kind()),
                });
            }
        };
        let image = inner.image(&spec.identity, &digest).await?;
        // The supervisor's launch data (I6-20): the command as the runtime would run it.
        let (entrypoint, cmd) = inner.image_command(&spec.identity, &digest).await?;
        let mut argv = entrypoint;
        argv.extend(if spec.command.is_empty() {
            cmd
        } else {
            spec.command.clone()
        });
        if argv.is_empty() {
            return Err(RuntimeError::UnsupportedImage {
                reason: "the image has no command and the spec gives none".to_owned(),
            });
        }
        let rec = Record::new(&spec, id, image);
        // Before anything is made: a shared service that does not resolve now fails here.
        let body = inner.expected_pod(&rec).await?;
        let name = object_name(id);
        let token = spec.workload_token.expose().to_owned();
        let fresh = Sealed {
            generation: 0,
            digest: pod::fixed_digest(&rec),
            argv,
            env: pod::secret_env(&spec),
            previous: spec
                .previous_secrets
                .iter()
                .map(|v| v.expose().to_owned())
                .filter(|v| !v.is_empty())
                .collect(),
            token: token.clone(),
            earlier_tokens: Vec::new(),
            // The spec's token was made elsewhere, at a time this driver does not know: the
            // first launch replaces it with a token of the source (card RT-TOKEN).
            token_made_ms: None,
            token_key_sha256: None,
            run: rec.run,
            pod_uid: None,
            launched: Vec::new(),
            sent_pod: None,
            extra: serde_json::Map::new(),
        };
        // The launch data must pass the supervisor's own checks.
        Launch {
            v: LAUNCH_VERSION,
            argv: fresh.argv.clone(),
            env: fresh.env.clone(),
            redact: launch_redact(&fresh),
            token: Some(token.clone()),
            pids_limit: inner.cfg.pids_limit,
            file_size_limit: Some(file_size_limit(&spec.limits)),
            token_poll_secs: Some(TOKEN_POLL_SECS),
            token_key: Some("0".repeat(TOKEN_KEY_LEN)),
            app_jwks: inner.app_jwks(),
            visitor_env: inner.visitor_env(&spec.identity),
            db_ca: inner.db_ca(&spec.routes),
        }
        .check()
        .map_err(|why| RuntimeError::invalid("spec", why))?;
        // The record with its largest seal must fit one ConfigMap (backlog I620-14): the seal of a
        // launched run (a pod uid, the most launched pods kept) after the most token rotations
        // (earlier tokens of this token's length and some more), checked before anything is made.
        {
            let mut largest = fresh.clone();
            largest.generation = u64::MAX;
            largest.pod_uid = Some(uuid::Uuid::nil().to_string());
            largest.launched = vec![uuid::Uuid::nil().to_string(); MAX_LAUNCHED];
            largest.token_key_sha256 = Some(key_digest(&"0".repeat(TOKEN_KEY_LEN)));
            largest.token_made_ms = Some(i64::MAX);
            // Without the copy of the pod, which goes when there is no room ([`Inner::seal_into`]).
            largest.sent_pod = None;
            largest.earlier_tokens = vec!["x".repeat(token.len() + 256); MAX_KEPT_TOKENS - 1];
            let mut probe = rec.clone();
            probe.sealed = Some(
                seal::seal(inner.key(), &name, &uuid::Uuid::nil().to_string(), &largest)
                    .map_err(|reason| RuntimeError::Internal { reason })?,
            );
            check_record_size(&probe)?;
        }
        let base: Vec<String> = spec
            .redacted_values()
            .into_iter()
            .filter(|v| *v != token)
            .map(str::to_owned)
            .collect();
        let local = Arc::new(Local {
            id,
            identity: spec.identity,
            made: Instant::now(),
            rotating: tokio::sync::Mutex::new(()),
            redactors: Mutex::new(None),
            st: Mutex::new(LocalSt {
                ring: Ring::new(inner.cfg.log_lines, MAX_LOG_BYTES, inner.cfg.max_line_bytes)
                    .with_budget(inner.live.clone(), spec.identity.tenant),
                base,
                tokens: VecDeque::from([token]),
                followed_run: 0,
                followers: Vec::new(),
                touched_ms: rec.last_touch_ms,
                ended_at: None,
                parked_at: None,
            }),
        });
        // Room for its logs in this process, before anything is made (the Local is added).
        inner.trim_locals(Some(&local))?;
        // The record first (unsealed): a crash after it leaves a record that the sweep ends and
        // removes. The pod comes next, then the seal that names the pod (`begin_run`).
        let made = inner
            .api
            .create(Kind::ConfigMap, &pod::record_body(&inner.cfg, &rec, None))
            .await;
        let made_uid = match made {
            Ok(Write::Done(v)) => v
                .pointer("/metadata/uid")
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty())
                .map(str::to_owned),
            other => {
                inner.locals.lock().expect("locals lock").remove(&id);
                return Err(other.err().unwrap_or_else(|| RuntimeError::Internal {
                    reason: format!("the instance record {name} exists already"),
                }));
            }
        };
        let first = match &made_uid {
            Some(uid) => Ok(Fresh {
                sealed: &fresh,
                record_uid: uid,
            }),
            None => Err(RuntimeError::Internal {
                reason: format!("the API server gave the instance record {name} no uid"),
            }),
        };
        let begun = match first {
            Ok(f) => inner.begin_run(&rec, body, Some(f)).await,
            Err(e) => Err(e),
        };
        if let Err(e) = begun {
            let _ = inner.api.delete(Kind::Pod, &pod_name(id, 1), Some(0)).await;
            let deleted = inner
                .api
                .delete(Kind::ConfigMap, &object_name(id), None)
                .await;
            // The marks `begin_run` may have raised go with the record (review of I620-G,
            // required change 5a). A record that stays is the sweep's, which forgets them.
            if deleted.is_ok()
                && let Some(record_uid) = made_uid
            {
                inner
                    .forget_deleted(rec.identity.tenant, id, &record_uid)
                    .await;
            }
            inner.locals.lock().expect("locals lock").remove(&id);
            return Err(e);
        }
        Ok(inner.status_of(&rec, Health::Unknown))
    }

    /// The records with the identity's labels, whose record names exactly the identity and has
    /// not ended (card I6-15). Static instances run no code and are not listed.
    async fn instances_of(
        &self,
        identity: &WorkloadIdentity,
    ) -> Result<Vec<InstanceId>, RuntimeError> {
        let inner = &self.inner;
        let (tenant, app, deployment) = (
            identity.tenant.0.to_string(),
            identity.app.0.to_string(),
            identity.deployment.to_string(),
        );
        let mut sel: Vec<(&str, &str)> = vec![
            (LABEL_MANAGED, MANAGED),
            (crate::driver::LABEL_TENANT, tenant.as_str()),
            (crate::driver::LABEL_APP, app.as_str()),
            (crate::driver::LABEL_DEPLOYMENT, deployment.as_str()),
            (crate::driver::LABEL_ENV, identity.environment.as_str()),
        ];
        for (k, v) in &inner.cfg.extra_labels {
            sel.push((k.as_str(), v.as_str()));
        }
        let records = inner.api.list(Kind::ConfigMap, &sel).await?;
        Ok(records
            .iter()
            .filter_map(pod::read_record)
            .filter(|(rec, _)| {
                rec.identity == *identity
                    && !matches!(rec.state, InstanceState::Stopped | InstanceState::Exited(_))
            })
            .map(|(rec, _)| rec.instance)
            .collect())
    }

    async fn status(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> Result<InstanceStatus, RuntimeError> {
        if let Some(s) = self
            .inner
            .statics
            .lock()
            .expect("statics lock")
            .get(&instance)
        {
            return if s.identity.tenant == tenant {
                Ok(static_status(instance, s))
            } else {
                Err(not_found(instance))
            };
        }
        let cm = self
            .inner
            .api
            .get(Kind::ConfigMap, &object_name(instance))
            .await?
            .ok_or_else(|| not_found(instance))?;
        match pod::read_record(&cm) {
            Some((rec, _)) if rec.identity.tenant == tenant && rec.instance == instance => {}
            _ => return Err(not_found(instance)),
        }
        self.inner.observe(cm).await
    }

    async fn stop(&self, tenant: TenantId, instance: InstanceId) -> Result<(), RuntimeError> {
        {
            let mut statics = self.inner.statics.lock().expect("statics lock");
            if let Some(s) = statics.get(&instance) {
                if s.identity.tenant != tenant {
                    return Err(not_found(instance));
                }
                statics.remove(&instance);
                return Ok(());
            }
        }
        let inner = &self.inner;
        for _ in 0..4 {
            let (rec, rv) = inner.record(tenant, instance).await?;
            match rec.state {
                // An exited pod holds no address and no resources (it stays for its logs).
                InstanceState::Exited(_) => return Ok(()),
                // Stopped by an earlier call whose cleanup may have failed: the cleanup again
                // (idempotent), so a caller that tries the stop again until it succeeds gets
                // success only once the pod is gone (Kimi review of LIM-1, run 24, finding 2).
                InstanceState::Stopped => {
                    let pod = pod_name(rec.instance, rec.run);
                    let registered = rec.registered.clone();
                    return inner
                        .finish_cleanup(rec, registered, Some(pod.as_str()))
                        .await
                        .stopped();
                }
                _ => {}
            }
            // No output after the stop: the followers end now.
            if let Some(l) = inner.local(instance) {
                for t in l.st.lock().expect("local lock").followers.drain(..) {
                    t.abort();
                }
            }
            if let Some((_, left)) = inner.end_run_left(rec, &rv, InstanceState::Stopped).await? {
                // The record says stopped; an error while a registration or the pod is left,
                // so the caller tries again (the sweep also finishes it).
                return left.stopped();
            }
        }
        Err(RuntimeError::Unavailable {
            reason: "the instance record changes too often".to_owned(),
        })
    }

    async fn touch(&self, tenant: TenantId, instance: InstanceId) -> Result<(), RuntimeError> {
        if let Some(s) = self
            .inner
            .statics
            .lock()
            .expect("statics lock")
            .get(&instance)
        {
            return if s.identity.tenant == tenant {
                Ok(())
            } else {
                Err(not_found(instance))
            };
        }
        let inner = &self.inner;
        // The record holds the touch for the other processes, and for this one when it does not hold
        // the instance. So a touch that did not reach the record is an error, never a success: the
        // report of an open connection comes again then (card LR-2).
        for _ in 0..4 {
            let (mut rec, rv) = inner.record(tenant, instance).await?;
            if !matches!(rec.kind, KindRec::Service { .. }) {
                return Err(state_err("touch", &rec.state));
            }
            match rec.state {
                InstanceState::Running | InstanceState::Starting => {}
                InstanceState::ScaledToZero => return Ok(()),
                s => return Err(state_err("touch", &s)),
            }
            let now = pod::now_ms();
            if let Some(l) = inner.local(instance) {
                l.st.lock().expect("local lock").touched_ms = now;
            }
            let KindRec::Service {
                idle_timeout_ms: Some(idle),
                ..
            } = rec.kind
            else {
                return Ok(());
            };
            // Written at most every quarter of the idle timeout (so the idle check of the other
            // processes never runs ahead of a visited service).
            let every = (idle as i64 / 4).clamp(1, 30_000);
            if now - rec.last_touch_ms < every {
                return Ok(());
            }
            rec.last_touch_ms = now;
            if inner.put(&rec, &rv).await? {
                return Ok(());
            }
            // Somebody changed the record since it was read: look again.
        }
        Err(RuntimeError::Unavailable {
            reason: "the instance record changes too often".to_owned(),
        })
    }

    async fn wake(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> Result<InstanceStatus, RuntimeError> {
        if let Some(s) = self
            .inner
            .statics
            .lock()
            .expect("statics lock")
            .get(&instance)
        {
            return if s.identity.tenant == tenant {
                Err(state_err("wake", &s.state))
            } else {
                Err(not_found(instance))
            };
        }
        let inner = &self.inner;
        for _ in 0..4 {
            let (mut rec, rv) = inner.record(tenant, instance).await?;
            if !matches!(rec.kind, KindRec::Service { .. }) {
                return Err(state_err("wake", &rec.state));
            }
            match rec.state {
                InstanceState::Running | InstanceState::Starting => {
                    // It runs already: a touch that could not be recorded does not fail the wake.
                    match self.touch(tenant, instance).await {
                        Ok(()) | Err(RuntimeError::Unavailable { .. }) => {}
                        Err(e) => return Err(e),
                    }
                    // Observed, not the bare record: another process may have woken a new run,
                    // and the gateway's address must be this run's.
                    return self.status(tenant, instance).await;
                }
                InstanceState::ScaledToZero => {}
                s => return Err(state_err("wake", &s)),
            }
            // The image is asked for before anything changes, as at a start (card APP-HEAL): a
            // run whose image the registry lost would sit in an image pull error and end as a
            // crash of the app. Only the registry's own "not there" refuses: a registry that
            // does not answer must not stop a wake (the node may hold the image).
            if let Some(digest) = rec
                .image
                .rsplit_once('@')
                .and_then(|(_, d)| OciDigest::parse(d).ok())
                && let Err(e @ RuntimeError::ImageNotFound { .. }) =
                    inner.image(&rec.identity, &digest).await
            {
                return Err(e);
            }
            // A record of the release before card SBX-2. Before the pod is made from it (the
            // integration of run 42): else the pod keeps `PATH` and `LD_*` for its probe. In
            // memory only until the record is written below.
            let moved = match inner.move_loader_env(&mut rec, &rv).await {
                Ok(m) => m,
                Err(None) => continue,
                Err(Some(e)) => return Err(e),
            };
            // The new run's pod, also before anything changes (card SANDBOX-2, RUNTIME-2): a
            // shared service that does not resolve now leaves the instance scaled to zero, and
            // the next request wakes it.
            let body = {
                let mut next = rec.clone();
                next.run += 1;
                inner.expected_pod(&next).await?
            };
            // The previous run's registration goes first: a new run would forget it, and its
            // pod would be deleted while the proxy still names this app for its address.
            if let Some(reg) = rec.registered.clone() {
                if !inner.unregister_recorded(&rec, &reg).await {
                    return Err(RuntimeError::Unavailable {
                        reason: "the previous run's egress registration is not removed yet"
                            .to_owned(),
                    });
                }
                rec.registered = None;
            }
            let now = pod::now_ms();
            rec.state = InstanceState::Starting;
            rec.run += 1;
            rec.run_started_ms = now;
            rec.last_touch_ms = now;
            rec.registered = None;
            if !inner.put(&rec, &rv).await? {
                continue;
            }
            // As in `reseal`: the write is done, a ledger error only delays the mark.
            if let Some((uid, generation)) = moved
                && let Err(e) = inner.fresh_gen(&rec, &uid, generation).await
            {
                tracing::warn!(target: "ruum::runtime", code = e.code(), "the seal ledger did not take a new generation");
            }
            if let Some(l) = inner.local(instance) {
                l.st.lock().expect("local lock").touched_ms = now;
            }
            if let Err(e) = inner.begin_run(&rec, body, None).await {
                // The run did not start: the instance ended (a wake does not leave a record
                // that says starting with no pod; the sweep would end it anyway). Killed, not a
                // crash: the next request starts the deployment again (the sandbox directory).
                if let Ok((r, rv)) = inner.record(tenant, instance).await {
                    let _ = inner
                        .end_run(
                            r,
                            &rv,
                            InstanceState::Exited(ExitStatus::of(ExitReason::Killed)),
                        )
                        .await;
                }
                return Err(e);
            }
            return Ok(inner.status_of(&rec, Health::Unknown));
        }
        Err(RuntimeError::Unavailable {
            reason: "the instance record changes too often".to_owned(),
        })
    }

    async fn logs(
        &self,
        tenant: TenantId,
        instance: InstanceId,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Vec<LogLine>, RuntimeError> {
        if let Some(s) = self
            .inner
            .statics
            .lock()
            .expect("statics lock")
            .get(&instance)
        {
            return if s.identity.tenant == tenant {
                Ok(Vec::new())
            } else {
                Err(not_found(instance))
            };
        }
        let local = self.inner.local(instance);
        match local {
            Some(l) if l.identity.tenant == tenant => {
                let lines = l.st.lock().expect("local lock").ring.after(after, limit);
                Ok(lines)
            }
            Some(_) => Err(not_found(instance)),
            None => {
                // Another process started it (or this one restarted): only that process knows
                // the values to redact, so this one reads no log of it.
                self.inner.record(tenant, instance).await?;
                Err(RuntimeError::Unavailable {
                    reason: "the logs of this instance are with the server process that started it"
                        .to_owned(),
                })
            }
        }
    }

    async fn rotate_token(
        &self,
        tenant: TenantId,
        instance: InstanceId,
        token: SecretValue,
    ) -> Result<(), RuntimeError> {
        if token.expose().is_empty() {
            return Err(RuntimeError::invalid("workload_token", "must not be empty"));
        }
        check_secret_value("workload_token", token.expose())?;
        if let Some(s) = self
            .inner
            .statics
            .lock()
            .expect("statics lock")
            .get(&instance)
        {
            return if s.identity.tenant == tenant {
                Err(state_err("rotate the token of", &s.state))
            } else {
                Err(not_found(instance))
            };
        }
        let inner = &self.inner;
        let (rec, _) = inner.record(tenant, instance).await?;
        if !matches!(
            rec.state,
            InstanceState::Starting | InstanceState::Running | InstanceState::ScaledToZero
        ) {
            return Err(state_err("rotate the token of", &rec.state));
        }
        // Redact the new value before the process can read it. Only the process that follows the
        // log can (it holds the values): another one refuses, so a new token never reaches a
        // log that does not redact it (fails closed; the renewal tries again). The supervisor
        // redacts it in the sandbox too, before it writes the token file.
        let Some(l) = inner.local(instance) else {
            return Err(RuntimeError::Unavailable {
                reason:
                    "the token of this instance is rotated by the server process that started it"
                        .to_owned(),
            });
        };
        let _one = l.rotating.lock().await;
        {
            let all = {
                let mut st = l.st.lock().expect("local lock");
                st.tokens.push_back(token.expose().to_owned());
                while st.tokens.len() > MAX_KEPT_TOKENS {
                    st.tokens.pop_front();
                }
                st.values()
            };
            if let Some(r) = l.redactors.lock().expect("redactors lock").as_ref() {
                r.lock().unwrap_or_else(|p| p.into_inner()).set(&all);
            }
        }
        // The new token into the seal; the supervisor fetches it at its next token request.
        let new = token.expose().to_owned();
        let made = inner.token_now();
        inner
            .reseal(instance, None, |now, s| {
                if !matches!(
                    now.state,
                    InstanceState::Starting | InstanceState::Running | InstanceState::ScaledToZero
                ) || !may_rotate(s)
                {
                    return false;
                }
                swap_token(s, &new, made);
                true
            })
            .await
    }
}

/// Whether a rotation may put a new token into `s` (independent Kimi re-check of RT-TOKEN,
/// finding 2): not while the run's pod was launched by an earlier release (no token key in the
/// seal). Such a run answers a token request without a key, so its app could fetch the new
/// token before its supervisor redacts it; its next launch gets a key and a fresh token.
fn may_rotate(s: &Sealed) -> bool {
    let launched = s
        .pod_uid
        .as_ref()
        .is_some_and(|u| s.launched.iter().any(|l| l == u));
    s.token_key_sha256.is_some() || !launched
}

/// What a request of the supervisor listener asks for: the launch data, or the current token
/// with the request's token key.
#[derive(Clone, Copy)]
enum Ask<'a> {
    Launch,
    Token(Option<&'a str>),
}

/// The SHA-256 (hex) of a run's token key, as the seal keeps it.
fn key_digest(key: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(key.as_bytes()))
}

/// Whether the token key of a request is the run's (`sealed`: the seal's
/// [`Sealed::token_key_sha256`]), compared in constant time.
fn token_key_matches(sealed: &str, presented: Option<&str>) -> bool {
    let Some(k) = presented.filter(|k| token_key_ok(k)) else {
        return false;
    };
    aws_lc_rs::constant_time::verify_slices_are_equal(key_digest(k).as_bytes(), sealed.as_bytes())
        .is_ok()
}

/// Makes `new` (made at `made_ms`) the current token of a seal; the token it replaces joins the
/// earlier tokens (newest last, at most `MAX_KEPT_TOKENS - 1`), which a new pod's supervisor
/// redacts too.
fn swap_token(s: &mut Sealed, new: &str, made_ms: i64) {
    if s.token != new {
        let old = std::mem::replace(&mut s.token, new.to_owned());
        s.earlier_tokens.retain(|t| *t != old && t != new);
        s.earlier_tokens.push(old);
        let over = s.earlier_tokens.len().saturating_sub(MAX_KEPT_TOKENS - 1);
        s.earlier_tokens.drain(..over);
    }
    s.token_made_ms = Some(made_ms);
}

/// The proxy variables of a launch, with the run's credential at the egress proxy: over the ones of
/// the pod, which have none (a pod's variables can be read in the API). The credential is redacted
/// like a secret value.
fn add_proxy_env(
    proxy: &SharedService,
    credential: &EgressCredential,
    env: &mut Vec<(String, String)>,
    redact: &mut Vec<String>,
) {
    let url = credential.proxy_url(&proxy.alias, proxy.port);
    for name in pod::PROXY_ENV {
        env.push(((*name).to_owned(), url.clone()));
    }
    // The supervisor takes these two beside the largest spec (`EXTRA_VALUES`).
    redact.push(credential.expose().to_owned());
}

/// The values a launch answer redacts besides the secret values and the current token: the
/// previous values, then the earlier tokens newest first, each once. A valid spec (at most
/// `MAX_SECRET_VALUES` values, its token among them) with at most `MAX_KEPT_TOKENS - 1` earlier
/// tokens always fits the supervisor's limits (`Launch::check`: `MAX_REDACT` entries, the bytes
/// of the secret set plus the kept tokens), so no earlier token that is still valid is left out
/// (Kimi re-check of I6-20 in run 16, defect 3). The limits stay as a guard here: a token left
/// out is one the driver's own redactor still has.
fn launch_redact(s: &Sealed) -> Vec<String> {
    use ruum_core::runtime::redact::{MAX_SECRET_TOTAL_BYTES, MAX_SECRET_VALUE_BYTES};
    use ruum_supervisor::protocol::MAX_REDACT;
    let mut seen: std::collections::HashSet<&str> = s
        .env
        .iter()
        .map(|(_, v)| v.as_str())
        .chain(std::iter::once(s.token.as_str()))
        .collect();
    let mut out: Vec<String> = Vec::new();
    for v in &s.previous {
        if !v.is_empty() && seen.insert(v.as_str()) {
            out.push(v.clone());
        }
    }
    let mut bytes: usize = seen.iter().map(|v| v.len()).sum();
    let budget =
        MAX_SECRET_TOTAL_BYTES + MAX_KEPT_TOKENS * MAX_SECRET_VALUE_BYTES - PROXY_REDACT_BYTES;
    for t in s.earlier_tokens.iter().rev() {
        if t.is_empty() || seen.contains(t.as_str()) {
            continue;
        }
        if out.len() >= MAX_REDACT || bytes + t.len() > budget {
            break;
        }
        seen.insert(t.as_str());
        bytes += t.len();
        out.push(t.clone());
    }
    out
}

/// An address in one form: an IPv4-mapped IPv6 address as IPv4.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Refills a token bucket (last refill, tokens) at `rate` per second up to `burst`.
fn refill(b: &mut (Instant, f64), rate: u32, burst: u32) {
    let add = b.0.elapsed().as_secs_f64() * f64::from(rate);
    b.1 = (b.1 + add).min(f64::from(burst));
    b.0 = Instant::now();
}

/// The record, its `resourceVersion` and its `metadata.uid` of an instance record ConfigMap.
fn record_parts(cm: &Value) -> Result<(Record, String, String), RuntimeError> {
    let uid = cm
        .pointer("/metadata/uid")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| RuntimeError::Internal {
            reason: "an instance record has no uid".to_owned(),
        })?
        .to_owned();
    let (rec, rv) = pod::read_record(cm).ok_or_else(|| RuntimeError::Internal {
        reason: "an instance record does not read".to_owned(),
    })?;
    Ok((rec, rv, uid))
}

/// The addresses of a pod in its status (`podIPs` and `podIP`; the kubelet writes them).
fn pod_ips(pod: &Value) -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = pod
        .pointer("/status/podIPs")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("ip").and_then(Value::as_str))
                .filter_map(|x| x.parse::<IpAddr>().ok())
                .collect()
        })
        .unwrap_or_default();
    if let Some(ip) = pod
        .pointer("/status/podIP")
        .and_then(Value::as_str)
        .and_then(|x| x.parse::<IpAddr>().ok())
    {
        ips.push(ip);
    }
    ips
}

/// The pod (name, uid) a projected service account token claims, read without its signature
/// (backlog I620-12: a cheap check before a `TokenReview`; the review decides). `None` unless the
/// token is a JWT of three parts whose claims name `namespace`, the subject `user`, the audience
/// `audience` (a string or a list), a future `exp` and exactly one pod name and uid
/// (`kubernetes.io.pod`).
fn projected_claims(
    token: &str,
    namespace: &str,
    user: &str,
    audience: &str,
    now: i64,
) -> Option<(String, String)> {
    use base64::Engine;
    let mut parts = token.split('.');
    let (_, payload, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let c: Value = serde_json::from_slice(&raw).ok()?;
    if c.get("sub").and_then(Value::as_str) != Some(user) {
        return None;
    }
    let aud_ok = match c.get("aud")? {
        Value::String(a) => a == audience,
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(audience)),
        _ => false,
    };
    if !aud_ok
        || c.get("exp")
            .and_then(Value::as_i64)
            .is_none_or(|e| e <= now)
    {
        return None;
    }
    let k = c.get("kubernetes.io")?;
    if k.get("namespace").and_then(Value::as_str) != Some(namespace) {
        return None;
    }
    let name = k.pointer("/pod/name").and_then(Value::as_str)?;
    let uid = k.pointer("/pod/uid").and_then(Value::as_str)?;
    // Unverified input goes into the API path of the pod read: only the driver's own pod name
    // and a uid in the API server's form pass (review of I620-G, required change 1).
    sandbox_pod(name)?;
    if !canonical_uid(uid) {
        return None;
    }
    Some((name.to_owned(), uid.to_owned()))
}

/// The instance and run of a sandbox pod name, only in the exact form [`pod_name`] writes
/// (`ruum-i-<32 lower-case hex digits>-<run>`, no sign or leading zero): so the name is a
/// single path segment of letters, digits and dashes.
fn sandbox_pod(name: &str) -> Option<(InstanceId, u32)> {
    let (object, run) = name.rsplit_once('-')?;
    let hex = object.strip_prefix("ruum-i-")?;
    if hex.len() != 32
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let id = InstanceId(uuid::Uuid::parse_str(hex).ok()?);
    let run: u32 = run.parse().ok()?;
    (pod_name(id, run) == name).then_some((id, run))
}

/// A uid in the form the API server writes (a lower-case hyphenated UUID).
fn canonical_uid(uid: &str) -> bool {
    uuid::Uuid::parse_str(uid).is_ok_and(|u| u.hyphenated().to_string() == uid)
}

/// The `exp` claim of a JWT (seconds), read without checking the signature: the `TokenReview`
/// checked the token; this only bounds how long its answer is kept.
fn jwt_exp(token: &str) -> Option<i64> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<Value>(&raw)
        .ok()?
        .get("exp")?
        .as_i64()
}

fn static_status(id: InstanceId, s: &StaticInst) -> InstanceStatus {
    InstanceStatus {
        id,
        identity: s.identity,
        kind: s.kind,
        state: s.state,
        health: Health::Healthy,
        warming: false,
        applied: Applied {
            routes: Vec::new(),
            network: None,
            limits: s.limits,
        },
        started_at: s.started_at,
    }
}

/// What the cleanup of an ended run left ([`Inner::finish_cleanup`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    /// Nothing: no registration, and the pod's delete was accepted (or there was no pod).
    Nothing,
    /// The pod: its delete failed.
    Pod,
    /// The registration (and so the pod, which stays while the proxy names it).
    Registration,
}

impl Left {
    /// The answer of a stop: success only when nothing is left.
    fn stopped(self) -> Result<(), RuntimeError> {
        match self {
            Left::Nothing => Ok(()),
            Left::Pod => Err(RuntimeError::Unavailable {
                reason: "the instance stopped, but deleting its pod failed".to_owned(),
            }),
            Left::Registration => Err(RuntimeError::Unavailable {
                reason: "the instance stopped, but its egress unregistration failed".to_owned(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_core::runtime::redact::MAX_SECRET_VALUES;

    /// RUNTIME-4: the pauses of a log follower grow, and the longest stays below the wait for the
    /// followers at the end of a run.
    #[test]
    fn the_pause_of_a_log_follower_grows_to_its_bound() {
        let mut p = LOG_PAUSE;
        let got: Vec<u128> = (0..7).map(|_| next_pause(&mut p).as_millis()).collect();
        assert_eq!(got, [100, 200, 400, 800, 1600, 2000, 2000]);
        assert!(LOG_PAUSE_MAX < FOLLOWER_DRAIN);
    }

    /// Independent Kimi review of I620-R, finding 4: only the pod names of an instance's own runs
    /// are its registration keys.
    #[test]
    fn only_the_pods_of_its_runs_are_an_instances_registrations() {
        let id = InstanceId::new();
        assert!(own_registration(id, &pod_name(id, 1)));
        assert!(own_registration(id, &pod_name(id, u32::MAX)));
        let other = InstanceId::new();
        for reg in [
            pod_name(other, 1),
            object_name(id),
            format!("{}-", object_name(id)),
            format!("{}-01", object_name(id)),
            format!("{}-+1", object_name(id)),
            format!("{}-1-1", object_name(id)),
            format!("{}-4294967296", object_name(id)),
            format!("x{}", pod_name(id, 1)),
            String::new(),
        ] {
            assert!(!own_registration(id, &reg), "{reg}");
        }
    }

    /// Kimi re-check of I620-R: a record at the cap of the seal writes still takes every plain
    /// write that follows (ended, a registration's pod name, touched) within the ConfigMap's
    /// 1 MiB, and one byte more is refused.
    #[test]
    fn a_record_at_the_seal_cap_can_still_be_ended() {
        let mut rec: Record = serde_json::from_value(serde_json::json!({
            "v": 1, "instance": InstanceId::new(),
            "identity": { "tenant": uuid::Uuid::now_v7(), "app": uuid::Uuid::now_v7(),
                "deployment": uuid::Uuid::now_v7(), "environment": "live" },
            "kind": { "kind": "service", "port": 8080, "health": null, "idle_timeout_ms": null },
            "routes": [], "limits": { "cpu_millis": 250, "memory_bytes": 67108864, "disk_bytes": 1048576 },
            "image": "r/ruum/t/a@sha256:00", "command": ["serve"], "env": [],
            "started_at_ms": 1, "state": { "state": "starting" }, "run": 1,
            "run_started_ms": 1, "last_touch_ms": 1,
        }))
        .unwrap();
        rec.sealed = Some(String::new());
        let base = serde_json::to_string(&rec).unwrap().len();
        rec.sealed = Some("x".repeat(MAX_RECORD_BYTES - base));
        assert_eq!(serde_json::to_string(&rec).unwrap().len(), MAX_RECORD_BYTES);
        assert!(check_record_size(&rec).is_ok());
        let mut over = rec.clone();
        over.sealed.as_mut().unwrap().push('x');
        assert!(check_record_size(&over).is_err());
        for end in [
            InstanceState::Exited(ExitStatus::of(ExitReason::Killed)),
            InstanceState::Exited(ExitStatus::completed(i32::MIN)),
            InstanceState::Stopped,
            InstanceState::ScaledToZero,
        ] {
            let mut ended = rec.clone();
            ended.state = end;
            ended.run = u32::MAX;
            ended.ended_ms = Some(i64::MIN);
            ended.last_touch_ms = i64::MIN;
            ended.run_started_ms = i64::MIN;
            ended.registered = Some(pod_name(rec.instance, u32::MAX));
            let data = "record".len() + serde_json::to_string(&ended).unwrap().len();
            assert!(data <= 1024 * 1024, "{data}");
        }
    }

    /// The largest valid spec: no secret environment value, 255 previous values and the token.
    fn largest(token: &str, earlier: &[&str]) -> Sealed {
        Sealed {
            generation: 1,
            digest: "d".into(),
            argv: vec!["/app".into()],
            env: Vec::new(),
            previous: (0..MAX_SECRET_VALUES - 1)
                .map(|i| format!("previous-{i}"))
                .collect(),
            token: token.into(),
            earlier_tokens: earlier.iter().map(|t| (*t).to_owned()).collect(),
            token_made_ms: None,
            token_key_sha256: None,
            run: 1,
            pod_uid: None,
            launched: Vec::new(),
            sent_pod: None,
            extra: serde_json::Map::new(),
        }
    }

    fn launch_of(s: &Sealed) -> Launch {
        Launch {
            v: LAUNCH_VERSION,
            argv: s.argv.clone(),
            env: s.env.clone(),
            redact: launch_redact(s),
            token: Some(s.token.clone()),
            pids_limit: None,
            file_size_limit: None,
            token_poll_secs: Some(TOKEN_POLL_SECS),
            token_key: None,
            app_jwks: None,
            visitor_env: Vec::new(),
            db_ca: None,
        }
    }

    /// Kimi re-check of I6-20 in run 16, defect 3: the largest valid spec, two rotations, then a
    /// wake within the first token's lifetime. The launch answer names both earlier tokens (the
    /// first one was left out at the old cap of 256 entries) and passes the supervisor's checks.
    #[test]
    fn a_wake_after_two_rotations_redacts_every_earlier_token() {
        let s = largest("t2", &["t0", "t1"]);
        let l = launch_of(&s);
        assert!(
            l.redact.iter().any(|v| v == "t0"),
            "the first token is left out"
        );
        assert!(
            l.redact.iter().any(|v| v == "t1"),
            "the second token is left out"
        );
        assert_eq!(l.check(), Ok(()));
    }

    /// The same spec with every kept token (15 earlier ones): all of them, and the checks pass.
    #[test]
    fn every_kept_token_fits_the_largest_spec() {
        let earlier: Vec<String> = (0..MAX_KEPT_TOKENS - 1).map(|i| format!("t{i}")).collect();
        let refs: Vec<&str> = earlier.iter().map(String::as_str).collect();
        let s = largest("current", &refs);
        let l = launch_of(&s);
        for t in &earlier {
            assert!(l.redact.contains(t), "{t} is left out");
        }
        assert_eq!(l.check(), Ok(()));
    }

    /// Card EGRESS-1: the proxy address of a launch and its credential are redacted, and the largest
    /// spec with every kept token still starts.
    #[test]
    fn the_proxy_address_fits_the_largest_spec() {
        let proxy = SharedService {
            address: "10.0.0.1".into(),
            alias: "ruum-egress".into(),
            port: 3128,
        };
        let credential = EgressCredential::random();
        for kept in [0, MAX_KEPT_TOKENS - 2, MAX_KEPT_TOKENS - 1] {
            let earlier: Vec<String> = (0..kept).map(|i| format!("t{i}")).collect();
            let refs: Vec<&str> = earlier.iter().map(String::as_str).collect();
            let mut l = launch_of(&largest("current", &refs));
            add_proxy_env(&proxy, &credential, &mut l.env, &mut l.redact);
            assert_eq!(l.check(), Ok(()), "{kept} earlier tokens");
            let values = l.values();
            assert!(values.contains(&credential.proxy_url("ruum-egress", 3128)));
            assert!(values.contains(&credential.expose().to_owned()));
        }
    }

    /// A value given twice (a previous value repeated, a token that is a previous value) is
    /// named once, so repeats never push a valid token out.
    #[test]
    fn repeated_values_are_named_once() {
        let mut s = largest("t2", &["t0", "t1", "previous-3"]);
        s.previous.extend(s.previous.clone());
        s.previous.push("t2".into());
        let l = launch_of(&s);
        let mut sorted = l.redact.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), l.redact.len(), "a value is named twice");
        assert!(
            !l.redact.contains(&"t2".to_owned()),
            "the token is in the list"
        );
        assert!(l.redact.contains(&"t0".to_owned()));
        assert_eq!(l.check(), Ok(()));
    }

    /// Card RT-GATE: the Kubernetes driver's peer record, on a fake pod list (the address
    /// book). Only one running, undeleted sandbox pod of the driver at the address answers;
    /// a deleted, ended or foreign pod never does, and two holders are refused.
    mod peers {
        use super::super::{peer_of_pods, pod_name};
        use ruum_core::runtime::{Environment, InstanceId, PeerLookup};
        use serde_json::{Value, json};
        use std::net::IpAddr;
        use uuid::Uuid;

        struct Pod {
            tenant: Uuid,
            app: Uuid,
            deployment: Uuid,
            env: &'static str,
            instance: InstanceId,
            run: u32,
        }

        fn sandbox(env: &'static str) -> Pod {
            Pod {
                tenant: Uuid::now_v7(),
                app: Uuid::now_v7(),
                deployment: Uuid::now_v7(),
                env,
                instance: InstanceId(Uuid::now_v7()),
                run: 1,
            }
        }

        fn json_of(p: &Pod, ip: &str, phase: &str, deleting: bool) -> Value {
            let mut v = json!({
                "metadata": {
                    "name": pod_name(p.instance, p.run),
                    "uid": Uuid::now_v7().to_string(),
                    "labels": {
                        "ruum.managed": "ruum-runtime",
                        "ruum.tenant": p.tenant.to_string(),
                        "ruum.app": p.app.to_string(),
                        "ruum.deployment": p.deployment.to_string(),
                        "ruum.env": p.env,
                        "ruum.instance": p.instance.0.to_string(),
                    },
                },
                "status": { "phase": phase, "podIP": ip, "podIPs": [{ "ip": ip }] },
            });
            if deleting {
                v["metadata"]["deletionTimestamp"] = json!("2026-12-15T10:00:00Z");
            }
            v
        }

        fn ip(s: &str) -> IpAddr {
            s.parse().unwrap()
        }

        #[test]
        fn one_running_sandbox_pod_answers_with_its_labels() {
            let a = sandbox("live");
            let pods = vec![json_of(&a, "10.0.0.9", "Running", false)];
            match peer_of_pods(&pods, ip("10.0.0.9")) {
                PeerLookup::Sandbox(s) => {
                    assert_eq!(s.instance, a.instance);
                    assert_eq!(s.identity.tenant.0, a.tenant);
                    assert_eq!(s.identity.app.0, a.app);
                    assert_eq!(s.identity.deployment, a.deployment);
                    assert_eq!(s.identity.environment, Environment::Live);
                }
                other => panic!("{other:?}"),
            }
            // The mapped IPv6 form of the address is the same address.
            assert!(matches!(
                peer_of_pods(&pods, ip("::ffff:10.0.0.9")),
                PeerLookup::Sandbox(_)
            ));
            // Another address: unknown, also when the list (a field selector the server did
            // not apply) holds the pod.
            assert_eq!(peer_of_pods(&pods, ip("10.0.0.10")), PeerLookup::Unknown);
            assert_eq!(peer_of_pods(&[], ip("10.0.0.9")), PeerLookup::Unknown);
            let preview = sandbox("preview");
            match peer_of_pods(
                &[json_of(&preview, "10.0.0.11", "Running", false)],
                ip("10.0.0.11"),
            ) {
                PeerLookup::Sandbox(s) => {
                    assert_eq!(s.identity.environment, Environment::Preview)
                }
                other => panic!("{other:?}"),
            }
        }

        /// The address reuse race (card RT-GATE 3): the stopped pod has a deletion time from
        /// the moment of the delete, so it never answers; when its address is already another
        /// pod's, only the new pod could answer, and while both hold it nobody does.
        #[test]
        fn a_stopped_or_ended_pod_never_answers() {
            let old = sandbox("live");
            let new = sandbox("live");
            let deleting = json_of(&old, "10.0.0.9", "Running", true);
            assert_eq!(
                peer_of_pods(std::slice::from_ref(&deleting), ip("10.0.0.9")),
                PeerLookup::Unknown
            );
            // The address of a pod being deleted, given to a new pod: refused, never the old
            // pod's tenant.
            let fresh = json_of(&new, "10.0.0.9", "Running", false);
            assert_eq!(
                peer_of_pods(&[deleting.clone(), fresh.clone()], ip("10.0.0.9")),
                PeerLookup::Ambiguous
            );
            // Once the old pod ended (or is gone), the new one answers.
            let ended = json_of(&old, "10.0.0.9", "Failed", false);
            match peer_of_pods(&[ended, fresh.clone()], ip("10.0.0.9")) {
                PeerLookup::Sandbox(s) => assert_eq!(s.instance, new.instance),
                other => panic!("{other:?}"),
            }
            for phase in ["Succeeded", "Failed", "Pending", "Unknown"] {
                assert_eq!(
                    peer_of_pods(&[json_of(&old, "10.0.0.9", phase, false)], ip("10.0.0.9")),
                    PeerLookup::Unknown,
                    "{phase}"
                );
            }
            // Two running pods at one address: refused.
            assert_eq!(
                peer_of_pods(
                    &[json_of(&old, "10.0.0.9", "Running", false), fresh.clone()],
                    ip("10.0.0.9")
                ),
                PeerLookup::Ambiguous
            );
        }

        /// Labels the driver did not write the way it writes them: no answer.
        #[test]
        fn a_pod_that_is_not_the_drivers_sandbox_never_answers() {
            let a = sandbox("live");
            let good = json_of(&a, "10.0.0.9", "Running", false);
            let mut variants = Vec::new();
            let mut v = good.clone();
            v["metadata"]["name"] = json!("ruum-build-x");
            variants.push(("a pod of another name", v));
            let mut v = good.clone();
            v["metadata"]["labels"]["ruum.instance"] = json!(Uuid::now_v7().to_string());
            variants.push(("an instance label of another instance", v));
            let mut v = good.clone();
            v["metadata"]["labels"]["ruum.env"] = json!("staging");
            variants.push(("an unknown environment", v));
            for k in ["ruum.tenant", "ruum.app", "ruum.deployment", "ruum.env"] {
                let mut v = good.clone();
                v["metadata"]["labels"].as_object_mut().unwrap().remove(k);
                variants.push((k, v));
            }
            for (what, v) in variants {
                assert_eq!(
                    peer_of_pods(std::slice::from_ref(&v), ip("10.0.0.9")),
                    PeerLookup::Unknown,
                    "{what}"
                );
                // Beside the right pod it makes the address ambiguous.
                assert_eq!(
                    peer_of_pods(&[v, good.clone()], ip("10.0.0.9")),
                    PeerLookup::Ambiguous,
                    "{what} beside the sandbox"
                );
            }
        }
    }

    /// Independent Kimi re-check of RT-TOKEN, finding 2: a run launched without a token key
    /// (an earlier release) gets no rotated token; a keyed run, or a run not launched yet, does.
    #[test]
    fn a_run_launched_without_a_key_is_not_rotated() {
        let mut s = largest("tok", &[]);
        s.pod_uid = Some("uid-a".into());
        assert!(may_rotate(&s), "not launched yet: its launch gets a key");
        s.launched = vec!["uid-a".into()];
        assert!(!may_rotate(&s), "launched by an earlier release");
        s.token_key_sha256 = Some(key_digest(&"7e".repeat(32)));
        assert!(may_rotate(&s), "launched with a key");
        s.token_key_sha256 = None;
        s.launched = vec!["uid-old".into()];
        assert!(may_rotate(&s), "only an earlier pod launched");
    }

    #[test]
    fn a_token_key_matches_only_itself() {
        let key = "7e".repeat(32);
        let sealed = key_digest(&key);
        assert!(token_key_matches(&sealed, Some(&key)));
        assert!(!token_key_matches(&sealed, None));
        assert!(!token_key_matches(&sealed, Some(&"7f".repeat(32))));
        assert!(!token_key_matches(&sealed, Some(&key[..63])));
        assert!(!token_key_matches(&sealed, Some(&key.to_uppercase())));
    }
}
