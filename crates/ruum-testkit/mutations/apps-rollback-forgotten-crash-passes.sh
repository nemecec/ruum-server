DESCRIPTION="a release that is down passes when the driver forgot its crash"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/if watch\.last_crashed_instance == Some\(id\.0\)/if false/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_crash_that_the_driver_forgot_still_counts_at_the_end -- --exact"
PLACEHOLDER=0
