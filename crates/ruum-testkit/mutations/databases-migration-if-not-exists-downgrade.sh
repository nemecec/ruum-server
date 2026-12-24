# An approved migration confirms the class of a column that it did not add (backlog DATABASES-3).
# Security rule: the classes of a decision count only for columns that the migration made or reset.
DESCRIPTION="approved migration confirms classes on columns not added or reset by the migration"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/\.filter\(\|\(c, _\)\| live\.contains\(c\) && mine\.contains\(c\)\)/.filter(|(c, _)| live.contains(c) && (run.decided.is_none() || mine.contains(c)))/'
TESTS="-p ruum-core --lib databases::migrations::tests::if_not_exists_in_an_approved_migration_never_downgrades_an_existing_column -- --exact"
PLACEHOLDER=0
