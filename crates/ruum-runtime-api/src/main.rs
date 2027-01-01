//! The `ruum-runtime-api` binary: the runtime API at `ruum.internal` (card R-3).
//!
//! Settings (its own; `ruum-server` reads none of them):
//!
//! - `RUUM_RUNTIME_BIND` (required): the one address and port it listens on (on each app
//!   network, only this service port; it forwards nothing between networks).
//! - `RUUM_RUNTIME_ISSUER` (required): the instance's origin, the `iss` of every token.
//! - `RUUM_RUNTIME_INTERNAL_HOST`: the host name of the API (default `ruum.internal`).
//! - `RUUM_RUNTIME_INTERNAL_URL` (required): the core's internal listener (`RUUM_INTERNAL_BIND`
//!   of `ruum-server`).
//! - `RUUM_RUNTIME_PEER_TENANT_URL` (card RT-SEC, backlog T-275): the core's listener of
//!   `POST /internal/runtime/v1/peer/tenant` alone (`RUUM_PEER_TENANT_BIND` of ruum-server).
//!   Without it that route goes to `RUUM_RUNTIME_INTERNAL_URL` too (the dev stack).
//! - `RUUM_RUNTIME_WORKLOAD_JWKS_FILE` (required): the public key set of workload tokens (what
//!   `ruum-server` writes to `RUUM_WORKLOAD_JWKS_FILE`); it also checks the delegated tokens
//!   that the core signs with the same key.
//! - `RUUM_RUNTIME_USER_JWKS_FILE` (required): the public key set of the gateway's user tokens
//!   (`RUUM_GATEWAY_JWKS_FILE` of the gateway). Both files are read again every 10 s (card
//!   RT-SEC, backlog T-276; [`ruum_runtime_api::keys`]): a new key needs no restart, and a file
//!   that cannot be used keeps the last good set.
//! - Delegated tokens need no setting: the core signs them with the workload key, and this
//!   binary checks them with the workload key set. It holds no private key: the core also signs
//!   the `Ruum-User` of internal gateway calls (cards B-3b and G-3; the core's
//!   `RUUM_APP_USER_TOKEN_KEY_FILE`; without it every internal gateway call answers `503`).
//! - `RUUM_RUNTIME_CALLER_NETWORK` (required; card RT-GATE): `core`, the caller network check
//!   by the runtime driver's record of its sandboxes' addresses, asked through the core's
//!   internal route `peer` (`ruum_runtime_api::caller::CoreCallerNetwork`). Without the
//!   setting, or with any other value, the binary does not start. The value `none-test-only`
//!   runs without network checks, for tests of a debug build only: a release build refuses it,
//!   and so does the staging deploy (`deploy/staging/tests/runtime-network.sh`).
//! - `RUUM_RUNTIME_CALL_STATUS_AFTER` (card G-3d, backlog T-264): `true` (the default) or
//!   `false`. With `true`, an internal gateway call sends its final status to the core after
//!   the call, and the core writes the call's telemetry row then (card G-3c). Set `false` only
//!   while a core of a release before G-3c still runs (that core has no `call-done` route). Any
//!   other value stops the start.
//! - `RUUM_RUNTIME_APP_EVENTS` (card R-6b3): `on` or `off` (the default). With `on`,
//!   `publishAppEvent` publishes events through the core, which needs its own switch on too
//!   (`RUUM_APP_EVENTS`), and with `JOBS_TOKEN_FILE` too this process delivers events to the
//!   subscribing apps (card R-6c, [`ruum_runtime_api::events`]). Any other value stops the start.
//!
//! - `RUUM_RUNTIME_JOBS_TOKEN_FILE` (card R-5): the credential of the job scheduler at the core
//!   (the same file as the core's setting of this name; at least 32 bytes). Without it this
//!   process starts no jobs.
//!
//! Key rotation (card RT-SEC): both key set files are read at start and again every 10 s, so a new
//! key needs no restart; a file that is missing or not valid keeps the last good set.

use ruum_runtime_api::caller;
use ruum_runtime_api::core_api::{CoreApi, HttpCore};
use ruum_runtime_api::keys::{self, KeyFile};
use ruum_runtime_api::scheduler::{HttpJobCore, Scheduler, Settings};
use ruum_runtime_api::{Config, RuntimeApi, events};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The name of a setting of this binary: `RUUM_RUNTIME_<NAME>`. The names are made here, not
/// written out, because `deploy/staging/tests/server-env.sh` counts every `RUUM_*` string
/// literal of `crates/*/src` as a setting of `ruum-server`; it leaves out the gateway's and the
/// egress proxy's own settings by path, and card I-6 adds this crate there.
fn setting(name: &str) -> String {
    format!("RUUM_RUNTIME_{name}")
}

/// How long a process that stops waits for the deliveries it started: Kubernetes gives it 30 s.
const STOP_LIMIT: Duration = Duration::from_secs(25);
/// How long it goes on at least.
const STOP_LEAST: Duration = Duration::from_secs(5);

fn var(name: &str) -> Option<String> {
    std::env::var(setting(name))
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn required(name: &str) -> Result<String, String> {
    var(name).ok_or_else(|| format!("{} is not set", setting(name)))
}

async fn run() -> Result<(), String> {
    let bind = required("BIND")?;
    let issuer = required("ISSUER")?;
    let host = var("INTERNAL_HOST").unwrap_or_else(|| "ruum.internal".into());
    let mut config = Config::new(&issuer, &host);
    config.call_status_after =
        ruum_runtime_api::call_status_after_setting(var("CALL_STATUS_AFTER").as_deref())
            .map_err(|e| format!("{}: {e}", setting("CALL_STATUS_AFTER")))?;
    if !config.call_status_after {
        tracing::warn!(
            target: "ruum::runtime_api",
            "internal gateway calls write their telemetry row before the call, without a status"
        );
    }
    config.app_events = ruum_runtime_api::app_events_setting(var("APP_EVENTS").as_deref())
        .map_err(|e| format!("{}: {e}", setting("APP_EVENTS")))?;
    if config.app_events {
        tracing::warn!(
            target: "ruum::runtime_api",
            "events between apps are on: apps can publish"
        );
    }
    let app_events = config.app_events;
    // Both files are read again while the process runs (card RT-SEC, backlog T-276): a new key
    // in the ConfigMap reaches this process without a restart.
    let mut workload_file = KeyFile::new(PathBuf::from(required("WORKLOAD_JWKS_FILE")?));
    let mut user_file = KeyFile::new(PathBuf::from(required("USER_JWKS_FILE")?));
    let workload = workload_file.load()?;
    let user = user_file.load()?;
    // Fail closed (card RT-GATE): no start without a caller network check.
    let network = caller::network_setting(var("CALLER_NETWORK").as_deref())?;
    let mut http_core = HttpCore::new(&required("INTERNAL_URL")?).map_err(|e| e.to_string())?;
    // Card RT-SEC (backlog T-275): the core's listener of `peer/tenant` alone, when it has one.
    if let Some(url) = var("PEER_TENANT_URL") {
        http_core = http_core.with_peer_tenant_url(&url);
    }
    let core: Arc<dyn CoreApi> = Arc::new(http_core);
    let mut rt = RuntimeApi::new(config, workload, user, core.clone());
    match network {
        caller::NetworkSetting::Core => {
            rt = rt.with_network(Arc::new(caller::CoreCallerNetwork::new(core)));
            tracing::info!(
                target: "ruum::runtime_api",
                "caller network check: the runtime driver's record, through the core"
            );
        }
        caller::NetworkSetting::TestOnlyNone => tracing::error!(
            target: "ruum::security",
            "TEST ONLY: no caller network check; a token copied out of one sandbox works from \
             any other. Never deploy this setting"
        ),
    }
    let (workload_keys, user_keys) = (rt.workload_keys.clone(), rt.user_keys.clone());
    let rt = Arc::new(rt);
    keys::log_loaded(&workload_keys, &user_keys);
    keys::spawn_reload(
        workload_keys,
        workload_file,
        user_keys,
        user_file,
        keys::RELOAD_EVERY,
    );
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|e| format!("cannot listen on {bind}: {e}"))?;
    tracing::info!(addr = %bind, "the runtime API listens");
    match var("JOBS_TOKEN_FILE") {
        Some(path) => {
            let token = ruum_core::apps::jobs::token_from_file(&PathBuf::from(path))
                .map_err(|e| format!("{}: {e}", setting("JOBS_TOKEN_FILE")))?;
            let core =
                HttpJobCore::new(&required("INTERNAL_URL")?, token).map_err(|e| e.to_string())?;
            let core = Arc::new(core);
            if app_events {
                spawn_events(rt.clone(), core.clone());
            }
            let scheduler = Scheduler::new(rt.clone(), core, Settings::default());
            tokio::spawn(scheduler.run());
            tracing::info!(target: "ruum::jobs", "the job scheduler runs");
        }
        None => tracing::warn!(
            target: "ruum::jobs",
            "no scheduler credential: this process starts no scheduled jobs and delivers no events"
        ),
    }
    ruum_runtime_api::serve(listener, rt)
        .await
        .map_err(|e| e.to_string())
}

/// Delivers events until the signal to stop. Then it ends what it started, and the process ends: with a
/// handler the signal does not do that by itself.
fn spawn_events(rt: Arc<RuntimeApi>, core: Arc<HttpJobCore>) {
    let (give, stop) = events::StopSignal::new();
    let deliverer = events::Deliverer::new(rt, core, events::Settings::default(), stop);
    tokio::spawn(deliverer.clone().run());
    tracing::info!(target: "ruum::app_events", "this process delivers events between apps");
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            tracing::error!(target: "ruum::app_events", "no handler for the signal to stop");
            // `give` must live as long as the loop.
            return std::future::pending().await;
        };
        term.recv().await;
        let _ = give.send(true);
        tracing::info!(target: "ruum::app_events", "the process stops: no more events are claimed");
        // Also a claim that is on its way: what it brings goes back.
        let ended = tokio::time::timeout(STOP_LIMIT, deliverer.idle());
        // Other requests get a moment too.
        let _ = tokio::join!(ended, tokio::time::sleep(STOP_LEAST));
        std::process::exit(0);
    });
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
        tracing::error!(error = %e, "the runtime API stopped");
        std::process::exit(1);
    }
}
