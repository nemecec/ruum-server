# The gateway takes the records of the full mode without the visitor's yes (card CONSENT-1; the
# person's decision 7b of 2026-12-22).
DESCRIPTION="clicks are recorded before the visitor agreed"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/ \|\| \(asks\(site\) && !inbound\.agreed\)//'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
