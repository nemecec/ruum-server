# The kernel may grow the buffers of a connection to an app (card GW-2: 7 MiB for one answer that
# nobody reads). Security rule: a few open answers cannot fill the memory of the gateway.
DESCRIPTION="the receive buffer of an app connection is not bounded"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/http\.set_recv_buffer_size\(Some\(SOCKET_BUFFER\)\);//'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
