# The page of a failed sign-in writes its links without escaping (card SIGN-IN, backlog A-32).
# Security rule: nothing of a request becomes markup of our own origin.
DESCRIPTION="the page of a failed sign-in does not escape its links"
FILE="crates/ruum-api/src/routes/auth/sign_in_page.rs"
PERL='s/html_escape\(&href\)/href/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page"
PLACEHOLDER=0
