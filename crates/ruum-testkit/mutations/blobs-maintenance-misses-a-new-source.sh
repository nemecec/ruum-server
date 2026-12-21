# Content maintenance does not lock its candidates before it reads again who names them (card
# APP-HEAL, backlog T-286): a deployment inserted meanwhile names a version that is gone. Needs
# DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance prunes the source of a deployment that is being inserted"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/order by id for update/order by id/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_a_deployment_never_names_a_pruned_source -- --exact"
PLACEHOLDER=0
