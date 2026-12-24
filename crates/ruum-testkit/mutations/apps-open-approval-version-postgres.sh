# An open request of an agent does not keep the version it names (card IMAGE-LIFE). Needs
# DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the kept releases ignore open approval requests in Postgres"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/on a\.tenant_id = \$1 and a\.deployment_id = r\.id \\\n(\s*)where a\.status in/on a.tenant_id = \$1 and a.deployment_id = r.id \\\n$1where false and a.status in/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
