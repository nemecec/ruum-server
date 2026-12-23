# The purge of expired trash does not look at the root again under its lock (Postgres store; card
# FILES-SAFE, AUTHZ-5). Rule: an item that was restored and trashed again keeps its whole trash period.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres purge of an expired root trusts the list"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/&& !trash_is_over\(&mut t\.tx, ctx\.tenant, &ids, oldest\)/\&\& false \&\& !trash_is_over(\&mut t.tx, ctx.tenant, \&ids, oldest)/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform -- --exact"
PLACEHOLDER=0
