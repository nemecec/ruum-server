# Card PRIV-1 (PV-1). Security rule: the address of a pending invitation shows only to a member who
# may share the node.
DESCRIPTION="listGrants shows the address of a pending invitation to everyone with view"
FILE="crates/ruum-api/src/routes/sharing.rs"
PERL='s/rules::hide_pending_email\(grant\);/let _ = grant;/'
TESTS="-p ruum-testkit --test names"
PLACEHOLDER=0
