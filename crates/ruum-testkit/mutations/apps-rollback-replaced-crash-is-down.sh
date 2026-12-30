DESCRIPTION="a crash whose instance was replaced counts as down at the end of the window"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/let Some\(id\) = live else/let Some(id) = live.filter(|_| watch.last_crashed_instance.is_none()) else/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_replaced_crash_cannot_release -- --exact"
PLACEHOLDER=0
