# The events of folders take all the storage of the events (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the events of folders take all the storage of the events"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s{ / NODE_SHARE,}{ * NODE_SHARE,}'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::the_rest_of_the_storage_stays_for_apps -- --exact"
PLACEHOLDER=0
