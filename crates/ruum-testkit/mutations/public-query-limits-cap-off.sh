# Card PUBQ-2 (T-250) mutation: the shared upsert of `PgPublicQueryLimiter` drops its
# `public_query_limits.count < $5` cap, so the shared public query limits never refuse.
# Security rule: the public query limits hold for every visitor and database across all server
# replicas. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="PUBQ-2"
DESCRIPTION="PgPublicQueryLimiter drops the count < limit cap in Postgres"
FILE="crates/ruum-core/src/databases/query/limits.rs"
PERL='s/where public_query_limits\.count < \$5/where \$5 > 0/'
TESTS="-p ruum-core --lib databases::query::limits::tests::two_servers_share_visitor_and_database_limits_in_postgres -- --exact"
PLACEHOLDER=0
