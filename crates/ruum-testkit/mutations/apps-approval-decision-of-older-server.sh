# A decision leaves the hash of the request as it is (card APPROVER, Kimi 1): then a use cannot tell
# that a server of the release before took the decision, without showing all that the request names.
DESCRIPTION="the decision does not change the bound hash"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/(fn decided_hash\(requested: &\[u8; 32\]\) -> \[u8; 32\] \{\n)/$1    return *requested;\n/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_decision_of_a_server_of_the_release_before_is_refused -- --exact"
PLACEHOLDER=0
