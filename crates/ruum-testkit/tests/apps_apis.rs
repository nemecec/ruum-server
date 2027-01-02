//! App acceptance cases of card B-3a: `listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey`, and of card
//! R-6d1: the events that an app receives.
//! See `tests/common/apps.rs` for the rules and `docs/TESTING.md`.

mod common;

#[tokio::test]
async fn apps_apis() {
    common::apps::run_group("app cases: apis", common::apps_apis::cases()).await;
}

#[tokio::test]
async fn apps_events() {
    common::apps::run_group("app cases: events", common::apps_events::cases()).await;
}
