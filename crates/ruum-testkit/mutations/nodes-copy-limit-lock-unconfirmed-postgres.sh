# A copy commits without checking that its limit lock still holds (Postgres node store; card
# LIMITS-3; Kimi review of LIMITS-3, finding 1). Rule: Postgres ends a hold that sat idle for
# 60 s; a copy whose hold ended must not commit, because another change may have counted
# without it meanwhile.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres node store commits a copy after its limit lock ended"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/hooks\.confirm_copies\(hold\)\.await\?;/let _ = (hold, hooks);/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::postgres_impl::a_copy_whose_limit_lock_ended_does_not_commit -- --exact"
PLACEHOLDER=0
