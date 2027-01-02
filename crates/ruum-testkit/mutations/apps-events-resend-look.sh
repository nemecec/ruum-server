# A call that changes nothing does not count in the budget of its app (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a call that changes nothing does not count in the budget of its app"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/Err\(wait\) => return Ok\(Err\(Acted::RateLimited\(wait\)\)\),/Err(_) => {}/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_look_counts -- --exact"
PLACEHOLDER=0
