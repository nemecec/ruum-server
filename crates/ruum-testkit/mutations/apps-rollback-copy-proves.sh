DESCRIPTION="a rollback by a person proves the release that it made"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/Ok\(row\s*\.published_at\s*\.is_some_and\(\|start\| ended - start/Ok(row.published_from.is_some() || row.published_at.is_some_and(|start| ended - start/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::person_goes_back"
PLACEHOLDER=0
