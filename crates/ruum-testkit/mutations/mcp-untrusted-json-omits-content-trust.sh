# Rule: JSON answers of MCP tools with untrusted output carry `content_trust: untrusted`.
DESCRIPTION="MCP JSON tool answers skip setting content_trust: untrusted"
FILE="crates/ruum-mcp/src/dispatch.rs"
PERL='s/if spec\.untrusted_output\n\s*&& let Value::Object\(ref mut map\) = v/if false && spec.untrusted_output && let Value::Object(ref mut map) = v/'
TESTS="-p ruum-mcp --test mcp_server read_file_and_untrusted_tools_mark_content_trust -- --exact"
PLACEHOLDER=0
