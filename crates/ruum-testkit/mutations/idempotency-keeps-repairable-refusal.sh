# The refusal of a missing chunk is stored as the answer of the key (card REVIEW-46): the client sends the
# chunk, and the same completion is refused for 24 hours.
DESCRIPTION="an answer that asks to repair and send again keeps its idempotency key"
FILE="crates/ruum-api/src/error.rs"
PERL='s/    if send_again \{\n/    if false \&\& send_again {\n/'
TESTS="-p ruum-testkit --test idempotency a_missing_chunk_gives_the_key_of_the_completion_up -- --exact"
PLACEHOLDER=0
