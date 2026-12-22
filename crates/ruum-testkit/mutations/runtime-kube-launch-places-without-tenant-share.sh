# The launches in work have no bound per tenant (card SANDBOX-2, independent Kimi review finding 1).
# Rule: one tenant's launches that hang never take every place of the process, so another
# tenant's sandbox still gets its launch data.
DESCRIPTION="one tenant can take every launch place"
FILE="crates/ruum-runtime/src/kube/places.rs"
PERL='s/Some\(_\) => self\.places\.tenant,/Some(_) => usize::MAX,/'
TESTS="-p ruum-runtime --test kube one_tenants_slow_launches_leave_places_for_the_others"
PLACEHOLDER=0
