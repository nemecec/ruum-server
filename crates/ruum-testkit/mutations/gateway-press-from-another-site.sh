# Another site can send the form of the report button (card CONSENT-1). Security rule: only the
# app's own page says which page a report is about.
DESCRIPTION="the press of the report button is taken from another site"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/        \("sec-fetch-site", "same-origin"\),\n//'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
