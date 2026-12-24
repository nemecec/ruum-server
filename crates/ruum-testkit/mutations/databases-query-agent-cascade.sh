# An agent asks for a schema change with CASCADE (card A2W).
# Security rule: the person sees everything that the statement drops.
DESCRIPTION="a schema change with CASCADE makes a request"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/if rules::drops_with_cascade\(engine, sql\) \{/if false {/'
TESTS="-p ruum-core --lib databases::query::tests::statements_that_no_person_is_asked_about -- --exact"
PLACEHOLDER=0
