# Rule: MemorySharingStore::resolve_share_link loads the tenant's freshness floor before reading the node.
DESCRIPTION="memory resolve_share_link skips loading the tenant freshness floor"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/\n\s*authz::load_request_floor\(&\*self\.freshness, row\.tenant\)\.await\?;//'
TESTS="-p ruum-core --lib sharing::conformance::memory_freshness_conforms -- --exact"
PLACEHOLDER=0
