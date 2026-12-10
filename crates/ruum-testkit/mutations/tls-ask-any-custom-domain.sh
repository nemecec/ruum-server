# The edge's ask endpoint gives a certificate to any well-formed custom domain without checking
# verification state (card W-5). Security rule: only verified hosts (`pending_certificate` or
# `active`) may get a certificate; unverified or unknown hosts must get 404.
DESCRIPTION="tls-ask answers 200 for any custom domain without checking the domain store"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/\.custom_domain_tls_known\(host\)\.await/.custom_domain_tls_known(host).await.map(|_| true)/'
TESTS="-p ruum-api --lib internal::"
PLACEHOLDER=0
