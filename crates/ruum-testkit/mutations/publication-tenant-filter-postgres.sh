# Card V-1a mutation: PgPublicationStore::get drops its tenant_id filter.
# Security rule: every query filters by tenant_id (CLAUDE.md, design section 2.6). The test turns
# FORCE row-level security off on project_publications, so only the query filter keeps another
# tenant away. Needs DATABASE_URL.
DESCRIPTION="PgPublicationStore::get drops the tenant_id filter"
FILE="crates/ruum-core/src/publication/postgres.rs"
PERL='s/where tenant_id = \$1 and project_node_id = \$2/where (\$1::uuid is not null) and project_node_id = \$2/'
TESTS="-p ruum-core --lib publication::tests::postgres_publication_lifecycle_and_isolation -- --exact"
PLACEHOLDER=0
