# A new foreign key makes Postgres go through the rows of both tables.
# (T-573, card DB-GATE-2).
DESCRIPTION="a new foreign key counts as harmless"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/TableConstraint::ForeignKey\(_\) if !not_valid => Both/TableConstraint::ForeignKey(_) if !not_valid => Nothing/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
