# A rollback on a server without the setting waits its turn too (card ALWAYSON2, review).
DESCRIPTION="a server without the setting does not count a rollback"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/let counted = crate::apps::keeper::asks_always_on/let counted = self.always_on() && crate::apps::keeper::asks_always_on/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
