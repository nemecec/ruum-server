# OIDC client honours HTTP_PROXY / ALL_PROXY (backlog S-81).
# Security rule: authorization codes, PKCE verifiers and client secrets never go through a proxy
# of the environment.
DESCRIPTION="the OIDC client uses a proxy of the environment"
FILE="crates/ruum-core/src/identity/oidc.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-core --test no_proxy"
PLACEHOLDER=0
