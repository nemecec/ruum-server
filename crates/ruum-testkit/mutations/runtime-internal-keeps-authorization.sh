# The internal gateway forwards the caller's Authorization header (workload/delegated token) to
# the called app (card G-3 + B-3b). Security rule (decision 0006-10): the called app must never
# see the caller's workload or delegated token.
DESCRIPTION="internal gateway does not strip Authorization header"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/name == "authorization"/false/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
