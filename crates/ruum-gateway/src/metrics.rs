//! Per-deployment server-side HTTP counters for automatic rollback (card W-3c; `docs/STEP3.md`
//! "Deploy, publish, roll back", decision 0006-17).
//!
//! Only **live** deployments are counted, and only after a request passed host resolution and
//! access checks (`check::check`). Browser telemetry (`/.ruum/v1/telemetry`), gateway auth
//! endpoints (`/.ruum/*`), client `4xx` responses (including `4xx` from the app's own handler),
//! body-size refusals (`413`), and platform capacity/hold/availability `503` pages
//! (`Route::OverLimit`, `Route::Starting`, `Route::Busy`, `Route::Unavailable`, WebSocket limits)
//! never count as server-side deployment errors.

use crate::Site;
use http::StatusCode;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::GatewayMetricSample;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::Mutex;
use uuid::Uuid;

/// Maximum distinct live deployments kept in memory between flushes.
pub const MAX_TRACKED_DEPLOYMENTS: usize = 10_000;
/// Maximum samples sent in one `POST /internal/gateway/v1/metrics` flush.
pub const MAX_FLUSH_BATCH: usize = 500;

/// Accumulated counts for one live deployment since the last flush.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub requests: u64,
    pub upstream_5xx: u64,
    pub gateway_5xx: u64,
}

impl Counts {
    pub fn errors_5xx(self) -> u64 {
        self.upstream_5xx.saturating_add(self.gateway_5xx)
    }
}

type Key = (TenantId, NodeId, Uuid);

/// Bounded in-process counters per live deployment, drained periodically to the core.
#[derive(Default)]
pub struct DeploymentMetrics {
    counts: Mutex<HashMap<Key, Counts>>,
}

impl DeploymentMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(site: &Site) -> Option<Key> {
        (site.info.environment == AppEnv::Live).then_some((
            site.resolved.tenant_id,
            site.resolved.app_id,
            site.resolved.deployment_id,
        ))
    }

    fn add(&self, key: Key, requests: u64, upstream_5xx: u64, gateway_5xx: u64) {
        if requests == 0 {
            return;
        }
        let mut map = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&key) && map.len() >= MAX_TRACKED_DEPLOYMENTS {
            return;
        }
        let entry = map.entry(key).or_default();
        entry.requests = entry.requests.saturating_add(requests);
        entry.upstream_5xx = entry.upstream_5xx.saturating_add(upstream_5xx);
        entry.gateway_5xx = entry.gateway_5xx.saturating_add(gateway_5xx);
    }

    /// Records a response returned by the deployment's upstream app handler.
    /// `500..=599` increments `upstream_5xx`; `1xx`..`4xx` increment `requests` only.
    pub fn record_upstream(&self, site: &Site, status: StatusCode) {
        let Some(key) = Self::key(site) else {
            return;
        };
        let err = u64::from(status.is_server_error());
        self.add(key, 1, err, 0);
    }

    /// Records a gateway `502`/`504` caused by the live deployment's upstream crashing,
    /// failing to connect/respond, or timing out.
    pub fn record_gateway_5xx(&self, site: &Site) {
        let Some(key) = Self::key(site) else {
            return;
        };
        self.add(key, 1, 0, 1);
    }

    /// Records a non-503 response served for a static live deployment (`2xx`/`3xx`/`4xx`).
    /// Platform/object-store `503` answers are not deployment errors and are skipped.
    pub fn record_static(&self, site: &Site, status: StatusCode) {
        if status.is_server_error() {
            return;
        }
        let Some(key) = Self::key(site) else {
            return;
        };
        self.add(key, 1, 0, 0);
    }

    /// Returns a point-in-time snapshot without clearing the counters (for tests).
    pub fn snapshot(&self) -> Vec<GatewayMetricSample> {
        let map = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, c)| c.requests > 0)
            .map(
                |((tenant_id, app_id, deployment_id), c)| GatewayMetricSample {
                    tenant_id: *tenant_id,
                    app_id: *app_id,
                    deployment_id: *deployment_id,
                    requests: c.requests,
                    upstream_5xx: c.upstream_5xx,
                    gateway_5xx: c.gateway_5xx,
                },
            )
            .collect()
    }

    /// Drains all accumulated counters for flushing to the core.
    pub fn drain(&self) -> Vec<GatewayMetricSample> {
        let mut map = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        map.drain()
            .filter(|(_, c)| c.requests > 0)
            .map(
                |((tenant_id, app_id, deployment_id), c)| GatewayMetricSample {
                    tenant_id,
                    app_id,
                    deployment_id,
                    requests: c.requests,
                    upstream_5xx: c.upstream_5xx,
                    gateway_5xx: c.gateway_5xx,
                },
            )
            .collect()
    }

    /// Merges unsent samples back when a flush to the core fails transiently.
    pub fn restore(&self, samples: Vec<GatewayMetricSample>) {
        for s in samples {
            self.add(
                (s.tenant_id, s.app_id, s.deployment_id),
                s.requests,
                s.upstream_5xx,
                s.gateway_5xx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{AppHost, Resolved};
    use ruum_core::identity::app_sign_in::AppBinding;
    use ruum_core::identity::app_sign_in::wire::DeploymentInfo;

    fn site(env: AppEnv) -> Site {
        let tenant_id = TenantId::new();
        let app_id = NodeId::new();
        let deployment_id = Uuid::now_v7();
        Site {
            host: AppHost {
                tenant_slug: "acme".into(),
                app_slug: "shop".into(),
                short_id: (env == AppEnv::Preview).then(|| "abcd1234".into()),
            },
            name: "shop.acme.ruumapps.localhost".into(),
            resolved: Resolved {
                tenant_id,
                app_id,
                deployment_id,
            },
            info: DeploymentInfo {
                environment: env,
                access: "platform".into(),
                public_approved: false,
                serving: true,
                sandbox: true,
                telemetry_mode: "privacy".into(),
                report_widget_enabled: false,
                report_widget_position: "bottom_right".into(),
            },
            binding: AppBinding::of(tenant_id, app_id, env, deployment_id),
            ui_origin: "https://ruum.localhost".into(),
            custom_domain: false,
        }
    }

    #[test]
    fn counts_only_live_deployments_and_separates_4xx_from_5xx() {
        let m = DeploymentMetrics::new();
        let live = site(AppEnv::Live);
        let preview = site(AppEnv::Preview);

        // Preview requests are ignored completely.
        m.record_upstream(&preview, StatusCode::INTERNAL_SERVER_ERROR);
        m.record_gateway_5xx(&preview);
        assert!(m.snapshot().is_empty());

        // Live 2xx and 4xx increment requests only; 5xx increments upstream_5xx; gateway 5xx
        // increments gateway_5xx.
        m.record_upstream(&live, StatusCode::OK);
        m.record_upstream(&live, StatusCode::BAD_REQUEST);
        m.record_upstream(&live, StatusCode::NOT_FOUND);
        m.record_upstream(&live, StatusCode::TOO_MANY_REQUESTS);
        m.record_upstream(&live, StatusCode::INTERNAL_SERVER_ERROR);
        m.record_upstream(&live, StatusCode::SERVICE_UNAVAILABLE);
        m.record_gateway_5xx(&live);
        // Static 503 is ignored; static 200 and 404 count as non-error requests.
        m.record_static(&live, StatusCode::SERVICE_UNAVAILABLE);
        m.record_static(&live, StatusCode::OK);
        m.record_static(&live, StatusCode::NOT_FOUND);

        let drained = m.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].requests, 9);
        assert_eq!(drained[0].upstream_5xx, 2);
        assert_eq!(drained[0].gateway_5xx, 1);
        assert!(m.snapshot().is_empty());

        // Restore merges back on transient flush failure.
        m.restore(drained);
        assert_eq!(m.snapshot().len(), 1);
        assert_eq!(m.snapshot()[0].requests, 9);
    }
}
