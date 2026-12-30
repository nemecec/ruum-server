# The Postgres sharing store re-checks under its row locks that the grant role and caller rights
# snapshot checked before the lock did not change meanwhile.
# Security rule: every right checked before the lock is re-checked under the lock.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="PgSharingStore skips the under-lock grant role and rights snapshot re-check"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/if old\.role != old_role \|\| after != before \{/if old.role != old.role && old_role != old_role && after != before {/g'
TESTS="-p ruum-core --lib sharing::conformance::postgres_sharing_rechecks_rights_under_lock"
PLACEHOLDER=0
