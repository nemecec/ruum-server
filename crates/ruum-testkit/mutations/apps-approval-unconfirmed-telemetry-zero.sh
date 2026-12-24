# An agent's publish request reports 0 unconfirmed telemetry fields instead of reading the
# app's telemetry field store (card APPROVER, backlog W3B-1).
DESCRIPTION="unconfirmed_telemetry_fields hardcoded to 0"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/"unconfirmed_telemetry_fields": unconfirmed_telemetry_fields,/"unconfirmed_telemetry_fields": 0,/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_request_counts_unconfirmed_telemetry_fields -- --exact"
PLACEHOLDER=0
