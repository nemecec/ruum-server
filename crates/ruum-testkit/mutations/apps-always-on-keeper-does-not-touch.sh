# The keeper keeps an app without visitors awake (card LR-5a).
DESCRIPTION="the keeper never touches a running instance"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/if due && self\.directory/if false \&\& due \&\& self.directory/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_without_visitors_runs_on_and_sleeps_without_the_keeper::in_memory -- --exact"
PLACEHOLDER=0
