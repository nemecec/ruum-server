# Rule: PgSharingStore::shared_with_me loads each item tenant's freshness floor before reading nodes.
# Needs DATABASE_URL.
DESCRIPTION="Postgres shared_with_me skips raising the per-tenant freshness floor"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/if let Some\(tok\) = tok \{\n(\s+)authz::raise_request_floor\(&tok\);/if false \&\& tok.is_some() {\n${1}let _ = tok;/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_freshness_conforms -- --exact"
PLACEHOLDER=0
