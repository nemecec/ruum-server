# The automatic rollback stops whatever the slot names (card LR-4).
DESCRIPTION="an automatic rollback stops the instance of another deployment"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/Ok\(None\) => return,/Ok(None) => {}/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_rollback_stops_only_an_instance_of_its_deployment -- --exact"
PLACEHOLDER=0
