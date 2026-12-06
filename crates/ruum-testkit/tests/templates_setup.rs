//! Template cases of card L-2 (`instantiateTemplate`, `getTemplateSetup`) through the API, on
//! the backend of the suites (`RUUM_SUITE_BACKEND=memory|postgres`). See `tests/common/mod.rs`
//! for the rules (planned, pending, passed, failed). The in-memory service tests (the gallery's
//! node22 and Postgres templates, agents, placeholders, the sweeper) are in
//! `crates/ruum-core/src/templates/setup/tests.rs`.

mod common;

#[tokio::test]
async fn templates_setup() {
    common::run_group("template cases: setup", common::templates::cases()).await;
}
