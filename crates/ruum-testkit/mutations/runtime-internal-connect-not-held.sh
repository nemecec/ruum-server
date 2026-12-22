# The internal gateway does not hold a call while the woken called app does not listen yet
# (card INT-COLD). Rule: a refused connection sent nothing to the app, so the call connects
# again within its deadline.
DESCRIPTION="internal gateway answers 502 at once while the woken app does not listen yet"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/Err\(e\) if e\.is_connect\(\) => Upstream::Failed\(e\),/Err(e) if false => Upstream::Failed(e),/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_call_to_a_scaled_to_zero_app_is_held_and_answers_200 -- --exact"
PLACEHOLDER=0
