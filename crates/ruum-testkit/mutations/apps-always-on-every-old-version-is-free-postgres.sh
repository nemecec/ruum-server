# Only one old version runs on the place of the app (card ALWAYSON2).
DESCRIPTION="fast publishes run any number of versions above the limit"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/let places = places\n\s+\+ old/let places = places + 0 * old/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
