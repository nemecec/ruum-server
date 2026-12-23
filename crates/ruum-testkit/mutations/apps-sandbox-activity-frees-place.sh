# An app that lives on an open connection loses its place under the workspace limit (card LR-2, F-3).
DESCRIPTION="an open connection does not count for the workspace limit"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/        inner\.mark_active\(&key\)\.await;\n        Ok\(true\)/        Ok(true)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_memory -- --exact"
PLACEHOLDER=0
