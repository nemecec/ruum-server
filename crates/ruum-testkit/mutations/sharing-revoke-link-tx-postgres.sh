# The Postgres sharing store commits its pre-read before calling the authorization engine in
# revoke_share_link, so no transaction stays open across SpiceDB or a second pool connection.
# Security/reliability rule: no SpiceDB call or second pool connection inside an open transaction.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgSharingStore::revoke_share_link keeps its pre-read transaction open across authz::require"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/(let before = read_rights_on\(&mut peek, ctx, node_id\)\.await\?;)\n\s+peek\.commit\(\)\.await\?;\n(\s+authz::require\()/$1\n$2/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_scoped_agent_works_on_one_connection_pool"
PLACEHOLDER=0
