CARD="DB-CLASSES"
DESCRIPTION="A Postgres restore point omits the confirmed class rows"
FILE="crates/ruum-core/src/databases/backups/store.rs"
PERL='s/Json\(kept\)/Json(kept.into_iter().take(0).collect::<Vec<_>>())/'
TESTS="-p ruum-core --lib databases::classes::tests::postgres_restore_reinstates_a_dropped_secret -- --exact"
PLACEHOLDER=0
