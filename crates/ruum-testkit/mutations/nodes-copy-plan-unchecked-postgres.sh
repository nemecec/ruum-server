# A copy of an app or a database does not count against the plan (Postgres node store; card
# LIMITS-3, backlog T-319). Rule: a copy, alone or inside a folder copy, takes the limit lock
# and counts each copied app and database as a create does; over a count it makes nothing.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres node store copies typed nodes without the plan count"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/hooks\.admit_copies\(ctx, &typed\)\.await\?/{ let _ = \&typed; None::<crate::tenants::LimitHold> }/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::postgres_impl::copies_count_against_the_plan -- --exact"
PLACEHOLDER=0
