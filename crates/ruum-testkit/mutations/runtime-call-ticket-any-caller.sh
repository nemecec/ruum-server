# Any app with a valid token can send another app's call ticket back (card G-3c). Rule: a ticket
# writes only for the caller it was made for.
DESCRIPTION="a call ticket is taken from another caller"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/!same_caller\(&caller_of\(&t\.caller\), &q\.caller\) \|\| //'
TESTS="-p ruum-runtime-api --test t6_world calls::a_call_ticket_writes_one_row_for_its_own_caller_once -- --exact"
PLACEHOLDER=0
