# A due time starts a second run while a run of the job goes on (card R-5; design 9.11).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a job is claimed again while its run goes on"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/and next_due = \$6 and run_id is null/and next_due = $6/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_store_conforms"
PLACEHOLDER=0
