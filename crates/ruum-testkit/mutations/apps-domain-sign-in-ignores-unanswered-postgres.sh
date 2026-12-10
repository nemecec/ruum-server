# The Postgres sign-in check of a custom domain forgets that the last re-check got no DNS answer
# (card W-5, second review, T-196). Security rule: a new DNS owner who makes Ruum's queries fail
# (a lame delegation of `_ruum-challenge.<host>`) must not keep the host a sign-in target.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgDomainStore::is_active_for_app ignores an unanswered last attempt"
FILE="crates/ruum-core/src/apps/domains/postgres.rs"
PERL='s/and \(d\.last_attempt_at is null or d\.last_attempt_at <= d\.last_checked_at\)\)/and true)/'
TESTS="-p ruum-core --lib apps::domains::conformance::runner::postgres_domain_store_conforms -- --exact"
PLACEHOLDER=0
