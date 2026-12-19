# A new member reads the plan without the limit lock of the tenant (Postgres store; card PLAN-2,
# backlog T-314). Rule: an operation that adds to a counted item locks the tenant row, reads the
# plan under the lock, counts and writes; a plan change holds the same lock, so no space ends
# above a limit after a new member and a smaller plan at the same time.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="accepting an invitation counts members without the limit lock"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/let plan = hold::lock_for_count\(&mut tx, t\)\.await\?;/let plan = tenant_row(&mut tx, t).await?.plan;/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::new_members_wait_for_the_limit_lock -- --exact"
PLACEHOLDER=0
