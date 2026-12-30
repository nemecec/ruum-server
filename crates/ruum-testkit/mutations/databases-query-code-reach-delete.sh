# A delete can set a column of another table to its default, and that column can refer to a third table.
# (T-573, card DB-GATE-2).
DESCRIPTION="a delete looks into no referred table"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/\n        \| Statement::Delete\(_\)(\n        \| Statement::Merge\(_\) => Referred,)/$1\n        Statement::Delete(_) => Nothing,/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
