# A due time starts a second run while a run of the job goes on (card R-5; design 9.11: at most
# one run at a time).
DESCRIPTION="a job starts again while its run goes on"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/if newer \{\s+Claimed::Skipped/if newer { Claimed::Yes/'
TESTS="-p ruum-runtime-api --test t6_world a_run_that_goes_on_skips_the_next_due_time"
PLACEHOLDER=0
