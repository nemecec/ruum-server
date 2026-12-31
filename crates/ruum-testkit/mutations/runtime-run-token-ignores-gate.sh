# The source of the run tokens does not ask whether the app may run (card TRASHSTOP).
DESCRIPTION="an app in the trash gets a new workload token"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/Ok\(verdict\.is_ok\(\)\)/Ok(verdict.is_ok() || true)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::an_app_in_the_trash_gets_no_token::in_memory -- --exact"
PLACEHOLDER=0
