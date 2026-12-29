# The content is stored in clear text (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the content is stored in clear text"
FILE="crates/ruum-core/src/apps/events/mod.rs"
PERL='s/out\.extend_from_slice\(\&sealed\)\;/out.extend_from_slice(content);/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_dump_shows_no_content -- --exact"
PLACEHOLDER=0
