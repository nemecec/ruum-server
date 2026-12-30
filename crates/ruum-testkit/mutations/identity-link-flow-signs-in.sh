# A link flow opens as a sign-in flow (card A-34).
# Security rule: the purpose of the seal says what a flow does (design 4.2.1).
DESCRIPTION="a link flow has the seal of a sign-in"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/const LINK_PURPOSE: &str = "identity_link";/const LINK_PURPOSE: &str = "login";/'
TESTS="-p ruum-api --lib routes::auth::tests::a_link_flow_and_a_sign_in_flow_never_change_places -- --exact"
PLACEHOLDER=0
