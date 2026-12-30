DESCRIPTION="a list of policies in one header counts as one policy"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/csp\.split\(\x27,\x27\)/std::iter::once(csp)/'
TESTS="-p ruum-gateway --lib proxy::tests::frame_ancestors_follow_the_environment"
