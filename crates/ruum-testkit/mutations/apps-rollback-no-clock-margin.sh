DESCRIPTION="a release proves itself in 24 hours by clocks that differ"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/time::Duration::days\(1\) \+ CLOCK_MARGIN/time::Duration::days(1)/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
