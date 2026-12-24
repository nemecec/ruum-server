# A WebDAV PUT joins a save that came while it ran (Postgres store; card FILES-SAFE, FILES-5). Rule: a
# save that its client did not see stays in the history.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="an upload joins the head although the file changed since the caller saw it"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/&& seen\.is_none_or\(\|r\| r == n\.revision\)/\&\& (seen.is_none() || seen.is_some())/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_preconditions_stop_lost_updates -- --exact"
PLACEHOLDER=0
