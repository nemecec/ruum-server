DESCRIPTION="a start check starts an app whose live bindings are not written"
FILE="crates/ruum-core/src/apps/rollback/check.rs"
PERL='s/Ok\(false\) => return unknown\("bindings_incomplete"\),/Ok(false) => {}/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::missing_bindings_are_unknown_without_a_start -- --exact"
PLACEHOLDER=0
