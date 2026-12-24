# SpiceDB client honours HTTP_PROXY / ALL_PROXY (backlog S-81).
# Security rule: the SpiceDB preshared key and permission checks go only to SpiceDB directly,
# never through a proxy of the environment.
DESCRIPTION="the SpiceDB client uses a proxy of the environment"
FILE="crates/ruum-core/src/authz/spicedb.rs"
PERL='s/\.no_proxy\(\)//'
TESTS="-p ruum-core --test no_proxy"
PLACEHOLDER=0
