# The in-memory bind of app roles does not look again, under the limit lock, whether the person
# still holds the address (card PEOPLE; Kimi PEOPLE-R5-1).
DESCRIPTION="an in-memory app role bind uses the address of before its wait"
FILE="crates/ruum-core/src/apps/roles.rs"
PERL='s/if !self\.tenants\.holds_address\(user, email\)\.await\?/if false/'
TESTS="-p ruum-core --lib apps::roles::tests::a_memory_bind_sees_what_changed_while_it_waited -- --exact"
PLACEHOLDER=0
