# A late event brings the ID of an erased person back (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a late event brings the ID of an erased person back"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/Some\(person\)\.filter\(\|_\| \!erased\)/Some(person).filter(|_| true)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::erasure -- --exact"
PLACEHOLDER=0
