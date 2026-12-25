# The repair looks only for sessions that Postgres shows (card T-508). Security rule: a login that
# is in progress when its password ends does not outlive the repair.
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a login in progress outlives its ended password"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/if let Err\(e\) = end_sessions\(engine, std::slice::from_ref\(&ended\.name\), None\)\.await \{/if live_sessions(engine, std::slice::from_ref(\&ended.name), None).await? > 0 \&\& let Err(e) = end_sessions(engine, std::slice::from_ref(\&ended.name), None).await {/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_login_in_progress_does_not_outlive_its_ended_password -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
