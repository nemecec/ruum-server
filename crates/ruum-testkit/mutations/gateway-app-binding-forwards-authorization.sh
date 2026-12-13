# Gateway app_binding check forwards Authorization instead of stripping it (card B-3b).
# Security rule: the called app must receive Ruum-User and never the raw binding token.
DESCRIPTION="gateway app_binding does not strip Authorization"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/(visitor: Visitor::App \{[\s\S]*?strip_authorization: )true,/$1false,/'
TESTS="-p ruum-gateway --test t6_world app_binding_token_calls_external_api_and_enforces_revocation_expiry_and_isolation -- --exact"
PLACEHOLDER=0
