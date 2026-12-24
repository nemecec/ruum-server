# The second pass of the repair uses the answer of the first about the branch (card MAIL-1, Kimi
# finding 2).
DESCRIPTION="the repair does not look at the branch again"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/Some\(r\) => self\.is_current\(tenant, &r, false\)\.await\?,/Some(_) => current,/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::a_repair_during_a_stricter_class_leaves_no_role -- --exact"
PLACEHOLDER=0
