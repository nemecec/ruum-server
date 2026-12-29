# A delivery starts although its subscription ended (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a delivery starts although its subscription ended"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/where s\.tenant_id \= \$1 \\\n                    and s\.id \= \$3 and s\.state \= \x27active\x27\) \\/where s.tenant_id = \$1 \\\n                    and s.id = \$3 and true) \\/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::matching_and_subscriptions -- --exact"
PLACEHOLDER=0
