# A copy without a job is called lost at once (card DBCOPY). Rule: a server of the release before
# this card makes copies without a job; the new one waits for them.
CARD="DBCOPY"
DESCRIPTION="a copy without a job fails at the first poll"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if crate::now\(\) - row\.state_at < NO_JOB_GRACE \{/if false {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_copy_of_the_previous_release_is_not_lost_and_not_dropped -- --exact"
PLACEHOLDER=0
