# A static file on its way is not counted as an open request (card GW-2). Security rule: visitors
# that do not read a large file cannot fill the memory of the gateway.
DESCRIPTION="an open static file holds no place"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/resp\.map\(\|body\| proxy::holding\(body, Arc::new\(slot\)\)\)/{ drop(slot); resp }/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
