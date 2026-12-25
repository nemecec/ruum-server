# Snapshot visibility ignores in-progress transactions (xip), skipping out-of-order commits (card GW-FEED, Rule 2).
DESCRIPTION="Snapshot::visible ignores xip so out-of-order commits are skipped"
FILE="crates/ruum-core/src/gateway_invalidations/mod.rs"
PERL='s/txid < self\.xmax && \(txid < self\.xmin \|\| self\.xip\.binary_search\(&txid\)\.is_err\(\)\)/txid < self.xmax/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::memory_out_of_order_commits_never_skip_smaller_seq -- --exact"
PLACEHOLDER=0
