# Gateway app_binding verification skips the tenant and target app isolation check (card B-3b).
# Security rule (CLAUDE.md tenant isolation): a binding token minted for tenant A / app B must
# never authenticate on tenant B or another app.
DESCRIPTION="gateway app_binding skips tenant and target app check"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if bt\.caller\.tenant != tenant \|\| bt\.target_app != target_app \{/if false {/'
TESTS="-p ruum-gateway --test t6_world app_binding_token_calls_external_api_and_enforces_revocation_expiry_and_isolation -- --exact"
PLACEHOLDER=0
