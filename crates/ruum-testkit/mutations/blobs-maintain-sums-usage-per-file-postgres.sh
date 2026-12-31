# maintain sums the sizes of all nodes of the tenant for each file (card FILESAFE2). Rule: the
# retention of a plan is read from the tenant row alone.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres maintain runs the usage query of the tenant for each file"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/let policy = Self::retention_policy\(&mut tx, tenant\)\.await\?;/let (policy, _, _) = Self::policy(\&mut tx, tenant).await?;/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_maintenance_reads_no_usage -- --exact"
PLACEHOLDER=0
