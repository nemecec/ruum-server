# The report windows keep every visitor forever, without a bound (card G-4, review finding 2).
# Security rule: every in-memory map of the gateway is bounded and a full one never refuses all.
DESCRIPTION="the report window map has no bound"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/if !expired && self\.counts\.len\(\) < cap\.max\(1\) \{/if !expired {/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
