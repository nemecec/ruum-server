# A slower server moves the erasure of an account back (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a slower server moves the erasure of an account back"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/and after_tenant is not distinct from \$5"/and (\$5::uuid is null or true)"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_slower_server_never_moves_an_erasure_back -- --exact"
PLACEHOLDER=0
