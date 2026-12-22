# The TLS control listener asks for no client certificate (card EGRESS-1, backlog I6-2). Security
# rule: only ruum-server registers networks.
DESCRIPTION="the egress control port takes a client without a certificate"
FILE="crates/ruum-egress/src/tls.rs"
PERL='s/\.with_client_cert_verifier\(clients\)/.with_client_cert_verifier({ let _ = clients; rustls::server::WebPkiClientVerifier::no_client_auth() })/'
TESTS="-p ruum-egress --test control_tls"
PLACEHOLDER=0
