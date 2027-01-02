DESCRIPTION="a server checks the start of apps without the setting"
FILE="crates/ruum-core/src/apps/rollback/check.rs"
PERL='s/on: AtomicBool::new\(false\)/on: AtomicBool::new(true)/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::without_the_setting_nothing_is_checked -- --exact"
PLACEHOLDER=0
