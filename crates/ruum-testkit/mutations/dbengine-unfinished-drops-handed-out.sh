# The drop of an unfinished database ignores the mark of a database that was handed out (card
# DBCOPY). Rule: a live database is never dropped as a half-made one. Needs RUUM_DBHOST_URL.
CARD="DBCOPY"
DESCRIPTION="drop_unfinished ignores the mark on the data cluster"
FILE="crates/ruum-dbengine/src/postgres/unfinished.rs"
PERL='s/if in_use \{/if false \&\& in_use {/'
TESTS="-p ruum-dbengine --lib unfinished"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
