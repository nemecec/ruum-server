# Card PRIV-1 (PV-1). Security rule: the address of a pending app role grant shows only to a member
# who may change the role grants.
DESCRIPTION="listAppRoleGrants shows the address of a pending grantee to everyone with view"
FILE="crates/ruum-api/src/routes/apps/roles.rs"
PERL='s/hide_pending_email\(grant\);/let _ = grant;/'
TESTS="-p ruum-testkit --test publication"
PLACEHOLDER=0
