# An approved migration confirms classes on existing untouched columns matched by IF NOT EXISTS (DATABASES-3).
# Security rule: an agent's migration approval cannot downgrade an existing column's confirmed class via IF NOT EXISTS.
DESCRIPTION="approved migration confirms classes on columns not added or reset by the migration"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/\.filter\(\|\(c, _\)\| live\.contains\(c\) && mine\.contains\(c\)\)/.filter(|(c, _)| live.contains(c) && (run.decided.is_none() || mine.contains(c)))/'
TESTS="-p ruum-core --lib databases::migrations::tests::if_not_exists_in_an_approved_migration_never_downgrades_an_existing_column -- --exact"
PLACEHOLDER=0
