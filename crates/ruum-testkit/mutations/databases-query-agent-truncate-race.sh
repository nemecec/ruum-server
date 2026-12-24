# The engine checks the tables of a TRUNCATE only before it holds their locks (card A2W).
# Security rule: a trigger, a child table or a reference made in between is found.
DESCRIPTION="truncate_tables trusts the check before the lock"
FILE="crates/ruum-dbengine/src/postgres/truncate.rs"
PERL='s/(\.await\?;\n        )check\(conn, tables\)\.await\?;\n        session::refuse_tenant_code\(conn, &state\)\.await\?;\n        raw/$1raw/'
TESTS="-p ruum-dbengine --lib postgres::tests::truncate::a_change_right_before_the_truncate_is_found -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
