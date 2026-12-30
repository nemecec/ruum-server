# Events are stored over the cap of the tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="events are stored over the cap of the tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/Room\:\:Full \=\> return Ok\(Published\:\:StorageFull\)\,/Room::Full => {}/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::storage_cap -- --exact"
PLACEHOLDER=0
