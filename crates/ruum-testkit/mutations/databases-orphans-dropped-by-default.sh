# The look for unknown engine databases drops them without the setting of the owner (card DBCOPY).
# Rule: by default it only counts and names them.
CARD="DBCOPY"
DESCRIPTION="unknown engine databases are dropped in the mode report"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if sweep\.mode != Orphans::Drop \|\| u\.in_use \|\| !old \{/if u.in_use || !old {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::unknown_engine_databases_are_reported_and_dropped_only_when_sure -- --exact"
PLACEHOLDER=0
