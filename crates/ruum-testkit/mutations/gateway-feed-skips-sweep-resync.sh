# Resync check ignores swept_through_xid so cursors behind swept rows silently miss invalidations (card GW-FEED, Rule 7).
DESCRIPTION="needs_resync ignores swept_xid and misses swept invalidations"
FILE="crates/ruum-core/src/gateway_invalidations/mod.rs"
PERL='s/if swept_xid\.is_some_and\(\|swept\| swept >= prev\.snap\.xmin\) \{/if false \&\& swept_xid.is_some_and(|swept| swept >= prev.snap.xmin) {/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::memory_pagination_and_sweep_resync -- --exact"
PLACEHOLDER=0
