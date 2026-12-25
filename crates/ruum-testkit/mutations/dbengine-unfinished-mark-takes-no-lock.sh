# Rule (card DBCOPY, the integration of run 49): the mark and the drop of a database are never on their way at the same time.
# Needs RUUM_DBHOST_URL.
CARD="DBCOPY"
DESCRIPTION="mark_in_use takes a lock that no drop takes"
FILE="crates/ruum-dbengine/src/postgres/unfinished.rs"
PERL='s/lifecycle_lock\(engine, \&state\.name\)/lifecycle_lock(engine, "none")/'
TESTS="-p ruum-dbengine --lib a_mark_waits_for_a_drop_and_then_fails"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
