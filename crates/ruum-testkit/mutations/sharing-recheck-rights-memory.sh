# The in-memory sharing store re-checks under its locks that the caller's membership, role and
# sharing settings did not change since the pre-lock engine check.
# Security rule: every right checked before the lock is re-checked under the lock.
DESCRIPTION="MemorySharingStore skips the under-lock rights snapshot re-check"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/if after != \*before \{/if after != after && *before != *before {/'
TESTS="-p ruum-core --lib sharing::conformance::memory_sharing_rechecks_rights_under_lock"
PLACEHOLDER=0
