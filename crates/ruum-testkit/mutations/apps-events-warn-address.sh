# The mail about a full space goes to an address that nobody confirmed (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the mail about a full space goes to an address that nobody confirmed"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/holds_address!\("u"\)/"true"/'
TESTS="-p ruum-core --lib apps::events::conformance::look::postgres_a_full_space_tells_the_people_who_run_it -- --exact"
PLACEHOLDER=0
