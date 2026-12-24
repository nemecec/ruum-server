# Sign-in start accepts an arbitrary return_to URL (open redirect).
# Security rule: return_to must be a relative path of our own web UI.
DESCRIPTION="login_start skips return_to validation"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if !valid_return_to\(&return_to\) \{/if false \&\& !valid_return_to(\&return_to) {/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
