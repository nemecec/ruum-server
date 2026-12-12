# A signed-in outsider of a public app cannot report, while an anonymous visitor can (card G-4,
# Kimi's draft 1 confirmed by the second review). Rule: the core accepts a reporter by the same
# public_open rule as the gateway's check.
DESCRIPTION="a signed-in outsider of a public app cannot report"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/            if !allowed && !public \{/            if !allowed {/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
