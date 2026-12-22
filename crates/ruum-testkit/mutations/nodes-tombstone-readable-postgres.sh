# The hidden tombstone of a purged app is open to a person whom the graph lets in (Kimi,
# TREE1-PURGE-1). Security rule: it is 404 for everybody.
DESCRIPTION="a purged app can be read until its provider is done"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/if tombstone \{/if tombstone \&\& ctx.tenant != ctx.tenant {/'
TESTS="-p ruum-core --lib nodes::conformance::races::a_waiting_grant_never_reaches_a_purged_app -- --exact"
PLACEHOLDER=0
