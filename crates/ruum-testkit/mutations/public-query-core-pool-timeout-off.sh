# Card PUBQ-2 (T-247) mutation: `apply_timeouts` stops attaching `statement_timeout`,
# `lock_timeout` and `idle_in_transaction_session_timeout` to core Postgres pool connections.
# Security rule: every core pool connection must enforce database-level timeouts so slow queries
# and lock waits cannot hold connections indefinitely. Needs DATABASE_URL.
CARD="PUBQ-2"
DESCRIPTION="core Postgres pool connections do not set statement_timeout and lock_timeout"
FILE="crates/ruum-core/src/db_pool.rs"
PERL='s/pub fn apply_timeouts\(opts: PgConnectOptions, timeouts: CorePoolTimeouts\) -> PgConnectOptions \{/pub fn apply_timeouts(opts: PgConnectOptions, timeouts: CorePoolTimeouts) -> PgConnectOptions { if true { let _ = timeouts; return opts; }/'
TESTS="-p ruum-core --lib db_pool::tests::core_pool_enforces_statement_and_lock_timeouts -- --exact"
PLACEHOLDER=0
