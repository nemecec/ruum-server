# The core does not compare the environment of the egress proxy with its record (card I-8;
# independent Kimi review, I8-02): the use of a preview is charged to the app.
DESCRIPTION="egress of a preview is charged as live"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/Some\(d\) if live != \(d\.environment == Environment::Live\) => None,//'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::egress_is_charged_by_the_records -- --exact"
PLACEHOLDER=0
