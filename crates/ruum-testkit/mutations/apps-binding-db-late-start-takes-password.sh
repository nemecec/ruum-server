# The start of a replaced version gets a password without a look at the live deployment while no
# other password can be issued (card DB-RENEW, Kimi review, finding 1). Security rule: only the
# live version and running previews hold a password.
DESCRIPTION="a late start of a replaced version takes a database password"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/if !fence\.holds\(\)\.await \{/if !fence.holds().await \&\& false {/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::a_late_start_of_a_replaced_version_takes_no_password -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
