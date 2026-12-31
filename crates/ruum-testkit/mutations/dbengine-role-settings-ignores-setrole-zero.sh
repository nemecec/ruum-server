# The database branch of RolePool::check_settings drops r.setrole = 0 (card DBSAFE).
# Rule: a platform role's settings check inspects only that role's own settings and database-wide
# defaults, never settings of other roles. Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="RolePool::check_settings includes other roles' per-database settings"
FILE="crates/ruum-dbengine/src/postgres/pool.rs"
PERL='s/or \(r\.setrole = 0\s+and r\.setdatabase =/or (true and r.setdatabase =/'
TESTS="-p ruum-dbengine --lib postgres::tests::security::role_settings_check_ignores_other_roles_per_database_settings -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
