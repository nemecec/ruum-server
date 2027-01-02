# What a replay sends does not count in the budget of its app (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="what a replay sends does not count in the budget of its app"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(count_many\(window, resend_cap\(limits\), sub\.now, )count\)/${1}0)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_replay_has_a_budget_of_its_own -- --exact"
PLACEHOLDER=0
