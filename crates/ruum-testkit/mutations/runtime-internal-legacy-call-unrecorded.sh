# The core takes every runtime API for one that sends the call's status afterwards, so a call
# of a runtime API of the earlier release gets no telemetry row (review of G-3c, finding 3:
# rolling deploy). Rule: every call has its row.
DESCRIPTION="the core writes no row for a call of an earlier runtime API"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/let ticket = if q\.status_after \{/let ticket = if true {/'
TESTS="-p ruum-runtime-api --test t6_world calls::an_earlier_runtime_api_gets_its_row_before_the_call -- --exact"
PLACEHOLDER=0
