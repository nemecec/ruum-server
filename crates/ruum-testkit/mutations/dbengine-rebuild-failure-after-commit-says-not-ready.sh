# The answer of a migration keeps the kind of a failed rebuild after `up` is committed (card DBSAFE).
# Rule: after a committed change every failure of the rebuild has the one kind that says so.
CARD="DBSAFE"
DESCRIPTION="a failed rebuild after a committed change answers with its own kind"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/\(Ok\(_\), Err\(e\)\) => Err\(EngineError::CatalogSync\(e\.to_string\(\)\)\)/(Ok(_), Err(e)) => Err(e)/'
TESTS="-p ruum-dbengine --lib postgres::tests::lens_rebuild::a_rebuild_that_cannot_connect_after_a_committed_change_says_so -- --exact"
PLACEHOLDER=0
