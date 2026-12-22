# A claimed run starts although its app is in the trash (card R-5; Kimi review, finding 7).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="mark_started does not look at the trash"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/ and n\.trashed_at is null//'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_starts_only_a_run_that_still_serves"
PLACEHOLDER=0
