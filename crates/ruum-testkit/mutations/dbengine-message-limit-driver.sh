# Card SQL-SAFE (deep review 1, SQL-2) mutation: the driver ignores the message limit.
# Security rule: the driver reads no message over the limit into memory.
CARD="SQL-SAFE"
DESCRIPTION="the driver ignores the message limit"
FILE="third_party/sqlx-postgres/src/connection/stream.rs"
PERL='s/max_message_len\.filter\(\|max\| message_len > \*max\)/max_message_len.filter(|_| false)/'
TESTS="-p ruum-dbengine --lib postgres::tests::limits::a_large_message_is_refused_by_its_header -- --exact"
PLACEHOLDER=0
