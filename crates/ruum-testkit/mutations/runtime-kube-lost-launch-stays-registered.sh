# A launch that registered its pod at the egress proxy after the end of its run leaves the
# registration there until its lease ends (card EGRESS-1; review of I6-1, change 1).
DESCRIPTION="a launch that lost its run leaves its egress registration"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/let back = self\.take_back\(&rec, &pod_n\);/let back = async { let _ = \&rec; };/'
TESTS="-p ruum-runtime --test kube a_launch_that_lost_its_run"
PLACEHOLDER=0
