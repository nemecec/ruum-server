//! Card X-2: `createIssueRevealRequest`, `resolveIssueReceipt`, `decideIssueReveal`.
//!
//! `501` stubs until the card builds them (made by card X-1).

use crate::routes::apps::stub;
use crate::state::AppState;
use axum::Router;
use axum::routing::post;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/issues/{node_id}/reveal-requests",
            post(create_issue_reveal_request),
        )
        .route("/v1/issue-receipts/resolve", post(resolve_issue_receipt))
        .route("/v1/issue-receipts/decision", post(decide_issue_reveal))
}

stub!(create_issue_reveal_request, "createIssueRevealRequest");
stub!(resolve_issue_receipt, "resolveIssueReceipt");
stub!(decide_issue_reveal, "decideIssueReveal");
