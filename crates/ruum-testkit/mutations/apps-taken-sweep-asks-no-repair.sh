# A sweep whose record another one took ends without a new record (card PUBLISH-2): its late write of role flags
# can leave the powers of a version that is not live.
DESCRIPTION="a sweep that failed does not look whether its record is its own"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/self\.repair_again_when_taken\(&run\)\.await;\s*continue;/continue;/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_sweep_whose_record_was_taken_asks_for_another_one -- --exact"
PLACEHOLDER=0
