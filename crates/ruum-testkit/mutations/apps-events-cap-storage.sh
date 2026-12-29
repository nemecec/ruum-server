# Events are stored over the cap of the tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="events are stored over the cap of the tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/if freed \< need \{\n                    return Ok\(Published\:\:StorageFull\)/if false {\n                    return Ok(Published::StorageFull)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::storage_cap -- --exact"
PLACEHOLDER=0
