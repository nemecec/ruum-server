# The redaction cache compares only the revision of the live values (card TELE-KEEP, T-177).
# Rule: a new secret value is hidden at once, a preview value of another server too.
DESCRIPTION="kept secret values ignore new preview values"
FILE="crates/ruum-core/src/apps/secrets.rs"
PERL='s/\.filter\(\|e\| e\.revision == revision\)/.filter(|e| e.revision.0 == revision.0)/'
TESTS="-p ruum-core --lib apps::secrets::tests::a_new_secret_is_hidden_at_once_inside_the_cache_window"
PLACEHOLDER=0
