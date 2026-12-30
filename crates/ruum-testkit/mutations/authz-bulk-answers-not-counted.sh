# A bulk check with fewer answers than questions passes.
# Security rule: another number of answers than questions is an error, never a skipped check
# (authz/mod.rs, `check_each`).
DESCRIPTION="check_each does not compare the number of answers"
FILE="crates/ruum-core/src/authz/mod.rs"
PERL='s/if answers\.len\(\) != objects\.len\(\)/if false/'
TESTS="-p ruum-core --lib authz::tests_require::a_bulk_check_answers_every_question"
PLACEHOLDER=0
