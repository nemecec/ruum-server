# The drop of unknown engine databases does not ask whether the node is being restored (card
# DBCOPY). Rule: the database that a restore in place makes is never dropped.
CARD="DBCOPY"
DESCRIPTION="the new database of a restore in place is dropped as unknown"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if deps\.store\.restoring\(tenant, node\)\.await\?\n/if false\n/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::unknown_engine_databases_are_reported_and_dropped_only_when_sure -- --exact"
PLACEHOLDER=0
