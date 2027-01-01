//! The Ruum core service. It reads its config from the environment, wires the modules and serves
//! the REST API (`/v1`) and the MCP server (`/mcp`) on `RUUM_BIND`, and WebDAV on its own
//! listener `RUUM_DAV_BIND` for the WebDAV host (decision 0002-3, see `app.rs`).
//!
//! `ruum-server seed-dev <file>` instead makes test users, a tenant and credentials on a laptop
//! stack and exits (see `seed.rs`).
//!
//! `ruum-server migrate` runs the pending migrations under an advisory lock and exits: the
//! migration step before a rollout (design 12.7, see `migrate.rs`).
//!
//! `ruum-server telemetry` runs only the telemetry role: the OTLP receiver, the driver log
//! shipper and the real telemetry store (card O-1b, see `telemetry.rs`). The serving process
//! starts the same role next to the API only with `RUUM_TELEMETRY=on` (default `off`).
//!
//! `ruum-server storage-check` writes and reads back one blob chunk and one static file with
//! the server's object storage settings and exits (card S3-EP, see `wiring::storage_check`).
//!
//! `ruum-server build-check` runs one build pod with an npm dependency through the egress proxy
//! and exits (card EGRESS-1, see `wiring::build_check`).
//!
//! `ruum-server registry-sweep [<tenant>]` sweeps the app images of one tenant (or of every
//! tenant) now and exits: the step of an erasure request that cannot wait for the next sweep
//! (card REG-CAP, see `ruum_core::apps::image_gc`). Only the form with a tenant erases the
//! repositories of a deleted tenant (and of an app whose row is missing) at once; without one
//! it follows the rules of the periodic sweep.

mod app;
mod build_channel;
mod config;
mod migrate;
mod seal_ledger;
mod seed;
mod settings;
mod shutdown;
mod supervisor;
mod telemetry;
mod wiring;

use anyhow::Context as _;
use config::Config;
use ruum_api::{ApiConfig, AppState};
use std::time::Duration;
use tracing_subscriber::EnvFilter;

/// How often the sweeper runs.
const SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// How often the mail outbox worker looks for due mails when nothing wakes it.
const MAIL_EVERY: Duration = Duration::from_secs(5);

/// The log directive that silences the notices of tenant databases.
const QUIET_NOTICES: &str = "sqlx::postgres::notice=off";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Notices of a tenant database (`RAISE NOTICE` in a trigger, with the values of the real
    // row) never reach the platform log, whatever RUST_LOG says (design 8.5: logs carry markers;
    // review-Q-2-2, notes).
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"))
        .add_directive(QUIET_NOTICES.parse()?);
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let config = Config::from_env()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut seed_out = None;
    let mut migrate_only = false;
    let mut telemetry_only = false;
    let mut storage_check = false;
    let mut build_check = false;
    let mut erasure = None;
    let mut registry_sweep: Option<Option<ruum_core::TenantId>> = None;
    let mut image_heal: Option<(ruum_core::TenantId, ruum_core::NodeId, Option<String>)> = None;
    // `Some(apply)`: compare the tree and the memberships with the engine (card TREE-1).
    let mut tree_repair: Option<bool> = None;
    match args.as_slice() {
        [] => {}
        [cmd, out] if cmd == "seed-dev" => seed_out = Some(out.clone()),
        [cmd] if cmd == "migrate" => migrate_only = true,
        [cmd, tenant, app, manager, subject] if cmd == "telemetry-shred" => {
            erasure = Some((
                tenant.parse::<ruum_core::TenantId>()?,
                app.parse::<ruum_core::NodeId>()?,
                manager.parse::<ruum_core::UserId>()?,
                subject.as_str(),
            ));
        }
        [cmd] if cmd == "telemetry" => telemetry_only = true,
        [cmd] if cmd == "storage-check" => storage_check = true,
        [cmd] if cmd == "build-check" => build_check = true,
        [cmd] if cmd == "tree-repair" => tree_repair = Some(false),
        [cmd, flag] if cmd == "tree-repair" && flag == "--apply" => tree_repair = Some(true),
        // The sweep of app images now (card REG-CAP; the runbook of an erasure request).
        [cmd] if cmd == "registry-sweep" => registry_sweep = Some(None),
        [cmd, tenant] if cmd == "registry-sweep" => {
            registry_sweep = Some(Some(tenant.parse::<ruum_core::TenantId>()?));
        }
        // The rebuild of an app's lost live image now (card APP-HEAL), or, for the staging
        // check only, the delete of that image and the stop of its instances (the live host of
        // the app is named too, so mixed arguments delete nothing).
        [cmd, tenant, app] if cmd == "image-heal" => {
            image_heal = Some((tenant.parse()?, app.parse()?, None));
        }
        [cmd, tenant, app, flag, host] if cmd == "image-heal" && flag == "--drop-for-check" => {
            image_heal = Some((tenant.parse()?, app.parse()?, Some(host.clone())));
        }
        _ => anyhow::bail!(
            "usage: ruum-server [seed-dev <file> | migrate | telemetry | telemetry-shred <tenant> <app> <manager> <pairwise-subject> | storage-check | build-check | tree-repair [--apply] | registry-sweep [<tenant>] | image-heal <tenant> <app> [--drop-for-check <host>]]"
        ),
    }
    if storage_check {
        // Object storage only, with the server's settings (card S3-EP, see wiring.rs).
        return wiring::storage_check().await;
    }
    if build_check {
        // One build pod, no database (card EGRESS-1, see wiring.rs).
        return wiring::build_check().await;
    }

    // The signal has a handler from here on: a first process of a container ignores a signal
    // without one, and the stop of a pod that still starts would wait for its whole grace time.
    let serving = args.is_empty() || telemetry_only;
    let stop = if serving {
        shutdown::stop_on_signal()
    } else {
        shutdown::Stop::never()
    };

    // RUUM_MIGRATE=false without DATABASE_URL refuses to start (Kimi review of O-25, finding 6).
    let plan = migrate::plan(config.database_url.is_some(), migrate_only, config.migrate)?;
    let pool = if let Some(url) = &config.database_url {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(config.db_max_connections)
            // The limits of every statement, lock wait and idle transaction (card CORE-3).
            .connect_with(ruum_core::db_pool::core_options(
                url.parse().context("read DATABASE_URL")?,
            ))
            .await
            .context("connect to DATABASE_URL")?;
        let migrator = migrate::load(&config.migrations_dir).await?;
        if plan == migrate::Plan::Migrate {
            let applied = migrate::run(&pool, &migrator, migrate::LOCK_WAIT).await?;
            tracing::info!(applied, "migrations are up to date");
            if let Some(role) = &config.db_runtime_role {
                migrate::restrict_runtime_role(&pool, role).await?;
                tracing::info!(role = %role, "the runtime role cannot write _sqlx_migrations and has no DDL rights");
            }
            if migrate_only {
                return Ok(());
            }
        } else {
            // A serving pod of a rollout (RUUM_MIGRATE=false): the migration Job ran first.
            migrate::check(&pool, &migrator).await?;
            tracing::info!("the database has every migration of this release");
        }
        Some(pool)
    } else {
        tracing::warn!("DATABASE_URL is not set; using in-memory services");
        None
    };

    if let Some(apply) = tree_repair {
        // Before the services, which start the workers of a server: a comparison starts none.
        let pool = pool
            .as_ref()
            .context("tree-repair needs persistent storage")?;
        let cfg = ruum_core::authz::spicedb::SpiceDbConfig::from_env()
            .context("tree-repair needs SpiceDB (RUUM_SPICEDB_PRESHARED_KEY)")?;
        let engine = wiring::spicedb_engine(pool, cfg).await?;
        let r = ruum_core::nodes::repair::run(pool, &engine, apply).await?;
        for d in &r.differences {
            println!("tenant {}: {}", d.tenant, d.object);
            for u in &d.updates {
                match u {
                    ruum_core::authz::RelationshipUpdate::Touch(t) => println!("  + {t}"),
                    ruum_core::authz::RelationshipUpdate::Delete(t) => println!("  - {t}"),
                }
            }
        }
        println!(
            "{} tenants and {} nodes compared, {} differences{}",
            r.tenants,
            r.nodes,
            r.differences.len(),
            if apply {
                ", written to the engine through the outbox"
            } else {
                " (nothing changed; --apply writes them)"
            }
        );
        return Ok(());
    }
    let sweep_pool = pool.clone();
    let role = match (telemetry_only, serving) {
        (true, _) => wiring::Role::Telemetry,
        (_, true) => wiring::Role::Serve,
        _ => wiring::Role::Command,
    };
    let (services, workers) = wiring::services(&config.public_url, pool, role).await?;
    if let Some((tenant, app, manager, subject)) = erasure {
        anyhow::ensure!(
            sweep_pool.is_some(),
            "telemetry-shred needs persistent storage"
        );
        let ctx = ruum_core::Context {
            tenant,
            actor: ruum_core::Actor::user(manager),
            scope: None,
            idempotency_key: None,
        };
        let count = services
            .telemetry
            .erase_for_manager(&services, &ctx, app, subject)
            .await?;
        println!("{count} raw-copy keys removed");
        return Ok(());
    }
    if let Some((tenant, app, drop)) = image_heal {
        anyhow::ensure!(sweep_pool.is_some(), "image-heal needs persistent storage");
        anyhow::ensure!(
            services.apps.has_image_registry(),
            "image-heal needs the node22 builder with RUUM_BUILD_SWEEP_USER and RUUM_BUILD_SWEEP_PASSWORD_FILE"
        );
        // This process ends with the command: no rebuild in the background.
        services.apps.pause_background_heals();
        if let Some(host) = drop {
            let d = services
                .apps
                .drop_live_image_for_check(tenant, app, &host)
                .await?;
            println!(
                "deleted the live image {} of deployment {} and stopped its instances; the next request rebuilds it",
                d.digest, d.deployment
            );
            return Ok(());
        }
        // The build pod reaches this process, not the server beside it.
        let heal = services.apps.heal_live_image_now(tenant, app);
        let healed = wiring::with_build_channel(wiring::BUILDER.get(), heal).await;
        // The meters of the build (card I-8).
        services.usage.stop().await;
        return match healed?? {
            Ok(ruum_core::apps::image_heal::HealOutcome::Done { digest }) => {
                println!("rebuilt: the live deployment now names {digest}");
                Ok(())
            }
            Ok(other) => anyhow::bail!("the rebuild did not end well: {other:?}"),
            Err(ruum_core::apps::image_heal::HealAnswer::Present) => {
                println!("the live image is in the registry: nothing to rebuild");
                Ok(())
            }
            Err(answer) => anyhow::bail!("no rebuild began: {answer:?}"),
        };
    }
    if let Some(tenant) = registry_sweep {
        anyhow::ensure!(
            sweep_pool.is_some(),
            "registry-sweep needs persistent storage"
        );
        // This process ends with the command: no rebuild of a lost image in the background
        // (card APP-HEAL; the serving servers' sweep begins them).
        services.apps.pause_background_heals();
        anyhow::ensure!(
            services.apps.has_image_registry(),
            "registry-sweep needs the node22 builder with RUUM_BUILD_SWEEP_USER and RUUM_BUILD_SWEEP_PASSWORD_FILE"
        );
        let r = match tenant {
            Some(t) => services.apps.sweep_images(t).await?,
            None => services.apps.sweep_images_all().await?,
        };
        println!(
            "{} images deleted ({} bytes), {} repositories erased, {} deployments marked, {} tenants failed, {} deletes failed, {} repositories held (missing tenant or app row; see the log), {} lost release images rebuilding",
            r.deleted, r.bytes, r.erased, r.marked, r.failed, r.delete_failed, r.held, r.rebuilding
        );
        anyhow::ensure!(
            r.failed == 0 && r.delete_failed == 0,
            "the sweep of some tenants or images failed (see the log)"
        );
        // The erasure of a deleted tenant (card APP-HEAL): a build that ran at the deletion may
        // still push, so a run that deleted something is no proof.
        anyhow::ensure!(
            !r.unsettled,
            "the images are deleted, but the erasure is not proven yet: a build that still runs may push again. Run this command again 2 hours after the deletion of the tenant; the erasure is proven when that run deletes nothing"
        );
        return Ok(());
    }
    if let Some(out) = seed_out {
        return seed::run(&services, &config.public_url, &out).await;
    }
    if telemetry_only {
        // The telemetry role alone (card O-1b): the receiver, the shipper and the real store.
        let listeners = telemetry::bind(&config.telemetry).await?;
        let (receivers, shipping) =
            telemetry::start(&config.telemetry, &services, stop.clone(), listeners).await?;
        if stop.is_stopped() {
            return stopped_at_start(Some(shipping)).await;
        }
        workers.start_own();
        tokio::spawn(
            services
                .usage
                .clone()
                .run_flusher(ruum_core::usage::service::PASS_EVERY),
        );
        let drained = shutdown::drain(receivers, async {}, stop, config.shutdown_grace).await;
        // The meters since the last pass (card I-8), then the last logs.
        services.usage.stop().await;
        shipping.finish().await;
        log_drained(&drained?, config.shutdown_grace);
        return Ok(());
    }
    // A wrong object storage setting stops a serving process here, not at the first upload
    // (card S3-EP).
    wiring::check_object_storage().await?;
    let orphans = ruum_core::databases::provider::Orphans::setting(
        std::env::var("RUUM_DATABASE_ORPHANS").ok().as_deref(),
    )?;
    // Everything that can fail comes before the first piece of work: a start that fails leaves
    // nothing half done and ends the process with an error. The listeners stand from here; their
    // connections wait until the servers run.
    let bind = async |addr: &str, name: &str| {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind the address of {name}"))?;
        tracing::info!(addr = %addr, "listening ({name})");
        anyhow::Ok(listener)
    };
    let listener = bind(&config.bind, "RUUM_BIND").await?;
    let dav_listener = bind(&config.dav_bind, "RUUM_DAV_BIND").await?;
    // The internal listener (the edge's on-demand TLS `ask`, review 1 B-6), when configured.
    let internal_listener = match &config.internal_bind {
        Some(a) => Some(bind(a, "RUUM_INTERNAL_BIND").await?),
        None => None,
    };
    // The listener of `peer/tenant` alone (card RT-SEC, backlog T-275), when configured: the
    // network policy lets only the runtime API reach it.
    let peer_tenant_listener = match &config.peer_tenant_bind {
        Some(a) => Some(bind(a, "RUUM_PEER_TENANT_BIND").await?),
        None => None,
    };
    // The supervisor listener of the Kubernetes driver (backlog S-89), with the driver.
    let supervisor_listener = match wiring::SUPERVISOR.get() {
        Some(s) => Some((
            s,
            bind(&s.listen.to_string(), "RUUM_KUBE_SUPERVISOR_LISTEN").await?,
        )),
        None => None,
    };
    // The build channel of the Kubernetes builder (card I6-13), TLS with the pinned key.
    let build_listener = match wiring::BUILDER.get() {
        Some(b) => Some((
            b,
            bind(&b.listen.to_string(), "RUUM_BUILD_CHANNEL_LISTEN").await?,
        )),
        None => None,
    };
    let identity = ruum_core::identity::setup::IdentitySettings::from_env(&config.public_url)?;
    let mailer = ruum_core::identity::setup::mailer(&identity)?;
    // The usage of apps: the hard caps (known before the first request) and the storage snapshot
    // (card I-8).
    services
        .usage
        .first_check()
        .await
        .context("read the spaces that a usage cap stopped")?;
    let state = AppState::new(
        services.clone(),
        ApiConfig {
            public_url: config.public_url.clone(),
            content_url: config.content_url.clone(),
            dav_url: config.dav_url.clone(),
            signup: config.signup.clone().map(std::sync::Arc::new),
            platform_admins: std::sync::Arc::new(config.platform_admins.clone()),
            ..ApiConfig::default()
        },
    );
    if config.platform_admins.is_empty() {
        tracing::info!(
            "the admin console has no platform admins (RUUM_PLATFORM_ADMINS is not set)"
        );
    } else {
        tracing::info!(
            admins = config.platform_admins.len(),
            "the admin console is open to the listed platform admins"
        );
        if let Some(issuer) = config.oidc_issuer.as_deref()
            && config
                .platform_admins
                .issuers()
                .any(|i| i != issuer.trim_end_matches('/'))
        {
            tracing::warn!(
                "RUUM_PLATFORM_ADMINS lists an issuer that is not RUUM_OIDC_ISSUER; such an entry never matches a sign-in"
            );
        }
    }
    match &config.signup {
        Some(list) => tracing::info!(
            entries = list.len(),
            "sign-up is closed: only addresses on the allow-list can sign in and create spaces"
        ),
        None => tracing::info!("sign-up is open (RUUM_SIGNUP_ALLOWED_EMAILS is not set)"),
    }

    // The telemetry role next to the API, only with RUUM_TELEMETRY=on (card O-1b). Its receiver is
    // one of the servers: when it fails, the process ends.
    let (receivers, shipping) = if telemetry::starts_with_server(&config.telemetry) {
        let listeners = telemetry::bind(&config.telemetry).await?;
        let (receivers, shipping) =
            telemetry::start(&config.telemetry, &services, stop.clone(), listeners).await?;
        (Some(receivers), Some(shipping))
    } else {
        (None, None)
    };
    if stop.is_stopped() {
        return stopped_at_start(shipping).await;
    }
    let grace = config.shutdown_grace;
    // The rounds of the apps end at the signal: they do not begin again while the open requests
    // take their time.
    let (rounds, stopped) = (services.apps.clone(), stop.clone());
    tokio::spawn(async move {
        stopped.stopped().await;
        tracing::info!(
            grace_seconds = grace.as_secs(),
            "shutting down: no new connections; open requests may finish"
        );
        rounds.stop_rounds();
    });
    // From here on the server works.
    workers.start();
    // The delivery worker and the reconciler of typed nodes (card D-1).
    wiring::start_typed_node_tasks(&services);
    wiring::start_job_records_task(&services);
    // The scheduled catalog sync of the column classes (card K-1).
    tokio::spawn(ruum_core::databases::classes::run_scheduled_sync(
        services.databases.clone(),
        ruum_core::databases::classes::SYNC_EVERY,
    ));
    tokio::spawn(ruum_core::databases::access::grants::run_sweeper(
        services.databases.clone(),
    ));
    tokio::spawn(ruum_core::databases::backups::run_sweeper(
        services.databases.clone(),
    ));
    // The lens rebuild after a migration whose catalog sync failed (card D-2).
    tokio::spawn(ruum_core::databases::migrations::run_lens_sweeper(
        services.databases.clone(),
    ));
    // Database creates, branches and copies that no server works on any more, and the engine
    // databases that nobody knows (card DBCOPY).
    tokio::spawn(ruum_core::databases::provider::run_copy_sweeper(
        services.databases.clone(),
        orphans,
    ));
    // Template setups without a runner (a restart) end as failed (card L-2).
    tokio::spawn(ruum_core::templates::setup::run_sweeper(
        services.template_setups.clone(),
    ));
    // Issue reports: deletes `reporter_email` 30 days after close, clears ended holds and
    // retries failed hold releases (card X-2).
    tokio::spawn(ruum_core::issues::reports::run_sweeper(
        services.clone(),
        ruum_core::issues::reports::SWEEP_EVERY,
    ));
    tokio::spawn(
        services
            .usage
            .clone()
            .run(ruum_core::usage::service::PASS_EVERY),
    );
    tokio::spawn(
        services
            .usage
            .clone()
            .run_stopping_egress(ruum_core::usage::service::STOPPING_EGRESS_EVERY),
    );
    // Automatic rollback after a publish on server-side signals (card W-3c).
    tokio::spawn(ruum_core::apps::rollback::run_watcher(
        services.clone(),
        ruum_core::apps::rollback::WATCH_EVERY,
    ));
    // The changes that every gateway has heard of (card GW-FEED).
    tokio::spawn(
        services
            .gateway_feed
            .clone()
            .run_sweeper(ruum_core::gateway_invalidations::SWEEP_EVERY),
    );
    tokio::spawn(ruum_core::telemetry::erasure::run(
        sweep_pool.clone(),
        services.tenants.clone(),
        services.telemetry.raw_copies.clone(),
        ruum_core::telemetry::retention::LogRetention::new(services.telemetry.store().clone())
            .with_metrics_and_traces_delete(config.telemetry.metrics_traces_retention_delete),
    ));

    // The sweeper deletes what has ended: unused OAuth clients, OAuth codes, idempotency keys
    // and sessions.
    if let Some(pool) = &sweep_pool {
        tokio::spawn(ruum_core::identity::sweep::run(pool.clone(), SWEEP_EVERY));
        // The purge of expired trash (card FILES-SAFE): off unless RUUM_TRASH_PURGE says else.
        tokio::spawn(ruum_core::nodes::trash_sweep::run(
            pool.clone(),
            services.nodes.clone(),
            config.trash_purge,
            ruum_core::nodes::trash_sweep::SWEEP_EVERY,
        ));
        // The end of old records: audit, journal and query log (card ERASE-1).
        tokio::spawn(ruum_core::retention::run(pool.clone(), config.retention));
        // The clean-up of events between apps, and the people to erase from them (card R-6b1).
        let events = ruum_core::apps::events::postgres::PgEventStore::new(pool.clone());
        tokio::spawn(ruum_core::apps::events::upkeep::run(std::sync::Arc::new(
            events,
        )));
        // The mail outbox worker: share and invitation emails (decision 0003-3).
        tokio::spawn(ruum_core::mailing::outbox::run_worker(
            pool.clone(),
            mailer,
            identity.public_url.clone(),
            MAIL_EVERY,
        ));
    }

    if sweep_pool.is_none() {
        // The events in memory need the same clean-up (card R-6b3).
        let events = services.apps.deps().events.clone();
        tokio::spawn(ruum_core::apps::events::upkeep::run(events));
    }

    let platform = app::platform(state.clone(), config.request_timeout);
    let dav = app::dav(&state, config.request_timeout);

    // The peer address is the key of the rate limits (`ruum_api::limits`).
    let platform = axum::serve(
        listener,
        platform.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(stop.clone().stopped());
    let dav = axum::serve(dav_listener, dav.into_make_service())
        .with_graceful_shutdown(stop.clone().stopped());
    let internal = match internal_listener {
        Some(listener) => {
            // App hosts of the apps domain get certificates too (card I-6): the same domain as
            // the server's app addresses (RUUM_APPS_DOMAIN), plus verified custom domains when
            // RUUM_APPS_CUSTOM_DOMAINS is on (card W-5).
            let ask = ruum_api::internal::TlsAskConfig::for_content_url(
                &config.content_url,
                config.tls_ask_new_hosts_per_hour,
            )
            .with_apps_domain(&state.services.apps.deps().config.apps_domain)
            .with_custom_domains(state.services.apps.custom_domains_enabled());
            // With a listener of its own for `peer/tenant` (card RT-SEC, backlog T-275), the
            // route without a token is not on this listener, but for the steps of a deploy that
            // still run a runtime API from before that listener.
            let router = if config.peer_tenant_bind.is_some() && !config.peer_tenant_also_internal {
                ruum_api::internal::router_without_peer_tenant(state.clone(), ask)
            } else {
                ruum_api::internal::router(state.clone(), ask)
            };
            Some(
                axum::serve(listener, router.into_make_service())
                    .with_graceful_shutdown(stop.clone().stopped()),
            )
        }
        None => None,
    };
    let internal = async move {
        match internal {
            Some(serve) => serve.await,
            None => Ok(()),
        }
    };
    let peer_tenant = peer_tenant_listener.map(|listener| {
        axum::serve(
            listener,
            ruum_api::internal::peer_tenant_router(state.clone()).into_make_service(),
        )
        .with_graceful_shutdown(stop.clone().stopped())
    });
    let peer_tenant = async move {
        match peer_tenant {
            Some(serve) => serve.await,
            None => Ok(()),
        }
    };
    // Its own connection caps: the callers run untrusted code (Kimi re-check of I6-20 in run 16,
    // defect 4). TLS with the pinned key (backlog I620-2) when set.
    let supervisor = supervisor_listener.map(|(sup, listener)| {
        supervisor::serve(
            listener,
            supervisor::router(sup.driver.clone()),
            supervisor::Caps::default(),
            sup.tls.clone(),
            stop.clone().stopped(),
        )
    });
    let supervisor = async move {
        match supervisor {
            Some(serve) => serve.await,
            None => Ok(()),
        }
    };
    let builds = build_listener.map(|(b, listener)| {
        supervisor::serve(
            listener,
            build_channel::router(b.builder.clone()),
            build_channel::caps(),
            Some(b.tls.clone()),
            stop.clone().stopped(),
        )
    });
    let builds = async move {
        match builds {
            Some(serve) => serve.await,
            None => Ok(()),
        }
    };
    let telemetry = async move {
        match receivers {
            Some(serve) => serve.await,
            None => Ok(()),
        }
    };
    let servers = async move {
        tokio::try_join!(
            platform,
            dav,
            internal,
            peer_tenant,
            supervisor,
            builds,
            telemetry
        )
        .map(|_| ())
    };
    // What goes on without its request: the writes whose clients went away (card IDEMP-1), the
    // changes over WebDAV that run to their end (card MCPDAV), then the
    // publishes and the stages of previews (card PUBLISH-2), which such a write can still start.
    let apps = services.apps.clone();
    let work = async move {
        ruum_api::auth::keyed_writes_done().await;
        ruum_webdav::changes_done().await;
        apps.stop_rounds();
        apps.background_idle().await
    };
    let drained = shutdown::drain(servers, work, stop, grace).await;
    // The meters since the last pass (card I-8), then the last logs.
    services.usage.stop().await;
    if let Some(shipping) = shipping {
        shipping.finish().await;
    }
    log_drained(&drained?, grace);
    Ok(())
}

/// The end of a process whose stop signal came while it started: no worker began, so only the last
/// logs are left.
async fn stopped_at_start(shipping: Option<telemetry::Shipping>) -> anyhow::Result<()> {
    tracing::info!("the stop signal came during the start: nothing begins; bye");
    if let Some(shipping) = shipping {
        shipping.finish().await;
    }
    Ok(())
}

fn log_drained(drained: &shutdown::Drained, grace: Duration) {
    match drained {
        shutdown::Drained::Ended | shutdown::Drained::Clean => {
            tracing::info!("every connection is closed and no publish runs; bye")
        }
        shutdown::Drained::TimedOut => tracing::warn!(
            grace_seconds = grace.as_secs(),
            "connections, writes or publishes still open at the end of the grace time; closing them"
        ),
    }
}
