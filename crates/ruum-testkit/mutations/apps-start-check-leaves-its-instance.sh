DESCRIPTION="the instance of a start check that the server ends runs on"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/gone = stop\(&\*inner\.driver, key\.0, pending\)\.await;/gone = true;/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::a_stopping_server_leaves_nothing -- --exact"
PLACEHOLDER=0
