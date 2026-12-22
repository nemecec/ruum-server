# The Service-Worker-Allowed header of an app passes (card GATEWAY-3, finding GATEWAY-2). Security
# rule: a worker script in a folder controls that folder only.
DESCRIPTION="an app may widen the scope of its service worker"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/    "service-worker-allowed",\n//'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
