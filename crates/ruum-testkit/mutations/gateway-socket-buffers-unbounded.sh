# The kernel may grow the buffers of a connection to an app (card GW-2: 7 MiB for one answer that
# nobody reads). Security rule: a few open answers cannot fill the memory of the gateway.
DESCRIPTION="the receive buffer of an app connection is not bounded"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/http\.set_recv_buffer_size\(Some\(buffer\)\);//'
TESTS="-p ruum-gateway --lib connections::tests::a_connection_to_an_app_has_bounded_buffers -- --exact"
PLACEHOLDER=0
