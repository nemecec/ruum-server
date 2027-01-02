DESCRIPTION="a start check loses its slot while the app starts"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/Ok\(Ok\(true\)\) => held_until = at \+ claim\.lease - every,/Ok(Ok(true)) => {}/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::the_slot_is_renewed_while_the_start_runs -- --exact"
PLACEHOLDER=0
