# Two starts compare and write the permission schema at the same time.
# Security rule: when servers of two releases start together, the newer permission schema is there
# after it, whoever was first (card OPS-9, RELIABILITY-5; design 12.7).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the schema write of a server start takes no advisory lock"
FILE="crates/ruum-core/src/authz/schema_version.rs"
PERL='s/select pg_advisory_lock\(\$1\)/select \$1::bigint/'
TESTS="-p ruum-core --lib authz::schema_version::tests::starts_at_the_same_time_end_with_the_newer_schema -- --exact"
PLACEHOLDER=0
