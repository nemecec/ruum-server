# ReportState skips the per-replica full-bucket cache and takes a tenant turn on every
# already-refused request (card GATEWAY-LOAD, backlog T-344). Security rule: one flooded
# address must not starve other visitors of the same tenant into 503 Busy.
DESCRIPTION="ReportState skips the per-replica full-bucket cache before taking a turn"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/            \.any\(\|\(kind, bucket, _\)\| self\.entries\.get\(&\(tenant, \*kind, \*bucket\)\)\.is_some\(\)\)/            .any(|_| false)/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
