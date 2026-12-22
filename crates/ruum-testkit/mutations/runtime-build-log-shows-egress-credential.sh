# The build log holds the build's credential at the egress proxy (card EGRESS-1, Kimi review 1,
# finding 5): it goes into the deployment's messages.
DESCRIPTION="a build log shows the build's egress credential"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/l\.push_bytes\(&egress\.redact\(&b\)\);/{ let _ = egress; l.push_bytes(\&b); }/'
TESTS="-p ruum-runtime --lib a_build_starts_once_its_internet_is_open"
PLACEHOLDER=0
