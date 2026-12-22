# The core charges the live egress of any app that the proxy names (card I-8; independent Kimi
# review, I8-02). Rule: only a deployment in the core's records charges a space.
DESCRIPTION="egress of an unknown live deployment is charged"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/(Some\(d\) => Charged::deployer\(d\.created_by\)\.ok\(\),\n\s*)None => None,/${1}None => live.then_some(Charged::App),/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::egress_is_charged_by_the_records -- --exact"
PLACEHOLDER=0
