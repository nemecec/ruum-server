# BOUND_VERSION was not bumped when new CHANGE_KEYS were added (card APPROVER): a PUBLISH-2
# server during a rolling update would accept an approval without checking apis_changed or secrets.
DESCRIPTION="BOUND_VERSION kept at version 2"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/b"ruum approval 3\\n"/b"ruum approval 2\\n"/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_server_of_the_release_before_refuses_a_new_approval -- --exact"
PLACEHOLDER=0
