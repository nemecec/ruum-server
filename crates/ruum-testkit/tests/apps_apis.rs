//! App acceptance cases of card B-3a: `listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey`.
//! See `tests/common/apps.rs` for the rules and `docs/TESTING.md`.

mod common;

#[tokio::test]
async fn apps_apis() {
    common::apps::run_group("app cases: apis", common::apps_apis::cases()).await;
}
