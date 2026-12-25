# The drop of unknown engine databases does not ask whether the node still exists (card DBCOPY).
# Rule: the new database of a restore in place, or of a copy whose row comes a moment later, is
# never dropped.
CARD="DBCOPY"
DESCRIPTION="an unknown engine database of a node that exists is dropped"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if deps\.typed\.get\(tenant, node\)\.await\?\.is_some\(\) \{/if false {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::unknown_engine_databases_are_reported_and_dropped_only_when_sure -- --exact"
PLACEHOLDER=0
