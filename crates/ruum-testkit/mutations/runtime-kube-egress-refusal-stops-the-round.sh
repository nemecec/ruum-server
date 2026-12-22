# A registration that the egress proxy refuses stops the renewals of every other tenant in the round
# (card EGRESS-1): one tenant's app takes the internet from the others when their leases end.
DESCRIPTION="one refused registration stops the renewals of the other tenants"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if matches!\(r, Err\(RuntimeError::Unavailable \{ \.\. \}\)\) \{/if r.is_err() {/'
TESTS="-p ruum-runtime --test kube a_refused_registration_does_not_stop_the_others"
PLACEHOLDER=0
