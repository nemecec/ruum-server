# Content maintenance prunes versions that other rows still name (card APPS-STG): a typed node's
# desired or observed manifest, a confirmed database column, a deployment. The delete breaks
# their foreign keys and rolls back the tenant's whole maintenance pass. The mutation finds no
# reference, so every candidate is deleted.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance deletes versions that other rows name"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/and \(exists \(select 1 from app_deployments d \\/and false and (exists (select 1 from app_deployments d \\/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_referenced_versions -- --exact"
PLACEHOLDER=0
