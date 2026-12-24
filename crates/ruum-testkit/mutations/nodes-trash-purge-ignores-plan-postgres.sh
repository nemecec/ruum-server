# The purge of expired trash follows only the time written at the trash (Postgres store; card FILES-SAFE,
# AUTHZ-5). Rule: a longer trash period of the plan holds also for items trashed before.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres sweep ignores the trash period of the plan"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/and r\.trashed_at < \$3 and r\.purge_after <= \$2/and \$3::timestamptz is not null and r.purge_after <= \$2/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform -- --exact"
PLACEHOLDER=0
