# The mark of a sweep does not keep the version of a request that a server with its clock behind wrote
# (card IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the mark has no margin for the clocks of servers (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(\x27approved\x27\) \\\n {14}and a\.expires_at > now\(\)) - interval \x271 hour\x27/$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
