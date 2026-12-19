# The report windows keep every visitor forever, without a bound (card G-4, review finding 2;
# card GW-SHARED: the bound in all and per tenant). Security rule: every in-memory map of the
# gateway is bounded and a full one never refuses all.
DESCRIPTION="the report window map has no bound"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/let need = \(self\.counts\.len\(\) \+ new\)/let need = 0 * (self.counts.len() + new)/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
