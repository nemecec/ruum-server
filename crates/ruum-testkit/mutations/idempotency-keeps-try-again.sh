# A refusal with a time to wait is stored as the answer of the key (backlog T-421, integration of run 46).
# Rule: "try again later" is no answer to keep; the retry with the same key runs.
DESCRIPTION="the idempotency layer keeps a refusal that says when to try again"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/ \|\| failed_late \|\| try_again \{/ || failed_late {/'
TESTS="-p ruum-api --lib auth::tests::an_answer_to_try_again_gives_the_key_up"
PLACEHOLDER=0
