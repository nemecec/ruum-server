# Content maintenance does not hold the file versions that an open preview packed from a folder
# (`source_files`, card APP-HEAL, backlog T-286). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="maintenance prunes the file versions a folder preview packed"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(and f->>.node_id. = \$2::text )/and false $1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_maintenance_keeps_the_sources_of_kept_deployments -- --exact"
PLACEHOLDER=0
