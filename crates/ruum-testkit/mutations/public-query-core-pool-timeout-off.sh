# Card PUBQ-2 (T-247) mutation: `begin_tenant_with_timeout` sets `statement_timeout` and
# `lock_timeout` to 0 (no limit), so a slow public-query statement or lock wait on the core pool
# holds its connection for ever.
# Security rule: the core-pool work of a public query runs under database-level timeouts.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="PUBQ-2"
DESCRIPTION="public-query core-pool transactions run without statement_timeout and lock_timeout"
FILE="crates/ruum-core/src/db_pool.rs"
PERL='s/\.bind\(pg_ms\((statement|lock)_timeout\)\)/.bind("0".to_string())/g'
TESTS="-p ruum-core --lib db_pool::tests::public_core_transaction_enforces_statement_and_lock_timeouts -- --exact"
PLACEHOLDER=0
