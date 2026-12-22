# Names of the cluster are looked up, so the answers tell an app which exist (RUNTIME-6).
DESCRIPTION="the egress proxy looks up the cluster's own names"
FILE="crates/ruum-egress/src/policy.rs"
PERL='s/if internal_name\(name\) \{/if internal_name(name) \&\& name.is_empty() {/'
TESTS="-p ruum-egress internal_names"
PLACEHOLDER=0
