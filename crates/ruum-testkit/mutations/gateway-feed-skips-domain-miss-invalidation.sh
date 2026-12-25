# Unified domain invalidation skips clearing negative activate_domain misses (card GW-FEED, backlog T-209).
DESCRIPTION="Gateway::invalidate_domain leaves cached activate_domain misses behind"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/            self\.core\.invalidate_domain_miss\(&normalized\);/            let _ = \&normalized;/'
TESTS="-p ruum-gateway --test invalidation_feed two_gateway_replicas_drop_cached_entries_within_one_second -- --exact"
PLACEHOLDER=0
