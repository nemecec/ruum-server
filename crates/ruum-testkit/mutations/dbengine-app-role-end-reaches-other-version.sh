# The end of the second role of a binding acts with the rights it inherits from the first (card
# T-508). Rule: the end of an old version ends no login of the new one.
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the end of one version ends a login of the other"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/inherit\(false\)/inherit(true)/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::the_end_of_one_version_leaves_a_login_of_the_other -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
