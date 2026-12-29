# A new call passes with an app_binding token that has ended (card LR-3). Security rule: only a call
# that is open may outlive its token of 60 s.
DESCRIPTION="an ended app_binding token begins a new call"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/let verified = if recheck \{/let verified = if recheck || !recheck {/'
TESTS="-p ruum-gateway --test t6_world app_binding_token_calls_external_api_and_enforces_revocation_expiry_and_isolation -- --exact"
PLACEHOLDER=0
