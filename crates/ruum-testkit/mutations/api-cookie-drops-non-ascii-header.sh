# Rule: cookie parsing splits raw Cookie header bytes on ';' so non-ASCII sibling cookies do not
# drop valid cookies on the same header.
DESCRIPTION="ruum-api cookie parser drops the entire Cookie header on non-ASCII bytes"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/\.flat_map\(\|v\| v\.as_bytes\(\)\.split\(\|&b\| b == b'\'';'\''\)\)/.filter_map(|v| v.to_str().ok()).flat_map(|v| v.as_bytes().split(|&b| b == b'\'';'\''))/'
TESTS="-p ruum-api --lib auth::tests::cookie_ignores_non_ascii_sibling_cookies -- --exact"
PLACEHOLDER=0
