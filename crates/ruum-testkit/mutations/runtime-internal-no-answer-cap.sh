# The internal gateway reads a streamed answer of a called app without a size cap (card G-3c,
# backlog T-255). Rule: an answer over the cap is a clear 502 for the caller, and the called
# app's connection is closed.
DESCRIPTION="internal gateway has no size cap on a streamed answer"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/if body\.len\(\) \+ chunk\.len\(\) > cap \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world calls::an_answer_over_the_size_cap_is_refused_and_its_connection_closed -- --exact"
PLACEHOLDER=0
