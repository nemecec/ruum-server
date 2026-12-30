# Rule: the MCP endpoint admits only agent and user bearer tokens, never share-link tokens.
DESCRIPTION="MCP api_token admits ShareLink tokens"
FILE="crates/ruum-mcp/src/lib.rs"
PERL='s/!matches!\(claims\.typ, TokenType::Agent \| TokenType::User\)/!matches!(claims.typ, TokenType::Agent | TokenType::User | TokenType::ShareLink)/'
TESTS="-p ruum-mcp --test mcp_server share_link_tokens_are_refused_on_mcp -- --exact"
PLACEHOLDER=0
