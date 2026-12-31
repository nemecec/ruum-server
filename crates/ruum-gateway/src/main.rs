//! The `ruum-gateway` binary: the app gateway on its own listener (decision 0006-1).
//!
//! At SIGTERM it takes no new connection; open answers get 20 s, WebSockets close with `1012` within
//! 10 s, and the last counts are written in 5 s more (`ruum_gateway::StopTimes`).
//!
//! Settings (the gateway's own; `ruum-server` reads none of them). One that is set but empty or
//! wrong stops the start with its name:
//!
//! - `RUUM_GATEWAY_BIND` (required): the one address and port it listens on. It opens no other
//!   listener and forwards nothing between networks.
//! - `RUUM_APPS_DOMAIN`: the apps domain (default `ruumapps.localhost`).
//! - `RUUM_GATEWAY_ISSUER` (required): the instance's origin, the `iss` of user tokens.
//! - `RUUM_GATEWAY_PLATFORM_URL`: where the platform's `/v1/auth/login` is (default: the issuer).
//! - `RUUM_GATEWAY_UI_ORIGIN`: the Ruum UI origin, the `frame-ancestors` of previews (default:
//!   the platform URL).
//! - `RUUM_GATEWAY_INTERNAL_URL` (required): the core's internal listener (`RUUM_INTERNAL_BIND`
//!   of `ruum-server`), never reachable from the internet.
//! - `RUUM_GATEWAY_DATABASE_URL` (required): Postgres as the gateway's role, which may only
//!   execute `ruum_app_host_lookup`, `ruum_app_moved_lookup` (migration 0029),
//!   `ruum_partner_key_lookup` (migration 0034), `ruum_app_domain_lookup` (migration 0038) and
//!   the nine `ruum_gateway_report_*` functions of the report state (migration 0045) and the
//!   three `ruum_gateway_visit_*` functions of the shared visit map (migration 0046) and
//!   `ruum_gateway_trace_claim` (migration 0073). Three
//!   pools of this URL: one of 8 connections for the lookups, the report store's own of 4
//!   (`PgReportStore::pool`: a 2 s wait for a connection, `statement_timeout` 5 s,
//!   `lock_timeout` 2 s), so reports can never take the connections that app requests need
//!   (review of GW-SHARED, finding 1), and the visit store's own of 1 (`PgVisitStore::pool`: a
//!   1 s wait, the same timeouts), so the visit map never takes the report state's (Kimi's
//!   final re-check of run 39). At most 13 connections per replica.
//! - `RUUM_GATEWAY_TOKEN_KEY_FILE` (required): the user-token key, a file with the Ed25519 seed as
//!   base64url (never an environment value). `RUUM_GATEWAY_JWKS_FILE` (optional): where to write
//!   the public key set at start, for the runtime and the SDK.
//! - The gateway holds no object store key (decision 0008-4): static files come through links
//!   that the core's internal listener signs for one object and one minute.
//! - Sandboxes (card G-1b; whole seconds or counts, each above zero): `RUUM_GATEWAY_WAKE_HOLD`
//!   (default 10): how long a request is held while its app starts; `RUUM_GATEWAY_HOLD_PER_APP`
//!   (64), `RUUM_GATEWAY_HOLD_PER_TENANT` (256) and `RUUM_GATEWAY_HOLD_GLOBAL` (1024): held
//!   requests per deployment, per tenant and in all; `RUUM_GATEWAY_WS_PER_APP` (256),
//!   `RUUM_GATEWAY_WS_PER_VISITOR` (64, one visitor of an app),
//!   `RUUM_GATEWAY_WS_PER_TENANT` (2048) and `RUUM_GATEWAY_WS_GLOBAL` (8192): open WebSockets per
//!   app, per tenant and in all; `RUUM_GATEWAY_OPEN_PER_APP` (128),
//!   `RUUM_GATEWAY_OPEN_PER_VISITOR` (100), `RUUM_GATEWAY_OPEN_PER_TENANT`
//!   (256) and `RUUM_GATEWAY_OPEN_GLOBAL` (1024): open requests to apps and static files, until
//!   the answer's body ended (card GW-2; at worst 1 MiB each); `RUUM_GATEWAY_CONNECTIONS`
//!   (12288): open connections in all; `RUUM_GATEWAY_UPSTREAM_TIMEOUT` (60): until the head of an app's
//!   answer; `RUUM_GATEWAY_WS_IDLE` (600): an idle WebSocket closes. Where an instance runs comes
//!   from the core's internal listener (`RUUM_GATEWAY_INTERNAL_URL`), never from a setting.
//! - Browser telemetry (card G-2): `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE` (optional): the file
//!   holding the bearer credential the gateway sends to the core's internal browser-telemetry
//!   route (never an environment value); without it telemetry batches fail closed. The request
//!   counts of the deployments (usage and automatic rollback) and the reports of open connections
//!   (card LR-2) use the same credential; without it the core takes none, and an app sleeps after its
//!   idle time also while a connection to it is in use.
//!   `RUUM_GATEWAY_REPORTS_WIDGET_ENABLED` (`on`/`off`, default `off`): server switch for the
//!   report widget button in `/.ruum/v1/script.js` (card G-4 serves the handoff; the switch
//!   stays off until card U-4b builds the report page).
//! - The report origin (card G-4): `RUUM_GATEWAY_REPORT_ORIGIN` (default the platform URL): the
//!   platform origin whose `/.ruum-report/v1/` paths Caddy routes to the gateway and whose
//!   `/report/callback` gets the handoff code. The report calls to the core use the credential of
//!   `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`; without it they fail closed (`503`). The handoff codes,
//!   report sessions and report limit windows live in Postgres (card GW-SHARED: the functions
//!   of migration 0045 through `RUUM_GATEWAY_DATABASE_URL`), so every replica shares them;
//!   their payloads are sealed with a key derived from the user-token key, which every replica
//!   holds. A sweep every minute deletes what expired. The visit map (the traces and raw-copy
//!   locators of a visit) is shared too (card REPORT-5, backlog T-325): each replica writes its
//!   new entries about once a second through the report store's pool, and a report reads the
//!   entries of every replica.
//! - Custom domains (card W-5): `RUUM_GATEWAY_CUSTOM_DOMAINS` (`on`/`off`, default `off`): the
//!   gateway resolves hosts outside the apps domain through `ruum_app_domain_lookup`. Off, every
//!   such host gets the gateway's `404` at once, with no lookup (the chart turns it on with
//!   `apps.customDomains.enabled`, together with `RUUM_APPS_CUSTOM_DOMAINS` of `ruum-server`).

use ruum_gateway::connections::ConnectionConfig;
use ruum_gateway::core_api::HttpCore;
use ruum_gateway::domains::PgCustomDomainLookup;
use ruum_gateway::host::PgHostLookup;
use ruum_gateway::invalidations::{FollowerConfig, HttpFeed, spawn_follower};
use ruum_gateway::partner::PgPartnerKeyLookup;
use ruum_gateway::proxy::ProxyConfig;
use ruum_gateway::reports::{HttpReportCore, PgReportStore, ReportConfig};
use ruum_gateway::sandbox::{HoldConfig, HttpSandboxes};
use ruum_gateway::static_files::HttpSiteFiles;
use ruum_gateway::telemetry::{HttpTelemetrySink, NoTelemetrySink, TelemetryConfig, TelemetrySink};
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::visit_store::{FLUSH_EVERY, PgVisitStore};
use ruum_gateway::{Config, Gateway, StopTimes};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// A setting; one that is set but empty, or no text, stops the start with its name.
fn var(name: &str) -> Result<Option<String>, String> {
    ruum_core::process::setting(name)
}

fn required(name: &str) -> Result<String, String> {
    var(name)?.ok_or_else(|| format!("{name} is not set"))
}

/// A whole number above zero, or `default` when the setting is not there.
fn count(name: &str, default: u64) -> Result<u64, String> {
    match var(name)? {
        None => Ok(default),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("{name} must be a whole number above zero")),
    }
}

fn hold_config() -> Result<HoldConfig, String> {
    let d = HoldConfig::default();
    let size = |name: &str, default: usize| {
        count(name, default as u64)
            .and_then(|n| usize::try_from(n).map_err(|_| format!("{name} is too large")))
    };
    Ok(HoldConfig {
        hold: Duration::from_secs(count("RUUM_GATEWAY_WAKE_HOLD", d.hold.as_secs())?),
        per_app: size("RUUM_GATEWAY_HOLD_PER_APP", d.per_app)?,
        per_tenant: size("RUUM_GATEWAY_HOLD_PER_TENANT", d.per_tenant)?,
        global: size("RUUM_GATEWAY_HOLD_GLOBAL", d.global)?,
        ws_per_app: size("RUUM_GATEWAY_WS_PER_APP", d.ws_per_app)?,
        ws_per_visitor: size("RUUM_GATEWAY_WS_PER_VISITOR", d.ws_per_visitor)?,
        ws_per_tenant: size("RUUM_GATEWAY_WS_PER_TENANT", d.ws_per_tenant)?,
        ws_global: size("RUUM_GATEWAY_WS_GLOBAL", d.ws_global)?,
        open_per_app: size("RUUM_GATEWAY_OPEN_PER_APP", d.open_per_app)?,
        open_per_visitor: size("RUUM_GATEWAY_OPEN_PER_VISITOR", d.open_per_visitor)?,
        open_per_tenant: size("RUUM_GATEWAY_OPEN_PER_TENANT", d.open_per_tenant)?,
        open_global: size("RUUM_GATEWAY_OPEN_GLOBAL", d.open_global)?,
        retry: d.retry,
    })
}

fn connection_config() -> Result<ConnectionConfig, String> {
    let d = ConnectionConfig::default();
    let most = count("RUUM_GATEWAY_CONNECTIONS", d.most as u64)?;
    Ok(ConnectionConfig {
        most: usize::try_from(most)
            .ok()
            .filter(|n| *n <= tokio::sync::Semaphore::MAX_PERMITS)
            .ok_or("RUUM_GATEWAY_CONNECTIONS is too large")?,
        ..d
    })
}

fn switch(name: &str, default: bool) -> Result<bool, String> {
    match var(name)? {
        None => Ok(default),
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" => Ok(true),
            "off" | "false" | "0" => Ok(false),
            _ => Err(format!("{name} must be on or off")),
        },
    }
}

fn proxy_config() -> Result<ProxyConfig, String> {
    let d = ProxyConfig::default();
    Ok(ProxyConfig {
        first_byte: Duration::from_secs(count(
            "RUUM_GATEWAY_UPSTREAM_TIMEOUT",
            d.first_byte.as_secs(),
        )?),
        ws_idle: Duration::from_secs(count("RUUM_GATEWAY_WS_IDLE", d.ws_idle.as_secs())?),
        ..d
    })
}

async fn run() -> Result<(), String> {
    // First: a first process of a container ignores a signal that has no handler.
    let stop = ruum_core::process::stop_on_signal();
    let bind = required("RUUM_GATEWAY_BIND")?;
    let issuer = required("RUUM_GATEWAY_ISSUER")?;
    let platform_url = var("RUUM_GATEWAY_PLATFORM_URL")?.unwrap_or_else(|| issuer.clone());
    let config = Config {
        apps_domain: var("RUUM_APPS_DOMAIN")?.unwrap_or_else(|| "ruumapps.localhost".into()),
        ui_origin: var("RUUM_GATEWAY_UI_ORIGIN")?.unwrap_or_else(|| platform_url.clone()),
        platform_url,
    };
    let key_file = PathBuf::from(required("RUUM_GATEWAY_TOKEN_KEY_FILE")?);
    let tokens = UserTokenSigner::from_key_file(&issuer, &key_file).map_err(|e| e.to_string())?;
    if let Some(out) = var("RUUM_GATEWAY_JWKS_FILE")? {
        let jwks = serde_json::to_vec_pretty(&tokens.jwks()).map_err(|e| e.to_string())?;
        std::fs::write(&out, jwks).map_err(|e| {
            format!(
                "cannot write the file of RUUM_GATEWAY_JWKS_FILE: {}",
                e.kind()
            )
        })?;
    }
    let database_url = required("RUUM_GATEWAY_DATABASE_URL")?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_lazy(&database_url)
        .map_err(|e| format!("RUUM_GATEWAY_DATABASE_URL: {e}"))?;
    // The report store's own small pool with bounded waits (review of GW-SHARED, finding 1). Its
    // connections are open before the first visitor comes (card GATEWAY-LOAD).
    let report_pool = PgReportStore::pool(&database_url)
        .await
        .map_err(|e| format!("RUUM_GATEWAY_DATABASE_URL: {e}"))?;
    let internal = required("RUUM_GATEWAY_INTERNAL_URL")?;
    let sandboxes = HttpSandboxes::new(&internal).map_err(|e| e.to_string())?;
    let sites = HttpSiteFiles::new(&internal).map_err(|e| e.to_string())?;
    let telemetry_sink: Arc<dyn TelemetrySink> = match var("RUUM_GATEWAY_TELEMETRY_TOKEN_FILE")? {
        Some(path) => Arc::new(
            HttpTelemetrySink::from_token_file(&internal, std::path::Path::new(&path))
                .map_err(|e| e.to_string())?,
        ),
        None => Arc::new(NoTelemetrySink),
    };
    let gateway_token = match var("RUUM_GATEWAY_TELEMETRY_TOKEN_FILE")? {
        Some(path) => {
            // `from_token_file` above refused a missing and an empty file.
            let raw = std::fs::read_to_string(&path).map_err(|e| {
                format!(
                    "cannot read the file of RUUM_GATEWAY_TELEMETRY_TOKEN_FILE: {}",
                    e.kind()
                )
            })?;
            Some(ruum_core::runtime::SecretValue::new(raw.trim().to_owned()))
        }
        None => None,
    };
    if gateway_token.is_none() {
        tracing::warn!(
            "RUUM_GATEWAY_TELEMETRY_TOKEN_FILE is not set: the core takes no request counts of \
             this gateway (no request usage, no automatic rollback) and no reports, and an app \
             sleeps under an open connection"
        );
    }
    let core = HttpCore::new(&internal)
        .map_err(|e| e.to_string())?
        .with_token(gateway_token.clone());
    let invalidation_feed =
        HttpFeed::new(&internal, gateway_token.clone()).map_err(|e| e.to_string())?;
    let report_origin =
        var("RUUM_GATEWAY_REPORT_ORIGIN")?.unwrap_or_else(|| config.platform_url.clone());
    let report_config = ReportConfig::of_platform_url(&report_origin)
        .ok_or("RUUM_GATEWAY_REPORT_ORIGIN (or the platform URL without it) is not a URL")?;
    let report_core = HttpReportCore::new(&internal, gateway_token).map_err(|e| e.to_string())?;
    // The shared visit map has a pool of its own (one connection, bounded waits), so its
    // flushes, sweeps and reads never take the report state's connections (Kimi's final
    // re-check of run 39). At most 13 connections per replica in all
    // (deploy/staging/README.md "Connection budget").
    let visit_pool =
        PgVisitStore::pool(&database_url).map_err(|e| format!("RUUM_GATEWAY_DATABASE_URL: {e}"))?;
    let visit_store = Arc::new(PgVisitStore::new(visit_pool, &tokens));
    let report_store = Arc::new(PgReportStore::new(report_pool, &tokens));
    let telemetry_config = TelemetryConfig {
        report_widget_enabled: switch("RUUM_GATEWAY_REPORTS_WIDGET_ENABLED", false)?,
        ..TelemetryConfig::default()
    };
    let mut gateway = Gateway::new(
        config,
        Arc::new(PgHostLookup::new(pool.clone())),
        Arc::new(core),
        tokens,
        Arc::new(sites),
    )
    .with_partner_keys(Arc::new(PgPartnerKeyLookup::new(pool.clone())));
    if switch("RUUM_GATEWAY_CUSTOM_DOMAINS", false)? {
        gateway = gateway.with_custom_domains(Arc::new(PgCustomDomainLookup::new(pool)));
    }
    let gw = Arc::new(
        gateway
            .with_sandboxes(Arc::new(sandboxes), hold_config()?)
            .with_proxy(proxy_config()?)
            .with_connections(connection_config()?)
            .with_telemetry(telemetry_sink, telemetry_config)
            .with_reports(report_config, Arc::new(report_core))
            .with_report_store(report_store)
            .with_visit_store(visit_store)
            .with_stop(stop, StopTimes::default()),
    );
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|e| format!("cannot listen on the address of RUUM_GATEWAY_BIND: {e}"))?;
    ruum_gateway::spawn_metrics_flusher(gw.clone(), Duration::from_secs(5));
    ruum_gateway::spawn_activity_reporter(gw.clone());
    ruum_gateway::reports::spawn_report_sweeper(gw.clone(), Duration::from_secs(60));
    ruum_gateway::visit_store::spawn_visit_flusher(gw.clone(), FLUSH_EVERY);
    spawn_follower(
        gw.clone(),
        Arc::new(invalidation_feed),
        FollowerConfig::default(),
    );
    tracing::info!(addr = %bind, "the app gateway listens");
    ruum_gateway::serve(listener, gw)
        .await
        .map_err(|e| e.to_string())
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .json()
        .init();
    if let Err(e) = run().await {
        tracing::error!(error = %e, "the app gateway stopped");
        std::process::exit(1);
    }
}
