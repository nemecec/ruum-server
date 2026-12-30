DESCRIPTION="a token of Ruum in the credentials of Basic reaches the app"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/\[value\.as_bytes\(\), &hidden_credentials\(value\.as_bytes\(\)\)\]/[value.as_bytes(), &Vec::new()]/'
TESTS="-p ruum-gateway --lib check::tests::tokens_of_ruum_never_pass_and_the_apps_own_pass_unchanged"
