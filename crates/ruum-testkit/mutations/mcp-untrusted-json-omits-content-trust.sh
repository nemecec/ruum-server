# Rule: JSON answers of MCP tools with untrusted output carry `content_trust: untrusted`.
DESCRIPTION="MCP JSON tool answers skip setting content_trust: untrusted"
FILE="crates/ruum-mcp/src/dispatch.rs"
PERL='s/Ok\(v\) if spec\.untrusted_output =>/Ok(v) if false \&\& spec.untrusted_output =>/'
TESTS="-p ruum-mcp --test mcp_server read_file_and_untrusted_tools_mark_content_trust -- --exact"
PLACEHOLDER=0
