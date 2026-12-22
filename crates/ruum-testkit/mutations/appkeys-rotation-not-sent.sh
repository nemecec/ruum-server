# A token answer names no app-token keys (card APP-KEYS): a running sandbox keeps its first set, so
# its app refuses every visitor after a key rotation, and trusts a key that was taken away.
DESCRIPTION="a running sandbox never gets the app-token keys of a rotation"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/(\n {20}token,\n {20}app_jwks: )self\.app_jwks\(\)/$1None/'
TESTS="-p ruum-runtime --test kube a_sandbox_gets_the_app_token_keys_and_their_rotation"
PLACEHOLDER=0
