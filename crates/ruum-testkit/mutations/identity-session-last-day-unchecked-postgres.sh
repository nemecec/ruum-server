# A session row whose end the previous release moved past the last day still works (card MAIL-1,
# AUTH-6). Needs DATABASE_URL.
DESCRIPTION="the Postgres session lookup does not check the last day"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/and expires_at > \$2 and created_at > \$3/and expires_at > \$2 and \$3::timestamptz is not null/'
TESTS="-p ruum-core --lib identity::tests::postgres_sessions_end_on_their_last_day -- --exact"
PLACEHOLDER=0
