# The Postgres identity store checks a candidate user for linking without locking the user row.
# Security rule: linking locks the candidate user row `for no key update` before checking
# `holds_address!` on a fresh READ COMMITTED snapshot, serializing with a concurrent address move.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres upsert_from_login drops 'for no key update' on the candidate user row"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/and u\.email_verified and u\.deleted_at is null for no key update/and u.email_verified and u.deleted_at is null/'
TESTS="-p ruum-core --lib identity::tests::postgres_link_waits_for_concurrent_email_move"
PLACEHOLDER=0
