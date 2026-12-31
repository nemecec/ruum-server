# PostgresEngine::export skips the one-time password renewal on auth failure (card DBSAFE).
# Rule: an export renews a changed owner password once.
# Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="PostgresEngine::export skips password renewal on authentication error"
FILE="crates/ruum-dbengine/src/postgres/export.rs"
PERL='s/if attempt == 0 && !sent_any && is_password_auth_error\(&err\) \{/if false \&\& attempt == 0 \&\& !sent_any \&\& is_password_auth_error(\&err) {/'
TESTS="-p ruum-dbengine --lib postgres::tests::security::export_renews_changed_owner_password_once -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
