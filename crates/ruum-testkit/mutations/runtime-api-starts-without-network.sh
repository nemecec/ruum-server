# The runtime API starts without a caller network check when RUUM_RUNTIME_CALLER_NETWORK is not
# set (card RT-GATE, backlog T-252). Security rule: fail closed; only the explicit test-only value
# runs without the check, and the staging deploy refuses that value.
DESCRIPTION="the runtime API starts without a caller network check when the setting is missing"
FILE="crates/ruum-runtime-api/src/caller.rs"
PERL='s/None \| Some\(""\) => Err\(/None | Some("") => return Ok(NetworkSetting::TestOnlyNone),\n        Some("\\u{0}") => Err(/'
TESTS="-p ruum-runtime-api --lib"
PLACEHOLDER=0
