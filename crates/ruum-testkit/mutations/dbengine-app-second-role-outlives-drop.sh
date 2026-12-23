# The end of a binding drops only the first of its two roles (card DB-RENEW). Security rule: no
# role and no password outlives its binding.
DESCRIPTION="the second role of a binding outlives it"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/for row in find_all\(engine, &state, role\)\.await\?\.into_iter\(\)\.rev\(\) \{/for row in find_all(engine, \&state, role).await?.into_iter().take(1) {/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::two_versions_of_an_app_keep_a_password_each -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
