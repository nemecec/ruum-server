# The gateway says that every report address came from the edge's X-Forwarded-For, also when the
# edge sent none (card REPORT-6): the staging check ops/report-edge-check.sh would pass while all
# anonymous reporters share one bucket.
DESCRIPTION="a report answer names a forwarded client address when there is none"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/Source::ProxyItself => "proxy"/Source::ProxyItself => "forwarded"/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
