# The page of a failed sign-in links to any return address (card SIGN-IN, backlog A-32).
# Security rule: a page of ours never sends a person to another site.
DESCRIPTION="the page of a failed sign-in links to another site"
FILE="crates/ruum-api/src/routes/auth/sign_in_page.rs"
PERL='s/return_to\.filter\(\|r\| valid_return_to\(r\)\)/return_to.filter(|_| true)/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
