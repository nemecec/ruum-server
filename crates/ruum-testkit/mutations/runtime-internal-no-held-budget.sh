# The internal gateway holds call bodies without the budget of held bytes (review of G-3c,
# finding 4). Rule: the bodies one tenant holds are bounded, so its calls cannot fill the
# runtime API's memory.
DESCRIPTION="internal gateway holds answers without the held-bytes budget"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/body\.push\(&chunk, cap, held\)\.map_err\(Upstream::Busy\)\?;/body.push(\&chunk, cap, \&mut crate::limits::Limiter::new(crate::limits::Caps::default()).hold(tenant)).map_err(Upstream::Busy)?;/'
TESTS="-p ruum-runtime-api --test t6_world calls::call_bodies_over_the_held_budget_are_refused_and_given_back -- --exact"
PLACEHOLDER=0
