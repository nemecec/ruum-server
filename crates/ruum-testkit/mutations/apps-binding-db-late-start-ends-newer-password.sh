# A start of an older version shortens the password of the newer one (card DB-RENEW). Security
# rule: only the newer version ends the password of the older one.
DESCRIPTION="an older version ends the database password of a newer one"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/s\.in_use && s\.issued\(\) < own/s.in_use \&\& s.issued() != own/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::the_password_of_an_older_version_ends_soon -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
