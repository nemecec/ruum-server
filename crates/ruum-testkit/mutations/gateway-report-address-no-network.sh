# An IPv6 client gets no bucket of its /48, so a home network with many /64 prefixes gets an
# allowance per prefix (card REPORT-LIM, backlog T-233).
DESCRIPTION="report limits have no IPv6 /48 bucket"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/\(IpAddr::V4\(_\), Prefix::Network\) => return None,/(IpAddr::V4(_) | IpAddr::V6(_), Prefix::Network) => return None,/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
