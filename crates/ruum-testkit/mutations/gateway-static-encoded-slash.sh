# An encoded slash in the path of a static file counts as a slash (card GATEWAY-3, finding GATEWAY-6).
# Security rule: decision 0006 G point 4, encoded separators are refused.
DESCRIPTION="the path of a static file may have an encoded slash"
FILE="crates/ruum-core/src/apps/static_site.rs"
PERL='s/if decoded == b\x27\/\x27 \{/if false {/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
