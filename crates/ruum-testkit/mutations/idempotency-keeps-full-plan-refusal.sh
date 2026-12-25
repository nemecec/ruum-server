# The refusal of a full plan is stored as the answer of the key (card SMALL-48): after the client made
# room, the same request is refused for 24 hours.
DESCRIPTION="a refusal of a full plan keeps its idempotency key"
FILE="crates/ruum-api/src/error.rs"
PERL='s/e\.send_again \|\| e\.code\.is_full_plan\(\)/e.send_again/'
TESTS="-p ruum-testkit --test idempotency a_request_refused_for_a_full_plan_gives_its_key_up -- --exact"
PLACEHOLDER=0
