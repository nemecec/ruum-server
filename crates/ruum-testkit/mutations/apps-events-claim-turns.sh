# Two claims of a tenant count its leases at the same time (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="two claims of a tenant count its leases at the same time"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/select pg_advisory_xact_lock\(hashtextextended\(\x27app\-events\:\x27 \|\| \$1\:\:text\, 0\)\)/select \$1::text/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_claims_of_a_tenant_take_turns -- --exact"
PLACEHOLDER=0
