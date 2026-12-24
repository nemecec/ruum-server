# The purge of expired trash does not look at the root again (in-memory store; card FILES-SAFE,
# AUTHZ-5). Rule: an item that was restored and trashed again keeps its whole trash period.
DESCRIPTION="the in-memory purge of an expired root trusts the list"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/if oldest\.is_some_and\(\|oldest\| !st\.purge_is_due\(row, now, oldest\)\) \{/if oldest.is_some() \&\& false {/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform -- --exact"
PLACEHOLDER=0
