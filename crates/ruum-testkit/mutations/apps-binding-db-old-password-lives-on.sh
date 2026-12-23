# The password of the version before a release keeps its whole life (card DB-RENEW). Security rule:
# a password of a retired version ends soon after the release.
DESCRIPTION="a release leaves the database password of the old version its whole life"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/if let Err\(e\) = db\n\s+\.roles\n\s+\.end_older_credentials\(tenant, binding, kind, deployment, OLD_VERSION_KEEPS\)/if let Err(e) = db.roles.end_older_credentials(tenant, binding, kind, binding, OLD_VERSION_KEEPS)/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::a_release_leaves_the_old_version_its_password_for_a_short_time -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
