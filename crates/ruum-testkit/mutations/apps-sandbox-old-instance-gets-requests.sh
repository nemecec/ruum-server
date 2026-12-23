# A request goes to a running instance past the last age of its database password (card DB-RENEW, Kimi
# review 4).
DESCRIPTION="requests go to an instance whose database password ends"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if self\.spec\.is_some\(\) && ages\.last_due\(id, crate::now\(\)\) =>/if self.spec.is_some() \&\& ages.last_due(id, crate::now()) \&\& false =>/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_is_replaced_in_memory -- --exact"
PLACEHOLDER=0
