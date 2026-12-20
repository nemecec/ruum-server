# A copy counts against the plan without the limit lock (Postgres stores; card LIMITS-3,
# backlog T-319). Rule: the copy keeps the limit lock from its count until it has committed,
# so a plan change that runs meanwhile is serialized with it and the copy reads the new plan.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the plan count of copies takes no limit lock"
FILE="crates/ruum-core/src/providers/hooks.rs"
PERL='s/let hold = self\.tenants\.hold_limits\(ctx\.tenant\)\.await\?;/let hold = crate::tenants::LimitHold::new(ctx.tenant, self.tenants.find(ctx.tenant).await?.plan, Box::new(()));/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::postgres_impl::a_copy_and_a_downgrade_are_serialized -- --exact"
PLACEHOLDER=0
