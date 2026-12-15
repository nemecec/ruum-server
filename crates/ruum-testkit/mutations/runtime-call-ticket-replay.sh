# A call ticket writes a telemetry row each time it is sent back (card G-3c; its claim is in
# the shared idempotency store since the review of G-3c). Rule: one row per
# call; whoever holds a ticket cannot write more rows into the called app's telemetry.
DESCRIPTION="a call ticket can be used again"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/Ok\(Begin::Replay\(_\)\) \| Err\(Error::Api\(_\)\) => Ok\(None\),/Ok(Begin::Replay(_)) | Err(Error::Api(_)) => Ok(Some(key)),/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_ticket_writes_once_across_core_processes_and_a_failed_write_can_be_retried -- --exact"
PLACEHOLDER=0
