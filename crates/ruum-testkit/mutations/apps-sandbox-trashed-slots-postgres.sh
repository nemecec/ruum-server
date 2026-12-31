# The sweep does not read the slots of apps in the trash (card TRASHSTOP).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="nobody stops what a server left that is gone"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/not \(n\.trashed_at is null and /not (/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_sweep_of_another_server_stops_an_app_in_the_trash::in_postgres -- --exact"
PLACEHOLDER=0
