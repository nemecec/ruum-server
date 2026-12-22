# The allow list of a record is outside the sealed digest (card EGRESS-1): a writer of ConfigMaps
# widens an app's internet.
DESCRIPTION="a changed allow list in a record is accepted"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/egress_allow: &rec\.egress_allow,/egress_allow: \&None,/'
TESTS="-p ruum-runtime --test kube a_record_without_its_allow_list_launches_nothing"
PLACEHOLDER=0
