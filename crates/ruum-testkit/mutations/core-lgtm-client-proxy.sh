# Telemetry LGTM client honours HTTP_PROXY / ALL_PROXY (backlog S-81).
# Security rule: the Collector bearer token and tenant telemetry never go through a proxy of the
# environment.
DESCRIPTION="the telemetry LGTM client uses a proxy of the environment"
FILE="crates/ruum-core/src/telemetry/lgtm.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-core --test no_proxy"
PLACEHOLDER=0
