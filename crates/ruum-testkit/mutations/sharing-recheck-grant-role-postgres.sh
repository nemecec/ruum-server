# The Postgres sharing store re-checks under its row locks that the role of the grant that it
# changes is the role that the permission check before the lock looked at.
# Security rule: every right checked before the lock is re-checked under the lock.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgSharingStore skips the under-lock check of the role of the changed grant"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/if old\.role != old_role \{/if old_role != old_role {/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_sharing_rechecks_rights_under_lock"
PLACEHOLDER=0
