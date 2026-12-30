# The Postgres tag store commits the transaction that reads node-tag pairs before asking the
# authorization engine and node store which tags are visible.
# Security/reliability rule: no SpiceDB call or second pool connection inside an open transaction.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgTagStore::list keeps its read transaction open across rules::visible_tags"
FILE="crates/ruum-core/src/tags/postgres.rs"
PERL='s/c\.commit\(\)\.await\?;\n(\s+)let seen = rules::visible_tags/$1let seen = rules::visible_tags/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_scoped_agent_works_on_one_connection_pool"
PLACEHOLDER=0
