# Reading the records of a visit takes a slot in the telemetry read budget (card APPREAD).
# Rule: visit_records acquires a telemetry read-budget permit and answers 503 when busy.
CARD="APPREAD"
DESCRIPTION="visit record reads skip the telemetry read budget"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/let _permit = s\.telemetry\.permit_visit\(v\.tenant_id\)\?;/let _permit = ();/'
TESTS="-p ruum-core --lib issues::tests::report_origin::visit_records_respects_telemetry_read_budget -- --exact"
PLACEHOLDER=0
