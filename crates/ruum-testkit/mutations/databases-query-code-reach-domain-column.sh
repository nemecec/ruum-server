# A new column with a domain or `serial` makes Postgres write the table again, with its indexes
# (T-573, card DB-GATE-2).
DESCRIPTION="the type of a new column is not looked at"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/!is_builtin_type\(&column_def\.data_type\)/false/'
TESTS="-p ruum-core --lib databases::query::rules::tests::the_forms_that_run_code_of_the_rows"
PLACEHOLDER=0
