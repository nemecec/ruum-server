# The mark of a sweep does not wait for a request that is being written, so an agent's request can
# name a version whose image or files go (card IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="mark_versions_reclaimed does not lock the rows first"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/order by id for update",(\s*\)\s*\.bind\(tenant\)\s*\.bind\(&versions\)\s*\.execute\(&mut \*tx\)\s*\.await\?;\s*\/\/ A version stays)/order by id",$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_request_that_is_being_written_keeps_its_version -- --exact"
PLACEHOLDER=0
