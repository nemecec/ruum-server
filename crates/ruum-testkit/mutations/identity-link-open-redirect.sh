# Starting a link accepts an arbitrary return_to URL (open redirect, card A-34).
# Security rule: return_to must be a relative path of our own web UI.
DESCRIPTION="start_identity_link skips return_to validation"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if !valid_return_to\(&back_to\) \{/if false \&\& !valid_return_to(\&back_to) {/'
TESTS="-p ruum-api --lib routes::auth::tests::a_link_flow_and_a_sign_in_flow_never_change_places -- --exact"
PLACEHOLDER=0
