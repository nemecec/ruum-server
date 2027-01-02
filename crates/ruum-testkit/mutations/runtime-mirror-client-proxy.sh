# The builder's mirror of the base image honours HTTP_PROXY / ALL_PROXY (backlog S-81, T-563).
DESCRIPTION="the mirror of the base image uses a proxy of the environment"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-runtime --test no_proxy"
PLACEHOLDER=0
