# An event trigger starts with every schema change (T-573, card DB-GATE-2).
DESCRIPTION="an event trigger does not count"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/if sites\.events \{/if false {/'
TESTS="-p ruum-core --lib databases::query::agent_statements::tests::the_words_say_whether_a_change_starts_code"
PLACEHOLDER=0
