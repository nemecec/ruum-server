# Card CORE-3 (T-259) mutation: the core pool opens its connections without `statement_timeout`,
# `lock_timeout` and `idle_in_transaction_session_timeout`, so a write that never gets its answer
# keeps an app's live switch for ever (T-247).
# Security rule: every connection of the core pool has database-level limits.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="the core pool has no database-level limits"
FILE="crates/ruum-core/src/db_pool.rs"
PERL='s/pg_ms\((statement|lock|idle)\)\),/"0".to_string()),/g'
TESTS="-p ruum-core --lib db_pool::core_tests::every_connection_has_the_limits -- --exact"
PLACEHOLDER=0
