# Card PUBQ-2 (T-250) mutation: `PgPublicQueryLimiter::try_increment` drops its
# `public_query_limits.count < $5` cap check so shared limits never refuse across servers.
# Security rule: shared public query rate limits must cap every visitor and database across all
# server replicas. Needs DATABASE_URL.
CARD="PUBQ-2"
DESCRIPTION="PgPublicQueryLimiter drops the count < limit cap check in Postgres"
FILE="crates/ruum-core/src/databases/query/limits.rs"
PERL='s/where public_query_limits\.count < \$5/where (\$5 > 0)/'
TESTS="-p ruum-core --lib databases::query::limits::tests::two_servers_share_visitor_and_database_limits_in_postgres -- --exact"
PLACEHOLDER=0
