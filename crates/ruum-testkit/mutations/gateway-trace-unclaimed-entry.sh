# A report takes a shared trace that no gateway claimed (card CONSENT-1, Kimi's re-check of the
# fixes, finding 1). Security rule: a report has the server records of its own page only.
DESCRIPTION="a shared trace without a claim counts"
FILE="crates/ruum-gateway/src/visit_store.rs"
PERL='s/if w\.c && ruum_core::telemetry::is_trace_id/if ruum_core::telemetry::is_trace_id/'
TESTS="-p ruum-gateway --lib visit_store::tests"
PLACEHOLDER=0
