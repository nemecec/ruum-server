# Card PRIV-1 (PV-1). Security rule: as names-pending-email-in-grants, for the answer of updateGrant.
DESCRIPTION="updateGrant shows a guest the address of a pending invitation"
FILE="crates/ruum-api/src/routes/sharing.rs"
PERL='s/rules::hide_pending_email\(&mut value\);/let _ = \&mut value;/'
TESTS="-p ruum-testkit --test names"
PLACEHOLDER=0
