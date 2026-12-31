# The place of an always-on app that is down stays its own (card LR-5b).
DESCRIPTION="a kept app takes no place"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/others\.saturating_add\(i64::try_from\(places\)\.unwrap_or\(i64::MAX\)\)/others/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
