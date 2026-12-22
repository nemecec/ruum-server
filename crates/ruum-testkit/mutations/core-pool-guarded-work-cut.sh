# Card CORE-3 (T-259) mutation: a transaction on the core pool that guards outside work (a mail,
# a provider delivery, a purge, the database role lock) is cut at the idle limit: a slow purge
# never ends, a slow mail goes out twice.
# Security rule: a lock that guards work outside the database lives as long as that work.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="the idle limit cuts a transaction that guards outside work"
FILE="crates/ruum-core/src/db_pool.rs"
PERL='s/set local idle_in_transaction_session_timeout = 0/select 1/'
TESTS="-p ruum-core --lib db_pool::core_tests::a_purge_outlives_the_idle_limit -- --exact"
PLACEHOLDER=0
