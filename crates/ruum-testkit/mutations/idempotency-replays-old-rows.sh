# An answer with rows that the previous release stored is given out (card IDEMP-1, WEB-2).
# Security rule: rows of a tenant database are never replayed from the platform database.
DESCRIPTION="replayable lets every stored answer of queryDatabase through"
FILE="crates/ruum-core/src/identity/idempotency.rs"
PERL='s/\} else if query && stored\.status != 409 \{/} else if query \&\& false {/'
TESTS="-p ruum-core --lib identity::idempotency::tests::an_old_answer_with_rows_is_not_replayed -- --exact"
PLACEHOLDER=0
