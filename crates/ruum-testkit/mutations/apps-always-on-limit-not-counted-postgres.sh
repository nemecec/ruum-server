# A space has one always-on app (card LR-5b).
DESCRIPTION="a release does not count the always-on apps"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/if self\.always_on\(\) && crate::apps::keeper::asks_always_on/if false \&\& crate::apps::keeper::asks_always_on/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
