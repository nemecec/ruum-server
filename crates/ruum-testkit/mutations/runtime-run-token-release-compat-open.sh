# The age of a release start's ID counts for ever, not only in the compat window after the
# migration that brings the records of release starts (card RT-SEC, backlog T-307). Security
# rule: without a record, a recent UUIDv7 counts only during the rolling deploy that brings the
# records (RELEASE_START_COMPAT after the migration of app_release_starts), never after it.
DESCRIPTION="a release start without a record counts by the age of its ID after the compat window"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if !compat_until\.is_some_and\(\|until\| now < until\) \{/if false {/'
TESTS="-p ruum-core --lib a_release_start_without_a_record_counts_only_in_the_compat_window"
PLACEHOLDER=0
