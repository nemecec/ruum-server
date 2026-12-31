# A sign-in keeps the session of an identity that the person removed meanwhile (card A-34).
# Security rule: no session of a removed identity outlives the removal.
DESCRIPTION="the callback does not look for the identity of its new session"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/if identity\.is_none\(\) \{/if false \&\& identity.is_none() {/'
TESTS="-p ruum-api --lib routes::auth::tests::a_sign_in_with_an_identity_removed_meanwhile_leaves_no_session -- --exact"
PLACEHOLDER=0
