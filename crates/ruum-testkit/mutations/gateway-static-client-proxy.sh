# The gateway's static file client honours HTTP_PROXY / ALL_PROXY (backlog S-84).
# Security rule: signed static file links act as bearer secrets for 60 seconds and must never go
# through a proxy of the environment.
DESCRIPTION="the gateway static file client uses a proxy of the environment"
FILE="crates/ruum-gateway/src/static_files.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-gateway --test no_proxy"
PLACEHOLDER=0
