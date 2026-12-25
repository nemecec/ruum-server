# A sign-in flow that took more than 20 minutes still signs in (card SMALL-48).
# Security rule: the cookie lives longer than the sign-in, only to keep the way back.
DESCRIPTION="a late sign-in flow still signs in"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/let start: LoginStart = open_login_flow\(/let start: LoginStart = read_login_flow(/'
TESTS="-p ruum-api --lib routes::auth::sign_in_page::tests::a_late_sign_in_keeps_the_way_back -- --exact"
PLACEHOLDER=0
