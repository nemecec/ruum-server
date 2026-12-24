# The values of a report open after the days of the plan (card TELE-KEEP, T-323).
# Rule: no read shows a record older than the plan allows.
DESCRIPTION="a raw copy past the days of the plan opens"
FILE="crates/ruum-core/src/telemetry/raw_copy.rs"
PERL='s/records\.iter\(\)\.any\(\|r\| r\.time < floor\)/records.iter().any(|r| r.time < floor \&\& false)/'
TESTS="-p ruum-core --lib telemetry::tests::raw::a_hold_that_the_plan_allows_always_opens"
PLACEHOLDER=0
