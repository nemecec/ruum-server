# The report origin's bodies are not counted together (card GW-2, review finding 1). Security rule: the
# report origin, which needs no session for its first call, has the same limits as telemetry.
DESCRIPTION="each report body has a count of its own"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/gw\.own_bodies\.admit\(kind, None, arrived, req\)/own_bodies::OwnBodies::default().admit(kind, None, arrived, req)/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
