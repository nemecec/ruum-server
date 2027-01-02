//! Routes of the tag `apps` (`docs/STEP3.md`, area 1 and the areas `roles`, `apis` and
//! `telemetry` that live under `/v1/apps/`). The logic is in `ruum_core::apps` (the
//! `AppService` of the services); these handlers parse the request and render the JSON of
//! `contracts/openapi.yaml`.
//!
//! Card W-1 builds `createApp`, `getApp`, `updateAppSettings`, `listAppDeployments` and
//! `getAppDeployment` (in [`apps`]). The other handlers of the tag live in the submodule of their
//! card: `deployments` (W-2, W-3a), `secrets` (W-4), `domains` (W-5), `approvals` (W-3b), `roles`
//! (B-2), `apis` (B-3), `events` (R-6d1) and `telemetry` (the O cards). Project publication (card V-1a) lives in
//! `routes::projects`.

pub mod apis;
pub mod approvals;
// The handlers of card W-1 (the file name the card gives).
#[allow(clippy::module_inception)]
pub mod apps;
pub mod deployments;
pub mod domains;
pub mod events;
pub mod roles;
pub mod secrets;
pub mod telemetry;

use crate::state::AppState;
use axum::Router;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(apps::router())
        .merge(deployments::router())
        .merge(secrets::router())
        .merge(domains::router())
        .merge(approvals::router())
        .merge(roles::router())
        .merge(apis::router())
        .merge(events::router())
        .merge(telemetry::router())
}
