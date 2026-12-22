# Card SQL-SAFE (deep review 1, SQL-6) mutation: the query roles get the high limit of the owner.
# Security rule: one query cannot fill the disk of the data cluster: every platform role has a temp_file_limit. Needs RUUM_DBHOST_URL.
CARD="SQL-SAFE"
DESCRIPTION="the query roles get the high limit of the owner"
FILE="crates/ruum-dbengine/src/postgres/mod.rs"
PERL='s/_ => self\.query_temp_file_limit_kb/_ => self.owner_temp_file_limit_kb/'
TESTS="-p ruum-dbengine --lib postgres::tests::limits::every_platform_role_has_a_temp_file_limit -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
