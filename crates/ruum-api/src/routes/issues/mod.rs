//! Routes of the tag `issues` (`docs/STEP3.md`, area 6). The logic is in `ruum_core::issues`
//! (the `IssueService` of the services); these handlers parse the request and render the JSON
//! of `contracts/openapi.yaml`.
//!
//! Card X-1 builds `listIssues`, `createIssue`, `getIssue`, `updateIssue` and
//! `listIssueEvents` (in [`issues`]). Card X-2 builds `createIssueRevealRequest`,
//! `resolveIssueReceipt` and `decideIssueReveal` (in [`receipts`]).

// The handlers of card X-1 (the file name the card gives).
#[allow(clippy::module_inception)]
pub mod issues;
pub mod receipts;

use crate::state::AppState;
use axum::Router;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(issues::router())
        .merge(receipts::router())
}
