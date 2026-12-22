# The core signs links to the static files of a suspended app (card I-8).
DESCRIPTION="static files are served over the usage cap"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/if info\.serving && capped\(&s, q\.tenant_id, info\.environment\)/if false \&\& capped(\&s, q.tenant_id, info.environment)/'
TESTS="-p ruum-gateway --test static_links a_usage_cap_stops_static_files -- --exact"
PLACEHOLDER=0
