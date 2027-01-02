DESCRIPTION="a full workspace counts as a failure of the app"
FILE="crates/ruum-core/src/apps/rollback/check.rs"
PERL='s/Hold::Full => return unknown\("no_place"\),/Hold::Full => return Step::Result(StartCheckResult::Failed, "no_place"),/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::a_full_workspace_is_unknown_and_a_check_takes_no_build_slot -- --exact"
PLACEHOLDER=0
