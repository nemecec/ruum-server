# Card V-1b mutation: PgPublicationStore::published_database drops its `tenant_id = $1` filter.
# Security rule: every Postgres query filters by `tenant_id` (CLAUDE.md, design section 2.6).
# The test turns FORCE row-level security off on `project_publications`, so only the query filter
# keeps another tenant out. Needs DATABASE_URL.
DESCRIPTION="PgPublicationStore::published_database drops the tenant_id filter"
FILE="crates/ruum-core/src/publication/postgres.rs"
PERL='s/where tenant_id = \$1 and \(audience = '\''public'\''/where (\$1::uuid is not null) and (audience = '\''public'\''/'
TESTS="-p ruum-core --lib publication::tests::postgres_public_database_lifecycle_and_isolation -- --exact"
PLACEHOLDER=0
