# Two publishes at the same time wait for each other (card LR-5b).
DESCRIPTION="the always-on apps are counted without the lock of the workspace"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/lock_workspace_limit\(&mut tx, "sandboxes", tenant\)\.await\?;\n(\s+)always_on_places_in/always_on_places_in/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
