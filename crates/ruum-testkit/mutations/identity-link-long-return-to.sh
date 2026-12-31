# Starting a link accepts a long return_to (card A-34).
# Rule: the flow cookies of links stay small, so return_to has a limit of its own.
DESCRIPTION="start_identity_link takes a return_to of any length"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if back_to\.len\(\) > LINK_RETURN_TO_MAX \{/if false {/'
TESTS="-p ruum-api --lib routes::auth::tests::a_link_flow_cookie_ends_soon_after_the_flow -- --exact"
PLACEHOLDER=0
