# Rule: `write_file` checks the base64 content size before decoding.
DESCRIPTION="MCP write_file decodes base64 before checking the size limit"
FILE="crates/ruum-mcp/src/dispatch.rs"
PERL='s/check_base64_size\(trimmed\)\?;/let _ = trimmed;/'
TESTS="-p ruum-mcp --lib dispatch::tests::write_file_checks_size_before_decoding -- --exact"
PLACEHOLDER=0
