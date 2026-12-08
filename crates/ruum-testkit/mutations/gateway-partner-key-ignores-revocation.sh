# Partner API key revocation is not checked by the gateway (card B-3a). Security rule:
# docs/STEP3.md "Partner API keys": a revoked key must be refused within a few seconds.
DESCRIPTION="partner key revocation not checked"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/\|\| info\.revoked\n/|| false\n/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
