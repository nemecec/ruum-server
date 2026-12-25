# The next try of a copy opens its source while a restore of the source is not finished (card
# DBCOPY). Rule: a restore keeps its database closed until its own recovery opens it.
CARD="DBCOPY"
DESCRIPTION="reopen_source does not ask for a restore"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if deps\.store\.restoring\(src\.tenant_id, src\.node_id\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::the_source_is_opened_again_only_when_nothing_else_uses_it -- --exact"
PLACEHOLDER=0
