# One tenant takes every diff slot of the process (card FILES-SAFE, FILES-2). Rule: the diffs of one
# tenant never keep the other tenants from theirs.
DESCRIPTION="one tenant can hold every diff slot"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/Semaphore::new\(MAX_TENANT_DIFFS\)/Semaphore::new(MAX_DIFFS)/'
TESTS="-p ruum-core --lib versions::diff::tests::one_tenant_does_not_take_every_slot -- --exact"
PLACEHOLDER=0
