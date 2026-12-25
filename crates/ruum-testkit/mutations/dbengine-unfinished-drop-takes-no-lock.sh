# Rule (card DBCOPY, the integration of run 49): a database with the mark is never dropped, also when the mark comes during the drop.
# Needs RUUM_DBHOST_URL.
CARD="DBCOPY"
DESCRIPTION="drop_unfinished takes a lock that no mark takes"
FILE="crates/ruum-dbengine/src/postgres/unfinished.rs"
PERL='s/lifecycle_lock\(engine, \&db\.engine_name\)/lifecycle_lock(engine, "none")/'
TESTS="-p ruum-dbengine --lib an_unfinished_drop_sees_a_mark_that_comes_meanwhile"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
