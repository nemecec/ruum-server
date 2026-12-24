# An equal request that is there is returned before the look whether its version was given up
# (card IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a repeated request can name a version that was given up (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(the look for an equal request: [^\n]*\n\s*)refuse_reclaimed\(&mut tx, tenant, a\.deployment_id\)\.await\?;/$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
