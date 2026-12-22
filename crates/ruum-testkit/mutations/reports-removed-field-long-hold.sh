# Card PRIV-2 (Kimi re-check, finding 7; design 9.7): a report with a removed field never keeps the shared key longer.
DESCRIPTION="a report with a removed field holds the raw copies for 30 days"
FILE="crates/ruum-core/src/issues/reports.rs"
PERL='s/if removes && !records\.is_empty\(\) \{/if removes \&\& records.is_empty() {/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_removed_field_is_not_held -- --exact"
PLACEHOLDER=0
