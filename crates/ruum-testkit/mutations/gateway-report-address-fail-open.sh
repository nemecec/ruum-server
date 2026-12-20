# Without the connection's peer the gateway lets an anonymous report request through without the
# buckets of its address (card REPORT-LIM, Kimi round 1 finding 3). Security rule: the address
# limits fail closed.
DESCRIPTION="anonymous report requests without a client address skip the address limits"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/    let addr = addr\?;\n    let key = gw\.tokens\.report_address_key\(\);/    let Some(addr) = addr else {\n        return Some(Vec::new());\n    };\n    let key = gw.tokens.report_address_key();/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
