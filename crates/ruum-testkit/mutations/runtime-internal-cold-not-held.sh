# The internal gateway does not hold a call while the core wakes the called app (card
# INT-COLD). Rule: a call to a called app that scaled to zero is held until the app listens,
# within the call's deadline, and answers.
DESCRIPTION="internal gateway answers 503 at once while the called app wakes"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/let ApiCallAnswer::Starting \{ held \} = &answer else \{/let ApiCallAnswer::Starting { held } = \&ApiCallAnswer::Denied else {/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_call_to_a_scaled_to_zero_app_is_held_and_answers_200 -- --exact"
PLACEHOLDER=0
