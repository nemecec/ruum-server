# The purge of an expired folder does not look at the items inside it that went to the trash before it
# (Postgres store; card FILES-SAFE, AUTHZ-5). Rule: an item that went to the trash on
# its own keeps its own trash period, also inside a folder that followed it.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres purge takes an inner item before its time"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/if inner_waits \{/if inner_waits \&\& false {/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform -- --exact"
PLACEHOLDER=0
