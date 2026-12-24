# The mark gives up one release of a version, and an agent can still ask for another one of it (card
# IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="mark_versions_reclaimed marks only the releases it is given (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/( select id from releases where) \(app_node_id, content\) in \( \\\n\s*select app_node_id, content from releases where id = any\(\$3\)\)/$1 id = any(\$3)/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
