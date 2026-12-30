# Rule: PgSharingStore::resolve_share_link loads the tenant's freshness floor before reading the node.
# Needs DATABASE_URL.
DESCRIPTION="Postgres resolve_share_link skips loading the tenant freshness floor"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/\n\s*authz::load_request_floor\(&\*self\.freshness, tenant\)\.await\?;//'
TESTS="-p ruum-core --lib sharing::conformance::postgres_freshness_conforms -- --exact"
PLACEHOLDER=0
