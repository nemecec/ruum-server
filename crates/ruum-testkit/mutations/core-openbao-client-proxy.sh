# OpenBao transit client honours HTTP_PROXY / ALL_PROXY (backlog S-81).
# Security rule: the Vault token and wrapped tenant keys never go through a proxy of the
# environment.
DESCRIPTION="the OpenBao transit client uses a proxy of the environment"
FILE="crates/ruum-core/src/privacy/keys.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-core --test no_proxy"
PLACEHOLDER=0
