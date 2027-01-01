# A space has one always-on app (card LR-5b).
DESCRIPTION="a release does not count the always-on apps"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/places\.admit_release\(d\.app_node_id, r\.kind\)\?;//'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
