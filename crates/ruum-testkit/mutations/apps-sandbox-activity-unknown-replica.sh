# The replica that gets a report does not learn the instance (card LR-2), so its sweep never sees it.
DESCRIPTION="a report leaves the map of its replica as it is"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/        inner\.adopt\(&key, epoch, id, slot\.secrets_rev, q\.app_id\);\n//'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0
