# A run may start twice (card R-5): a retry after a lost answer calls the app again.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="mark_started takes a run that started before"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/and started_at is null and lease_until > clock_timestamp\(\) for update/and lease_until > clock_timestamp() for update/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_store_conforms"
PLACEHOLDER=0
