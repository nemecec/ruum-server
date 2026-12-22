# A claimed run starts although its app is suspended (card R-5; Kimi review, finding 7).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="mark_started does not look at the state of the app"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/and t\.state not in \(.suspended., /and t.state not in (/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_starts_only_a_run_that_still_serves"
PLACEHOLDER=0
