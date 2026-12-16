# The core's exchange grants a delegated token to a request from an address that is not the
# caller's sandbox (card G-3d, backlog T-273 item 4; review of RT-GATE, note 3). Security rule:
# with the runtime driver's record, the exchange gives a token only to a request from the
# caller's own sandbox, and a refused exchange does not use up the user token.
DESCRIPTION="the core's exchange admits an address that is not the caller's sandbox"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/(reason = "exchange_from_another_sandbox",.*?)return Ok\(ExchangeAnswer::Gone\);/${1}None/s'
TESTS="-p ruum-runtime-api --test t6_world security::the_core_binds_an_exchange_to_the_callers_own_sandbox -- --exact"
PLACEHOLDER=0
