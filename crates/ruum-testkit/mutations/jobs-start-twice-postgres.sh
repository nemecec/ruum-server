# A run may start twice (card R-5): two replicas, or a retry after a lost answer, call the app
# again for one due time. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="mark_started takes a run that started before"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/and started_at is null and lease_until > clock_timestamp\(\)/and lease_until > clock_timestamp()/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_store_conforms"
PLACEHOLDER=0
