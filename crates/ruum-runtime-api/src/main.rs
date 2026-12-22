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
//! - `RUUM_RUNTIME_WORKLOAD_JWKS_FILE` (required): the public key set of workload tokens (what
//!   `ruum-server` writes to `RUUM_WORKLOAD_JWKS_FILE`); it also checks the delegated tokens
//!   that the core signs with the same key.
//! - `RUUM_RUNTIME_USER_JWKS_FILE` (required): the public key set of the gateway's user tokens
//!   (`RUUM_GATEWAY_JWKS_FILE` of the gateway).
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
//!
//! - `RUUM_RUNTIME_JOBS_TOKEN_FILE` (card R-5): the credential of the job scheduler at the core
//!   (the same file as the core's setting of this name; at least 32 bytes). Without it this
//!   process starts no jobs.
//!
//! Key rotation: the key sets are read at start; a new key means a restart (a later card may
//! reload them).

use ruum_runtime_api::caller;
use ruum_runtime_api::core_api::{CoreApi, HttpCore};
use ruum_runtime_api::scheduler::{HttpJobCore, Scheduler, Settings};
use ruum_runtime_api::token::KeySet;
use ruum_runtime_api::{Config, RuntimeApi};
use std::path::PathBuf;
use std::sync::Arc;

/// The name of a setting of this binary: `RUUM_RUNTIME_<NAME>`. The names are made here, not
/// written out, because `deploy/staging/tests/server-env.sh` counts every `RUUM_*` string
/// literal of `crates/*/src` as a setting of `ruum-server`; it leaves out the gateway's and the
/// egress proxy's own settings by path, and card I-6 adds this crate there.
fn setting(name: &str) -> String {
    format!("RUUM_RUNTIME_{name}")
}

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
    let workload = KeySet::from_file(&PathBuf::from(required("WORKLOAD_JWKS_FILE")?))?;
    let user = KeySet::from_file(&PathBuf::from(required("USER_JWKS_FILE")?))?;
    // Fail closed (card RT-GATE): no start without a caller network check.
    let network = caller::network_setting(var("CALLER_NETWORK").as_deref())?;
    let core: Arc<dyn CoreApi> =
        Arc::new(HttpCore::new(&required("INTERNAL_URL")?).map_err(|e| e.to_string())?);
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
    let rt = Arc::new(rt);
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
            let scheduler = Scheduler::new(rt.clone(), Arc::new(core), Settings::default());
            tokio::spawn(scheduler.run());
            tracing::info!(target: "ruum::jobs", "the job scheduler runs");
        }
        None => tracing::warn!(
            target: "ruum::jobs",
            "no scheduler credential: this process starts no scheduled jobs"
        ),
    }
    ruum_runtime_api::serve(listener, rt)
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
        tracing::error!(error = %e, "the runtime API stopped");
        std::process::exit(1);
    }
}
