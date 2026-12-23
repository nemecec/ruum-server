# The idempotency layer checks the session of a caller who opens a share link (card IDEMP-1,
# WEB-3). Rule: a write without sign-in runs outside the layer.
DESCRIPTION="resolveShareLink runs inside the idempotency layer"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/"\/v1\/share-links\/resolve"\n\s*\| "\/v1\/invitations\/preview"/"\/v1\/invitations\/preview"/'
TESTS="-p ruum-api --lib a_share_link_opens_with_an_ended_session"
PLACEHOLDER=0
