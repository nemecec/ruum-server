DESCRIPTION="a start without a verdict in time counts as a failure of the app"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/Tried::NoVerdict\("no_verdict_in_time"\)/Tried::AppFailed("no_verdict_in_time")/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::a_start_that_outlasts_its_time_is_unknown -- --exact"
PLACEHOLDER=0
