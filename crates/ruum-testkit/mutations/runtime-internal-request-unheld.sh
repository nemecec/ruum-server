# The internal gateway reads a caller's request body without counting it in the budget of held
# bytes (Kimi re-check of G-3c, finding 2). Rule: the bodies one tenant holds are bounded, also
# while they arrive.
DESCRIPTION="internal gateway reads request bodies outside the held-bytes budget"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/out\.push\(&chunk, MAX_CALL_BODY_BYTES, held\)/out.push(\&chunk, MAX_CALL_BODY_BYTES, \&mut crate::limits::Limiter::new(crate::limits::Caps::default()).hold(a.caller.tenant_id))/'
TESTS="-p ruum-runtime-api --test t6_world calls::call_bodies_over_the_held_budget_are_refused_and_given_back -- --exact"
PLACEHOLDER=0
