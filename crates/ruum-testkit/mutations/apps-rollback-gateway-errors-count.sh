DESCRIPTION="a crash that one visitor caused counts for everybody who meets it"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/if after\.error_people < cfg/if after.error_sources < cfg/'
TESTS="-p ruum-core --lib apps::rollback::tests::gateway_errors_never_stand_for_errors_of_the_app -- --exact"
PLACEHOLDER=0
