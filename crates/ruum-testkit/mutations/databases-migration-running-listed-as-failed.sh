# The list of migrations shows the intent row of a run that goes on as failed (card DBCOPY, D2-5).
CARD="DBCOPY"
DESCRIPTION="list_migrations keeps the intent row while the lock is busy"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/rows\.items\.retain\(\|r\| !intent\(r\)\);//'
TESTS="-p ruum-core --lib databases::migrations::tests::a_run_that_goes_on_is_not_listed_as_failed -- --exact"
PLACEHOLDER=0
