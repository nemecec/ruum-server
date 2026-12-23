# The order of a binding's passwords follows the clock, also when it goes back (card DB-RENEW, Kimi's
# fresh review, finding 2).
DESCRIPTION="after a step back of the clock a release cuts off the version before it"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/\.max\(newest\.saturating_add\(1\)\)/.max(newest.min(0))/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_clock_that_goes_back_does_not_change_the_order_of_versions -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
