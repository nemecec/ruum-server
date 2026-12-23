# The idempotency table keeps the OAuth authorization code in clear (card IDEMP-1, AUTH-8).
# Security rule: a one-time secret is never stored in plain text (decision 0001-7).
DESCRIPTION="oauthConsent does not say no-store"
FILE="crates/ruum-api/src/routes/agents.rs"
PERL='s/\[\(CACHE_CONTROL, HeaderValue::from_static\("no-store"\)\)\],/[(CACHE_CONTROL, HeaderValue::from_static("private"))],/'
TESTS="-p ruum-api --lib routes::auth::tests::an_oauth_code_is_never_kept_for_a_retry"
PLACEHOLDER=0
