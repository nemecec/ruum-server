# The supervisor listener gives launch data and tokens to a pod that differs from the one the
# driver sent (card SANDBOX-2, RUNTIME-1). Security rule: a pod that a holder of the runtime
# token changed after its create (another image, another mount) gets no value.
DESCRIPTION="a changed sandbox pod gets launch data and tokens"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if let Err\(what\) = pod::verify\(&self\.cfg, &want, &pod\) \{/if let Err(what) = pod::verify(\&self.cfg, \&want, \&pod) \&\& what.is_empty() {/'
TESTS="-p ruum-runtime --test kube a_sandbox_of_another_release_is_held_to_the_pod_it_was_made_as"
PLACEHOLDER=0
