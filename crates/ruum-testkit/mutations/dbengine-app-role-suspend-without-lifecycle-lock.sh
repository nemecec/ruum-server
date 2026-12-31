# app_roles::set_login skips lifecycle_lock (card DBSAFE).
# Rule: suspend and credential give-out take the same database lifecycle lock.
# Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="app_roles::set_login skips lifecycle_lock"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/let lock = lifecycle_lock\(engine, &state\.name\)\.await\?;\s*let r = set_login_locked\(engine, &state, role, login\)\.await;\s*unlock\(lock\)\.await;/let r = set_login_locked(engine, \&state, role, login).await;/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::suspend_app_role_waits_for_lifecycle_lock -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
