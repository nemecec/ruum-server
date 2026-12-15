# The core admits a token from another sandbox's address (card RT-GATE, backlog T-252). Security
# rule: the runtime API finds the calling app from the token and the network identity of the
# sandbox; the driver's record at the peer address must be the token's own tenant, app,
# deployment and environment, so a token copied out of app A's sandbox is refused from app B's
# (runtime.openapi.yaml "The app's credential").
DESCRIPTION="the core's peer check admits the address of another sandbox"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/return refuse\("another_sandbox"\);/return Ok(PeerAnswer::Admitted);/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
