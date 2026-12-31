# An always-on instance that nobody keeps must end by itself, so it keeps its idle timer (card LR-5a).
DESCRIPTION="an app has no idle timer"
FILE="crates/ruum-core/src/apps/deployments/node22.rs"
PERL='s/idle_timeout: Some\(settings\.idle_timeout\)/idle_timeout: None/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::an_app_without_visitors_runs_on_and_sleeps_without_the_keeper::in_memory -- --exact"
PLACEHOLDER=0
