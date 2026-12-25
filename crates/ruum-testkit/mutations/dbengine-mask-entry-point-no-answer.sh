CARD="DB-CLASSES"
DESCRIPTION="A masked copy goes on when the pseudonym functions give no answer"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/match answers \{/match answers || true {/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_copy_whose_entry_points_do_not_answer_fails -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
