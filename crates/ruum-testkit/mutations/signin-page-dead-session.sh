# The page of a used sign-in says "signed in" for any session cookie (card SIGN-IN, backlog A-32).
# Security rule: only a live session counts as signed in.
DESCRIPTION="a dead session counts as signed in on the page of a used sign-in"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/(if ruum_core::identity::auth::authenticate_session\(\s*&state\.services,\s*&secret,?\s*\)\s*\.await\s*)\.is_ok\(\) =>/$1.is_ok() || true =>/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
