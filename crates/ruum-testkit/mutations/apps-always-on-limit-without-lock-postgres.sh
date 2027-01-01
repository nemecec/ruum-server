# Two publishes at the same time wait for each other (card LR-5b).
DESCRIPTION="the always-on apps are counted without the lock of the workspace"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/\.bind\(workspace_limit_key\("sandboxes", tenant\)\)/.bind(rand::random::<i64>())/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
