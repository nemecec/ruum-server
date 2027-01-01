# A rollback does not take the place of another app (card ALWAYSON2).
DESCRIPTION="an older app takes the place with a rollback"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/waits_behind = places\.waits_behind\(d\.app_node_id\);//'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
