# The runtime API ends while an app-to-app call whose caller went away still runs (card SERVSAFE).
DESCRIPTION="the stop does not wait for a call without its caller"
FILE="crates/ruum-runtime-api/src/lib.rs"
PERL='s/calls: calls\.count\(\),/calls: calls.count() * 0,/'
TESTS="-p ruum-runtime-api --test t6_world a_stop_waits_for_a_call_without_its_caller"
PLACEHOLDER=0
