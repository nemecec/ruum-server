DESCRIPTION="a token that the gateway signed itself reaches the app"
FILE="crates/ruum-gateway/src/token.rs"
PERL='s/jsonwebtoken::decode::<Value>\(token, &self\.decoding, &v\)\.is_ok\(\)/{ let _ = (token, v); false }/'
TESTS="-p ruum-gateway --lib check::tests::tokens_of_ruum_never_pass_and_the_apps_own_pass_unchanged"
