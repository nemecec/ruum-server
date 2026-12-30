# The room that a refused publish made is lost (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the room that a refused publish made is lost"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/free_bytes\(\&mut tx\, e\.tenant\, freed\)\.await\?\;\n                        tx\.commit\(\)\.await\?\;/free_bytes(\&mut tx, e.tenant, freed).await?;/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::room_in_steps -- --exact"
PLACEHOLDER=0
