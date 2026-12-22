# A path with dot segments reaches the app (card GATEWAY-3, finding GATEWAY-8). Security rule: the path
# that the app reads is the path that the gateway checked.
DESCRIPTION="a path may turn into another one in the app"
FILE="crates/ruum-gateway/src/paths.rs"
PERL='s/if segments\.clone\(\)\.any\(/if false \&\& segments.clone().any(/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
