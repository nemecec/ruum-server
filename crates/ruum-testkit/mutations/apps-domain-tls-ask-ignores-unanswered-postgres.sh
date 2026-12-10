# The Postgres `tls_ask_known` approves a `pending_certificate` host after a newer re-check got no
# DNS answer (card W-5, Kimi review of round 2; the T-196 rule on the pending path). Security
# rule: no certificate for a host whose only proof is older than an unanswered attempt.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgDomainStore::tls_ask_known ignores a newer unanswered attempt"
FILE="crates/ruum-core/src/apps/domains/postgres.rs"
PERL='s/or d\.last_attempt_at <= d\.last_checked_at\)\)\)\)/or true))))/'
TESTS="-p ruum-core --lib apps::domains::conformance::runner::postgres_domain_store_conforms -- --exact"
PLACEHOLDER=0
