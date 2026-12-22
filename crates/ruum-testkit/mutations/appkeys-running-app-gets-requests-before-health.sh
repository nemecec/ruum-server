# A server that finds an app running sends it a request before its health check has a result (card
# APP-KEYS, backlog P-91): the visitor sees the app's own errors of its start.
DESCRIPTION="a running app without a health result gets requests at another server"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/InstanceState::Running if st\.warming => Action::Poll\(id\),//'
TESTS="-p ruum-core --lib a_start_waits_for_the_health_check"
PLACEHOLDER=0
