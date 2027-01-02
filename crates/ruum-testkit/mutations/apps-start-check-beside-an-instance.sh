DESCRIPTION="a start check starts beside an instance that the slot does not name"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/if others\.iter\(\)\.any\(\|i\| Some\(i\.0\) != free\.abandoned\)/if others.is_empty() \&\& false/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::nothing_starts_beside_a_live_instance -- --exact"
PLACEHOLDER=0
