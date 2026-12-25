# The server that takes over the job of a purged node makes the copy (card DBCOPY). Security
# rule: no copy of personal data lives longer than its row.
CARD="DBCOPY"
DESCRIPTION="the end of a job does not ask whether its node was purged"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if self\.deps\.store\.is_node_purged\(tenant, target\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_purge_waits_for_the_job_and_leaves_no_copy -- --exact"
PLACEHOLDER=0
