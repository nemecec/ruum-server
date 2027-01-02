# People who do not run a space hear how full it is (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="people who do not run a space hear how full it is"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/ and m\.role in \('\''owner'\'', '\''admin'\''\)//'
TESTS="-p ruum-core --lib apps::events::conformance::look::postgres_a_full_space_tells_the_people_who_run_it -- --exact"
PLACEHOLDER=0
