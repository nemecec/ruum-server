# A request wakes an instance whatever the age of its database password (card DB-RENEW).
DESCRIPTION="a request wakes an instance whose database password ended"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/        if let Action::Wake\(id\) = action \{/        if let Action::Wake(id) = action \&\& false {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_is_replaced_in_memory -- --exact"
PLACEHOLDER=0
