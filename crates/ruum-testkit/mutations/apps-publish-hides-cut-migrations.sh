# A publish deletes the records of earlier releases that were cut off (card PUBLISH-2): nobody learns
# that one of them changed a live database.
DESCRIPTION="a successful release ends every record of its app"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/(if synced\.is_ok\(\) \{\s*)self\.end_release_run\(ctx\.tenant, app\.node_id, run\)\s*\.await;/$1let _ = self.deps.store.end_release_run(ctx.tenant, app.node_id, None).await;/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::a_publish_does_not_hide_the_migrations_of_an_earlier_cut_release -- --exact"
PLACEHOLDER=0
