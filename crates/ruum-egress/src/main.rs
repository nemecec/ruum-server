//! The `ruum-egress` binary: reads the configuration from the environment (crate README),
//! refuses to start on a bad one, and serves the proxy and control listeners until SIGTERM. Then
//! the open tunnels get their time and the last byte counters are taken ([`ruum_egress::Running::stop`]).

use std::sync::Arc;

use ruum_egress::config::{Config, SETTINGS};
use ruum_egress::proxy::TracingLog;
use ruum_egress::resolver::SystemResolver;
use ruum_egress::{COLLECT_LIMIT, Options, start};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

/// Ends the start with an error that names the setting, never its value.
fn refuse(why: impl std::fmt::Display) -> ! {
    eprintln!("ruum-egress: {why}");
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    // First: a first process of a container ignores a signal that has no handler. `docker stop`
    // and the kubelet send SIGTERM; a terminal sends SIGINT.
    let mut term = signal(SignalKind::terminate())
        .unwrap_or_else(|e| refuse(format!("cannot watch SIGTERM: {e}")));
    let mut int = signal(SignalKind::interrupt())
        .unwrap_or_else(|e| refuse(format!("cannot watch SIGINT: {e}")));

    for name in SETTINGS {
        if std::env::var_os(name).is_some_and(|v| v.to_str().is_none()) {
            refuse(format!(
                "configuration error: {name} cannot be read: it is no text"
            ));
        }
    }
    let config = Config::from_vars(|name| std::env::var(name).ok())
        .unwrap_or_else(|e| refuse(format!("configuration error: {e}")));
    let filter = std::env::var("RUUM_EGRESS_LOG").unwrap_or_else(|_| "info".to_string());
    let filter = EnvFilter::try_new(filter)
        .unwrap_or_else(|_| refuse("configuration error: RUUM_EGRESS_LOG is no log filter"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let opts = Options::new(Arc::new(SystemResolver), Arc::new(TracingLog));
    let mut running = start(config, opts)
        .await
        .unwrap_or_else(|e| refuse(format!("cannot listen: {e}")));
    tokio::select! {
        r = &mut running.proxy_task => {
            eprintln!("ruum-egress: the proxy listener stopped: {r:?}");
            std::process::exit(1);
        }
        r = &mut running.control_task => {
            eprintln!("ruum-egress: the control listener stopped: {r:?}");
            std::process::exit(1);
        }
        _ = int.recv() => {}
        _ = term.recv() => {}
    }
    if running.stop(COLLECT_LIMIT).await {
        tracing::info!("ruum-egress ended");
    } else {
        tracing::warn!(
            "ruum-egress ended; nobody took its last byte counters, they are not counted"
        );
    }
}
