# A publish is refused while the storage is above a cap that fell (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a publish is refused while the storage is above a cap that fell"
FILE="crates/ruum-core/src/apps/events/mod.rs"
PERL='s/\} else if freed \>\= cost \{\n        Room\:\:Store/} else if false {\n        Room::Store/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_fallen_cap -- --exact"
PLACEHOLDER=0
