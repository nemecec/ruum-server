# The gateway keeps every connection to an app after its answer (card GW-2, Kimi review 1, finding
# 1). Security rule: what an ended request leaves is bounded too.
DESCRIPTION="the unused connections to an app are not bounded"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/\.pool_max_idle_per_host\(UNUSED_PER_ADDRESS\)//'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
