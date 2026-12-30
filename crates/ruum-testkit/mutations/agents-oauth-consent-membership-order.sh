# Rule: OAuth consent verifies tenant membership before resolving the scope subtree root.
DESCRIPTION="the memory OAuth consent skips the initial membership check before checking the scope root"
FILE="crates/ruum-core/src/agents/oauth_memory.rs"
PERL='s/if self\.area\.lock\(\)\.role_of\(tenant, user\)\.is_none\(\) \{/if self.area.lock().role_of(tenant, user).is_none() && false {/'
TESTS="-p ruum-core --lib agents::tests::memory_impl::oauth_consent_checks_tenant_membership_before_scope_root -- --exact"
PLACEHOLDER=0
