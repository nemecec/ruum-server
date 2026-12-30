# The sweep stops the instance of a replaced deployment at once, as before card LR-4.
DESCRIPTION="a sweep cuts the calls of the old version before the new one is healthy"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/ \|\| self\.inner\.draining_for\(&a, &d, now\)\.await\)/)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_release_hands_over_to_the_new_instance::in_memory -- --exact"
PLACEHOLDER=0
