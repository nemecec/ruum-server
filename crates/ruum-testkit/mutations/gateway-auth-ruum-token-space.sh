DESCRIPTION="only a space ends the scheme of a bearer token, and other schemes are not read"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/v\.split_once\(\|c: char\| c\.is_ascii_whitespace\(\)\)\?/v.split_once(" ")?/; s/let tokens = eddsa_jwts\(headers\);/let tokens: Vec<String> = Vec::new();/'
TESTS="-p ruum-gateway --lib check::tests::tokens_of_ruum_never_pass_and_the_apps_own_pass_unchanged"
