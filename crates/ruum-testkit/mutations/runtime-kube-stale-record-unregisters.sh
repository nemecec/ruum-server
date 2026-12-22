# An observation from an old record takes the internet from the running pod (backlog S-103).
DESCRIPTION="an old record removes the current pod's registration"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/&& !self\.unregister_earlier\(&rec, &old\)\.await/\&\& !self.unregister_recorded(\&rec, \&old).await/'
TESTS="-p ruum-runtime --test kube an_old_record_removes_only_the_old_registration"
PLACEHOLDER=0
