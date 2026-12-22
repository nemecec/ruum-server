# The kernel may grow the send buffer of a visitor connection (card GW-2). Security rule: as
# gateway-socket-buffers-unbounded.
DESCRIPTION="the send buffer of a visitor connection is not bounded"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/socket\.set_send_buffer_size\(SOCKET_BUFFER\)\?;//'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
