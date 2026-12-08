# `tls_ask_known` accepts `pending_dns` custom domains before DNS ownership is proven (card W-5).
# Security rule: an unverified pending host must never receive a TLS certificate.
DESCRIPTION="MemoryDomainStore::tls_ask_known accepts pending_dns hosts"
FILE="crates/ruum-core/src/apps/domains/memory.rs"
PERL='s/DomainState::PendingCertificate \| DomainState::Active/DomainState::PendingDns | DomainState::PendingCertificate | DomainState::Active/'
TESTS="-p ruum-core --lib apps::domains::"
PLACEHOLDER=0
