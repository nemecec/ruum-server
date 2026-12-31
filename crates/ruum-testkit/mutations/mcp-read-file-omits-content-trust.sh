# Rule: `read_file` marks its answer with `content_trust: untrusted`.
DESCRIPTION="MCP read_file omits content_trust from its metadata"
FILE="crates/ruum-mcp/src/dispatch.rs"
PERL='s/\s*"content_trust": "untrusted",\n(\s*"encoding": encoding,)/\n$1/'
TESTS="-p ruum-mcp --lib dispatch::tests::read_file_marks_content_trust_untrusted -- --exact"
PLACEHOLDER=0
