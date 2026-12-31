# The core signs links to the static files of a suspended app (card I-8).
DESCRIPTION="static files are served over the usage cap"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if capped\(\) \{/if false \&\& capped() {/'
TESTS="-p ruum-gateway --test static_links a_usage_cap_stops_static_files -- --exact"
PLACEHOLDER=0
