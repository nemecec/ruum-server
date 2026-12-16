# Content maintenance prunes versions that other rows still name (card APPS-STG). On staging the
# pass of a tenant with a live app stopped on the foreign key of app_deployments: the release of
# an earlier publish was past retention. The mutation makes no version held.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance holds no version that a deployment names"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/\)\) as held \\/)) and false as held \\/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_a_deployed_release_past_retention -- --exact"
PLACEHOLDER=0
