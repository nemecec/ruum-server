# The gateway takes the first X-Forwarded-For address (which the client wrote) instead of the
# last (which the local proxy added): a client picks its own address (card REPORT-LIM).
DESCRIPTION="the report client address is the client-written X-Forwarded-For entry"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/\.filter_map\(\|s\| s\.trim\(\)\.parse::<IpAddr>\(\)\.ok\(\)\)\n        \.next_back\(\);/.filter_map(|s| s.trim().parse::<IpAddr>().ok())\n        .next();/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
