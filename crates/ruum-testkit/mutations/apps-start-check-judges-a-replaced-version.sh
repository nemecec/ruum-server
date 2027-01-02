DESCRIPTION="the end of a version that does not serve any more counts as its failure"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/Ok\(Record::NotRunning\) => Tried::Lost\("not_serving"\),\s*Ok\(Record::OverLimit\)/Ok(Record::NotRunning) => Tried::AppFailed(code),\n            Ok(Record::OverLimit)/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::an_app_that_stops_serving_is_not_judged -- --exact"
PLACEHOLDER=0
