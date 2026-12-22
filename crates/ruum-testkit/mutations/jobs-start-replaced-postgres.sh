# A claimed run starts although its deployment was replaced (card R-5; Kimi review, finding 1).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="mark_started does not look at the live deployment"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/if live != Some\(deployment\) \{\n(\s+return Ok\(Marked::Gone\))/if live.is_none() {\n$1/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_starts_only_a_run_that_still_serves"
PLACEHOLDER=0
