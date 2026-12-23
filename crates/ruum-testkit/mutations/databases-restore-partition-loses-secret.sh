# A partition of a secret column is personal after a restore into a new database, where nothing
# follows its parent table: each person with view reads it there (card MAIL-1, DATABASES-2).
DESCRIPTION="a restore point forgets the secret class that a partition follows"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/r\.confirmed\.as_ref\(\)\.or_else\(\|\| secret_above\(&places, r\)\)\?/r.confirmed.as_ref().or_else(|| secret_above(\&places, r).filter(|_| false))?/'
TESTS="-p ruum-core --lib databases::classes::kept::tests::a_partition_of_a_secret_column_stays_secret -- --exact"
PLACEHOLDER=0
