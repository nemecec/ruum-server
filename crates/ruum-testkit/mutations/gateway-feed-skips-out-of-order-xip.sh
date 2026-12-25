# A snapshot counts the open transactions as seen (card GW-FEED).
DESCRIPTION="Snapshot::sees ignores the open transactions"
FILE="crates/ruum-core/src/gateway_invalidations/mod.rs"
PERL='s/txid < self\.xmax && self\.open\.binary_search\(&txid\)\.is_err\(\)/txid < self.xmax/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::in_memory::commits_in_another_order_are_all_seen -- --exact"
PLACEHOLDER=0
