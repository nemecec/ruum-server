# An app may put the script of a service worker at its root (card GATEWAY-3, finding GATEWAY-2).
# Security rule: a service worker of the app never sees the address of the sign-in callback.
DESCRIPTION="a service worker may control the whole app origin"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/if req\.headers\(\)\.contains_key\("service-worker"\) &&/if false \&\&/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
