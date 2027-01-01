DESCRIPTION="an automatic rollback trusts a person who left the space"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/if d\.tenants\.role_of\(tenant, person\)\.await\?\.is_none\(\)/if false/'
TESTS="-p ruum-core --lib apps::bindings::tests::an_automatic_rollback_refuses_a_binding_of_a_person_who_left -- --exact"
PLACEHOLDER=0
