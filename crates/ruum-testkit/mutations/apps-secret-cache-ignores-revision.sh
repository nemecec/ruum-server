# The kept secret values ignore the revision of the secrets (card TELE-KEEP, T-177).
# Rule: a new secret value is hidden at once, also when another server took it.
DESCRIPTION="kept secret values ignore the revision"
FILE="crates/ruum-core/src/apps/secrets.rs"
PERL='s/\.filter\(\|e\| e\.revision == revision\)/.filter(|e| e.revision <= revision)/'
TESTS="-p ruum-core --lib apps::secrets::tests::a_new_secret_is_hidden_at_once_inside_the_cache_window"
PLACEHOLDER=0
