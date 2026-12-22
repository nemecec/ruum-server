# A request goes to an app that runs but has no result of its health check yet (card APP-KEYS,
# backlog P-91), after a start and at a replica that finds it running.
DESCRIPTION="a sandbox start does not wait for the app's health check"
FILE="crates/ruum-core/src/runtime/mod.rs"
PERL='s/self\.state == InstanceState::Running && self\.health_check && self\.health == Health::Unknown/false/'
TESTS="-p ruum-core --lib a_start_waits_for_the_health_check"
PLACEHOLDER=0
