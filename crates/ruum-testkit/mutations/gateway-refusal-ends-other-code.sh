# A refused callback with a code in its address clears the code cookie of another sign-in (card
# SIGN-IN). Rule: another tab or another site cannot end the sign-in that runs in this browser.
DESCRIPTION="any refused callback clears the code cookie of the running sign-in"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/if code_of_cookie \{/if code_of_cookie || true {/'
TESTS="-p ruum-gateway --test app_origin a_refused_callback_leaves_another_sign_in_alone"
PLACEHOLDER=0
