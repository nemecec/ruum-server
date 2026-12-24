# A report whose slot cannot be written counts as done (card LR-2, Kimi review, finding 1).
DESCRIPTION="a failed write of the running time is hidden from the report"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if !inner\.holds_place\(&key, id\)\.await\? \{/if !inner.holds_place(\&key, id).await.unwrap_or(true) {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_that_cannot_be_recorded_fails -- --exact"
PLACEHOLDER=0
