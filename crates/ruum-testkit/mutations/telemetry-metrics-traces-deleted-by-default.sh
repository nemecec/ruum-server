# The daily sweep deletes old metrics and traces without the setting (card TELE-KEEP, T-512).
# Rule: until RUUM_METRICS_TRACES_RETENTION_DELETE is on they are only counted.
DESCRIPTION="metrics and traces are deleted by default"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/delete_metrics_and_traces: false,/delete_metrics_and_traces: true,/'
TESTS="-p ruum-core --lib telemetry::retention::"
PLACEHOLDER=0
