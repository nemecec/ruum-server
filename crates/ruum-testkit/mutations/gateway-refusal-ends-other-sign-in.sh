# A refused callback clears the nonce of a sign-in that is not its own (card SIGN-IN). Rule: another
# tab or another site cannot end the sign-in that runs in this browser.
DESCRIPTION="any refused callback clears the nonce of the running sign-in"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/if own_nonce \{/if own_nonce || true {/'
TESTS="-p ruum-gateway --test app_origin a_refused_callback_leaves_another_sign_in_alone"
PLACEHOLDER=0
