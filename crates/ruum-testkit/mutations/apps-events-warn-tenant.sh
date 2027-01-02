# People of another space hear how full a space is (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="people of another space hear how full a space is"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/where m\.tenant_id = \$1 and m\.role/where \$1::uuid is not null and m.role/'
TESTS="-p ruum-core --lib apps::events::conformance::look::postgres_a_full_space_tells_the_people_who_run_it -- --exact"
PLACEHOLDER=0
