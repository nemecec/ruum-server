# Rule: the mail of a share to a person goes only to an address that the person holds now, and
# the reply address is one that the sender holds now (card SHAREADDR).
DESCRIPTION="the Postgres sharing store queues a share mail to an address of the past"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/match address_now\(&mut \*conn, \*id\)\.await\? \{/match sqlx::query_scalar::<_, String>("select email from users where id = \$1").bind(id.0).fetch_optional(&mut *conn).await? {/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_share_emails_follow_the_address_held_now -- --exact"
PLACEHOLDER=0
