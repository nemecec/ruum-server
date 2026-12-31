//! Configuration from the environment. Every setting has a `RUUM_` name, except `DATABASE_URL`
//! and `SMTP_URL`. Other crates read more settings (identity, SpiceDB, S3, KEK, WebDAV). Every
//! name the server reads is listed in `crates/ruum-server/env-names.txt`; the staging tests
//! (`deploy/staging/tests/server-env.sh`) check that list against the code and the Helm chart.

use anyhow::Context as _;
use std::path::PathBuf;

/// The default listen address. Ports 5433, 8080, 8787 and 8788 are taken by another local project.
pub const DEFAULT_BIND: &str = "127.0.0.1:8490";
/// The default listen address of the WebDAV host (decision 0002-3).
pub const DEFAULT_DAV_BIND: &str = "127.0.0.1:8492";

// The OIDC and S3 settings are read again by `ruum_core` (`identity::setup`, `blobs::object`);
// these copies are not used yet.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct Config {
    /// `RUUM_BIND`
    pub bind: String,
    /// `RUUM_PUBLIC_URL`
    pub public_url: String,
    /// `RUUM_CONTENT_URL`: the user content domain (downloads, share links).
    pub content_url: String,
    /// `RUUM_DAV_BIND`: the listener of the WebDAV host (decision 0002-3).
    pub dav_bind: String,
    /// `RUUM_DAV_URL`: the public URL of the WebDAV host, for example
    /// `https://dav.ruum.space/`. Default: `https://dav.<host>/` for an https public URL, else
    /// `http://<RUUM_DAV_BIND>/`.
    pub dav_url: String,
    /// `DATABASE_URL`. Without it the server uses in-memory services, but only on a laptop
    /// (`RUUM_MIGRATE` on): with `RUUM_MIGRATE=false` it refuses to start (see `migrate::plan`).
    pub database_url: Option<String>,
    /// `RUUM_DB_MAX_CONNECTIONS`
    pub db_max_connections: u32,
    /// `RUUM_MIGRATE` (`true` or `false`): run migrations at start. A cluster turns it off and
    /// runs `ruum-server migrate` as its own step before the rollout (design 12.7); the server
    /// then only checks that the database has every migration of its release.
    pub migrate: bool,
    /// `RUUM_MIGRATIONS_DIR`
    pub migrations_dir: PathBuf,
    /// `RUUM_DB_RUNTIME_ROLE`: the database role of the serving pods. After the migrations,
    /// `ruum-server migrate` takes every write right on `_sqlx_migrations` from it and checks that
    /// it has no DDL rights (`migrate::restrict_runtime_role`). Set only on the migration Job.
    pub db_runtime_role: Option<String>,
    /// `RUUM_OIDC_ISSUER`: the Zitadel issuer URL.
    pub oidc_issuer: Option<String>,
    /// `RUUM_OIDC_CLIENT_ID`
    pub oidc_client_id: Option<String>,
    /// `RUUM_OIDC_CLIENT_SECRET`
    pub oidc_client_secret: Option<String>,
    /// `RUUM_S3_ENDPOINT`: Garage on the laptop, Hetzner Object Storage in production.
    pub s3_endpoint: Option<String>,
    /// `RUUM_S3_BUCKET`
    pub s3_bucket: Option<String>,
    /// `RUUM_DBHOST_URL`: the `ruum_dbhost` URL of the data cluster (card D-1). Without it the
    /// server has no database engine and `createDatabase` answers `422` (no node is made).
    /// With it, and with `DATABASE_URL` alone too, the server needs a key-encryption key
    /// (`RUUM_LOCAL_KEK_FILE` or `RUUM_OPENBAO_ADDR`) or it does not start: tenant keys are
    /// made by app sign-in, the runtime API and telemetry as well. `wiring::install_databases`
    /// reads it.
    pub dbhost_url: Option<String>,
    /// `RUUM_REQUEST_TIMEOUT_SECONDS`: a request without an answer after this time gets `408`
    /// (default 120; the longest long poll is 30 seconds).
    pub request_timeout: std::time::Duration,
    /// `RUUM_INTERNAL_BIND`: the listener of the internal router (`ruum_api::internal`: the
    /// on-demand TLS `ask` endpoint of the edge). Off when not set. Never route it through the
    /// public edge.
    pub internal_bind: Option<String>,
    /// `RUUM_PEER_TENANT_BIND` (card RT-SEC, backlog T-275): a listener of its own for
    /// `POST /internal/runtime/v1/peer/tenant`, the internal route without a token, which the
    /// network policy lets only the runtime API reach. With it the route is not on the internal
    /// listener (`RUUM_INTERNAL_BIND`), which the edge and the app gateway reach too. Without
    /// it the route stays on the internal listener (the dev stack). Never route it through the
    /// public edge.
    pub peer_tenant_bind: Option<String>,
    /// `RUUM_PEER_TENANT_ALSO_INTERNAL=true` (card RT-SEC): with `RUUM_PEER_TENANT_BIND`, the
    /// internal listener keeps the route too. `deploy/staging/ops/deploy-chart.sh` sets it only
    /// while a runtime API from before the listener runs next to this server (expand, then
    /// contract: design 12.7), and takes it away in the last step of that deploy.
    pub peer_tenant_also_internal: bool,
    /// `RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR`: new content hosts that may get a certificate per hour
    /// (default 20).
    pub tls_ask_new_hosts_per_hour: usize,
    /// `RUUM_SHUTDOWN_GRACE_SECONDS`: after SIGTERM, how long open requests may finish
    /// (default 35, longer than the longest long poll; `shutdown.rs`).
    pub shutdown_grace: std::time::Duration,
    /// `RUUM_SIGNUP_ALLOWED_EMAILS` and `RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS`: the allow-list of
    /// a closed server (`ruum_api::signup`). `None` when neither is set: open.
    pub signup: Option<ruum_api::signup::EmailAllowList>,
    /// `RUUM_PLATFORM_ADMINS`: the identities of the platform admins of the admin console
    /// (card ADMIN-1), `<issuer>#<subject>` entries separated by commas or spaces. Empty: none.
    /// A value that does not parse stops the server at start.
    pub platform_admins: ruum_core::admin::PlatformAdmins,
    /// `RUUM_RETENTION` (card ERASE-1): `on` deletes old records (audit, journal, query log);
    /// unset or `dry-run` counts them and writes the counts to the log. Another value stops the
    /// server at start.
    pub retention: ruum_core::retention::Mode,
    /// The telemetry role (card O-1b): `RUUM_TELEMETRY` and the `RUUM_TELEMETRY_*` settings.
    pub telemetry: crate::telemetry::TelemetrySettings,
    /// `RUUM_TRASH_PURGE` (card FILES-SAFE): `off` (default), `count` or `on`: the purge of trash
    /// whose period is over (`ruum_core::nodes::trash_sweep`). `on` deletes data of users for
    /// good: a person decides it.
    pub trash_purge: ruum_core::nodes::trash_sweep::TrashPurge,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        crate::settings::check(|name| std::env::var_os(name))?;
        let public_url = normalize_public_url(
            &var("RUUM_PUBLIC_URL").unwrap_or_else(|| "https://ruum.localhost".into()),
        );
        let dav_bind = var("RUUM_DAV_BIND").unwrap_or_else(|| DEFAULT_DAV_BIND.into());
        let dav_url = var("RUUM_DAV_URL")
            .map(|u| format!("{}/", u.trim_end_matches('/')))
            .unwrap_or_else(|| default_dav_url(&public_url, &dav_bind));
        Ok(Self {
            bind: var("RUUM_BIND").unwrap_or_else(|| DEFAULT_BIND.into()),
            public_url,
            content_url: var("RUUM_CONTENT_URL")
                .unwrap_or_else(|| "https://content.ruumapps.localhost".into()),
            dav_bind,
            dav_url,
            database_url: var("DATABASE_URL"),
            db_max_connections: var("RUUM_DB_MAX_CONNECTIONS")
                .map(|v| v.parse())
                .transpose()
                .context("RUUM_DB_MAX_CONNECTIONS must be a number")?
                .unwrap_or(10),
            migrate: var("RUUM_MIGRATE")
                .map(|v| v.parse())
                .transpose()
                .context("RUUM_MIGRATE must be true or false")?
                .unwrap_or(true),
            migrations_dir: var("RUUM_MIGRATIONS_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("migrations")),
            db_runtime_role: var("RUUM_DB_RUNTIME_ROLE"),
            oidc_issuer: var("RUUM_OIDC_ISSUER"),
            oidc_client_id: var("RUUM_OIDC_CLIENT_ID"),
            oidc_client_secret: var("RUUM_OIDC_CLIENT_SECRET"),
            s3_endpoint: var("RUUM_S3_ENDPOINT"),
            s3_bucket: var("RUUM_S3_BUCKET"),
            dbhost_url: var("RUUM_DBHOST_URL"),
            request_timeout: std::time::Duration::from_secs(
                var("RUUM_REQUEST_TIMEOUT_SECONDS")
                    .map(|v| v.parse::<u64>())
                    .transpose()
                    .context("RUUM_REQUEST_TIMEOUT_SECONDS must be a number")?
                    .map_or(Ok(120), |s| {
                        anyhow::ensure!(
                            s > 30,
                            "RUUM_REQUEST_TIMEOUT_SECONDS must be above 30, the longest long poll"
                        );
                        Ok(s)
                    })?,
            ),
            internal_bind: var("RUUM_INTERNAL_BIND"),
            peer_tenant_bind: var("RUUM_PEER_TENANT_BIND"),
            peer_tenant_also_internal: var("RUUM_PEER_TENANT_ALSO_INTERNAL")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true")),
            tls_ask_new_hosts_per_hour: var("RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR")
                .map(|v| v.parse::<usize>())
                .transpose()
                .context("RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR must be a number")?
                .unwrap_or(20),
            shutdown_grace: var("RUUM_SHUTDOWN_GRACE_SECONDS")
                .map(|v| v.parse::<u64>())
                .transpose()
                .context("RUUM_SHUTDOWN_GRACE_SECONDS must be a number")?
                .map(std::time::Duration::from_secs)
                .unwrap_or(crate::shutdown::DEFAULT_GRACE),
            // As they are: a list that is set but empty lets nobody in.
            signup: ruum_api::signup::EmailAllowList::from_settings(
                std::env::var("RUUM_SIGNUP_ALLOWED_EMAILS").ok().as_deref(),
                std::env::var("RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS")
                    .ok()
                    .as_deref(),
            ),
            platform_admins: ruum_core::admin::PlatformAdmins::parse(
                var("RUUM_PLATFORM_ADMINS").as_deref(),
            )
            .map_err(anyhow::Error::msg)?,
            retention: ruum_core::retention::Mode::from_setting(var("RUUM_RETENTION").as_deref())?,
            telemetry: telemetry_settings()?,
            trash_purge: ruum_core::nodes::trash_sweep::TrashPurge::parse(
                var("RUUM_TRASH_PURGE").as_deref(),
            )?,
        })
    }
}

/// The workload token settings (card R-3): `RUUM_WORKLOAD_TOKEN_KEY_FILE`, the Ed25519 seed of
/// the workload token issuer (a file, never an environment value), and
/// `RUUM_WORKLOAD_JWKS_FILE`, where the server writes the public key set at start for the
/// runtime API (`RUUM_RUNTIME_WORKLOAD_JWKS_FILE` there). Both optional: without a key the
/// server issues no workload tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkloadTokenSettings {
    pub key_file: Option<PathBuf>,
    pub jwks_file: Option<PathBuf>,
    /// `RUUM_WORKLOAD_PUBLISHED_JWKS_FILE` (card RT-SEC, backlog T-276): the published workload
    /// key set, the file the runtime API reads (public keys only). The server accepts its keys
    /// next to its own key and reads the file again every 10 s, so replicas that sign with
    /// different keys during a rotation accept each other's tokens. Optional; a missing or bad
    /// file leaves the own key alone.
    pub published_jwks_file: Option<PathBuf>,
    /// `RUUM_APP_USER_TOKEN_KEY_FILE` (cards B-3b and G-3): the Ed25519 seed of the platform user
    /// tokens, the app gateway's `RUUM_GATEWAY_TOKEN_KEY_FILE` (decision 0006-1). The core signs
    /// the `Ruum-User` of internal gateway (app-to-app) calls with it, so called apps check one
    /// key set and the runtime API holds no private key. Optional: without it every internal
    /// gateway call answers `503`.
    pub app_user_key_file: Option<PathBuf>,
    /// `RUUM_APP_USER_PUBLISHED_JWKS_FILE` (card APP-KEYS, backlog P-97): the published user-token
    /// key set, the file the runtime API reads (public keys only). The runtime driver puts these
    /// keys, and the own key, into every sandbox, so an app checks its visitor; the server reads
    /// the file again every 10 s. Optional; without it, or while it is missing or bad at the
    /// start, the sandboxes get the own key alone.
    pub published_app_user_jwks_file: Option<PathBuf>,
}

impl WorkloadTokenSettings {
    pub fn from_env() -> Self {
        Self {
            key_file: var("RUUM_WORKLOAD_TOKEN_KEY_FILE").map(PathBuf::from),
            jwks_file: var("RUUM_WORKLOAD_JWKS_FILE").map(PathBuf::from),
            published_jwks_file: var("RUUM_WORKLOAD_PUBLISHED_JWKS_FILE").map(PathBuf::from),
            app_user_key_file: var("RUUM_APP_USER_TOKEN_KEY_FILE").map(PathBuf::from),
            published_app_user_jwks_file: var("RUUM_APP_USER_PUBLISHED_JWKS_FILE")
                .map(PathBuf::from),
        }
    }
}

/// The gallery of templates (card L-1, `ruum_core::templates::source`):
/// `RUUM_GALLERY_DIR`, the directory it is loaded from at start (default `gallery`, relative to
/// the working directory; the server image sets `/app/gallery`), and `RUUM_GALLERY_STRICT`
/// (`true` or `false`, default `true`): a template that fails its checks stops the start, or
/// with `false` is skipped with a warning. A missing or empty directory gives an empty gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GallerySettings {
    pub dir: PathBuf,
    pub strict: bool,
}

impl GallerySettings {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            dir: var("RUUM_GALLERY_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("gallery")),
            strict: var("RUUM_GALLERY_STRICT")
                .map(|v| v.parse::<bool>())
                .transpose()
                .context("RUUM_GALLERY_STRICT must be true or false")?
                .unwrap_or(true),
        })
    }
}

/// The runtime driver of the sandboxes (backlog I6-1). `RUUM_RUNTIME_DRIVER`: `memory` (the
/// default: nothing runs) or `kubernetes` (pods in gVisor; the Docker driver of the laptop is
/// wired by card I-4). The Kubernetes settings:
///
/// - `RUUM_KUBE_API_URL` (default `https://kubernetes.default.svc`; `https://` only),
///   `RUUM_KUBE_TOKEN_FILE` and `RUUM_KUBE_CA_FILE` (the projected token and the cluster CA);
/// - `RUUM_KUBE_NAMESPACE` (default `ruum-apps`) and `RUUM_KUBE_RUNTIME_CLASS` (default
///   `gvisor`);
/// - `RUUM_REGISTRY`: the registry the nodes pull app images from (`host:port`); without it
///   every app image is `image_not_found` (fails closed);
/// - `RUUM_KUBE_EGRESS_PROXY`: the egress proxy's Service as `host:port` (the sandboxes' only
///   way out). `RUUM_KUBE_EGRESS_CONTROL` (card EGRESS-1): the proxies' control listener as
///   `host:port`, where the driver and the builder register each pod's address. It speaks only
///   TLS with a certificate on both sides, so it is set together with
///   `RUUM_KUBE_EGRESS_CONTROL_CA_FILE` (the authority of the proxies' certificate),
///   `RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE` (this server's certificate and key, both PEM) and
///   `RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE`. Without them no pod is registered and the proxy
///   refuses every sandbox and build (fails closed): that is how to turn the internet off;
/// - `RUUM_KUBE_INTERNAL_GATEWAY` (card RT-DEPLOY, backlog T-253): the runtime API's Service as
///   `host:port` (the internal gateway at `ruum.internal`). The driver writes its address into
///   the `/etc/hosts` of a sandbox that calls or serves a bound API, under `ruum.internal` and
///   each binding name (`<binding>.<api>.ruum.internal`). Without it a spec with that route is
///   refused (fails closed);
/// - `RUUM_KUBE_POOLER` (card DATA-STG, backlog D5-4): the Service of the database pooler as
///   `host:port`. A sandbox with a database binding gets its address in `/etc/hosts` as
///   `db.ruum.internal` (`RUUM_DATA_APP_HOST` names the same). Without it such an app does not start
///   (fails closed). `RUUM_KUBE_POOLER_CA_FILE`: the pooler's public CA certificate (PEM), which
///   such a sandbox gets as a file; the URL of the binding names it.
/// - `RUUM_KUBE_SPLIT_LOG_STREAMS` (`on` or `off`, default `off`): read standard output and
///   standard error apart (the API server's feature gate `PodLogsQuerySplitStreams`).
/// - `RUUM_KUBE_EPHEMERAL_STORAGE` (`on` or `off`, default `off`; card SBX-2): the sandbox pods
///   say `ephemeral-storage` requests and limits. Turn it on only when every server process, and
///   the release a rollback goes to, has card SBX-2: an older one refuses such a pod its launch
///   data and its token renewals (design 12.7).
/// - The sandbox supervisor (backlog I6-20, S-89; `docs/STEP3.md` "The sandbox supervisor"), all
///   required with `kubernetes`: `RUUM_KUBE_RECORD_KEY_FILE` (64 hexadecimal characters: the
///   key that seals the values in the instance records), `RUUM_KUBE_SUPERVISOR_IMAGE` (the
///   supervisor's image, by digest), `RUUM_KUBE_SUPERVISOR_SERVICE` (`host:port`: the listener as
///   the sandboxes reach it, a Service), `RUUM_KUBE_SUPERVISOR_LISTEN` (`addr:port`: the
///   listener of this process) and `RUUM_KUBE_SUPERVISOR_NETWORK`: `tls` (the launch channel is
///   TLS 1.3 with the listener's key derived from the record key, pinned by the supervisor;
///   backlog I620-2) or `encrypted` (plain HTTP, because node-to-node traffic is encrypted and
///   authenticated; decision 0006 I point 4). `RUUM_KUBE_NODE_ARCH` (default `amd64`): the platform of a multi-arch image.
/// - `RUUM_KUBE_RUNTIME_CLASS_OVERHEAD` (`cpu=50m,memory=64Mi`; default none): the runtime
///   class's `overhead.podFixed`, exactly as its manifest has it. The RuntimeClass admission
///   plugin writes it into every pod and the driver's read-back must know it (review of I6-20).
/// - `RUUM_KUBE_PRIORITY_CLASS` (default none), `RUUM_KUBE_PRIORITY_VALUE` (default `0`) and
///   `RUUM_KUBE_PREEMPTION_POLICY` (default `PreemptLowerPriority`): the platform's
///   PriorityClass of the sandbox pods, exactly as the class has them; needed only in a cluster
///   with a cluster-wide default class (backlog I620-10). Staging has none.
/// - `RUUM_KUBE_START_DEADLINE_SECS` (default `600`, at least `60`): how long a run may stay
///   starting with its pod before it ends as killed (backlog I6-21).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeSettings {
    Memory,
    Kubernetes(Box<KubeSettings>),
}

/// The control listener of the egress proxies ([`RuntimeSettings`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressControl {
    /// `host:port`.
    pub address: String,
    pub token_file: PathBuf,
    pub ca_file: PathBuf,
    pub client_file: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KubeSettings {
    pub api_url: String,
    pub token_file: Option<PathBuf>,
    pub ca_file: Option<PathBuf>,
    pub namespace: String,
    pub runtime_class: String,
    pub registry: Option<String>,
    pub egress_proxy: Option<(String, u16)>,
    /// `RUUM_KUBE_INTERNAL_GATEWAY` (card RT-DEPLOY): the runtime API's Service.
    pub internal_gateway: Option<(String, u16)>,
    /// `RUUM_KUBE_POOLER` (card DATA-STG): the database pooler's Service.
    pub pooler: Option<(String, u16)>,
    /// `RUUM_KUBE_POOLER_CA_FILE` (card DATA-STG).
    pub pooler_ca_file: Option<PathBuf>,
    /// `RUUM_KUBE_EGRESS_CONTROL` and its files (card EGRESS-1); `None`: no internet.
    pub egress_control: Option<EgressControl>,
    pub split_log_streams: bool,
    /// `RUUM_KUBE_EPHEMERAL_STORAGE` (card SBX-2).
    pub ephemeral_storage: bool,
    pub record_key_file: PathBuf,
    pub supervisor_image: String,
    pub supervisor_service: (String, u16),
    pub supervisor_listen: std::net::SocketAddr,
    /// `RUUM_KUBE_SUPERVISOR_NETWORK=tls` (else `encrypted`).
    pub supervisor_tls: bool,
    pub node_arch: String,
    pub runtime_class_overhead: std::collections::BTreeMap<String, String>,
    /// The PriorityClass of the pods: name, value, preemption policy (backlog I620-10).
    pub priority_class: Option<(String, i32, String)>,
    /// `RUUM_KUBE_START_DEADLINE_SECS` (backlog I6-21).
    pub start_deadline_secs: u64,
    /// The node22 builder on Kubernetes (card I6-13); `None`: node22 deployments stay off.
    pub builder: Option<BuildSettings>,
}

/// The settings of the node22 builder on Kubernetes (card I6-13), on with
/// `RUUM_BUILDER=kubernetes` (only next to `RUUM_RUNTIME_DRIVER=kubernetes`):
///
/// - `RUUM_BUILD_REGISTRY_URL` (required): the cluster registry as this process pushes to it
///   (`http://host:port` or `https://host:port`, no path); `RUUM_REGISTRY` (required too) is
///   the same registry as the nodes pull from it;
/// - `RUUM_BUILD_PUSH_USER` and `RUUM_BUILD_PUSH_PASSWORD_FILE` (required): the push
///   credential (the registry has no anonymous access); it never reaches a build;
/// - `RUUM_BUILD_CHANNEL_SERVICE` (`host:port`, required): the build channel as the build pods
///   reach it: this process's own pod address (a build's channel entry lives in the process that
///   started it, so not a Service over every replica), and `RUUM_BUILD_CHANNEL_LISTEN` (`addr:port`, required): the
///   listener of this process. TLS 1.3 with the supervisor listener's certificate (derived from
///   the record key), pinned by the build pods;
/// - `RUUM_BUILD_NAMESPACE` (default `ruum-builds`), `RUUM_BUILD_OUTPUT_MAX` (bytes, default
///   64 MiB), `RUUM_BUILD_MAX_PARALLEL` (default 1) and `RUUM_BUILD_TENANT_MAX` (default 1,
///   at most the former). The defaults are those of `KubeBuilderConfig::new`: an output is in
///   the server's memory until its push;
/// - `RUUM_BUILD_SWEEP_USER` and `RUUM_BUILD_SWEEP_PASSWORD_FILE` (card REG-CAP; both or
///   neither): the registry user of the platform's sweep of app images, which may read and
///   delete app images and nothing else. Without them node22 deployments stay off (the quota
///   and the sweep of app images need it; fail closed);
/// - `RUUM_BUILD_CPU_MILLIS` (default 1000, [`BUILD_CPU_MILLIS`]) and `RUUM_BUILD_MEMORY_MIB`
///   (default 1024, [`BUILD_MEMORY_MIB`]): the CPU and memory of a build pod, its requests and
///   its limits (equal: a build has Guaranteed QoS). The scheduler places the pod only on a node
///   with that much free next to the runtime class overhead, so a small node needs lower values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildSettings {
    pub registry_url: String,
    pub push_user: String,
    pub push_password_file: PathBuf,
    pub channel_service: (String, u16),
    pub channel_listen: std::net::SocketAddr,
    pub namespace: String,
    pub output_max: Option<u64>,
    pub max_parallel: Option<usize>,
    pub tenant_max: Option<usize>,
    /// `RUUM_BUILD_CPU_MILLIS`: the CPU of a build pod in millicores.
    pub cpu_millis: u32,
    /// `RUUM_BUILD_MEMORY_MIB`: the memory of a build pod in MiB.
    pub memory_mib: u32,
    /// `RUUM_BUILD_SWEEP_USER` and `RUUM_BUILD_SWEEP_PASSWORD_FILE` (card REG-CAP).
    pub sweep: Option<(String, PathBuf)>,
}

impl BuildSettings {
    /// The node22 settings of these builder settings: the defaults with the build pod's CPU and
    /// memory of `RUUM_BUILD_CPU_MILLIS` and `RUUM_BUILD_MEMORY_MIB`.
    pub fn node22(&self) -> ruum_core::apps::deployments::node22::Node22Settings {
        let mut s = ruum_core::apps::deployments::node22::Node22Settings::default();
        s.build_limits.cpu_millis = self.cpu_millis;
        s.build_limits.memory_bytes = u64::from(self.memory_mib) * 1024 * 1024;
        s
    }
}

/// The bounds of `RUUM_BUILD_CPU_MILLIS`: from a tenth of a core to 16 cores.
pub const BUILD_CPU_MILLIS: std::ops::RangeInclusive<u32> = 100..=16_000;
/// The bounds of `RUUM_BUILD_MEMORY_MIB`: npm needs about 256 MiB; at most 64 GiB.
pub const BUILD_MEMORY_MIB: std::ops::RangeInclusive<u32> = 256..=65_536;

/// The builder settings of `get` (see [`BuildSettings`]); `None` without `RUUM_BUILDER`.
fn build_settings(
    get: &impl Fn(&str) -> Option<String>,
    registry: Option<&str>,
) -> anyhow::Result<Option<BuildSettings>> {
    match get("RUUM_BUILDER").as_deref() {
        None | Some("off") => return Ok(None),
        Some("kubernetes") => {}
        Some(_) => anyhow::bail!("RUUM_BUILDER must be kubernetes or off"),
    }
    let need = |name: &str| {
        get(name).with_context(|| format!("{name} is required with RUUM_BUILDER=kubernetes"))
    };
    anyhow::ensure!(
        registry.is_some_and(|r| !r.is_empty() && !r.contains('/')),
        "RUUM_BUILDER=kubernetes needs RUUM_REGISTRY (host:port: the registry the nodes pull from)"
    );
    let registry_url = need("RUUM_BUILD_REGISTRY_URL")?;
    let rest = registry_url
        .strip_prefix("http://")
        .or_else(|| registry_url.strip_prefix("https://"))
        .context("RUUM_BUILD_REGISTRY_URL must start with http:// or https://")?;
    anyhow::ensure!(
        !rest.is_empty() && !rest.trim_end_matches('/').contains('/'),
        "RUUM_BUILD_REGISTRY_URL must have no path (a path prefix refuses every upload, backlog P-84)"
    );
    let num = |name: &str| -> anyhow::Result<Option<u64>> {
        get(name)
            .map(|v| {
                v.parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .with_context(|| format!("{name} must be a number above zero"))
            })
            .transpose()
    };
    let max_parallel = num("RUUM_BUILD_MAX_PARALLEL")?.map(|n| n as usize);
    let tenant_max = num("RUUM_BUILD_TENANT_MAX")?.map(|n| n as usize);
    if let (Some(all), Some(one)) = (max_parallel, tenant_max) {
        anyhow::ensure!(
            one <= all,
            "RUUM_BUILD_TENANT_MAX must be at most RUUM_BUILD_MAX_PARALLEL"
        );
    }
    // The defaults are those of the node22 settings (1 core, 1 GiB).
    let defaults = ruum_core::apps::deployments::node22::Node22Settings::default().build_limits;
    let bounded = |name: &str, range: std::ops::RangeInclusive<u32>, default: u32| match get(name) {
        None => Ok(default),
        Some(v) => v
            .parse::<u32>()
            .ok()
            .filter(|n| range.contains(n))
            .with_context(|| {
                format!(
                    "{name} must be a number from {} to {}",
                    range.start(),
                    range.end()
                )
            }),
    };
    let cpu_millis = bounded(
        "RUUM_BUILD_CPU_MILLIS",
        BUILD_CPU_MILLIS,
        defaults.cpu_millis,
    )?;
    let memory_mib = bounded(
        "RUUM_BUILD_MEMORY_MIB",
        BUILD_MEMORY_MIB,
        u32::try_from(defaults.memory_bytes / (1024 * 1024)).unwrap_or(1024),
    )?;
    Ok(Some(BuildSettings {
        registry_url: registry_url.trim_end_matches('/').to_owned(),
        push_user: need("RUUM_BUILD_PUSH_USER")?,
        push_password_file: PathBuf::from(need("RUUM_BUILD_PUSH_PASSWORD_FILE")?),
        channel_service: host_port(
            "RUUM_BUILD_CHANNEL_SERVICE",
            &need("RUUM_BUILD_CHANNEL_SERVICE")?,
        )?,
        channel_listen: need("RUUM_BUILD_CHANNEL_LISTEN")?
            .parse()
            .context("RUUM_BUILD_CHANNEL_LISTEN must be addr:port")?,
        namespace: get("RUUM_BUILD_NAMESPACE").unwrap_or_else(|| "ruum-builds".into()),
        output_max: num("RUUM_BUILD_OUTPUT_MAX")?,
        max_parallel,
        tenant_max,
        cpu_millis,
        memory_mib,
        sweep: match (
            get("RUUM_BUILD_SWEEP_USER"),
            get("RUUM_BUILD_SWEEP_PASSWORD_FILE"),
        ) {
            (None, None) => None,
            (Some(user), Some(file)) if !user.is_empty() && !file.is_empty() => {
                Some((user, PathBuf::from(file)))
            }
            _ => anyhow::bail!(
                "RUUM_BUILD_SWEEP_USER and RUUM_BUILD_SWEEP_PASSWORD_FILE go together (card REG-CAP)"
            ),
        },
    }))
}

/// `name=quantity,...` of `RUUM_KUBE_RUNTIME_CLASS_OVERHEAD` (the driver checks the names and
/// the quantities).
fn overhead(v: &str) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    for part in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, q) = part
            .split_once('=')
            .context("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD must be name=quantity,...")?;
        let (k, q) = (k.trim(), q.trim());
        anyhow::ensure!(
            matches!(k, "cpu" | "memory") && !q.is_empty(),
            "RUUM_KUBE_RUNTIME_CLASS_OVERHEAD names cpu or memory with a quantity"
        );
        anyhow::ensure!(
            out.insert(k.to_owned(), q.to_owned()).is_none(),
            "RUUM_KUBE_RUNTIME_CLASS_OVERHEAD names a resource twice"
        );
    }
    Ok(out)
}

/// `host:port` of a setting.
fn host_port(name: &str, v: &str) -> anyhow::Result<(String, u16)> {
    let (host, port) = v
        .rsplit_once(':')
        .with_context(|| format!("{name} must be host:port"))?;
    let port: u16 = port
        .parse()
        .with_context(|| format!("{name} must be host:port"))?;
    anyhow::ensure!(!host.is_empty() && port != 0, "{name} must be host:port");
    Ok((host.to_owned(), port))
}

impl RuntimeSettings {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(var)
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        match get("RUUM_RUNTIME_DRIVER").as_deref() {
            None | Some("memory") => {
                anyhow::ensure!(
                    matches!(get("RUUM_BUILDER").as_deref(), None | Some("off")),
                    "RUUM_BUILDER=kubernetes needs RUUM_RUNTIME_DRIVER=kubernetes (the images it builds run there)"
                );
                return Ok(Self::Memory);
            }
            Some("kubernetes") => {}
            Some(_) => anyhow::bail!(
                "RUUM_RUNTIME_DRIVER must be memory or kubernetes (the Docker driver is wired by card I-4)"
            ),
        }
        let service_at = |name: &str| -> anyhow::Result<Option<(String, u16)>> {
            let Some(v) = get(name) else {
                return Ok(None);
            };
            let (host, port) = v
                .rsplit_once(':')
                .with_context(|| format!("{name} must be host:port"))?;
            let port: u16 = port
                .parse()
                .with_context(|| format!("{name} must be host:port"))?;
            anyhow::ensure!(!host.is_empty() && port != 0, "{name} must be host:port");
            Ok(Some((host.to_owned(), port)))
        };
        let egress_proxy = service_at("RUUM_KUBE_EGRESS_PROXY")?;
        let internal_gateway = service_at("RUUM_KUBE_INTERNAL_GATEWAY")?;
        let pooler = service_at("RUUM_KUBE_POOLER")?;
        let pooler_ca_file = get("RUUM_KUBE_POOLER_CA_FILE").map(PathBuf::from);
        anyhow::ensure!(
            pooler.is_some() || pooler_ca_file.is_none(),
            "RUUM_KUBE_POOLER_CA_FILE needs RUUM_KUBE_POOLER"
        );
        // `host:port` and nothing else: there is no form without TLS, so the control token never
        // crosses a network in clear.
        let egress_control = match (
            service_at("RUUM_KUBE_EGRESS_CONTROL")?,
            get("RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE"),
            get("RUUM_KUBE_EGRESS_CONTROL_CA_FILE"),
            get("RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE"),
        ) {
            (None, None, None, None) => None,
            (Some((host, port)), Some(token), Some(ca), Some(client)) => {
                anyhow::ensure!(
                    !host.contains(['/', ':']) || host.parse::<std::net::Ipv6Addr>().is_ok(),
                    "RUUM_KUBE_EGRESS_CONTROL is host:port, without a scheme (it is always TLS)"
                );
                anyhow::ensure!(
                    egress_proxy.is_some(),
                    "RUUM_KUBE_EGRESS_CONTROL needs RUUM_KUBE_EGRESS_PROXY"
                );
                Some(EgressControl {
                    address: format!("{host}:{port}"),
                    token_file: token.into(),
                    ca_file: ca.into(),
                    client_file: client.into(),
                })
            }
            _ => anyhow::bail!(
                "RUUM_KUBE_EGRESS_CONTROL, RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE, RUUM_KUBE_EGRESS_CONTROL_CA_FILE and RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE are set together"
            ),
        };
        let split_log_streams = match get("RUUM_KUBE_SPLIT_LOG_STREAMS").as_deref() {
            None | Some("off") => false,
            Some("on") => true,
            Some(_) => anyhow::bail!("RUUM_KUBE_SPLIT_LOG_STREAMS must be on or off"),
        };
        let ephemeral_storage = match get("RUUM_KUBE_EPHEMERAL_STORAGE").as_deref() {
            None | Some("off") => false,
            Some("on") => true,
            Some(_) => anyhow::bail!("RUUM_KUBE_EPHEMERAL_STORAGE must be on or off"),
        };
        // The sandbox supervisor (I6-20, S-89): no Kubernetes driver without it.
        let need = |name: &str| {
            get(name).with_context(|| {
                format!("{name} is required with RUUM_RUNTIME_DRIVER=kubernetes (the sandbox supervisor, backlog S-89)")
            })
        };
        let record_key_file = PathBuf::from(need("RUUM_KUBE_RECORD_KEY_FILE")?);
        let supervisor_image = need("RUUM_KUBE_SUPERVISOR_IMAGE")?;
        anyhow::ensure!(
            supervisor_image.contains("@sha256:"),
            "RUUM_KUBE_SUPERVISOR_IMAGE must name the image by digest (name@sha256:...)"
        );
        let supervisor_service = host_port(
            "RUUM_KUBE_SUPERVISOR_SERVICE",
            &need("RUUM_KUBE_SUPERVISOR_SERVICE")?,
        )?;
        let supervisor_listen: std::net::SocketAddr = need("RUUM_KUBE_SUPERVISOR_LISTEN")?
            .parse()
            .context("RUUM_KUBE_SUPERVISOR_LISTEN must be addr:port")?;
        let supervisor_tls = match get("RUUM_KUBE_SUPERVISOR_NETWORK").as_deref() {
            Some("tls") => true,
            Some("encrypted") => false,
            _ => anyhow::bail!(
                "RUUM_KUBE_SUPERVISOR_NETWORK must be tls (the launch channel with a pinned certificate, backlog I620-2) or encrypted (plain HTTP over node-to-node traffic that is encrypted and authenticated; decision 0006 I point 4)"
            ),
        };
        // The platform's PriorityClass (backlog I620-10); the driver checks the name and values.
        let priority_class = match get("RUUM_KUBE_PRIORITY_CLASS") {
            None => {
                anyhow::ensure!(
                    get("RUUM_KUBE_PRIORITY_VALUE").is_none()
                        && get("RUUM_KUBE_PREEMPTION_POLICY").is_none(),
                    "RUUM_KUBE_PRIORITY_VALUE and RUUM_KUBE_PREEMPTION_POLICY need RUUM_KUBE_PRIORITY_CLASS"
                );
                None
            }
            Some(name) => {
                let value: i32 = get("RUUM_KUBE_PRIORITY_VALUE")
                    .as_deref()
                    .unwrap_or("0")
                    .parse()
                    .context("RUUM_KUBE_PRIORITY_VALUE must be a whole number")?;
                let policy = get("RUUM_KUBE_PREEMPTION_POLICY")
                    .unwrap_or_else(|| "PreemptLowerPriority".into());
                anyhow::ensure!(
                    matches!(policy.as_str(), "PreemptLowerPriority" | "Never"),
                    "RUUM_KUBE_PREEMPTION_POLICY must be PreemptLowerPriority or Never"
                );
                Some((name, value, policy))
            }
        };
        let start_deadline_secs: u64 = get("RUUM_KUBE_START_DEADLINE_SECS")
            .as_deref()
            .unwrap_or("600")
            .parse()
            .context("RUUM_KUBE_START_DEADLINE_SECS must be a number of seconds")?;
        anyhow::ensure!(
            start_deadline_secs >= 60,
            "RUUM_KUBE_START_DEADLINE_SECS is at least 60"
        );
        // The service account token goes to the API server over TLS only.
        let registry = get("RUUM_REGISTRY");
        let builder = build_settings(&get, registry.as_deref())?;
        let api_url =
            get("RUUM_KUBE_API_URL").unwrap_or_else(|| "https://kubernetes.default.svc".into());
        anyhow::ensure!(
            api_url.starts_with("https://"),
            "RUUM_KUBE_API_URL must be an https:// address"
        );
        Ok(Self::Kubernetes(Box::new(KubeSettings {
            api_url,
            token_file: get("RUUM_KUBE_TOKEN_FILE").map(PathBuf::from),
            ca_file: get("RUUM_KUBE_CA_FILE").map(PathBuf::from),
            namespace: get("RUUM_KUBE_NAMESPACE").unwrap_or_else(|| "ruum-apps".into()),
            runtime_class: get("RUUM_KUBE_RUNTIME_CLASS").unwrap_or_else(|| "gvisor".into()),
            registry,
            egress_proxy,
            internal_gateway,
            pooler,
            pooler_ca_file,
            egress_control,
            split_log_streams,
            ephemeral_storage,
            record_key_file,
            supervisor_image,
            supervisor_service,
            supervisor_listen,
            supervisor_tls,
            node_arch: get("RUUM_KUBE_NODE_ARCH").unwrap_or_else(|| "amd64".into()),
            runtime_class_overhead: overhead(
                &get("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD").unwrap_or_default(),
            )?,
            priority_class,
            start_deadline_secs,
            builder,
        })))
    }
}

/// The settings of the telemetry role (card O-1b). Each has a safe default; the role starts in
/// the serving process only with `RUUM_TELEMETRY=on`.
fn telemetry_settings() -> anyhow::Result<crate::telemetry::TelemetrySettings> {
    let d = crate::telemetry::TelemetrySettings::default();
    Ok(crate::telemetry::TelemetrySettings {
        enabled: crate::telemetry::parse_switch(var("RUUM_TELEMETRY").as_deref())?,
        grpc_listen: var("RUUM_TELEMETRY_GRPC_LISTEN").unwrap_or(d.grpc_listen),
        http_listen: var("RUUM_TELEMETRY_HTTP_LISTEN").unwrap_or(d.http_listen),
        collector_url: var("RUUM_TELEMETRY_COLLECTOR_URL").unwrap_or(d.collector_url),
        collector_token_file: var("RUUM_TELEMETRY_COLLECTOR_TOKEN_FILE").map(PathBuf::from),
        loki_url: var("RUUM_LOKI_URL").unwrap_or(d.loki_url),
        mimir_url: var("RUUM_MIMIR_URL").unwrap_or(d.mimir_url),
        tempo_url: var("RUUM_TEMPO_URL").unwrap_or(d.tempo_url),
        shipper_state: var("RUUM_TELEMETRY_SHIPPER_STATE").map(PathBuf::from),
        metrics_traces_retention_delete: crate::telemetry::parse_named_switch(
            "RUUM_METRICS_TRACES_RETENTION_DELETE",
            var("RUUM_METRICS_TRACES_RETENTION_DELETE").as_deref(),
        )?,
    })
}

/// Trims trailing slashes from `RUUM_PUBLIC_URL` so the configured origin matches token issuers
/// and link builders consistently.
fn normalize_public_url(url: &str) -> String {
    url.trim_end_matches('/').to_string()
}

/// The URL of the WebDAV host when `RUUM_DAV_URL` is not set: `https://dav.<host>/` next to an
/// https public URL (Caddy on the laptop, the load balancer in production), else the listener.
fn default_dav_url(public_url: &str, dav_bind: &str) -> String {
    match public_url.strip_prefix("https://") {
        Some(host) => format!("https://dav.{}/", host.trim_end_matches('/')),
        None => format!("http://{dav_bind}/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_url_trims_trailing_slashes() {
        assert_eq!(
            normalize_public_url("https://ruum.space/"),
            "https://ruum.space"
        );
        assert_eq!(
            normalize_public_url("https://ruum.space///"),
            "https://ruum.space"
        );
        assert_eq!(
            normalize_public_url("https://ruum.localhost"),
            "https://ruum.localhost"
        );
    }

    #[test]
    fn the_dav_url_follows_the_public_url() {
        assert_eq!(
            default_dav_url("https://ruum.localhost", DEFAULT_DAV_BIND),
            "https://dav.ruum.localhost/"
        );
        assert_eq!(
            default_dav_url("https://ruum.space/", DEFAULT_DAV_BIND),
            "https://dav.ruum.space/"
        );
        assert_eq!(
            default_dav_url("http://127.0.0.1:8490", "127.0.0.1:8492"),
            "http://127.0.0.1:8492/"
        );
    }

    fn runtime(pairs: &[(&str, &str)]) -> anyhow::Result<RuntimeSettings> {
        let m: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        RuntimeSettings::from_lookup(|k| m.get(k).cloned())
    }

    #[test]
    fn the_builder_needs_the_kubernetes_driver_a_registry_and_a_credential() {
        // Without the Kubernetes driver the builder is refused.
        assert!(runtime(&[("RUUM_BUILDER", "kubernetes")]).is_err());
        assert_eq!(
            runtime(&[("RUUM_BUILDER", "off")]).unwrap(),
            RuntimeSettings::Memory
        );
        let digest = format!("r/ruum-supervisor@sha256:{}", "a".repeat(64));
        let base = vec![
            ("RUUM_RUNTIME_DRIVER", "kubernetes"),
            ("RUUM_KUBE_RECORD_KEY_FILE", "/run/ruum-runtime/record-key"),
            ("RUUM_KUBE_SUPERVISOR_IMAGE", digest.as_str()),
            (
                "RUUM_KUBE_SUPERVISOR_SERVICE",
                "ruum-supervisor.ruum.svc:8091",
            ),
            ("RUUM_KUBE_SUPERVISOR_LISTEN", "0.0.0.0:8091"),
            ("RUUM_KUBE_SUPERVISOR_NETWORK", "tls"),
        ];
        let RuntimeSettings::Kubernetes(k) = runtime(&base).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(k.builder, None, "the builder is off by default");
        let mut full = base.clone();
        full.extend([
            ("RUUM_BUILDER", "kubernetes"),
            ("RUUM_REGISTRY", "registry.ruum.internal:5000"),
            (
                "RUUM_BUILD_REGISTRY_URL",
                "http://ruum-registry.ruum-registry.svc:5000/",
            ),
            ("RUUM_BUILD_PUSH_USER", "ruum-push"),
            (
                "RUUM_BUILD_PUSH_PASSWORD_FILE",
                "/run/ruum-registry/push-password",
            ),
            (
                "RUUM_BUILD_CHANNEL_SERVICE",
                "ruum-build-channel.ruum.svc:8092",
            ),
            ("RUUM_BUILD_CHANNEL_LISTEN", "0.0.0.0:8092"),
        ]);
        let RuntimeSettings::Kubernetes(k) = runtime(&full).unwrap() else {
            panic!("not kubernetes");
        };
        let b = k.builder.expect("the builder");
        assert_eq!(
            b.registry_url,
            "http://ruum-registry.ruum-registry.svc:5000"
        );
        assert_eq!(b.namespace, "ruum-builds");
        assert_eq!(b.channel_listen.port(), 8092);
        assert_eq!(b.output_max, None);
        // The build pod's CPU and memory: 1 core and 1 GiB unless set.
        assert_eq!((b.cpu_millis, b.memory_mib), (1000, 1024));
        // The sweep's registry user (card REG-CAP): both settings or neither.
        assert_eq!(b.sweep, None);
        let mut swept = full.clone();
        swept.extend([
            ("RUUM_BUILD_SWEEP_USER", "ruum-sweep"),
            (
                "RUUM_BUILD_SWEEP_PASSWORD_FILE",
                "/run/ruum-registry-sweep/sweep-password",
            ),
        ]);
        let RuntimeSettings::Kubernetes(k) = runtime(&swept).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(
            k.builder.unwrap().sweep,
            Some((
                "ruum-sweep".to_owned(),
                PathBuf::from("/run/ruum-registry-sweep/sweep-password")
            ))
        );
        for half in [
            ("RUUM_BUILD_SWEEP_USER", "ruum-sweep"),
            ("RUUM_BUILD_SWEEP_PASSWORD_FILE", "/run/x"),
        ] {
            let mut one = full.clone();
            one.push(half);
            assert!(runtime(&one).is_err(), "{} alone", half.0);
        }
        let mut small = full.clone();
        small.extend([
            ("RUUM_BUILD_CPU_MILLIS", "500"),
            ("RUUM_BUILD_MEMORY_MIB", "768"),
        ]);
        let RuntimeSettings::Kubernetes(k) = runtime(&small).unwrap() else {
            panic!("not kubernetes");
        };
        let b = k.builder.expect("the builder");
        assert_eq!((b.cpu_millis, b.memory_mib), (500, 768));
        // They reach the limits of every build; the rest stays the default.
        let n = b.node22();
        let d = ruum_core::apps::deployments::node22::Node22Settings::default();
        assert_eq!(n.build_limits.cpu_millis, 500);
        assert_eq!(n.build_limits.memory_bytes, 768 * 1024 * 1024);
        assert_eq!(n.build_limits.disk_bytes, d.build_limits.disk_bytes);
        assert_eq!(n.build_timeout, d.build_timeout);
        for (k, v) in [
            ("RUUM_BUILD_CPU_MILLIS", "100"),
            ("RUUM_BUILD_CPU_MILLIS", "16000"),
            ("RUUM_BUILD_MEMORY_MIB", "256"),
            ("RUUM_BUILD_MEMORY_MIB", "65536"),
        ] {
            let mut edge = full.clone();
            edge.push((k, v));
            assert!(runtime(&edge).is_ok(), "{k}={v} is in the bounds");
        }
        // Each required setting, and the bad shapes.
        for drop in [
            "RUUM_REGISTRY",
            "RUUM_BUILD_REGISTRY_URL",
            "RUUM_BUILD_PUSH_USER",
            "RUUM_BUILD_PUSH_PASSWORD_FILE",
            "RUUM_BUILD_CHANNEL_SERVICE",
            "RUUM_BUILD_CHANNEL_LISTEN",
        ] {
            let without: Vec<_> = full.iter().copied().filter(|(k, _)| *k != drop).collect();
            assert!(runtime(&without).is_err(), "without {drop}");
        }
        for (k, v) in [
            ("RUUM_BUILD_REGISTRY_URL", "ftp://r:5000"),
            ("RUUM_BUILD_REGISTRY_URL", "http://r:5000/prefix"),
            ("RUUM_BUILDER", "docker"),
            ("RUUM_BUILD_OUTPUT_MAX", "0"),
            ("RUUM_BUILD_CPU_MILLIS", "0"),
            ("RUUM_BUILD_CPU_MILLIS", "99"),
            ("RUUM_BUILD_CPU_MILLIS", "16001"),
            ("RUUM_BUILD_CPU_MILLIS", "500m"),
            ("RUUM_BUILD_MEMORY_MIB", "255"),
            ("RUUM_BUILD_MEMORY_MIB", "65537"),
            ("RUUM_BUILD_MEMORY_MIB", "768Mi"),
            ("RUUM_BUILD_MEMORY_MIB", "-1"),
        ] {
            let mut bad: Vec<_> = full.iter().copied().filter(|(n, _)| *n != k).collect();
            bad.push((k, v));
            assert!(runtime(&bad).is_err(), "{k}={v}");
        }
        let mut slots = full.clone();
        slots.extend([
            ("RUUM_BUILD_MAX_PARALLEL", "2"),
            ("RUUM_BUILD_TENANT_MAX", "3"),
        ]);
        assert!(runtime(&slots).is_err());
    }

    #[test]
    fn the_runtime_driver_is_memory_unless_kubernetes_is_asked() {
        assert_eq!(runtime(&[]).unwrap(), RuntimeSettings::Memory);
        assert!(runtime(&[("RUUM_RUNTIME_DRIVER", "docker")]).is_err());
        let digest = format!("r/ruum-supervisor@sha256:{}", "a".repeat(64));
        let base = [
            ("RUUM_RUNTIME_DRIVER", "kubernetes"),
            ("RUUM_KUBE_RECORD_KEY_FILE", "/run/ruum-runtime/record-key"),
            ("RUUM_KUBE_SUPERVISOR_IMAGE", digest.as_str()),
            (
                "RUUM_KUBE_SUPERVISOR_SERVICE",
                "ruum-supervisor.ruum.svc.cluster.local:8091",
            ),
            ("RUUM_KUBE_SUPERVISOR_LISTEN", "0.0.0.0:8091"),
            ("RUUM_KUBE_SUPERVISOR_NETWORK", "encrypted"),
        ];
        let mut ok = base.to_vec();
        ok.push((
            "RUUM_KUBE_EGRESS_PROXY",
            "ruum-egress.ruum.svc.cluster.local:3128",
        ));
        let RuntimeSettings::Kubernetes(k) = runtime(&ok).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(k.namespace, "ruum-apps");
        assert_eq!(k.runtime_class, "gvisor");
        assert_eq!(k.registry, None);
        assert_eq!(
            k.egress_proxy,
            Some(("ruum-egress.ruum.svc.cluster.local".to_owned(), 3128))
        );
        assert_eq!(k.internal_gateway, None);
        // The runtime API's Service (card RT-DEPLOY).
        let mut gw = ok.clone();
        gw.push((
            "RUUM_KUBE_INTERNAL_GATEWAY",
            "ruum-runtime-api.ruum.svc.cluster.local:80",
        ));
        let RuntimeSettings::Kubernetes(kg) = runtime(&gw).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(
            kg.internal_gateway,
            Some(("ruum-runtime-api.ruum.svc.cluster.local".to_owned(), 80))
        );
        for v in ["no-port", ":80", "host:0", "host:x"] {
            let mut bad = ok.clone();
            bad.push(("RUUM_KUBE_INTERNAL_GATEWAY", v));
            assert!(runtime(&bad).is_err(), "RUUM_KUBE_INTERNAL_GATEWAY={v}");
        }
        // The database pooler (card DATA-STG).
        assert_eq!((&k.pooler, &k.pooler_ca_file), (&None, &None));
        let mut db = ok.clone();
        db.push(("RUUM_KUBE_POOLER_CA_FILE", "/data-ca/ca.crt"));
        assert!(runtime(&db).is_err(), "a CA without a pooler");
        db.push((
            "RUUM_KUBE_POOLER",
            "data-pooler.ruum-data.svc.cluster.local:5432",
        ));
        let RuntimeSettings::Kubernetes(kd) = runtime(&db).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(
            kd.pooler,
            Some(("data-pooler.ruum-data.svc.cluster.local".to_owned(), 5432))
        );
        assert_eq!(kd.pooler_ca_file, Some(PathBuf::from("/data-ca/ca.crt")));
        assert!(!k.split_log_streams);
        assert!(!k.ephemeral_storage, "off until the release after SBX-2");
        assert_eq!(k.supervisor_listen.port(), 8091);
        assert!(!k.supervisor_tls);
        assert_eq!(k.node_arch, "amd64");
        assert!(k.runtime_class_overhead.is_empty());
        assert_eq!(k.priority_class, None);
        assert_eq!(k.start_deadline_secs, 600);
        // The platform's PriorityClass (backlog I620-10) and the start deadline (I6-21).
        let mut prio = ok.clone();
        prio.push(("RUUM_KUBE_PRIORITY_CLASS", "ruum-sandbox"));
        prio.push(("RUUM_KUBE_PREEMPTION_POLICY", "Never"));
        prio.push(("RUUM_KUBE_START_DEADLINE_SECS", "300"));
        let RuntimeSettings::Kubernetes(k) = runtime(&prio).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(
            k.priority_class,
            Some(("ruum-sandbox".to_owned(), 0, "Never".to_owned()))
        );
        assert_eq!(k.start_deadline_secs, 300);
        for extra in [
            ("RUUM_KUBE_PRIORITY_VALUE", "10"),
            ("RUUM_KUBE_START_DEADLINE_SECS", "59"),
        ] {
            let mut bad = ok.clone();
            bad.push(extra);
            assert!(runtime(&bad).is_err(), "{extra:?}");
        }
        let mut bad = prio.clone();
        bad.push(("RUUM_KUBE_PRIORITY_VALUE", "high"));
        assert!(runtime(&bad).is_err(), "a value that is no number");
        let mut with = ok.clone();
        with.push(("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD", "cpu=50m, memory=64Mi"));
        let RuntimeSettings::Kubernetes(k) = runtime(&with).unwrap() else {
            panic!("not kubernetes");
        };
        assert_eq!(
            k.runtime_class_overhead,
            std::collections::BTreeMap::from([
                ("cpu".to_owned(), "50m".to_owned()),
                ("memory".to_owned(), "64Mi".to_owned()),
            ])
        );
        // TLS on the launch channel (backlog I620-2).
        let mut tls: Vec<_> = ok
            .iter()
            .filter(|x| x.0 != "RUUM_KUBE_SUPERVISOR_NETWORK")
            .cloned()
            .collect();
        tls.push(("RUUM_KUBE_SUPERVISOR_NETWORK", "tls"));
        let RuntimeSettings::Kubernetes(k) = runtime(&tls).unwrap() else {
            panic!("not kubernetes");
        };
        assert!(k.supervisor_tls);
        // The supervisor settings are required, the image by digest, the network encrypted.
        for missing in base.iter().skip(1) {
            let all: Vec<_> = base.iter().filter(|x| x != &missing).cloned().collect();
            assert!(runtime(&all).is_err(), "without {}", missing.0);
        }
        for (name, value) in [
            ("RUUM_KUBE_SUPERVISOR_IMAGE", "r/ruum-supervisor:latest"),
            ("RUUM_KUBE_SUPERVISOR_NETWORK", "plain"),
            ("RUUM_KUBE_SUPERVISOR_SERVICE", "no-port"),
            ("RUUM_KUBE_SUPERVISOR_LISTEN", "nowhere"),
        ] {
            let mut all: Vec<_> = base.iter().filter(|x| x.0 != name).cloned().collect();
            all.push((name, value));
            assert!(runtime(&all).is_err(), "{name}={value}");
        }
        for bad in [
            &[("RUUM_KUBE_EGRESS_PROXY", "no-port")][..],
            &[("RUUM_KUBE_EGRESS_CONTROL", "unix:/run/x.sock")][..],
            &[("RUUM_KUBE_SPLIT_LOG_STREAMS", "yes")][..],
            &[("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD", "gpu=1")][..],
            &[("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD", "cpu=50m,cpu=60m")][..],
            &[("RUUM_KUBE_RUNTIME_CLASS_OVERHEAD", "memory")][..],
            // Credentials never in clear (Kimi review of I6-1, finding 9).
            &[("RUUM_KUBE_API_URL", "http://kubernetes.default.svc")][..],
        ] {
            let mut all = base.to_vec();
            all.extend_from_slice(bad);
            assert!(runtime(&all).is_err(), "{bad:?}");
        }
    }

    /// Card EGRESS-1: the internet is off without the control settings, and there is no way to
    /// set them without TLS on both sides.
    #[test]
    fn egress_control_is_off_or_complete() {
        let base = [
            ("RUUM_RUNTIME_DRIVER", "kubernetes"),
            ("RUUM_KUBE_RECORD_KEY_FILE", "/run/k"),
            (
                "RUUM_KUBE_SUPERVISOR_IMAGE",
                "ghcr.io/x/s@sha256:0000000000000000000000000000000000000000000000000000000000000001",
            ),
            ("RUUM_KUBE_SUPERVISOR_SERVICE", "s.ruum.svc:8091"),
            ("RUUM_KUBE_SUPERVISOR_LISTEN", "0.0.0.0:8091"),
            ("RUUM_KUBE_SUPERVISOR_NETWORK", "tls"),
            ("RUUM_KUBE_EGRESS_PROXY", "p.ruum.svc:3128"),
        ];
        let control = |all: &[(&str, &str)]| match runtime(all) {
            Ok(RuntimeSettings::Kubernetes(k)) => Ok(k.egress_control),
            Ok(RuntimeSettings::Memory) => panic!("not kubernetes"),
            Err(e) => Err(e.to_string()),
        };
        assert_eq!(control(&base), Ok(None));
        let full = [
            ("RUUM_KUBE_EGRESS_CONTROL", "c.ruum.svc:3129"),
            ("RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE", "/run/t"),
            ("RUUM_KUBE_EGRESS_CONTROL_CA_FILE", "/run/ca"),
            ("RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE", "/run/c"),
        ];
        let with = |extra: &[(&'static str, &'static str)]| [&base[..], extra].concat();
        let got = control(&with(&full)).unwrap().unwrap();
        assert_eq!(got.address, "c.ruum.svc:3129");
        for missing in 0..full.len() {
            let mut some = full.to_vec();
            some.remove(missing);
            assert!(
                control(&with(&some)).is_err(),
                "without {}",
                full[missing].0
            );
        }
        for plain in ["http://c.ruum.svc:3129", "unix:/run/c.sock", "c.ruum.svc"] {
            let mut bad = full;
            bad[0].1 = plain;
            assert!(control(&with(&bad)).is_err(), "{plain}");
        }
        let no_proxy: Vec<_> = with(&full)
            .into_iter()
            .filter(|(n, _)| *n != "RUUM_KUBE_EGRESS_PROXY")
            .collect();
        assert!(control(&no_proxy).is_err());
    }
}
