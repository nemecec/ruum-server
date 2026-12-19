# A call over the bound of held calls goes on asking the core while the called app wakes,
# without a held place (card INT-COLD; review of INT-COLD, required change 1). Rule: the held
# calls of one tenant are bounded also while the core answers `starting`; a call over the bound
# gets 503 "starting" at once.
DESCRIPTION="internal gateway holds a starting call over the bound of held calls"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/held_calls_full\(&a, which\);\n\s*break answer;/held_calls_full(&a, which);/'
TESTS="-p ruum-runtime-api --test t6_world cold::held_calls_are_bounded_per_tenant_while_the_app_wakes -- --exact"
PLACEHOLDER=0
