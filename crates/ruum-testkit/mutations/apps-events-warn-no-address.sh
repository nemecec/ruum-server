# A space where nobody has an address is left alone for a week (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a space where nobody has an address is left alone for a week"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/WARN_EVERY - ASK_AGAIN/ASK_AGAIN - ASK_AGAIN/'
TESTS="-p ruum-core --lib apps::events::conformance::look::postgres_a_space_without_an_address_is_asked_again_the_next_day -- --exact"
PLACEHOLDER=0
