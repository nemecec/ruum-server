# A space full of delivered events gets a mail (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a space full of delivered events gets a mail"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/(state in \(.waiting., .leased., .dead.)\)/$1, \x27delivered\x27)/'
TESTS="-p ruum-core --lib apps::events::conformance::look::postgres_a_space_full_of_delivered_events_hears_nothing -- --exact"
PLACEHOLDER=0
