DESCRIPTION="an instance that the platform killed counts as a failure of the app"
FILE="crates/ruum-core/src/apps/sandboxes/check.rs"
PERL='s/InstanceState::Exited\(exit\) if is_app_crash\(exit\) => \{\s*return Err\(Tried::AppFailed/InstanceState::Exited(_) => { return Err(Tried::AppFailed/'
TESTS="-p ruum-core --lib apps::rollback::tests::start_check::a_killed_instance_is_unknown -- --exact"
PLACEHOLDER=0
