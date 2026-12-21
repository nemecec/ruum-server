# Content maintenance does not hold the file version that a kept deployment names as its `file`
# source (card APP-HEAL, backlog T-286): a release's `AppDeployment.source` would name a version
# that is gone. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance prunes the file version a release was deployed from"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(and d\.source_node_id = \$2 )/and false $1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_the_sources_of_kept_deployments -- --exact"
PLACEHOLDER=0
