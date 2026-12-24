# An agent asks for a schema change with a text that the dialog does not show (card A2W).
# Security rule: the person sees what runs.
DESCRIPTION="a schema change with a hidden text makes a request"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/    if hides_literal \{/    if hides_literal \&\& false {/'
TESTS="-p ruum-core --lib databases::query::tests::statements_that_no_person_is_asked_about -- --exact"
PLACEHOLDER=0
