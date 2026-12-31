# Rule: MCP tool hints come from the contract instead of fixed open-world or destructive defaults.
DESCRIPTION="MCP catalog ignores open_world hint from contract"
FILE="crates/ruum-mcp/src/catalog.rs"
PERL='s/self\.open_world\.unwrap_or\(false\)/false/'
TESTS="-p ruum-mcp --test tools_contract tool_hints_match_their_operations -- --exact"
PLACEHOLDER=0
