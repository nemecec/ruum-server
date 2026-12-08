//! Public project cases of card V-1a (`getProjectPublication`, `updateProjectPublication`)
//! through the API on the backend of the suites (`RUUM_SUITE_BACKEND=memory|postgres`, and
//! SpiceDB when `RUUM_SUITE_AUTHZ=spicedb`). See `tests/common/publication.rs`.

mod common;

#[tokio::test]
async fn publication() {
    common::run_group("publication cases (V-1a)", common::publication::cases()).await;
}
