# The build program gives npm and the build's scripts the proxy address with the credential (Kimi
# review of EGRESS-1): a script that prints its environment puts it into the node's log.
DESCRIPTION="the scripts of a build get its egress credential"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/process\.env\[k\] = local;/process.env[k] = proxy;/'
TESTS="-p ruum-runtime --lib no_script_of_a_build_gets_its_credential"
PLACEHOLDER=0
