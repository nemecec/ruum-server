# The sweep leaves a running instance past the end of its database password (card DB-RENEW).
DESCRIPTION="a running instance is never replaced before its database password ends"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/\|\| !ages\.run_due\(id, crate::now\(\)\)/|| ages.run_due(id, crate::now())/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_is_replaced_in_memory -- --exact"
PLACEHOLDER=0
