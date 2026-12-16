# Content maintenance prunes app releases (card APPS-STG). An app node has a typed manifest
# version (its head) and its releases (app_release_v1): on staging the pass of a tenant with a
# live app tried to delete an old release that its deployment names, and the foreign key rolled
# the pass back every hour. A release is the rollback list (card W-2s). The mutation holds none.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance does not hold app releases"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL="s/\\(v.encoding = 'app_release_v1' or v.id in/(false or v.id in/"
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_a_deployed_release_past_retention -- --exact"
PLACEHOLDER=0
