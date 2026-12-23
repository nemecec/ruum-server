# A report whose place cannot be recorded still keeps the app awake (card LR-2, Kimi review 4): it runs
# on when the workspace limit no longer counts it.
DESCRIPTION="a report touches the instance before its place is recorded"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(if !inner\.mark_active\(&key, id\)\.await\? \{)/let _ = inner.driver.touch(q.tenant_id, id).await;\n        $1/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_that_cannot_be_recorded_fails -- --exact"
PLACEHOLDER=0
