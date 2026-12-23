# A replica that finds the instance in the shared slot wakes it whatever its age (card DB-RENEW).
DESCRIPTION="the instance of the shared slot is woken with an ended database password"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/Some\(true\) if self\.stop_expiring\(tenant, id\)\.await => return None,/Some(true) => {}/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_is_replaced_in_memory -- --exact"
PLACEHOLDER=0
