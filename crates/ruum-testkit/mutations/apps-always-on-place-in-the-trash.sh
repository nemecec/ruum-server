# An app that may not run takes no place (card LR-5a).
DESCRIPTION="an app in the trash takes the place of the next one"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/\.await\?\s*\.is_ok\(\)/.await?.is_ok() || true/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::only_the_first_app_of_a_workspace_is_kept -- --exact"
PLACEHOLDER=0
