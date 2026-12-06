//! Routes of the tag `issues` (`docs/STEP3.md`, area 6). The logic is in `ruum_core::issues`
//! (the `IssueService` of the services); these handlers parse the request and render the JSON
//! of `contracts/openapi.yaml`.
//!
//! Card X-1 builds `listIssues`, `createIssue`, `getIssue`, `updateIssue` and
//! `listIssueEvents` (in [`issues`]). The three operations of card X-2
//! (`createIssueRevealRequest`, `resolveIssueReceipt`, `decideIssueReveal`) are `501` stubs in
//! [`receipts`], so X-2 changes only its own file.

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
