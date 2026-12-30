# Any claim ends the lease of another one (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="any claim ends the lease of another one"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/subscription_id \= \$3 and claim_id \= \$4 \\\n           and state \= \x27leased\x27/subscription_id = \$3 and \$4::uuid is not null \\\n           and state = \x27leased\x27/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::leases -- --exact"
PLACEHOLDER=0
