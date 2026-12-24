# The refusal "copy again" of a file that changed is stored as the answer of the key (card REVIEW-46).
# Needs DATABASE_URL.
DESCRIPTION="a copy that was refused before its first write keeps its idempotency key"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/logic::send_again\(/logic::api(/'
ENV="RUUM_SUITE_BACKEND=postgres"
TESTS="-p ruum-testkit --test idempotency a_copy_of_a_changed_file_gives_its_key_up -- --exact"
PLACEHOLDER=0
