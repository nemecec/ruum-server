DESCRIPTION="a token of Ruum under another scheme than Bearer reaches the app"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/let tokens = eddsa_jwts\(headers\);/let tokens: Vec<String> = Vec::new();/'
TESTS="-p ruum-gateway --lib check::tests::tokens_of_ruum_never_pass_and_the_apps_own_pass_unchanged"
