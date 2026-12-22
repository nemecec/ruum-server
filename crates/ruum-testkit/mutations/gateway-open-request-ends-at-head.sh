# An open request is counted only until the head of its answer (card GW-2, T-5 finding S-3).
# Security rule: an answer that an app never ends keeps its place until the body ends.
DESCRIPTION="an open answer body holds no place"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/Response::new\(holding\(answer, slot\)\)/Response::new(answer)/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
