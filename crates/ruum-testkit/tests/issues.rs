//! Issue cases of card X-1: createIssue, listIssues, getIssue, updateIssue, listIssueEvents.
//! See `tests/common/issues.rs` and `docs/TESTING.md`.

mod common;

#[tokio::test]
async fn issues() {
    common::run_group("issue cases", common::issues::cases()).await;
}
