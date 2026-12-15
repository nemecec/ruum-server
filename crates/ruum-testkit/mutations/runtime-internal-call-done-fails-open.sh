# The internal gateway passes the called app's answer on although the call's telemetry row
# could not be written (review of G-3c, finding 2). Rule: no row, no answer (fail closed).
DESCRIPTION="internal gateway answers a call whose row was not written"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/if record_status\(&rt, &a, &done, target_app_id\)\.await \{/if { let _ = record_status(&rt, &a, &done, target_app_id).await; true } {/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_call_whose_row_cannot_be_written_is_not_answered -- --exact"
PLACEHOLDER=0
