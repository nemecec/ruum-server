# The sweep renews a pod's registration from a record that its run's seal does not vouch for (card
# EGRESS-1, Kimi review 1, finding 3).
DESCRIPTION="a changed record renews a pod's registration"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if !self\.run_sealed\(cm, rec, &object\) \{/if !self.run_sealed(cm, rec, \&object) \&\& ip.is_empty() {/'
TESTS="-p ruum-runtime --test kube a_changed_record_registers_nothing"
PLACEHOLDER=0
