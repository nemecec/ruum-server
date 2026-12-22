# Card CORE-3 (T-259) mutation: the pools of held locks keep the idle limit of the core pool, so
# Postgres frees a live switch or a migration lock while its holder still works.
# Security rule: a lock that guards work outside the database lives as long as that work.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="the idle limit frees held locks under a working holder"
FILE="crates/ruum-core/src/db_pool.rs"
PERL='s/\.options\(\[\("idle_in_transaction_session_timeout", "0"\)\]\)//'
TESTS="-p ruum-core --lib db_pool::core_tests::held_locks_outlive_the_idle_limit -- --exact"
PLACEHOLDER=0
