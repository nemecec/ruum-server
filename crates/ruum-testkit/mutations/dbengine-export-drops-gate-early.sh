# PostgresEngine::export drops the drain gate before pg_dump finishes (card DBSAFE).
# Rule: an export holds the drain gate until it ends or is dropped.
# Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="PostgresEngine::export drops the drain gate before streaming"
FILE="crates/ruum-dbengine/src/postgres/export.rs"
PERL='s/let mut gate = Some\(gate\);/drop(gate);\n    let mut gate = None::<tokio::sync::OwnedRwLockReadGuard<()>>;/'
TESTS="-p ruum-dbengine --lib postgres::tests::security::export_holds_drain_gate_until_finished_or_dropped -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
