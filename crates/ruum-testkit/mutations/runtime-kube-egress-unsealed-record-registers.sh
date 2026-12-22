# A pod is registered at the egress proxy from a record that its run's seal does not vouch for (card
# EGRESS-1, Kimi review 1, finding 3): a writer of ConfigMaps gives an app another tenant's name or a
# wider list for a minute.
DESCRIPTION="a changed record registers a pod at the egress proxy"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if !pod\.as_ref\(\)\.is_some_and\(\|p\| self\.run_sealed\(&cm, &rec, p\)\) \{/if !pod.as_ref().is_some_and(|p| self.run_sealed(\&cm, \&rec, p)) \&\& pod.is_none() {/'
TESTS="-p ruum-runtime --test kube a_changed_record_registers_nothing"
PLACEHOLDER=0
