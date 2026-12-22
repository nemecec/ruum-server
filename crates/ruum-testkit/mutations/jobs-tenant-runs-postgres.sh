# One tenant takes any number of the runs (card R-5).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the runs of a tenant are not bounded"
FILE="crates/ruum-core/src/apps/jobs/store.rs"
PERL='s/r\.lease_until > clock_timestamp\(\)\) < \$11/r.lease_until > clock_timestamp()) >= 0 and \$11::bigint > 0/'
TESTS="-p ruum-core --lib apps::jobs::store::tests::postgres_store_conforms"
PLACEHOLDER=0
