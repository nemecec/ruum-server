# An automatic rollback was decided, then the app went to the trash (card PUBLISH-2, backlog T-551):
# the release goes on, also after a restore.
DESCRIPTION="an automatic rollback does not see a trash after its decision"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/let seen = services\.typed_nodes\.last_trash\(tenant, app\)\.await\?;/let seen = services.typed_nodes.last_trash(tenant, app).await?.max(i64::MAX);/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_trash_between_decision_and_release_ends_an_automatic_rollback -- --exact"
PLACEHOLDER=0
