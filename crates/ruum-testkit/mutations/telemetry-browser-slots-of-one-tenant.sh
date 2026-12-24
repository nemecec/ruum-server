# One tenant takes every browser slot of a server (card TELE-KEEP, T-177).
# Rule: one app's slow secret load refuses no other tenant's batch.
DESCRIPTION="one tenant may hold every browser slot"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/unwrap_or\(0\) >= MAX_BROWSER_INGESTS_PER_TENANT/unwrap_or(0) >= usize::MAX/'
TESTS="-p ruum-core --lib telemetry::query::tests::one_tenant_never_takes_every_browser_slot"
PLACEHOLDER=0
