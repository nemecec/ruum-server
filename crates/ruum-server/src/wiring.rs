//! Builds the `Services` set: the real implementations that exist, in-memory for the rest.
//!
//! Without `DATABASE_URL` every module is in memory. With it every store uses Postgres: the
//! journal, audit log, sharing, nodes, tags, search, the content store (uploads, versions, diff)
//! and the identity, tenants and agents area. The authz engine is SpiceDB (when a preshared key
//! is set) with the outbox worker. Chunks go to S3 (Garage on the laptop) when the `RUUM_S3_*`
//! or `S3_*` settings are set, and stay in memory otherwise. Sign-in uses Zitadel when
//! `RUUM_OIDC_ISSUER` and `RUUM_OIDC_CLIENT_ID` are set (`identity::setup`).
//!
//! Databases (card D-1, [`install_databases`]): the Postgres engine on the data cluster of
//! `RUUM_DBHOST_URL`, the tenant keys wrapped by the KEK of `RUUM_LOCAL_KEK_FILE` or OpenBao
//! (`RUUM_OPENBAO_ADDR`), the typed node store and the provider `ruum.database`. The server
//! never uses the memory engine: without `RUUM_DBHOST_URL` it has no engine, and every
//! `createDatabase` answers `422 validation_failed` (hint: no database cluster) before a node
//! exists; `engine: sqlite` answers so too until card E-3. With `DATABASE_URL` or
//! `RUUM_DBHOST_URL` but no KEK, the server refuses to start: tenant keys are made by app
//! sign-in, the runtime API and telemetry too, not only by databases ([`choose_kek`]). Only the
//! in-memory server (no `DATABASE_URL`) runs on a random KEK of its process, with a warning.

use anyhow::Context as _;
use futures::future::BoxFuture;
use ruum_core::Services;
use ruum_core::audit::postgres::PgAuditLog;
use ruum_core::authz::Authz;
use ruum_core::authz::outbox;
use ruum_core::authz::schema::CONTRACT_SCHEMA;
use ruum_core::authz::schema_version;
use ruum_core::authz::spicedb::{SpiceDbAuthz, SpiceDbConfig};
use ruum_core::blobs::setup::{ContentSettings, install_postgres};
use ruum_core::databases::engine::postgres::{PostgresConfig, PostgresEngine};
use ruum_core::databases::{self, DatabaseParts, Engines, PgDatabaseStore};
use ruum_core::identity::setup::{IdentitySettings, install};
use ruum_core::journal::postgres::PgJournal;
use ruum_core::nodes::NodeStore;
use ruum_core::nodes::postgres::PgNodeStore;
use ruum_core::privacy::keys::{
    MemoryTenantKeyStore, PgTenantKeyStore, TenantKeys, wrapper_from_env,
};
use ruum_core::providers::deliveries::{Backoff, DeliveryWorker};
use ruum_core::providers::postgres::PgTypedNodeStore;
use ruum_core::providers::reconciler::Reconciler;
use ruum_core::search::postgres::PgSearch;
use ruum_core::services::MemoryHandles;
use ruum_core::sharing::postgres::PgSharingStore;
use ruum_core::tags::postgres::PgTagStore;
use std::sync::Arc;
use std::time::Duration;

/// How often the outbox worker applies relationship changes that the after-commit step missed.
const OUTBOX_EVERY: Duration = Duration::from_secs(5);

/// What this process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The server: the listeners and every worker.
    Serve,
    /// `ruum-server telemetry`: the receiver and the shipper.
    Telemetry,
    /// One command and the end (`image-heal`, `registry-sweep`, `telemetry-shred`, `seed-dev`). It
    /// can run beside a serving process on the same machine: a build channel of its own port.
    Command,
}

/// The loops of a server's own work in the background. [`services`] starts none of them: a
/// one-shot command ends without half-done work of a server, and a server starts them only once
/// all its listeners stand ([`Self::start`]).
#[derive(Default)]
pub struct Workers {
    /// The sweep of the Kubernetes driver (`KubeDriver::sweeps`), which every long-running process
    /// needs for what it holds itself: it follows the logs of the instances and learns the tokens
    /// that are taken out of them. The same sweep writes the changed states of instances, deletes
    /// pods without a record and registers running ones at the egress proxy again; several
    /// processes may do that side by side.
    own: Vec<BoxFuture<'static, ()>>,
    /// The work of the platform.
    server: Vec<BoxFuture<'static, ()>>,
}

impl Workers {
    fn add(&mut self, worker: impl Future<Output = ()> + Send + 'static) {
        self.server.push(Box::pin(worker));
    }

    /// Starts every worker: a serving process.
    pub fn start(self) {
        for w in self.own.into_iter().chain(self.server) {
            tokio::spawn(w);
        }
    }

    /// Starts only the sweep of the driver: the telemetry role ships the logs that it follows, and
    /// the server does the other work.
    pub fn start_own(self) {
        for w in self.own {
            tokio::spawn(w);
        }
    }
}

/// The services of a process, and the workers that it may start.
pub async fn services(
    public_url: &str,
    pool: Option<sqlx::PgPool>,
    role: Role,
) -> anyhow::Result<(Services, Workers)> {
    services_with(pool, &IdentitySettings::from_env(public_url)?, role).await
}

/// [`services`] with explicit identity settings (tests run two servers with one token key).
pub async fn services_with(
    pool: Option<sqlx::PgPool>,
    identity: &IdentitySettings,
    role: Role,
) -> anyhow::Result<(Services, Workers)> {
    let mut workers = Workers::default();
    let (mut services, handles) = Services::in_memory_with_handles();
    if let Some(pool) = &pool {
        match SpiceDbConfig::from_env() {
            Some(cfg) => {
                services.authz = Arc::new(spicedb_engine(pool, cfg).await?);
                tracing::info!("authz engine: SpiceDB");
            }
            None => tracing::warn!(
                "no SpiceDB preshared key (RUUM_SPICEDB_PRESHARED_KEY); the authz engine stays in memory and loses its relationships at a restart"
            ),
        }
        // Every request reads at least as fresh as its tenant's newest outbox token, so writes
        // of other servers and of `seed-dev` are seen at once (decision 0002-4).
        services.freshness = Arc::new(outbox::PgFreshness::new(pool.clone()));
        let authz: Arc<dyn Authz> = services.authz.clone();
        workers.add(outbox::run_worker(pool.clone(), authz, OUTBOX_EVERY));
        services.journal = Arc::new(PgJournal::new(pool.clone()));
        services.gateway_feed = Arc::new(ruum_core::gateway_invalidations::GatewayFeed::new(
            Arc::new(
                ruum_core::gateway_invalidations::postgres::PgGatewayInvalidations::new(
                    pool.clone(),
                ),
            ),
        ));
        // The node store first: sharing, tags and search read nodes through it.
        let nodes: Arc<dyn NodeStore> =
            Arc::new(PgNodeStore::new(pool.clone(), services.authz.clone()));
        services.nodes = nodes.clone();
        services.tags = Arc::new(PgTagStore::new(
            pool.clone(),
            services.authz.clone(),
            nodes.clone(),
        ));
        services.search = Arc::new(PgSearch::new(pool.clone(), services.authz.clone(), nodes));
        services.audit = Arc::new(PgAuditLog::new(pool.clone()));
        services.sharing = Arc::new(
            PgSharingStore::new(pool.clone(), services.authz.clone(), services.nodes.clone())
                .with_freshness(services.freshness.clone()),
        );
        // The content store writes the `nodes` rows of files in its own transactions, so it
        // comes after the Postgres node store. Its worker is the maintenance job (upload expiry,
        // version retention, chunk garbage collection).
        workers.add(
            install_postgres(&mut services, pool.clone(), &ContentSettings::from_env())
                .context("set up the content store")?,
        );
        tracing::info!("stores: Postgres");
    }
    // The identity, tenants and agents area: token key, OIDC, mail, plans, Postgres stores. It
    // takes `services.authz`, so it runs after the engine is chosen.
    install(&mut services, identity, pool.clone()).context("set up the identity area")?;
    let cursor_key = services
        .tokens
        .derive_key(ruum_core::paging::CURSOR_KEY_PURPOSE);
    services.nodes.set_cursor_key(cursor_key);
    services.sharing.set_cursor_key(cursor_key);
    services.tags.set_cursor_key(cursor_key);
    services.search.set_cursor_key(cursor_key);
    install_databases(&mut services, pool.clone(), &handles).await?;
    // The workload key before the apps area: node22 instances get tokens it signs (card I6-13).
    let token_settings = crate::config::WorkloadTokenSettings::from_env();
    services.workload_tokens = workload_tokens(&identity.public_url, &token_settings)?;
    services.app_user_tokens = app_user_tokens(&token_settings)?;
    services.app_keys = app_keys(
        &identity.public_url,
        &token_settings,
        services.app_user_tokens.as_deref(),
    )?;
    install_apps(&mut services, pool.clone(), &handles, role, &mut workers)?;
    install_issues(&mut services, pool.clone(), &handles)?;
    // The setups of `instantiateTemplate` (card L-2): `template_setups` with a pool.
    if let Some(pool) = &pool {
        services.template_setups =
            Arc::new(ruum_core::templates::setup::PgSetupStore::new(pool.clone()));
        ruum_core::publication::install_postgres(&mut services, pool.clone());
        // The visitor buckets are keyed with a secret derived from the signing key (set up by
        // `install` above), the same on every replica.
        let visitor_key = services
            .tokens
            .derive_key(ruum_core::databases::query::PUBLIC_QUERY_VISITOR_KEY_PURPOSE);
        services.public_query_limiter = Arc::new(
            ruum_core::databases::query::PgPublicQueryLimiter::new(pool.clone(), visitor_key),
        );
    } else {
        ruum_core::publication::install_memory(&mut services, &handles);
    }
    install_jobs(&mut services, pool.clone())?;
    install_telemetry(&mut services, pool)?;
    install_templates(&mut services, &crate::config::GallerySettings::from_env()?)?;
    // The owner of an app whose lost image cannot be rebuilt gets an issue (card APP-HEAL),
    // once the services are complete.
    services
        .apps
        .set_image_loss_notice(Arc::new(ruum_core::apps::image_heal::IssueNotice::new(
            services.clone(),
        )));
    // The owner of an app whose publish was cut off after its migrations gets one too (card
    // PUBLISH-2).
    services.apps.set_cut_release_notice(Arc::new(
        ruum_core::apps::deployments::runs::CutReleaseIssues::new(services.clone()),
    ));
    Ok((services, workers))
}

/// The SpiceDB engine of a server start. It writes the contract schema, but never over the schema
/// of a newer release (card OPS-9, RELIABILITY-5).
pub async fn spicedb_engine(
    pool: &sqlx::PgPool,
    cfg: SpiceDbConfig,
) -> anyhow::Result<SpiceDbAuthz> {
    let engine = SpiceDbAuthz::new(cfg).context("set up the SpiceDB client")?;
    let wrote = schema_version::write_unless_newer(
        pool,
        &engine,
        schema_version::CONTRACT_SCHEMA_VERSION,
        CONTRACT_SCHEMA,
    )
    .await
    .context("connect to SpiceDB and write the schema")?;
    if let schema_version::SchemaWrite::KeptNewer(newer) = wrote {
        tracing::warn!(
            newer,
            own = schema_version::CONTRACT_SCHEMA_VERSION,
            "SpiceDB holds the permission schema of a newer release; it stays"
        );
    }
    Ok(engine)
}

/// The scheduled jobs of apps (card R-5): on when `RUUM_RUNTIME_JOBS_TOKEN_FILE` names the
/// scheduler's credential (the same file as in the runtime API). Off without it: the scheduler's
/// routes refuse, and so does a deployment with `jobs`.
pub fn install_jobs(services: &mut Services, pool: Option<sqlx::PgPool>) -> anyhow::Result<()> {
    use ruum_core::apps::jobs::{AppJobs, store, token_from_file};
    const NAME: &str = "RUUM_RUNTIME_JOBS_TOKEN_FILE";
    let Some(path) = std::env::var(NAME).ok().filter(|v| !v.trim().is_empty()) else {
        return Ok(());
    };
    let token = token_from_file(std::path::Path::new(path.trim()))
        .map_err(|e| anyhow::anyhow!("{NAME}: {e}"))?;
    let store: Arc<dyn store::JobStore> = match pool {
        Some(pool) => Arc::new(store::PgJobStore::new(pool)),
        None => Arc::new(store::MemoryJobStore::default()),
    };
    let jobs = AppJobs::new(store, token)
        .ok_or_else(|| anyhow::anyhow!("{NAME}: the credential is too short"))?;
    services.set_app_jobs(jobs);
    tracing::info!("scheduled jobs of apps: on");
    Ok(())
}

/// The issues area (card X-1): the provider `ruum.issue` over the Postgres store with a pool;
/// the memory store over the memory node, typed-node and journal stores without one. Runs after
/// the apps area (the purge of an app clears the app link of its issues).
pub fn install_issues(
    services: &mut Services,
    pool: Option<sqlx::PgPool>,
    handles: &MemoryHandles,
) -> anyhow::Result<()> {
    let parts = match pool {
        Some(pool) => ruum_core::issues::IssueParts::postgres(pool),
        None => ruum_core::issues::IssueParts {
            store: Arc::new(ruum_core::issues::memory::MemoryIssueStore::new(
                handles.nodes.clone(),
                handles.typed.clone(),
                handles.journal.clone(),
            )),
        },
    };
    ruum_core::issues::install(services, parts).context("set up the issues area")
}

/// The gallery of templates (card L-1): the directory of `RUUM_GALLERY_DIR`, loaded once
/// (`ruum_core::templates::DirTemplateSource`). A template that fails its checks stops the
/// start unless `RUUM_GALLERY_STRICT=false`.
pub fn install_templates(
    services: &mut Services,
    settings: &crate::config::GallerySettings,
) -> anyhow::Result<()> {
    use ruum_core::templates::{DirTemplateSource, LoadOptions, TemplateService};
    let opts = LoadOptions {
        strict: settings.strict,
        ..LoadOptions::default()
    };
    let gallery = DirTemplateSource::load(&settings.dir, &opts)
        .with_context(|| format!("load the gallery of {}", settings.dir.display()))?;
    tracing::info!(
        dir = %settings.dir.display(),
        templates = ruum_core::templates::TemplateSource::templates(&gallery).len(),
        "gallery loaded"
    );
    services.templates = Arc::new(TemplateService::new(Arc::new(gallery)));
    Ok(())
}

/// The telemetry of the services (card O-2): the classes over `telemetry_fields` with a pool
/// (the memory store without), and the store that the read operations use: the real store
/// (Loki, Mimir, Tempo) when `RUUM_LOKI_URL`, `RUUM_MIMIR_URL` and `RUUM_TEMPO_URL` are all
/// set, else the memory store (no records: the reads answer empty pages). The telemetry role
/// (`RUUM_TELEMETRY=on`, `telemetry.rs`) writes through the same classes. Runs after the apps
/// area (deployments write their privacy file's suggestions into it).
pub fn install_telemetry(
    services: &mut Services,
    pool: Option<sqlx::PgPool>,
) -> anyhow::Result<()> {
    use ruum_core::telemetry::lgtm::{LgtmConfig, LgtmStore};
    use ruum_core::telemetry::{TelemetryStore, classes, source};
    let var = |n: &str| std::env::var(n).ok().filter(|v| !v.trim().is_empty());
    let store: Arc<dyn TelemetryStore> = match (
        var("RUUM_LOKI_URL"),
        var("RUUM_MIMIR_URL"),
        var("RUUM_TEMPO_URL"),
    ) {
        (Some(loki_url), Some(mimir_url), Some(tempo_url)) => {
            let collector_token = match var("RUUM_TELEMETRY_COLLECTOR_TOKEN_FILE") {
                Some(path) => {
                    let raw = std::fs::read_to_string(&path).with_context(|| {
                        "read the file of RUUM_TELEMETRY_COLLECTOR_TOKEN_FILE".to_owned()
                    })?;
                    ruum_core::runtime::SecretValue::new(raw.trim().to_owned())
                }
                None => ruum_core::runtime::SecretValue::new(String::new()),
            };
            tracing::info!("telemetry reads: Loki, Mimir and Tempo");
            Arc::new(
                LgtmStore::new(LgtmConfig {
                    collector_url: var("RUUM_TELEMETRY_COLLECTOR_URL")
                        .unwrap_or_else(|| "http://127.0.0.1:4318".into()),
                    loki_url,
                    mimir_url,
                    tempo_url,
                    collector_token,
                    timeout: Duration::from_secs(30),
                })
                .context("set up the telemetry read store")?,
            )
        }
        _ => {
            tracing::info!(
                "telemetry reads: the memory store (RUUM_LOKI_URL, RUUM_MIMIR_URL or RUUM_TEMPO_URL is not set)"
            );
            services.telemetry.store().clone()
        }
    };
    let fields: Arc<dyn classes::TelemetryFieldStore> = match pool.clone() {
        Some(pool) => Arc::new(classes::PgFieldStore::new(pool)),
        None => services.telemetry.fields().clone(),
    };
    ruum_core::telemetry::query::install_with_pool(services, store, fields, pool);
    if let Some(path) = var("RUUM_GATEWAY_TELEMETRY_TOKEN_FILE") {
        let auth = source::BrowserSourceAuthenticator::from_file(std::path::Path::new(&path))
            .map_err(|e| anyhow::anyhow!("RUUM_GATEWAY_TELEMETRY_TOKEN_FILE: {e}"))?;
        services.telemetry.set_browser_auth(Arc::new(auth));
        tracing::info!("browser telemetry source: configured");
    }
    Ok(())
}

/// The database area of the server (see the module docs). Runs after the node, tenant and
/// authz stores are chosen.
pub async fn install_databases(
    services: &mut Services,
    pool: Option<sqlx::PgPool>,
    handles: &MemoryHandles,
) -> anyhow::Result<()> {
    let mut engines = Engines::none();
    let cluster = PostgresConfig::from_env();
    let wrapper = choose_kek(
        wrapper_from_env(),
        kek_configured(),
        pool.is_some(),
        cluster.is_some(),
    )?;
    if let Some(config) = cluster {
        let engine = PostgresEngine::connect(config)
            .await
            .context("connect to the data cluster (RUUM_DBHOST_URL)")?;
        engines.postgres = Some(Arc::new(engine));
        tracing::info!("database engine: postgres on the data cluster");
    } else {
        tracing::warn!(
            "RUUM_DBHOST_URL is not set; createDatabase answers 422 (no database cluster)"
        );
    }
    let parts = match pool {
        Some(pool) => DatabaseParts {
            engines,
            keys: Arc::new(TenantKeys::new(
                Arc::new(PgTenantKeyStore::new(pool.clone())),
                wrapper,
            )),
            store: Arc::new(PgDatabaseStore::new(pool.clone())),
            typed: Arc::new(PgTypedNodeStore::new(pool.clone())),
            columns: Arc::new(databases::classes::postgres::PgColumnStore::new(
                pool.clone(),
            )),
            // The lens rules of Q-2 (Postgres) and Q-3 (SQLite) register here.
            masking: Arc::new(ruum_core::privacy::AllMaskingRules::new(vec![])),
            grants: Arc::new(databases::access::grants::PgGrantStore::new(pool.clone())),
            queries: Arc::new(databases::query::PgQueryLog::new(pool)),
        },
        None => DatabaseParts {
            engines,
            keys: Arc::new(TenantKeys::new(
                Arc::new(MemoryTenantKeyStore::new()),
                wrapper,
            )),
            store: handles.databases.clone(),
            typed: handles.typed.clone(),
            // The column store of the database store: a branch writes both under one lock.
            columns: handles.databases.columns(),
            masking: Arc::new(ruum_core::privacy::AllMaskingRules::new(vec![])),
            grants: Arc::new(databases::access::grants::MemoryGrantStore::new(
                handles.nodes.clone(),
                handles.journal.clone(),
                handles.typed.clone(),
                handles.databases.clone(),
            )),
            queries: Arc::new(databases::query::MemoryQueryLog::new()),
        },
    };
    databases::install(services, parts).context("set up the database area")?;
    Ok(())
}

/// Whether the environment names a key-encryption key (`RUUM_OPENBAO_ADDR` or
/// `RUUM_LOCAL_KEK_FILE`, not empty). Only the names are read here, never the key.
fn kek_configured() -> bool {
    use ruum_core::privacy::keys::{LOCAL_KEK_FILE_ENV, OPENBAO_ADDR_ENV};
    [OPENBAO_ADDR_ENV, LOCAL_KEK_FILE_ENV]
        .iter()
        .any(|n| std::env::var(n).is_ok_and(|v| !v.is_empty()))
}

/// The key-encryption key (KEK) of the tenant keys. Tenant pseudonym keys (card Q-4, table
/// `tenant_keys`) are made on first use by many paths, not only by databases: the gateway's app
/// sign-in (pairwise subjects), the runtime API (holders, token exchange, delegations), the
/// telemetry pipeline and its reads, and the database area. So:
/// - a KEK that is set must open, whatever else is set;
/// - with a durable key store (`DATABASE_URL`) or a data cluster (`RUUM_DBHOST_URL`) there must
///   be a KEK: a random KEK per process wraps keys that another replica, or this one after a
///   restart, can never unwrap;
/// - only the memory store (laptop or tests: every key dies with the process) gets a random KEK.
///
/// The errors name the settings, never a key.
fn choose_kek(
    from_env: ruum_core::Result<Arc<dyn ruum_core::privacy::keys::KeyWrapper>>,
    configured: bool,
    durable_store: bool,
    data_cluster: bool,
) -> anyhow::Result<Arc<dyn ruum_core::privacy::keys::KeyWrapper>> {
    match from_env {
        Ok(w) => Ok(w),
        Err(e) if configured => Err(anyhow::anyhow!("the key-encryption key does not open: {e}")),
        Err(e) if data_cluster => Err(anyhow::anyhow!(
            "RUUM_DBHOST_URL is set but there is no key-encryption key: {e}"
        )),
        Err(e) if durable_store => Err(anyhow::anyhow!(
            "DATABASE_URL is set (tenant keys are stored in Postgres) but there is no \
             key-encryption key: {e}. A random KEK per process would make the stored tenant \
             keys unreadable on the other replicas and after a restart"
        )),
        Err(_) => {
            tracing::warn!(
                "NO KEY-ENCRYPTION KEY: the tenant keys use a random KEK of this process and live \
                 in memory only (no DATABASE_URL); never run a deploy like this. Set \
                 RUUM_LOCAL_KEK_FILE or RUUM_OPENBAO_ADDR"
            );
            Ok(databases::throwaway_kek())
        }
    }
}

/// The apps area of the server (card W-1): the provider `ruum.webapp` next to `ruum.database`
/// in the shared registry, over the Postgres store with a pool, the memory store without.
/// Runs after the database area.
pub fn install_apps(
    services: &mut Services,
    pool: Option<sqlx::PgPool>,
    handles: &MemoryHandles,
    role: Role,
    workers: &mut Workers,
) -> anyhow::Result<()> {
    let ledger_pool = pool.clone();
    let mut parts = match pool {
        Some(pool) => ruum_core::apps::AppParts::postgres(pool),
        None => {
            let mut p = ruum_core::apps::AppParts::memory(Some(handles.journal.clone()));
            p.config = ruum_core::apps::AppConfig::from_env();
            p
        }
    };
    // The workspace limits on running sandboxes and builds (card LIM-1): a bad value stops the
    // start.
    let limits = ruum_core::apps::limits::WorkspaceLimits::from_lookup(|k| std::env::var(k).ok())
        .map_err(|e| anyhow::anyhow!(e))?;
    parts.config.limits = limits.clone();
    // Static sites (card W-2s) go to a bucket of their own when there is S3 (decision 0008-4).
    if let Some(s3) = ruum_core::blobs::object::S3Settings::from_env() {
        parts.sites = static_sites(
            &s3,
            ruum_core::blobs::object::S3Settings::static_bucket_from_env().as_deref(),
        )?;
    }
    // The runtime driver: the in-memory one, or pods in gVisor (backlog I6-1). The Docker driver
    // of the laptop is card I-4's.
    let runtime_settings = crate::config::RuntimeSettings::from_env()?;
    let kube = kube_driver(
        &runtime_settings,
        ledger_pool,
        parts.metering.meter.clone(),
        role,
    )?;
    if let Some(k) = &kube {
        workers.own.push(Box::pin(k.sweeps()));
        parts.runtime = k.clone();
    }
    let metering = parts.metering.clone();
    ruum_core::apps::install(services, parts).context("set up the apps area")?;
    // The stored usage (card I-8): the egress counters too. The process starts its one loop
    // (`UsageService::run` in the server, `run_flusher` in the telemetry role).
    if let Some(egress) = egress_usage(&runtime_settings)? {
        services.usage = Arc::new(
            ruum_core::usage::UsageService::new(metering, services.apps.clone())
                .with_egress(egress),
        );
    }
    // The start of a preview and the start before a release ask the same rule as a visit.
    services.apps.set_run_gate(services.run_gate());
    // Custom domains (card W-5): real DNS resolver for the background verifier worker.
    services.apps.set_domain_resolver(Arc::new(
        ruum_core::apps::domains::resolver::DnsDomainResolver::from_env(),
    ));
    if services.apps.custom_domains_enabled() {
        tracing::info!(
            cname = %services.apps.deps().config.custom_domains.cname_target,
            "custom domains are enabled (RUUM_APPS_CUSTOM_DOMAINS)"
        );
    }
    if services.apps.reclaim_old_versions() {
        tracing::info!("old app version reclamation is enabled (RUUM_APP_VERSION_RECLAIM)");
    }
    if services.apps.tombstone_erase() {
        tracing::info!(
            "tombstone-backed purged app image erasure is enabled (RUUM_APP_TOMBSTONE_ERASE)"
        );
    }
    if services.apps.delete_legacy_static() {
        tracing::info!(
            "legacy static site deletion from the blob bucket is enabled (RUUM_STATIC_DELETE_LEGACY)"
        );
    }
    if services.apps.events_enabled() {
        tracing::warn!(
            "events between apps are on (RUUM_APP_EVENTS): apps can publish, and nothing delivers yet"
        );
    }
    if let Some(k) = kube {
        // node22 deployments (card I6-13): only with the Kubernetes builder, whose images the
        // driver runs from the same registry.
        // The quota, the sweep and the erasure of app images (card REG-CAP) come first:
        // without them node22 deployments stay off (fail closed: unbounded images would fill
        // the registry for every tenant).
        // With the Kubernetes runtime the registry may hold app images (also of an earlier
        // start, with the builder on): an app purge then waits for the sweep user instead of
        // dropping the rows that name them, also while the builder is off (Kimi re-review of
        // REG-CAP, finding 1). Apps without image rows are purged as before.
        services.apps.require_image_registry();
        let builder = BUILDER.get().filter(|b| {
            if b.images.is_none() {
                tracing::error!(
                    "node22 deployments stay off: RUUM_BUILD_SWEEP_USER and RUUM_BUILD_SWEEP_PASSWORD_FILE are not set (card REG-CAP, the sweep and the quota of app images)"
                );
            }
            b.images.is_some()
        });
        if let Some(b) = builder {
            if let Some(images) = &b.images {
                // The room of a build follows RUUM_BUILD_OUTPUT_MAX; the builds between their
                // room check and their push follow RUUM_BUILD_MAX_PARALLEL.
                services.apps.set_image_registry(
                    images.clone(),
                    ruum_core::apps::image_gc::ImageRoom::for_output(b.output_max)
                        .with_pushes(b.max_parallel),
                );
            }
            services
                .apps
                .set_node22(ruum_core::apps::deployments::node22::Node22 {
                    builder: b.builder.clone(),
                    // The build pod's CPU and memory of RUUM_BUILD_CPU_MILLIS and
                    // RUUM_BUILD_MEMORY_MIB; the rest are the defaults.
                    settings: b.node22.clone(),
                    tokens: services.workload_tokens.clone(),
                });
            if services.workload_tokens.is_none() {
                tracing::warn!(
                    "node22 deployments without a workload key: each instance gets a random workload token, which the runtime API refuses"
                );
            }
            workers.add(sweep_builds(b.builder.clone()));
            workers.add(mirror_base(b.builder.clone()));
            tracing::info!("node22 deployments: the Kubernetes builder (card I6-13)");
        }
        // The workspace limit counts an instance until its idle time has passed (card LIM-1).
        let idle = BUILDER.get().map_or_else(
            || ruum_core::apps::deployments::node22::Node22Settings::default().idle_timeout,
            |b| b.node22.idle_timeout,
        );
        // Each run's workload token (card RT-TOKEN): a fresh one at every launch, and a new one
        // when the sandbox supervisor asks once the current one is 5 minutes old, only while the
        // deployment serves. Without a workload key the runs keep the spec's random token.
        if let Some(issuer) = &services.workload_tokens {
            k.set_run_tokens(Arc::new(ruum_core::apps::sandboxes::ServingRunTokens::new(
                services.run_gate(),
                issuer.clone(),
            )));
        }
        // The public keys that check a visitor, as a file in every sandbox (card APP-KEYS).
        match &services.app_keys {
            Some(keys) => {
                k.set_app_keys(keys.clone());
            }
            None => tracing::warn!(
                "the sandboxes get no app-token key set (neither RUUM_APP_USER_TOKEN_KEY_FILE nor RUUM_APP_USER_PUBLISHED_JWKS_FILE): an app cannot check its visitor"
            ),
        }
        // The runtime API's caller network check asks the driver's record of its pods'
        // addresses (card RT-GATE, the core's internal route `peer`).
        services.runtime_peers = Some(k.clone() as Arc<dyn ruum_core::runtime::PeerBook>);
        let directory = sandbox_directory(services, k)
            .with_spec_maker(services.apps.spec_maker())
            // Instances that started before a change of their app's secrets stop (card W-4).
            .with_secret_changes(services.apps.secret_changes())
            // Instances are replaced before their database password ends (card DB-RENEW).
            .with_renewal(
                ruum_core::apps::renewal::RenewalAges::for_lifetime(
                    ruum_core::databases::app_roles::MAX_CREDENTIAL_LIFETIME,
                ),
                services.apps.holds_database_password(),
            )
            // A start that finds the image of a release gone rebuilds it (card APP-HEAL).
            .with_image_lost(services.apps.image_lost_hook())
            .with_limit(ruum_core::apps::sandboxes::SandboxLimit::new(
                limits.sandboxes,
                idle,
            ));
        // Instances of retired deployments stop (card I6-13; Kimi I6-13, finding 1; card LR-4).
        workers.add(
            directory
                .clone()
                .run_sweeper(SANDBOX_SWEEP_EVERY, services.apps.rounds()),
        );
        let always_on = std::env::var("RUUM_APPS_ALWAYS_ON").ok();
        if let Some(keeper) = keeper(services, &directory, idle, always_on.as_deref()) {
            tracing::info!("always-on apps: the keeper is on (card LR-5a)");
            workers.add(keeper.run());
        }
        let start_check = std::env::var("RUUM_APP_START_CHECK").ok();
        if start_check
            .as_deref()
            .is_some_and(ruum_core::apps::domains::parse_switch)
        {
            tracing::info!("the start check after a publish is on (card W-3f1)");
            services.apps.set_start_checks(true);
        }
        let directory = Arc::new(directory);
        services.apps.set_sandbox_release_notice(directory.clone());
        services.sandboxes = Some(directory);
    }
    workers.add(services.apps.clone().run_sweeper(PREVIEW_SWEEP_EVERY));
    Ok(())
}

/// The Kubernetes runtime driver of `settings` (backlog I6-1), or `None` for the in-memory
/// driver. It makes no API call here and starts no sweep (`KubeDriver::sweeps`).
pub fn kube_driver(
    settings: &crate::config::RuntimeSettings,
    pool: Option<sqlx::PgPool>,
    usage: Arc<dyn ruum_core::runtime::RuntimeUsageSink>,
    role: Role,
) -> anyhow::Result<Option<Arc<ruum_runtime::KubeDriver>>> {
    use ruum_core::runtime::{Route, SecretValue};
    use ruum_runtime::{KubeConfig, SharedService};
    let crate::config::RuntimeSettings::Kubernetes(k) = settings else {
        return Ok(None);
    };
    let mut cfg = KubeConfig::new(&k.api_url, &k.namespace, &k.runtime_class);
    cfg.token_file = k.token_file.clone();
    cfg.ca_file = k.ca_file.clone();
    cfg.registry = k.registry.clone();
    cfg.split_log_streams = k.split_log_streams;
    cfg.ephemeral_storage = k.ephemeral_storage;
    // The sandbox supervisor (backlog I6-20, S-89): the record key, the pinned image, the
    // listener as the sandboxes reach it. The settings refuse a plain node network.
    let key = read_file("RUUM_KUBE_RECORD_KEY_FILE", &k.record_key_file)?;
    cfg.record_key = Some(
        ruum_runtime::kube::RecordKey::from_hex(&key)
            .map_err(|e| anyhow::anyhow!("RUUM_KUBE_RECORD_KEY_FILE: {e}"))?,
    );
    cfg.supervisor_image = k.supervisor_image.clone();
    cfg.supervisor_address = k.supervisor_service.0.clone();
    cfg.supervisor_port = k.supervisor_service.1;
    // TLS with a pinned certificate (backlog I620-2), or plain HTTP over an encrypted node
    // network (the setting says which; one of them is required).
    cfg.supervisor_tls = k.supervisor_tls;
    cfg.network_encrypted = !k.supervisor_tls;
    let tls = match (k.supervisor_tls, &cfg.record_key) {
        (true, Some(key)) => Some(crate::supervisor::tls_acceptor(
            &ruum_runtime::kube::tls::SupervisorTls::derive(key)
                .map_err(|e| anyhow::anyhow!("the supervisor listener's TLS: {e}"))?,
        )?),
        _ => None,
    };
    cfg.node_arch = k.node_arch.clone();
    cfg.runtime_class_overhead = k.runtime_class_overhead.clone();
    cfg.priority_class =
        k.priority_class
            .clone()
            .map(|(class, value, preemption)| ruum_runtime::PodPriority {
                class,
                value,
                preemption,
            });
    cfg.start_deadline = std::time::Duration::from_secs(k.start_deadline_secs);
    if let Some((host, port)) = &k.egress_proxy {
        cfg.routes.insert(
            Route::EgressProxy,
            SharedService {
                address: host.clone(),
                alias: "ruum-egress".to_owned(),
                port: *port,
            },
        );
    }
    // The internal gateway at `ruum.internal` (card RT-DEPLOY, backlog T-253): the runtime API's
    // Service. Sandboxes have no DNS, so the driver writes its address into their /etc/hosts.
    if let Some((host, port)) = &k.internal_gateway {
        cfg.routes.insert(
            Route::InternalGateway,
            SharedService {
                address: host.clone(),
                alias: "ruum.internal".to_owned(),
                port: *port,
            },
        );
    }
    // The database pooler (card DATA-STG): the way of an app to its bound databases.
    if let Some((host, port)) = &k.pooler {
        cfg.routes.insert(
            Route::Pooler,
            SharedService {
                address: host.clone(),
                alias: ruum_core::runtime::POOLER_ALIAS.to_owned(),
                port: *port,
            },
        );
    }
    if let Some(file) = &k.pooler_ca_file {
        let ca = read_file("RUUM_KUBE_POOLER_CA_FILE", file)?;
        anyhow::ensure!(
            ca.contains("-----BEGIN CERTIFICATE-----") && !ca.contains("PRIVATE KEY"),
            "RUUM_KUBE_POOLER_CA_FILE is not a certificate in PEM form alone"
        );
        cfg.pooler_ca = Some(ca);
    }
    let egress = egress_registry(k)?;
    if k.registry.is_none() {
        tracing::warn!(
            "the runtime driver has no registry (RUUM_REGISTRY): every app image is image_not_found"
        );
    }
    // With the builder (card I6-13) the driver checks app images at the cluster registry with
    // the builder's credential (no anonymous access there); the nodes pull by `RUUM_REGISTRY`.
    let push_password = match &k.builder {
        Some(b) => {
            let password = read_file("RUUM_BUILD_PUSH_PASSWORD_FILE", &b.push_password_file)?;
            let password = SecretValue::new(password.trim_end_matches(['\r', '\n']));
            cfg.registry_url = Some(b.registry_url.clone());
            cfg.registry_credential = Some((b.push_user.clone(), password.clone()));
            Some(password)
        }
        None => None,
    };
    // The anti-rollback ledger that every server replica shares (backlog I620-9): the platform
    // database. A process without one would keep the marks to itself, so it does not start.
    let pool = pool.context(
        "RUUM_RUNTIME_DRIVER=kubernetes needs the platform database (DATABASE_URL): the seal ledger of the sandbox launches is shared by every server replica (backlog I620-9)",
    )?;
    let driver = Arc::new(ruum_runtime::KubeDriver::unswept(
        cfg,
        egress.clone(),
        usage.clone(),
        Arc::new(crate::seal_ledger::PgSealLedger::new(pool)),
    )?);
    tracing::info!(
        namespace = %k.namespace,
        runtime_class = %k.runtime_class,
        "runtime driver: Kubernetes (backlog I6-1)"
    );
    // The node22 builder on Kubernetes (card I6-13), with the build channel of this process.
    if let Some(b) = &k.builder {
        let password = push_password
            .clone()
            .context("the builder's push password")?;
        let (mut bc, identity) = builder_config(k, b, &key, password)?;
        let mut listen = b.channel_listen;
        bc.channel_port = channel_port(role, bc.channel_port);
        listen.set_port(channel_port(role, listen.port()));
        let output_max = bc.output_max;
        let max_parallel = u32::try_from(bc.max_parallel).unwrap_or(u32::MAX);
        let builder = Arc::new(
            ruum_runtime::builder::kube::KubeBuilder::new(bc, usage, egress.clone())
                .map_err(|e| anyhow::anyhow!("the Kubernetes builder: {e}"))?,
        );
        // The registry user of the sweep of app images (card REG-CAP): read and delete of app
        // images only. Without it node22 deployments stay off (see `install_apps`).
        // A missing password file (the chart mounts its Secret as optional) keeps node22 off
        // too; any other read error stops the start.
        let images = match &b.sweep {
            Some((user, file)) => match std::fs::read_to_string(file) {
                Ok(password) => {
                    let password =
                        SecretValue::new(password.trim_end_matches(['\r', '\n']).to_owned());
                    Some(Arc::new(
                        ruum_runtime::images::RegistryImages::new(&b.registry_url, user, password)
                            .map_err(|e| anyhow::anyhow!("the registry of app images: {e}"))?,
                    ))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tracing::error!(
                        file = %file.display(),
                        "the password file of the sweep of app images is missing"
                    );
                    None
                }
                Err(e) => {
                    return Err(anyhow::Error::new(e)
                        .context("cannot read the file of RUUM_BUILD_SWEEP_PASSWORD_FILE"));
                }
            },
            None => None,
        };
        let _ = BUILDER.set(BuildChannel {
            builder,
            listen,
            tls: crate::supervisor::tls_acceptor(&identity)?,
            node22: b.node22(),
            images,
            output_max,
            max_parallel,
        });
    }
    // The supervisor listener of this process serves this driver (main.rs starts it).
    let _ = SUPERVISOR.set(Supervisor {
        driver: driver.clone(),
        listen: k.supervisor_listen,
        tls,
    });
    Ok(Some(driver))
}

/// The Kubernetes driver, the address of its supervisor listener (backlog S-89) and its TLS
/// acceptor (backlog I620-2; `None`: plain HTTP over an encrypted node network).
pub struct Supervisor {
    pub driver: Arc<ruum_runtime::KubeDriver>,
    pub listen: std::net::SocketAddr,
    pub tls: Option<tokio_rustls::TlsAcceptor>,
}

/// Set once by [`kube_driver`]; `main` serves [`crate::supervisor::router`] on it.
pub static SUPERVISOR: std::sync::OnceLock<Supervisor> = std::sync::OnceLock::new();

/// The Kubernetes builder (card I6-13), the address of its build channel and the channel's TLS
/// acceptor (the supervisor listener's identity).
pub struct BuildChannel {
    pub builder: Arc<ruum_runtime::builder::kube::KubeBuilder>,
    pub listen: std::net::SocketAddr,
    pub tls: tokio_rustls::TlsAcceptor,
    /// The settings of node22 deployments with this builder (the build pod's CPU and memory).
    pub node22: ruum_core::apps::deployments::node22::Node22Settings,
    /// The app images of the registry for their sweep, quota and erasure (card REG-CAP);
    /// `None` without `RUUM_BUILD_SWEEP_USER`.
    pub images: Option<Arc<ruum_runtime::images::RegistryImages>>,
    /// The largest output of a build (`RUUM_BUILD_OUTPUT_MAX`), for the room of a build.
    pub output_max: u64,
    /// The builds this builder runs at once (`RUUM_BUILD_MAX_PARALLEL`), for the builds
    /// between their room check and their push (`ImageRoom::pushes`).
    pub max_parallel: u32,
}

/// Set once by [`kube_driver`] with `RUUM_BUILDER=kubernetes`; `main` serves
/// [`crate::build_channel::router`] on it.
pub static BUILDER: std::sync::OnceLock<BuildChannel> = std::sync::OnceLock::new();

/// How often the sandbox directory stops the instances of retired deployments.
const SANDBOX_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// How often the build pods that a stopped server process left behind are deleted, and how
/// old they must be (longer than any build's timeout).
const BUILD_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(600);
const BUILD_SWEEP_AGE: std::time::Duration = std::time::Duration::from_secs(2 * 3600);

async fn sweep_builds(builder: Arc<ruum_runtime::builder::kube::KubeBuilder>) {
    let mut every = tokio::time::interval(BUILD_SWEEP_EVERY);
    loop {
        every.tick().await;
        match builder.sweep(BUILD_SWEEP_AGE).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(target: "ruum::runtime", deleted = n, "old build pods deleted"),
            Err(e) => {
                tracing::warn!(target: "ruum::runtime", code = e.code(), "the sweep of build pods failed")
            }
        }
    }
}

/// Copies the node22 base image into the cluster registry once (P-84), trying again every
/// minute while the registry or Docker Hub cannot be reached. Builds fail until it is there.
async fn mirror_base(builder: Arc<ruum_runtime::builder::kube::KubeBuilder>) {
    loop {
        match builder
            .mirror_base(
                "https://registry-1.docker.io",
                "https://auth.docker.io/token",
            )
            .await
        {
            Ok(true) => {
                tracing::info!(target: "ruum::runtime", "the node22 base image is mirrored into the cluster registry");
                return;
            }
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(target: "ruum::runtime", error = %e, "the node22 base image is not in the cluster registry yet; trying again in a minute")
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

/// The record key of the driver's settings (the build channel derives its TLS identity from it).
fn cfg_record_key(hex: &str) -> anyhow::Result<ruum_runtime::kube::RecordKey> {
    ruum_runtime::kube::RecordKey::from_hex(hex)
        .map_err(|e| anyhow::anyhow!("RUUM_KUBE_RECORD_KEY_FILE: {e}"))
}

/// The keeper of always-on apps, when the setting `RUUM_APPS_ALWAYS_ON` is `on` (card LR-5a; off by
/// default). `idle`: the idle time of the instances.
fn keeper(
    services: &Services,
    directory: &ruum_core::apps::sandboxes::SandboxDirectory,
    idle: std::time::Duration,
    setting: Option<&str>,
) -> Option<ruum_core::apps::keeper::Keeper> {
    use ruum_core::apps::keeper::{Keeper, KeeperSettings};
    // An app may ask for it only where a keeper runs (card LR-5b).
    services
        .apps
        .set_always_on(setting.is_some_and(ruum_core::apps::domains::parse_switch));
    setting
        .is_some_and(ruum_core::apps::domains::parse_switch)
        .then(|| {
            Keeper::new(
                directory.clone(),
                services.apps.always_on_plans(),
                KeeperSettings::for_idle(idle),
                services.apps.rounds(),
            )
        })
}

/// The sandbox directory over the Kubernetes driver: the gateway reaches a running pod at its
/// address and the service port (the driver's last status of it). No spec maker yet: nothing
/// starts a deployment's instance from a visit until the deploy pipeline builds node22 apps.
pub fn sandbox_directory(
    services: &Services,
    driver: Arc<ruum_runtime::KubeDriver>,
) -> ruum_core::apps::sandboxes::SandboxDirectory {
    use ruum_core::apps::sandboxes::{Locator, SandboxDirectory, Upstream};
    let locate = driver.clone();
    let locator: Locator = Arc::new(move |st: &ruum_core::runtime::InstanceStatus| {
        locate
            .upstream(st.id)
            .map(|(host, port)| Upstream { host, port })
    });
    SandboxDirectory::new(services.run_gate(), driver, locator)
}

/// The static sites over S3 (decision 0008-4). With `static_bucket` (`RUUM_STATIC_S3_BUCKET`):
/// that bucket, with the endpoint and the key of the blob store; the core signs the gateway's
/// short-lived read links with that key, and the objects that an earlier release wrote into the
/// blob bucket are copied over ([`ruum_core::apps::static_site::StaticSites::migrate_legacy`];
/// until a site is copied, its links point into the blob bucket). The
/// static bucket must not be the blob bucket. Without it (a laptop stack set up before the
/// static bucket existed), the sites stay in the blob bucket, and the gateway still gets only
/// signed links, never a key.
pub fn static_sites(
    s3: &ruum_core::blobs::object::S3Settings,
    static_bucket: Option<&str>,
) -> anyhow::Result<ruum_core::apps::static_site::StaticSites> {
    use ruum_core::apps::static_site::StaticSites;
    let Some(bucket) = static_bucket else {
        tracing::warn!(
            "RUUM_STATIC_S3_BUCKET is not set: static sites stay in the blob bucket (decision \
             0008-4 wants a bucket of their own)"
        );
        let store = Arc::new(
            s3.build()
                .context("set up the object store of static sites")?,
        );
        return Ok(StaticSites::new(store.clone()).with_links(store));
    };
    if bucket == s3.bucket {
        anyhow::bail!(
            "RUUM_STATIC_S3_BUCKET must not be the blob bucket RUUM_S3_BUCKET (decision 0008-4)"
        );
    }
    let store = Arc::new(
        s3.with_bucket(bucket)
            .build()
            .context("set up the object store of static sites")?,
    );
    let blobs = s3
        .build()
        .context("set up the blob bucket for the move of static sites")?;
    tracing::info!(
        bucket,
        "static sites: a bucket of their own (decision 0008-4)"
    );
    let blobs = Arc::new(blobs);
    Ok(StaticSites::new(store.clone())
        .with_links(store)
        .with_legacy(blobs.clone())
        .with_legacy_links(blobs))
}

/// The start check of object storage (card S3-EP): writes, reads back and deletes one small
/// object in the blob bucket and, when set, the static bucket, so a wrong endpoint, region,
/// request style, bucket or key stops the server at start instead of failing the first upload
/// (2026-12-01: no blob upload had ever worked on staging). Nothing to check without S3.
pub async fn check_object_storage() -> anyhow::Result<()> {
    use ruum_core::blobs::object::S3Settings;
    let Some(s3) = S3Settings::from_env() else {
        return Ok(());
    };
    s3.check_bucket("RUUM_S3_BUCKET")
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::info!(bucket = %s3.bucket, url = %s3.bucket_url(), "object storage: the blob bucket answers");
    if let Some(bucket) = S3Settings::static_bucket_from_env() {
        let st = s3.with_bucket(&bucket);
        st.check_bucket("RUUM_STATIC_S3_BUCKET")
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        tracing::info!(bucket = %st.bucket, url = %st.bucket_url(), "object storage: the static bucket answers");
    }
    Ok(())
}

/// The client of the egress proxies' control port (card EGRESS-1), when the settings name one.
fn egress_control(
    k: &crate::config::KubeSettings,
) -> anyhow::Result<Option<ruum_runtime::TlsEgressRegistry>> {
    let Some(c) = &k.egress_control else {
        return Ok(None);
    };
    let token = read_file("RUUM_KUBE_EGRESS_CONTROL_TOKEN_FILE", &c.token_file)?;
    Ok(Some(ruum_runtime::TlsEgressRegistry::new(
        &c.address,
        ruum_core::runtime::SecretValue::new(token.trim_end_matches(['\r', '\n'])),
        read_file("RUUM_KUBE_EGRESS_CONTROL_CA_FILE", &c.ca_file)?.as_bytes(),
        read_file("RUUM_KUBE_EGRESS_CONTROL_CLIENT_FILE", &c.client_file)?.as_bytes(),
    )?))
}

/// The byte counters of the egress proxies (card I-8).
fn egress_usage(
    settings: &crate::config::RuntimeSettings,
) -> anyhow::Result<Option<Arc<dyn ruum_core::usage::runtime::EgressProxies>>> {
    let crate::config::RuntimeSettings::Kubernetes(k) = settings else {
        return Ok(None);
    };
    Ok(egress_control(k)?.map(|e| Arc::new(e) as _))
}

/// The registry of apps and builds at the egress proxies' control port (card EGRESS-1), or none:
/// then nothing is registered and the proxies refuse every pod.
fn egress_registry(
    k: &crate::config::KubeSettings,
) -> anyhow::Result<Arc<dyn ruum_runtime::EgressRegistry>> {
    Ok(match egress_control(k)? {
        Some(control) => {
            tracing::info!(
                "apps and builds reach the internet through the egress proxy (card EGRESS-1)"
            );
            Arc::new(control)
        }
        None => {
            tracing::warn!(
                "the runtime driver has no egress control listener (RUUM_KUBE_EGRESS_CONTROL): no sandbox and no build is registered, so the egress proxy refuses them all (fails closed)"
            );
            Arc::new(ruum_runtime::NoEgress)
        }
    })
}

/// The settings of the Kubernetes builder (card I6-13) and the TLS identity of its build channel.
fn builder_config(
    k: &crate::config::KubeSettings,
    b: &crate::config::BuildSettings,
    key: &str,
    password: ruum_core::runtime::SecretValue,
) -> anyhow::Result<(
    ruum_runtime::builder::kube::KubeBuilderConfig,
    ruum_runtime::kube::tls::SupervisorTls,
)> {
    use ruum_runtime::SharedService;
    let key = cfg_record_key(key)?;
    let identity = ruum_runtime::kube::tls::SupervisorTls::derive(&key)
        .map_err(|e| anyhow::anyhow!("the build channel's TLS: {e}"))?;
    let mut bc = ruum_runtime::builder::kube::KubeBuilderConfig::new(
        &k.api_url,
        k.registry.as_deref().unwrap_or_default(),
        &b.registry_url,
        &b.channel_service.0,
        b.channel_service.1,
        ruum_runtime::builder::kube::ChannelTls {
            cert_der: identity.cert_der.clone(),
            pin: identity.pin.clone(),
        },
    );
    bc.token_file = k.token_file.clone();
    bc.ca_file = k.ca_file.clone();
    bc.namespace = b.namespace.clone();
    bc.runtime_class = k.runtime_class.clone();
    bc.node_arch = k.node_arch.clone();
    bc.credential = Some(ruum_runtime::RegistryCredential {
        username: b.push_user.clone(),
        password,
    });
    if let Some(n) = b.output_max {
        bc.output_max = n;
    }
    if let Some(n) = b.max_parallel {
        bc.max_parallel = n;
        bc.per_tenant = bc.per_tenant.min(n);
    }
    if let Some(n) = b.tenant_max {
        bc.per_tenant = n;
    }
    if let Some((host, port)) = &k.egress_proxy {
        bc.egress_proxy = Some(SharedService {
            address: host.clone(),
            alias: "ruum-egress".to_owned(),
            port: *port,
        });
    }
    Ok((bc, identity))
}

/// The port of the build channel of a command (`build-check`, `image-heal`), beside the serving
/// process's own. One command at a time on a machine; the network policy of builds allows it.
const COMMAND_CHANNEL_PORT: u16 = 8098;

/// The port of the build channel of a process: a command leaves the configured one to the serving
/// process of its machine.
fn channel_port(role: Role, configured: u16) -> u16 {
    match role {
        Role::Command => COMMAND_CHANNEL_PORT,
        Role::Serve | Role::Telemetry => configured,
    }
}

/// Runs `builds` while this process serves the build channel of its builder: a build pod sends to
/// and reads from the process that made it, and a command has no other listener. Without a builder
/// there is no channel, and `builds` says itself what it cannot do.
pub async fn with_build_channel<T>(
    builder: Option<&BuildChannel>,
    builds: impl Future<Output = T>,
) -> anyhow::Result<T> {
    let Some(b) = builder else {
        return Ok(builds.await);
    };
    serving_channel(b.builder.clone(), b.listen, b.tls.clone(), builds).await
}

async fn serving_channel<T>(
    builder: Arc<ruum_runtime::builder::kube::KubeBuilder>,
    listen: std::net::SocketAddr,
    tls: tokio_rustls::TlsAcceptor,
    builds: impl Future<Output = T>,
) -> anyhow::Result<T> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .context("the build channel of this command (another command with a build runs?)")?;
    let channel = crate::supervisor::serve(
        listener,
        crate::build_channel::router(builder),
        crate::build_channel::caps(),
        Some(tls),
        std::future::pending(),
    );
    tokio::select! {
        done = builds => Ok(done),
        ended = channel => {
            ended.context("the build channel of this command")?;
            anyhow::bail!("the build channel of this command ended")
        }
    }
}

/// The content of the file that the setting `name` names. The error names the setting only.
fn read_file(name: &str, file: &std::path::Path) -> anyhow::Result<String> {
    std::fs::read_to_string(file).with_context(|| format!("cannot read the file of {name}"))
}

/// `ruum-server build-check` (card EGRESS-1; `ops/egress-check.sh` runs it in a server pod): one
/// build pod with a real npm dependency, made as every build pod, registered at the egress proxy,
/// and with a channel of this process. Prints one PASS line per proof. No image is pushed.
pub async fn build_check() -> anyhow::Result<()> {
    let settings = crate::config::RuntimeSettings::from_env()?;
    let crate::config::RuntimeSettings::Kubernetes(k) = &settings else {
        anyhow::bail!("build-check needs RUUM_RUNTIME_DRIVER=kubernetes");
    };
    let b = k
        .builder
        .as_ref()
        .context("build-check needs the builder (RUUM_BUILDER)")?;
    let password = read_file("RUUM_BUILD_PUSH_PASSWORD_FILE", &b.push_password_file)?;
    let password = ruum_core::runtime::SecretValue::new(password.trim_end_matches(['\r', '\n']));
    let (mut bc, identity) = builder_config(
        k,
        b,
        &read_file("RUUM_KUBE_RECORD_KEY_FILE", &k.record_key_file)?,
        password,
    )?;
    bc.channel_port = COMMAND_CHANNEL_PORT;
    let builder = Arc::new(
        ruum_runtime::builder::kube::KubeBuilder::new(
            bc,
            Arc::new(ruum_core::runtime::MemoryUsage::new()),
            egress_registry(k)?,
        )
        .map_err(|e| anyhow::anyhow!("the Kubernetes builder: {e}"))?,
    );
    let listen = std::net::SocketAddr::from(([0, 0, 0, 0], COMMAND_CHANNEL_PORT));
    let tls = crate::supervisor::tls_acceptor(&identity)?;
    match serving_channel(builder.clone(), listen, tls, builder.check()).await? {
        Ok(lines) => {
            for line in lines {
                println!("PASS {line}");
            }
            Ok(())
        }
        Err(e) => anyhow::bail!("build-check: {e}"),
    }
}

/// `ruum-server storage-check` (card S3-EP; `ops/status-steps.sh --checks` runs it in the
/// server pod through the admin tunnel): the start check of every bucket, then
/// [`ruum_core::blobs::object::storage_check`] with the server's own settings and static sites.
/// Prints one PASS line per step; an error ends it with a non-zero exit.
pub async fn storage_check() -> anyhow::Result<()> {
    use ruum_core::blobs::object::S3Settings;
    let s3 = S3Settings::from_env()
        .context("no object storage settings (RUUM_S3_BUCKET and the key)")?;
    let static_bucket = S3Settings::static_bucket_from_env();
    check_object_storage().await?;
    println!("PASS object storage: write, read and delete in every bucket");
    let sites = static_sites(&s3, static_bucket.as_deref())?;
    let static_url =
        static_bucket.map_or_else(|| s3.bucket_url(), |b| s3.with_bucket(&b).bucket_url());
    for line in ruum_core::blobs::object::storage_check(&s3, &sites, &static_url)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
    {
        println!("PASS {line}");
    }
    Ok(())
}

/// The workload token issuer (card R-3; `ruum_core::apps::workload_tokens`), with the key of
/// `RUUM_WORKLOAD_TOKEN_KEY_FILE`; its public key set goes to `RUUM_WORKLOAD_JWKS_FILE` for the
/// runtime API. With `RUUM_WORKLOAD_PUBLISHED_JWKS_FILE` it also accepts the published keys
/// (card RT-SEC, backlog T-276), read again while the server runs. `None` without a key file.
/// The runs of the Kubernetes driver get their tokens
/// from it through `ServingRunTokens` (card RT-TOKEN, in `apps`): fresh at each launch and
/// renewed through the sandbox supervisor's token requests.
pub fn workload_tokens(
    public_url: &str,
    settings: &crate::config::WorkloadTokenSettings,
) -> anyhow::Result<Option<Arc<ruum_core::apps::workload_tokens::WorkloadTokenIssuer>>> {
    let Some(key) = &settings.key_file else {
        return Ok(None);
    };
    let mut issuer =
        ruum_core::apps::workload_tokens::WorkloadTokenIssuer::from_key_file(public_url, key)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Some(out) = &settings.jwks_file {
        let jwks = serde_json::to_vec_pretty(&issuer.jwks())?;
        std::fs::write(out, jwks).with_context(|| format!("cannot write {}", out.display()))?;
    }
    tracing::info!(kid = issuer.kid(), "workload tokens: the issuer is ready");
    let Some(path) = &settings.published_jwks_file else {
        return Ok(Some(Arc::new(issuer)));
    };
    use ruum_core::apps::key_files::{KeyFile, RELOAD_EVERY, SharedKeys, spawn_reload};
    let mut file = KeyFile::new(path.clone());
    let published = file.load().or_else(|e| {
        tracing::warn!(error = %e, "the published workload keys cannot be used yet; only the own key is accepted");
        ruum_core::apps::runtime_tokens::KeySet::from_jwks(&issuer.jwks())
    });
    let published = Arc::new(SharedKeys::new(
        published.map_err(|e| anyhow::anyhow!("the workload key set: {e}"))?,
    ));
    issuer = issuer.with_published(published.clone());
    let issuer = Arc::new(issuer);
    log_workload_keys(&issuer);
    let logged = issuer.clone();
    spawn_reload(vec![(published, file)], RELOAD_EVERY, move || {
        log_workload_keys(&logged)
    });
    Ok(Some(issuer))
}

/// Logs the `kid`s whose workload tokens this server accepts, with the runtime API's words: the
/// platform step waits for this line of every server pod before a new key signs
/// (`deploy/staging/k8s/apply.sh`).
fn log_workload_keys(issuer: &ruum_core::apps::workload_tokens::WorkloadTokenIssuer) {
    tracing::info!(
        workload_kids = %issuer.accepted_kids().join(","),
        "the key sets are loaded"
    );
}

/// The platform user-token key of `RUUM_APP_USER_TOKEN_KEY_FILE` (cards B-3b and G-3): the core
/// signs the `Ruum-User` of internal gateway calls with it. `None` without the setting.
pub fn app_user_tokens(
    settings: &crate::config::WorkloadTokenSettings,
) -> anyhow::Result<Option<Arc<ruum_core::apps::workload_tokens::Ed25519Key>>> {
    let Some(path) = &settings.app_user_key_file else {
        return Ok(None);
    };
    let key = ruum_core::apps::workload_tokens::Ed25519Key::from_key_file(path, "app user token")
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::info!(kid = %key.kid, "app user tokens: the core signs internal gateway calls");
    Ok(Some(Arc::new(key)))
}

/// The public app-token keys that the runtime driver puts into every sandbox (card APP-KEYS,
/// backlog P-97; `ruum_core::runtime::app_keys`): the published user-token key set
/// (`RUUM_APP_USER_PUBLISHED_JWKS_FILE`), read again while the server runs, and the core's own
/// key, which signs the `Ruum-User` of internal calls. `None` without any key.
///
/// The log line "the app key set is loaded" names the `kid`s: in a key rotation the platform
/// step waits for it from every server pod, then for the sandboxes' next poll, before the new
/// key signs (`deploy/staging/k8s/apply.sh`).
///
/// `public_url` is the issuer of every app token (`RUUM_PUBLIC_URL`, also of [`workload_tokens`]):
/// the sandboxes get it as the `iss` to accept (card APP-ENV). The gateway's own setting must be
/// the same origin (`deploy/staging/ops/runtime-api-check.sh` step 1).
pub fn app_keys(
    public_url: &str,
    settings: &crate::config::WorkloadTokenSettings,
    own: Option<&ruum_core::apps::workload_tokens::Ed25519Key>,
) -> anyhow::Result<Option<Arc<ruum_core::runtime::AppKeys>>> {
    app_keys_every(
        public_url,
        settings,
        own,
        ruum_core::apps::key_files::RELOAD_EVERY,
    )
}

fn app_keys_every(
    public_url: &str,
    settings: &crate::config::WorkloadTokenSettings,
    own: Option<&ruum_core::apps::workload_tokens::Ed25519Key>,
    every: Duration,
) -> anyhow::Result<Option<Arc<ruum_core::runtime::AppKeys>>> {
    use ruum_core::apps::key_files::{KeyFile, SharedKeys, spawn_reload};
    use ruum_core::runtime::AppKeys;
    let own: Vec<serde_json::Value> = own.iter().map(|k| k.jwks()).collect();
    let mut file = settings
        .published_app_user_jwks_file
        .clone()
        .map(KeyFile::new);
    let published = file.as_mut().and_then(|f| match f.load() {
        Ok(set) => Some(set),
        Err(e) => {
            tracing::warn!(error = %e, "the published app-token keys cannot be used yet; the sandboxes get the own key only");
            None
        }
    });
    let sets = |published: Option<serde_json::Value>| -> Vec<serde_json::Value> {
        published.into_iter().chain(own.iter().cloned()).collect()
    };
    let first = sets(published.as_ref().map(|p| p.jwks()));
    if first.is_empty() {
        return Ok(None);
    }
    let keys = Arc::new(
        AppKeys::new(public_url, &first).map_err(|e| anyhow::anyhow!("the app key set: {e}"))?,
    );
    let log = |keys: &AppKeys| {
        tracing::info!(user_kids = %keys.kids().join(","), "the app key set is loaded");
    };
    log(&keys);
    let Some(file) = file else {
        return Ok(Some(keys));
    };
    let start = match published {
        Some(p) => p,
        None => ruum_core::apps::runtime_tokens::KeySet::from_jwks(&first[0])
            .map_err(|e| anyhow::anyhow!("the app key set: {e}"))?,
    };
    let shared = Arc::new(SharedKeys::new(start));
    let (source, target, own) = (shared.clone(), keys.clone(), own.clone());
    spawn_reload(vec![(shared, file)], every, move || {
        let mut sets = vec![source.get().jwks()];
        sets.extend(own.iter().cloned());
        match target.set(&sets) {
            Ok(()) => log(&target),
            Err(e) => {
                tracing::warn!(error = %e, "the published app-token keys cannot be used; the last good key set stays");
            }
        }
    });
    Ok(Some(keys))
}

/// How often the preview sweeper ends expired previews.
const PREVIEW_SWEEP_EVERY: Duration = Duration::from_secs(300);

/// How often the delivery worker looks for due hook deliveries.
const DELIVERY_EVERY: Duration = Duration::from_secs(5);
/// How often the reconciler runs a round.
const RECONCILE_EVERY: Duration = Duration::from_secs(10);

/// Starts the task that writes the records of scheduled jobs into the apps' logs (card R-5), when
/// jobs are on.
pub fn start_job_records_task(services: &Services) {
    if services.app_jobs.is_some() {
        let jobs = ruum_core::apps::jobs::JobService::new(services);
        tokio::spawn(jobs.publish_forever());
    }
}

/// Starts the delivery worker and the reconciler of typed nodes as tasks. Each round runs in a
/// task of its own, so a panic in a provider ends the round, not the loop (re-review-P-2 F-2).
pub fn start_typed_node_tasks(services: &Services) {
    let worker = Arc::new(DeliveryWorker::new(
        services.typed_nodes.clone(),
        services.providers.clone(),
        Backoff::default(),
    ));
    let watched = worker.clone();
    tokio::spawn(async move { watched.watch().await });
    tokio::spawn(async move {
        loop {
            let w = worker.clone();
            match tokio::spawn(async move { w.run_once(DeliveryWorker::ROUND_LIMIT).await }).await {
                Ok(Ok(round)) if round.delivered + round.retried + round.refused > 0 => {
                    tracing::debug!(?round, "hook deliveries");
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(error = %e, "the delivery worker failed a round"),
                Err(e) => tracing::error!(error = %e, "a delivery round panicked"),
            }
            tokio::time::sleep(DELIVERY_EVERY).await;
        }
    });
    let reconciler = Arc::new(Reconciler::new(
        services.typed_nodes.clone(),
        services.providers.clone(),
    ));
    tokio::spawn(async move {
        loop {
            let r = reconciler.clone();
            match tokio::spawn(async move { r.run_once().await }).await {
                Ok(Ok(round)) if round != Default::default() => {
                    tracing::debug!(?round, "reconciler round");
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(error = %e, "the reconciler failed a round"),
                Err(e) => tracing::error!(error = %e, "a reconciler round panicked"),
            }
            tokio::time::sleep(RECONCILE_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use ruum_api::{ApiConfig, AppState};
    use ruum_core::actor::{Actor, Context};
    use ruum_core::identity::{VerifiedLogin, issue_user_token};
    use ruum_core::tenants::MemberRole;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    const URL: &str = "http://127.0.0.1:8490";

    fn s3(bucket: &str) -> ruum_core::blobs::object::S3Settings {
        ruum_core::blobs::object::S3Settings {
            endpoint: Some("http://127.0.0.1:1".into()),
            region: "garage".into(),
            bucket: bucket.into(),
            access_key_id: "test-key".into(),
            secret_access_key: "test-secret".into(),
            force_path_style: true,
        }
    }

    /// Card LR-5a: no keeper runs unless the setting says `on`.
    #[tokio::test]
    async fn the_keeper_is_off_by_default() {
        use ruum_core::apps::{run_gate::RunGate, sandboxes::SandboxDirectory};
        use ruum_core::runtime::{MemoryDriver, MemoryRegistry, MemoryUsage};
        let services = Services::in_memory();
        let store = Arc::new(ruum_core::apps::store::memory::MemoryAppStore::new(None));
        let driver = MemoryDriver::new(MemoryRegistry::new(), Arc::new(MemoryUsage::new()));
        let directory = SandboxDirectory::new(
            RunGate::uncapped(store),
            Arc::new(driver),
            Arc::new(|_| None),
        );
        let idle = std::time::Duration::from_secs(900);
        for (setting, runs) in [
            (None, false),
            (Some(""), false),
            (Some("off"), false),
            (Some("on"), true),
        ] {
            let keeper = keeper(&services, &directory, idle, setting);
            assert_eq!(keeper.is_some(), runs, "{setting:?}");
            // An app may ask for it only then (card LR-5b).
            assert_eq!(services.apps.always_on_enabled(), runs, "{setting:?}");
        }
    }

    /// Runs [`only_a_serving_process_starts_the_workers`] in a process with settings of its own
    /// (a key file, and the database `db`), so the settings of this one do not count.
    fn workers_of_a_process(db: Option<&str>) {
        let kek = std::env::temp_dir().join(format!("ruum-kek-{}", uuid::Uuid::now_v7()));
        ruum_core::privacy::keys::LocalKekWrapper::create_file(&kek).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        let test = "wiring::tests::only_a_serving_process_starts_the_workers";
        child
            .args(["--exact", test, "--nocapture"])
            .env_clear()
            .env(CHILD, db.unwrap_or_default())
            .env("RUUM_LOCAL_KEK_FILE", &kek);
        for name in ["PATH", "HOME", "TMPDIR", "LD_LIBRARY_PATH", "DATABASE_URL"] {
            if let Some(v) = std::env::var_os(name) {
                child.env(name, v);
            }
        }
        let out = child.output().unwrap();
        let _ = std::fs::remove_file(&kek);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    /// In the child of [`workers_of_a_process`]: the name of the database, or empty.
    const CHILD: &str = "WIRING_TEST_CHILD";

    /// Making the services starts nothing in the background: a one-shot command never calls
    /// [`Workers::start`], so it does no work of the server.
    #[tokio::test]
    async fn only_a_serving_process_starts_the_workers() {
        let Ok(db) = std::env::var(CHILD) else {
            return workers_of_a_process(None);
        };
        let pool = if db.is_empty() {
            None
        } else {
            let url = std::env::var("DATABASE_URL").unwrap();
            let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
            let pool = sqlx::PgPool::connect_with(options.database(&db)).await;
            Some(pool.unwrap())
        };
        let identity = IdentitySettings {
            public_url: URL.into(),
            token_signing_key: Some(ruum_core::identity::secret::random_secret("")),
            oidc: None,
            smtp_url: None,
            mail_from: None,
            plan_limits: None,
            plan_downgrades: None,
        };
        let running = || {
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
        };
        let before = running();
        let command = services_with(pool.clone(), &identity, Role::Command);
        let command = command.await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(running(), before, "a command");
        let (served, workers) = services_with(pool, &identity, Role::Serve).await.unwrap();
        assert_eq!(running(), before, "the listeners are not bound yet");
        let held = workers.own.len() + workers.server.len();
        assert!(held > 0);
        workers.start();
        assert!(running() >= before + held, "a server");
        drop((command, served));
    }

    /// The same with the database, where most of the workers are.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_command_leaves_the_queues_of_the_server_alone(pool: sqlx::PgPool) {
        let options = pool.connect_options();
        workers_of_a_process(options.get_database());
    }

    /// A command builds beside the server of its machine, and answers also without a builder.
    #[tokio::test]
    async fn a_command_has_a_build_channel_of_its_own() {
        assert_eq!(channel_port(Role::Serve, 8097), 8097);
        assert_eq!(channel_port(Role::Telemetry, 8097), 8097);
        assert_eq!(channel_port(Role::Command, 8097), COMMAND_CHANNEL_PORT);
        let answer = with_build_channel(None, async { "no rebuild" }).await;
        assert_eq!(answer.unwrap(), "no rebuild");
    }

    fn no_kek() -> ruum_core::Result<Arc<dyn ruum_core::privacy::keys::KeyWrapper>> {
        Err(ruum_core::Error::Internal(
            "no key-encryption key: set RUUM_OPENBAO_ADDR or RUUM_LOCAL_KEK_FILE".into(),
        ))
    }

    /// Staging 2026-12-02: a server with Postgres but no KEK ran on a random KEK per replica; the
    /// gateway's app sign-in made a tenant key on one replica that the other could not unwrap.
    /// A durable key store (or a data cluster) without a KEK must stop the start, naming the
    /// settings; only the memory store gets the throwaway KEK.
    #[test]
    fn a_durable_key_store_needs_a_kek() {
        for (durable, cluster) in [(true, false), (false, true), (true, true)] {
            let err = choose_kek(no_kek(), false, durable, cluster)
                .err()
                .expect("no start without a KEK")
                .to_string();
            assert!(
                err.contains("RUUM_LOCAL_KEK_FILE") && err.contains("RUUM_OPENBAO_ADDR"),
                "{err}"
            );
        }
        let w = choose_kek(no_kek(), false, false, false).expect("the memory store starts");
        assert!(w.kek_id().starts_with("local:"));
        // Two processes, two throwaway KEKs: why a durable store must never get one.
        let other = choose_kek(no_kek(), false, false, false).unwrap();
        assert_ne!(w.kek_id(), other.kek_id());
    }

    /// A KEK that is set but does not open stops the start, also without Postgres.
    #[test]
    fn a_configured_kek_that_does_not_open_stops_the_start() {
        let err = choose_kek(no_kek(), true, false, false)
            .err()
            .expect("a broken KEK setting is never replaced by a random KEK")
            .to_string();
        assert!(err.contains("does not open"), "{err}");
    }

    /// A KEK from the environment is used as it is, with or without a durable store.
    #[test]
    fn a_kek_from_the_environment_is_used() {
        let kek: Arc<dyn ruum_core::privacy::keys::KeyWrapper> = Arc::new(
            ruum_core::privacy::keys::LocalKekWrapper::from_bytes(&[7u8; 32]),
        );
        let id = kek.kek_id().to_string();
        for (durable, cluster) in [(false, false), (true, false), (true, true)] {
            let w = choose_kek(Ok(kek.clone()), true, durable, cluster).unwrap();
            assert_eq!(w.kek_id(), id);
        }
    }

    /// Decision 0008-4: the static bucket is never the blob bucket; with it the core signs
    /// links and moves what an earlier release wrote; without it the sites stay in the blob
    /// bucket, still with signed links only.
    #[test]
    fn static_sites_get_a_bucket_of_their_own() {
        let blobs = s3("ruum-blobs");
        let err = static_sites(&blobs, Some("ruum-blobs")).unwrap_err();
        assert!(
            err.to_string().contains("must not be the blob bucket"),
            "{err}"
        );
        let own = static_sites(&blobs, Some("ruum-static")).unwrap();
        assert!(own.links_enabled());
        assert!(own.has_legacy());
        assert!(format!("{own:?}").contains("ruum-static"), "{own:?}");
        let shared = static_sites(&blobs, None).unwrap();
        assert!(shared.links_enabled());
        assert!(!shared.has_legacy());
        assert!(format!("{shared:?}").contains("ruum-blobs"), "{shared:?}");
    }

    /// Card S3-EP on Garage (skipped without `RUUM_S3_*`): the start check and
    /// `ruum-server storage-check` pass with the stack's settings.
    #[tokio::test]
    async fn the_storage_check_passes_on_garage() {
        if ruum_core::blobs::object::S3Settings::from_env().is_none() {
            eprintln!("skipped: no RUUM_S3_* settings (Garage)");
            return;
        }
        check_object_storage().await.unwrap();
        storage_check().await.unwrap();
    }

    /// On Garage (the laptop stack and the build server; skipped without `RUUM_S3_*`): the
    /// objects of an earlier release move out of the blob bucket, and a link that the core
    /// signs reads exactly one object of the static bucket, without any key.
    #[tokio::test]
    async fn static_links_on_garage_read_one_object() {
        use ruum_core::apps::static_site::{IndexFate, StaticSites};
        let Some(blobs) = ruum_core::blobs::object::S3Settings::from_env() else {
            eprintln!("skipped: no RUUM_S3_* settings (Garage)");
            return;
        };
        // The static bucket of the stack (`scripts/dev.sh env`); the test writes only under
        // its own tenant.
        let Some(bucket) = ruum_core::blobs::object::S3Settings::static_bucket_from_env() else {
            eprintln!("skipped: no RUUM_STATIC_S3_BUCKET (a Garage stack before decision 0008-4)");
            return;
        };
        let sites = static_sites(&blobs, Some(&bucket)).unwrap();
        let earlier = StaticSites::new(Arc::new(blobs.build().unwrap()));
        let t = ruum_core::TenantId(uuid::Uuid::now_v7());
        let (old, new) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
        let files = vec![(
            "index.html".to_string(),
            bytes::Bytes::from_static(b"<h1>garage</h1>"),
        )];
        earlier.write_site(t, old, &files, None).await.unwrap();
        let r = sites.migrate_legacy(t, true).await.unwrap();
        assert_eq!((r.indexes, r.files_copied, r.skipped), (1, 1, 0), "{r:?}");
        assert!(earlier.read_index(t, old).await.unwrap().is_none());
        assert!(sites.read_index(t, old).await.unwrap().is_some());
        sites.write_site(t, new, &files, None).await.unwrap();
        let (entry, url) = sites.link(t, new, "", false).await.unwrap().unwrap();
        assert_eq!(entry.size, 15);
        let link = url.to_string();
        assert!(
            link.contains(&bucket),
            "path-style link to the static bucket"
        );
        assert!(link.contains("X-Amz-Expires=60"), "a one-minute link");
        assert!(!link.contains(&blobs.secret_access_key));
        let http = reqwest::Client::new();
        let got = http.get(&link).send().await.unwrap();
        assert_eq!(got.status().as_u16(), 200);
        assert_eq!(&got.bytes().await.unwrap()[..], b"<h1>garage</h1>");
        // The signature covers the key: the same link for another object is refused.
        let other = link.replace(&entry.hash, &"0".repeat(64));
        assert_eq!(
            http.get(&other).send().await.unwrap().status().as_u16(),
            403
        );
        // Clean up the test tenant.
        let gone = |_: uuid::Uuid| IndexFate::Delete;
        sites
            .collect(t, &gone, &Default::default(), ruum_core::now())
            .await
            .unwrap();
    }

    /// One server process: its own services (its own SpiceDB client and ZedTokens) on the shared
    /// database, and the platform router.
    async fn server(pool: &sqlx::PgPool, key: &str) -> (Services, axum::Router) {
        let settings = IdentitySettings {
            public_url: URL.into(),
            token_signing_key: Some(key.into()),
            oidc: None,
            smtp_url: None,
            mail_from: None,
            plan_limits: None,
            plan_downgrades: None,
        };
        let (s, workers) = services_with(Some(pool.clone()), &settings, Role::Serve)
            .await
            .unwrap();
        workers.start();
        let config = ApiConfig {
            public_url: URL.into(),
            content_url: "http://content.ruumapps.localhost".into(),
            dav_url: "http://127.0.0.1:8492/".into(),
            signup: None,
            ..ApiConfig::default()
        };
        let router = crate::app::platform(
            AppState::new(s.clone(), config),
            std::time::Duration::from_secs(60),
        );
        (s, router)
    }

    async fn call(
        app: &axum::Router,
        method: Method,
        uri: &str,
        token: &str,
        tenant: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("ruum-tenant", tenant);
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A server start writes its permission schema through the guard of card OPS-9 (RELIABILITY-5):
    /// not over the schema of a newer release, else once, with its number recorded. A small HTTP
    /// server stands in for SpiceDB, so this runs without a preshared key.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_start_keeps_the_permission_schema_of_a_newer_release(pool: sqlx::PgPool) {
        use axum::{Json, Router, routing::post};
        use ruum_core::authz::schema::CONTRACT_SCHEMA;
        use ruum_core::authz::schema_version::CONTRACT_SCHEMA_VERSION;
        let written = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = written.clone();
        let spicedb = Router::new()
            .route(
                "/v1/schema/read",
                post(|| async { Json(json!({ "schemaText": "definition newer {}" })) }),
            )
            .route(
                "/v1/schema/write",
                post(move |Json(body): Json<Value>| async move {
                    let schema = body["schema"].as_str().unwrap_or_default().to_owned();
                    log.lock().unwrap().push(schema);
                    Json(json!({ "writtenAt": { "token": "t" } }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = ruum_core::authz::spicedb::SpiceDbConfig {
            http_url: format!("http://{}", listener.local_addr().unwrap()),
            preshared_key: "test".into(),
        };
        let http = tokio::spawn(async move { axum::serve(listener, spicedb).await });

        // No record yet: one write of the contract schema, and its number.
        super::spicedb_engine(&pool, cfg.clone()).await.unwrap();
        assert_eq!(*written.lock().unwrap(), [CONTRACT_SCHEMA]);
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        let recorded: i64 = sqlx::query_scalar("select version from authz_schema_version")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(recorded, CONTRACT_SCHEMA_VERSION);

        // A newer release was here: no write at all.
        sqlx::query("update authz_schema_version set version = $1")
            .bind(CONTRACT_SCHEMA_VERSION + 1)
            .execute(&mut *conn)
            .await
            .unwrap();
        written.lock().unwrap().clear();
        super::spicedb_engine(&pool, cfg).await.unwrap();
        assert!(
            written.lock().unwrap().is_empty(),
            "a start of the older release replaced the newer schema"
        );
        http.abort();
    }

    /// Decision 0002-4: a grant and a revocation applied by one server (B) hold at once on
    /// another server (A), through A's real request path (the router, the extractor
    /// `RequestContext`, `context_for` with `PgFreshness`, the SpiceDB engine). Without the
    /// tenant token A reads at SpiceDB's quantization window (5 s): it misses the grant and
    /// keeps the revoked access. Needs the laptop stack (`DATABASE_URL`, SpiceDB).
    #[sqlx::test(migrations = "../../migrations")]
    async fn writes_of_another_server_hold_at_once(pool: sqlx::PgPool) {
        if ruum_core::authz::spicedb::SpiceDbConfig::from_env().is_none() {
            eprintln!("skipped: SPICEDB_PRESHARED_KEY is not set");
            return;
        }
        let key = ruum_core::identity::secret::random_secret("");
        let (sb, router_b) = server(&pool, &key).await;
        let (_sa, router_a) = server(&pool, &key).await;
        let run = ruum_core::ids::NodeId::new().0.simple().to_string();
        let login = |name: &str| VerifiedLogin {
            issuer: "https://dev-seed.ruum.localhost".into(),
            subject: format!("{name}-{run}"),
            email: Some(format!("{name}-{run}@example.test")),
            email_verified: true,
            name: Some(name.into()),
            id_token: None,
        };
        // Server B: Alice's team tenant, Bob a guest, a folder.
        let alice = sb
            .identity
            .upsert_from_login(&login("alice"))
            .await
            .unwrap();
        let bob = sb.identity.upsert_from_login(&login("bob")).await.unwrap();
        let team = sb
            .tenants
            .create_team(&Actor::user(alice.id), "Fresh".into())
            .await
            .unwrap();
        let alice_ctx = Context {
            tenant: team.id,
            actor: Actor::user(alice.id),
            scope: None,
            idempotency_key: None,
        };
        let (_, invitation) = sb
            .tenants
            .invite(&alice_ctx, bob.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
        sb.tenants
            .accept_invitation(&Actor::user(bob.id), &invitation)
            .await
            .unwrap();
        let alice_token = issue_user_token(sb.tokens.as_ref(), alice.id, 600).unwrap();
        let bob_token = issue_user_token(sb.tokens.as_ref(), bob.id, 600).unwrap();
        let tenant = team.id.0.to_string();
        let (st, created) = call(
            &router_b,
            Method::POST,
            "/v1/nodes",
            &alice_token,
            &tenant,
            Some(json!({ "parent_id": team.root_node_id.0, "name": "Shared", "kind": "folder" })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{created}");
        let folder = created["node"]["id"]
            .as_str()
            .or_else(|| created["id"].as_str())
            .expect("the folder id")
            .to_string();
        let node = format!("/v1/nodes/{folder}");
        let bob_on_a = || call(&router_a, Method::GET, &node, &bob_token, &tenant, None);
        // Server A sees Alice's folder at once (she created it on B).
        let (st, _) = call(&router_a, Method::GET, &node, &alice_token, &tenant, None).await;
        assert_eq!(st, StatusCode::OK, "A does not see B's new folder");
        assert_eq!(bob_on_a().await.0, StatusCode::NOT_FOUND);
        for round in 0..3 {
            // B grants Bob view; A lets Bob in at once.
            let (st, g) = call(
                &router_b,
                Method::POST,
                &format!("{node}/grants"),
                &alice_token,
                &tenant,
                Some(json!({ "grantee": { "type": "user", "id": bob.id.0 }, "role": "view" })),
            )
            .await;
            assert_eq!(st, StatusCode::CREATED, "{g}");
            let grant = g["grant"]["id"]
                .as_str()
                .or_else(|| g["id"].as_str())
                .expect("the grant id")
                .to_string();
            assert_eq!(bob_on_a().await.0, StatusCode::OK, "round {round}: grant");
            // B revokes it; A refuses Bob at once.
            let (st, r) = call(
                &router_b,
                Method::DELETE,
                &format!("{node}/grants/{grant}"),
                &alice_token,
                &tenant,
                None,
            )
            .await;
            assert!(st.is_success(), "{st} {r}");
            assert_eq!(
                bob_on_a().await.0,
                StatusCode::NOT_FOUND,
                "round {round}: revocation"
            );
        }
    }

    /// Kimi G-1a K-1: the roles claim of the gateway's `session` answer (internal API) follows a
    /// role revoke made on another server at once. Server B grants and revokes Bob's app role
    /// `approver`; Bob keeps `use` on the app (he is a member). Server A answers the gateway. Before
    /// the fix, the internal router ran without a request floor, so A read the roles at its own
    /// last token (or at SpiceDB's quantization window) and kept the revoked role. Needs the
    /// laptop stack (`DATABASE_URL`, SpiceDB).
    #[sqlx::test(migrations = "../../migrations")]
    async fn app_roles_revoked_on_another_server_leave_the_roles_claim_at_once(pool: sqlx::PgPool) {
        use ruum_core::apps::roles::AddRoleGrant;
        use ruum_core::apps::store::{
            Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
        };
        use ruum_core::identity::app_sign_in::wire::{PREFIX, SessionInfo, SessionRequest};
        use ruum_core::identity::app_sign_in::{AppBinding, NewAppCode};
        use ruum_core::sharing::Grantee;

        if ruum_core::authz::spicedb::SpiceDbConfig::from_env().is_none() {
            eprintln!("skipped: SPICEDB_PRESHARED_KEY is not set");
            return;
        }
        let key = ruum_core::identity::secret::random_secret("");
        let (sb, _) = server(&pool, &key).await;
        let (sa, _) = server(&pool, &key).await;
        let config = ApiConfig {
            public_url: URL.into(),
            content_url: "http://content.ruumapps.localhost".into(),
            dav_url: "http://127.0.0.1:8492/".into(),
            signup: None,
            ..ApiConfig::default()
        };
        let internal_a = ruum_api::internal::gateway::router(AppState::new(sa.clone(), config));
        let run = ruum_core::ids::NodeId::new().0.simple().to_string();
        let login = |name: &str| VerifiedLogin {
            issuer: "https://dev-seed.ruum.localhost".into(),
            subject: format!("{name}-{run}"),
            email: Some(format!("{name}-{run}@example.test")),
            email_verified: true,
            name: Some(name.into()),
            id_token: None,
        };
        // Server B: Alice's team, Bob a member, the app `Planner`, live with three roles.
        let alice = sb
            .identity
            .upsert_from_login(&login("alice"))
            .await
            .unwrap();
        let bob = sb.identity.upsert_from_login(&login("bob")).await.unwrap();
        let team = sb
            .tenants
            .create_team(&Actor::user(alice.id), "Roles".into())
            .await
            .unwrap();
        let alice_ctx = Context {
            tenant: team.id,
            actor: Actor::user(alice.id),
            scope: None,
            idempotency_key: None,
        };
        let (_, invitation) = sb
            .tenants
            .invite(&alice_ctx, bob.email.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        sb.tenants
            .accept_invitation(&Actor::user(bob.id), &invitation)
            .await
            .unwrap();
        let app = sb
            .apps
            .create(
                &alice_ctx,
                ruum_core::apps::CreateApp {
                    reuse_retired_address: false,
                    parent_id: team.root_node_id,
                    name: "Planner".into(),
                    settings: None,
                    on_conflict: ruum_core::nodes::OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        let manifest = json!({ "runtime": "static", "roles": {
            "member": { "description": "Can use the planner", "default": true },
            "approver": { "description": "Can approve orders" } } });
        sb.apps
            .store()
            .insert_deployment(
                &alice_ctx,
                NewDeployment {
                    image_digest: None,
                    id: ruum_core::ids::NodeId::new().0, // a UUIDv7
                    app_node_id: app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: ruum_core::apps::slugs::short_id(),
                    label: None,
                    draft: None,
                    source: DeploymentSource {
                        kind: "file".into(),
                        node_id: Some(ruum_core::ids::NodeId::new()),
                        version_id: Some(ruum_core::ids::VersionId::new()),
                        files: None,
                    },
                    archive: Archive {
                        content_hash: [1; 32],
                        size: 3,
                        chunks: vec![1],
                    },
                    manifest: Some(manifest),
                    stages: json!([]),
                    migrations: json!([]),
                    published_from: None,
                    expires_at: None,
                    new_chunks: Vec::new(),
                },
            )
            .await
            .unwrap();
        sb.apps.sync_active_roles(team.id, app).await.unwrap();
        // Bob's app session on the live app (the platform side of the gateway's sign-in).
        let binding = AppBinding::live(team.id, app);
        let (platform, _) = sb.identity.create_session(bob.id, None).await.unwrap();
        let state = format!("state-{run}");
        let code = sb
            .identity
            .create_app_code(NewAppCode {
                binding,
                user: bob.id,
                platform_session: platform.id,
                state: state.clone(),
            })
            .await
            .unwrap();
        let (_, session) = sb
            .identity
            .redeem_app_code(&binding, &code, &state)
            .await
            .unwrap()
            .expect("the app session");
        let request = serde_json::to_string(&SessionRequest { binding, session }).unwrap();
        let session_on_a = || async {
            let req = Request::builder()
                .method(Method::POST)
                .uri(format!("{PREFIX}/session"))
                .header("content-type", "application/json")
                .body(Body::from(request.clone()))
                .unwrap();
            let res = internal_a.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<SessionInfo>(&bytes).unwrap()
        };
        let info = session_on_a().await;
        assert!(info.allowed, "a member may use the app");
        assert_eq!(info.roles, vec!["member".to_string()], "the default role");
        for round in 0..3 {
            // B grants Bob `approver`; A's roles claim has it at once.
            let grant = sb
                .apps
                .add_app_role_grant(
                    &alice_ctx,
                    app,
                    AddRoleGrant {
                        role: "approver".into(),
                        grantee: Grantee::User { id: bob.id },
                        notify: false,
                    },
                )
                .await
                .unwrap()
                .value
                .id;
            let info = session_on_a().await;
            assert!(info.allowed, "round {round}: grant");
            assert_eq!(
                info.roles,
                vec!["approver".to_string()],
                "round {round}: grant"
            );
            // B revokes it; Bob keeps `use`, and A's roles claim loses `approver` at once.
            sb.apps
                .remove_app_role_grant(&alice_ctx, app, grant)
                .await
                .unwrap();
            let info = session_on_a().await;
            assert!(info.allowed, "round {round}: revoke keeps use");
            assert_eq!(
                info.roles,
                vec!["member".to_string()],
                "round {round}: a revoked app role stays in the roles claim"
            );
        }
    }
}

/// The workload token issuer of the server (card R-3).
#[cfg(test)]
mod workload_token_tests {
    use super::*;
    use crate::config::WorkloadTokenSettings;

    #[test]
    fn the_issuer_needs_its_key_file_and_writes_the_public_set() {
        assert!(
            workload_tokens("https://ruum.localhost", &WorkloadTokenSettings::default())
                .unwrap()
                .is_none()
        );
        let dir = std::env::temp_dir().join(format!(
            "ruum-r3-{}-{}",
            std::process::id(),
            ruum_core::TenantId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("workload.key");
        // 32 bytes of 9, base64url.
        std::fs::write(&key, "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk\n").unwrap();
        let jwks = dir.join("workload-jwks.json");
        let settings = WorkloadTokenSettings {
            key_file: Some(key.clone()),
            jwks_file: Some(jwks.clone()),
            published_jwks_file: None,
            published_app_user_jwks_file: None,
            app_user_key_file: None,
        };
        let issuer = workload_tokens("https://ruum.localhost/", &settings)
            .unwrap()
            .unwrap();
        assert_eq!(issuer.issuer(), "https://ruum.localhost");
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&jwks).unwrap()).unwrap();
        assert_eq!(written, issuer.jwks());
        std::fs::write(&key, "short").unwrap();
        assert!(workload_tokens("https://ruum.localhost", &settings).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Card RT-SEC (backlog T-276): the server accepts the keys of the published set next to its
    /// own; a missing or broken file leaves the own key alone and never stops the start.
    #[tokio::test]
    async fn the_published_key_set_is_accepted_next_to_the_own_key() {
        use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
        let dir = std::env::temp_dir().join(format!("ruum-rtsec-{}", ruum_core::TenantId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("workload.key");
        std::fs::write(&key, "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk\n").unwrap();
        let published = dir.join("workload.json");
        let settings = WorkloadTokenSettings {
            key_file: Some(key),
            published_jwks_file: Some(published.clone()),
            ..Default::default()
        };
        let build = || {
            workload_tokens("https://ruum.localhost", &settings)
                .unwrap()
                .unwrap()
        };
        let other = WorkloadTokenIssuer::generate("https://ruum.localhost");
        let own = build();
        assert_eq!(own.accepted_kids(), [own.kid()], "a missing file");
        std::fs::write(&published, "not json").unwrap();
        assert_eq!(build().accepted_kids(), [own.kid()], "a broken file");
        std::fs::write(&published, other.jwks().to_string()).unwrap();
        assert_eq!(build().accepted_kids(), [own.kid(), other.kid()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Card APP-KEYS (backlog P-97): the sandboxes get the published user-token keys and the own
    /// key; a key added to the file arrives without a restart, a removed one goes, and a missing
    /// or broken file never empties the set.
    #[tokio::test]
    async fn the_sandboxes_keys_follow_the_published_file() {
        use ruum_core::apps::workload_tokens::Ed25519Key;
        use serde_json::{Value, json};
        let dir = std::env::temp_dir().join(format!("ruum-appkeys-{}", ruum_core::TenantId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("user.json");
        let settings = WorkloadTokenSettings {
            published_app_user_jwks_file: Some(file.clone()),
            ..Default::default()
        };
        let (own, gateway, next) = (
            Ed25519Key::generate(),
            Ed25519Key::generate(),
            Ed25519Key::generate(),
        );
        let every = Duration::from_millis(20);
        let build = |own| app_keys_every("https://ruum.test", &settings, own, every).unwrap();
        assert!(build(None).is_none(), "no key at all");
        let keys = build(Some(&own)).expect("the own key without a file");
        assert_eq!(keys.kids(), std::slice::from_ref(&own.kid));
        let union = |sets: &[&Ed25519Key]| {
            let keys: Vec<Value> = sets.iter().map(|k| k.jwks()["keys"][0].clone()).collect();
            json!({ "keys": keys }).to_string()
        };
        let becomes = async |want: &[&Ed25519Key]| {
            let want: Vec<String> = want.iter().map(|k| k.kid.clone()).collect();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while keys.kids() != want {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{:?}, want {want:?}",
                    keys.kids()
                );
                tokio::time::sleep(every).await;
            }
        };
        std::fs::write(&file, union(&[&gateway])).unwrap();
        becomes(&[&gateway, &own]).await;
        std::fs::write(&file, union(&[&next, &gateway])).unwrap();
        becomes(&[&next, &gateway, &own]).await;
        // A private member in the published file: refused whole, at a reload and at the start
        // (Kimi review of APP-KEYS, finding 3).
        let mut private = Ed25519Key::generate().jwks();
        private["keys"][0]["d"] = json!("c2VlZA");
        for bad in ["", "not json", "{\"keys\":[]}", &private.to_string()] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(
                build(Some(&own)).unwrap().kids(),
                std::slice::from_ref(&own.kid)
            );
            assert!(build(None).is_none());
            tokio::time::sleep(every * 5).await;
            becomes(&[&next, &gateway, &own]).await;
        }
        std::fs::write(&file, union(&[&next])).unwrap();
        becomes(&[&next, &own]).await;
        assert_eq!(build(None).unwrap().kids(), [next.kid]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The staging deploy derives the runtime API's key sets from the seeds in a shell script
    /// (`deploy/staging/k8s/ed25519-jwks.sh`, card RT-DEPLOY). Its `x` and `kid` for the test
    /// vector of RFC 8037 appendix A must be the server's, or the runtime API never finds the
    /// key a token names. `deploy/staging/tests/run.sh` checks the script with the same vector.
    #[test]
    fn the_staging_key_set_script_matches_the_servers_kid() {
        let dir = std::env::temp_dir().join(format!(
            "ruum-rtdeploy-{}-{}",
            std::process::id(),
            ruum_core::TenantId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("workload.key");
        std::fs::write(&key, "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A\n").unwrap();
        let settings = WorkloadTokenSettings {
            key_file: Some(key),
            jwks_file: None,
            published_jwks_file: None,
            published_app_user_jwks_file: None,
            app_user_key_file: None,
        };
        let issuer = workload_tokens("https://ruum.localhost", &settings)
            .unwrap()
            .unwrap();
        assert_eq!(issuer.kid(), "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k");
        assert_eq!(
            issuer.jwks()["keys"][0]["x"],
            "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
