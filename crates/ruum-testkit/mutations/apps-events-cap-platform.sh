# A full platform holds back no large tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a full platform holds back no large tenant"
FILE="crates/ruum-core/src/apps/events/mod.rs"
PERL='s/self\.tenant_bytes\.min\(total \/ 16\)/self.tenant_bytes.min(i64::MAX)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::storage_cap -- --exact"
PLACEHOLDER=0
