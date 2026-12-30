# Rule: resolveShareLink issues tokens using the token issuer's normalized issuer and audience.
DESCRIPTION="resolveShareLink uses raw config.public_url instead of tokens.issuer and audience"
FILE="crates/ruum-api/src/routes/sharing.rs"
PERL='s/iss: state\.services\.tokens\.issuer\(\)\.to_string\(\),\n(\s+)aud: state\.services\.tokens\.audience\(\)\.to_string\(\),/iss: state.config.public_url.clone(),\n${1}aud: state.config.public_url.clone(),/'
TESTS="-p ruum-api --lib routes::sharing::tests::share_link_token_works_when_public_url_has_trailing_slash -- --exact"
PLACEHOLDER=0
