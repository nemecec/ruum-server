# An approval changes the class of a column that the approved run did not make (card PUBLISH-2,
# DATABASES-3): `add column if not exists` on a secret column makes it normal.
DESCRIPTION="the decided classes apply to every live column"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/live\.contains\(c\) && mine\.contains\(c\)/live.contains(c)/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_approval_never_relabels_a_column_that_was_there -- --exact"
PLACEHOLDER=0
