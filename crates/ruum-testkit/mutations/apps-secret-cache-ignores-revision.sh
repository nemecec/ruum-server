# The browser secret redaction cache ignores secrets_revision (card TELE-KEEP, backlog T-177).
# Security rule: a new secret value is hidden at once, even inside the 5-second cache TTL.
DESCRIPTION="secret redaction cache ignores secrets_revision"
FILE="crates/ruum-core/src/apps/secrets.rs"
PERL='s/\.filter\(\|e\| e\.revision == rev\)/.filter(|_| rev >= 0)/'
TESTS="-p ruum-core --lib apps::secrets::tests::a_new_secret_is_hidden_at_once_inside_the_cache_window -- --exact"
PLACEHOLDER=0
