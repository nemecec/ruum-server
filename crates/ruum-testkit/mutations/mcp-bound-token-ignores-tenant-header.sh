# Rule: a bound MCP token refuses a `Ruum-Tenant` header that names another tenant.
DESCRIPTION="MCP authenticate ignores a mismatched Ruum-Tenant header on bound tokens"
FILE="crates/ruum-mcp/src/lib.rs"
PERL='s/if let \(Some\(bound\), Some\(asked\)\) = \(who\.bound_tenant, header_tenant\)\n\s*&& bound != asked/if let (Some(bound), Some(asked)) = (who.bound_tenant, header_tenant) && bound != asked && false/'
TESTS="-p ruum-mcp --test mcp_server bound_token_refuses_mismatched_ruum_tenant_header -- --exact"
PLACEHOLDER=0
