# The mark of a sweep reads the end of a request from the clock of the server that wrote it, so a server
# that is behind loses the version it just approved (card IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="the mark ignores kept_until in Postgres"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/and greatest\(a\.expires_at, a\.kept_until\) > now\(\)\)\) \\/and a.expires_at > now())) \\/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
