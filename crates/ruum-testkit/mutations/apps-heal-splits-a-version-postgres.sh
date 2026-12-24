# A rebuild moves only its own release to the new image, so one version counts as two and one of the
# last 10 falls out (card IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a rebuilt image moves one release of its version only (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/\.bind\(&same\)(\s*\.bind\(new\))/.bind(vec![heal.deployment_id])$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
