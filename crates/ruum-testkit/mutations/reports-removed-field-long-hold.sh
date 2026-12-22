# Card PRIV-2 (Kimi re-checks; design 9.7): a report with a removed field never holds the shared key.
DESCRIPTION="a report with a removed field holds the raw copies"
FILE="crates/ruum-core/src/issues/reports.rs"
PERL='s/    removes && !records\.is_empty\(\)\n/    removes \&\& records.is_empty()\n/'
TESTS="-p ruum-core --lib issues::tests::a_report_with_a_removed_field_places_no_hold -- --exact"
PLACEHOLDER=0
