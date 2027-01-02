DESCRIPTION="a start that the runtime ends after a start check was cut off keeps running"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/if !start\.is_finished\(\)/if false/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::check::a_late_instance_is_stopped_too -- --exact"
PLACEHOLDER=0
