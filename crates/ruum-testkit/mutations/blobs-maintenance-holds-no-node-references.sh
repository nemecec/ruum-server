# Content maintenance does not hold the versions that rows about the node name (card APPS-STG):
# a typed node's desired or observed manifest, a deployment of the app, a confirmed column. The
# candidate guard still stops the foreign key error, but a named version then takes a thinning
# bucket and an unnamed version of the same day is deleted inside retention (Kimi review).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance holds no version that a row about the node names"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/or v\.id in \( \\/or false and v.id in ( \\/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_referenced_versions -- --exact"
PLACEHOLDER=0
