# The roles on an outdated branch stay when the lens of the live database cannot be rebuilt after a
# class became stricter (card MAIL-1, Kimi re-check).
DESCRIPTION="a failed lens keeps the roles on an outdated branch"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/self\.end_outdated_roles\(ctx\.tenant, id\)\.await;//'
TESTS="-p ruum-core --lib apps::bindings::database_tests::a_failed_lens_does_not_keep_the_role_on_an_outdated_branch -- --exact"
PLACEHOLDER=0
