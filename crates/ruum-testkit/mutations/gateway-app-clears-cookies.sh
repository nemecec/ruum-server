# An app may clear the cookies of its origin (card GATEWAY-3, finding GATEWAY-7). Security rule: an app
# cannot delete the cookies of the gateway with a header.
DESCRIPTION="the Clear-Site-Data of an app may clear cookies"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/matches!\(\*d, "\\"cache\\"" \|/matches!(*d, "\\"cookies\\"" | "\\"cache\\"" |/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
