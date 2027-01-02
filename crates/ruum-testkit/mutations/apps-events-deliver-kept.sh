# Busy spaces together take all places of a replica (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="busy spaces together take all places of a replica"
FILE="crates/ruum-runtime-api/src/events.rs"
PERL='s/self\.places \/ 4/self.places * 0/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::many_busy_spaces_leave_a_place_for_a_quiet_one -- --exact"
PLACEHOLDER=0
