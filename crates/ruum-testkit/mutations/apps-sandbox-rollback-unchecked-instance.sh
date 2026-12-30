# The automatic rollback stops an instance that the runtime could not name (card LR-4).
DESCRIPTION="an automatic rollback stops an instance without knowing whose it is"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/(could not check the instance of a rolled-back deployment[^\n]*\n)\s*return;\n/$1/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_rollback_stops_no_instance_that_it_could_not_check -- --exact"
PLACEHOLDER=0
