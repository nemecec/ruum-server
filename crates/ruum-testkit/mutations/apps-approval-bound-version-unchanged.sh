# BOUND_VERSION was not bumped with a new check of a use (card EVT-A): a server of the release before
# would accept an approval during a rolling update without the refusal of events that nobody saw.
DESCRIPTION="BOUND_VERSION kept at version 3"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/b"ruum approval 4\\n"/b"ruum approval 3\\n"/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_server_of_the_release_before_refuses_a_new_approval -- --exact"
PLACEHOLDER=0
