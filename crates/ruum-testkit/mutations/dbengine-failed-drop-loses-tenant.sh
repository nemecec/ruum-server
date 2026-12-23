# Card DATA-STG. Security rule: an app role counts in its tenant's share as long as it exists, also after a drop of its database that failed. Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the mark of a drop replaces the tenant's tag of an app role"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/let app = format!\("\{\}\{APP_DROPPED_WITH\}\{database\}", tenant_tag\(tenant\)\);/let _ = tenant; let app = format!("{DROPPED_WITH}{database}");/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_failed_drop_keeps_the_tenant_of_the_app_roles -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
