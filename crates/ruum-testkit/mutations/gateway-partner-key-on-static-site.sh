# Partner API key accepted by a static site (card B-3a, Kimi review finding 1). Security rule: only
# code can enforce the key's api and scopes, so a static site refuses partner keys.
DESCRIPTION="partner key accepted by a static site"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/if !site\.info\.sandbox && gw\.upstreams\.get\(site\.resolved\.deployment_id\)\.is_none\(\) \{/if false {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
