# A copy of an app or a database does not count against the plan (in-memory node store; card
# LIMITS-3, backlog T-319). Rule: a copy, alone or inside a folder copy, takes the limit lock
# and counts each copied app and database as a create does; over a count it makes nothing.
DESCRIPTION="the in-memory node store copies typed nodes without the plan count"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/hooks\.admit_copies\(ctx, &typed\)\.await\?/{ let _ = \&typed; None::<crate::tenants::LimitHold> }/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::memory_impl::copies_count_against_the_plan -- --exact"
PLACEHOLDER=0
