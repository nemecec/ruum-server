# The clean-up removes the note of an erased person that was renewed meanwhile (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the clean-up removes the note of an erased person that was renewed meanwhile"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/\) \\\n +and erased_at <= clock_timestamp\(\) - make_interval\(secs => \$1\)"/)"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_renewed_erasure_is_kept -- --exact"
PLACEHOLDER=0
