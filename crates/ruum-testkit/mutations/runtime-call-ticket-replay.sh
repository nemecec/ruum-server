# A call ticket writes a telemetry row each time it is sent back (card G-3c). Rule: one row per
# call; whoever holds a ticket cannot write more rows into the called app's telemetry.
DESCRIPTION="a call ticket can be used again"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/return TicketUse::Again;/{}/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_call_ticket_writes_one_row_for_its_own_caller_once -- --exact"
PLACEHOLDER=0
