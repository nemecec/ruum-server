# The blob store client honours HTTP_PROXY / ALL_PROXY (backlog S-81, T-563).
# Security rule: the files of the tenants and the signed requests for them never go through a
# proxy of the environment.
DESCRIPTION="the blob store client uses a proxy of the environment"
FILE="crates/ruum-core/src/blobs/object.rs"
PERL='s/\.with_proxy_url\("http:\/\/127\.0\.0\.1:9"\)\s+\.with_proxy_excludes\([^)]*\)//'
TESTS="-p ruum-core --test no_proxy"
PLACEHOLDER=0
