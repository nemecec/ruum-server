# An app-to-app call record is stored although the usage meter refused it (card B-3b; review of
# B-3b, required change 1; Kimi finding 5). Security rule (design 21.5): no stored telemetry
# without usage, and no call without its record.
DESCRIPTION="app-to-app call record ignores a metering failure"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/(meter: crate::usage::Meter::TelemetryBytes,\n(?:.*\n){3}\s*\.await)\?;/${1}.ok();/'
TESTS="-p ruum-core --lib telemetry::tests::app_call_records_are_metered_and_fail_closed -- --exact"
PLACEHOLDER=0
