# The reference to a page holds for every anonymous visitor (card CONSENT-1, Kimi's independent
# review, findings 2 and 3). Security rule: a link that somebody else sent names no page.
DESCRIPTION="a page reference is not bound to the visitor"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\("address", address::exact_key\(&key, at\.tenant, addr\?\)\)/{ let _ = (key, addr?); ("address", [0; 32]) }/'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
