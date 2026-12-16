# Content maintenance prunes a version that a row about another node names (card APPS-STG): the
# candidate guard (built from VERSION_REFERENCES) probes every foreign key to versions. The
# delete breaks that row's foreign key and rolls back the tenant's whole maintenance pass. The mutation finds no reference, so every
# candidate is deleted.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance deletes versions that other rows name"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/v\.id = any\(\$2\) and \(\{\}\)/v.id = any(\$2) and false and ({})/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_referenced_versions -- --exact"
PLACEHOLDER=0
