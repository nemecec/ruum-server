# Card SQL-SAFE (deep review 1, SQL-2) mutation: a statement runs without a limit on the length of a server message.
# Security rule: one large cell never fills the memory of the server: the connection refuses a message over the limit by its header. Needs RUUM_DBHOST_URL.
CARD="SQL-SAFE"
DESCRIPTION="a statement runs without a limit on the length of a server message"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/conn\.set_max_message_len\(Some\(message_limit\(request\.max_bytes\)\)\);//'
TESTS="-p ruum-dbengine --lib postgres::tests::limits::one_large_cell_never_reaches_the_platform -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
