# A report keeps an instance awake whose database password ends (card LR-2, independent Kimi review, finding 1).
DESCRIPTION="a report keeps an instance past the last age awake"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if inner\.past_last_age\(&key, id, &row\)\.await \{/if false \&\& inner.past_last_age(\&key, id, \&row).await {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_report_keeps_no_instance_past_the_last_age_awake -- --exact"
PLACEHOLDER=0
