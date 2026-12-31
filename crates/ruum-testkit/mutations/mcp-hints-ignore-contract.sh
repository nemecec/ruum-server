# Rule: the hints of a tool say what its operation can really do.
DESCRIPTION="MCP says of every tool that it stays inside the tenant"
FILE="crates/ruum-mcp/src/catalog.rs"
PERL='s/\.open_world\(self\.open_world\)/.open_world(false)/'
TESTS="-p ruum-mcp --test tools_contract tool_hints_match_their_operations -- --exact"
PLACEHOLDER=0
