# BOUND_VERSION was not bumped with a new part of what the page shows (cards EVT-A and DB-GATE-2): a server
# of the release before would accept an approval during a rolling update by its own, older rules.
DESCRIPTION="BOUND_VERSION kept at version 4"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/b"ruum approval 5\\n"/b"ruum approval 4\\n"/'
TESTS="-p ruum-core --lib apps::approvals::tests::a_server_of_the_release_before_refuses_a_new_approval -- --exact"
PLACEHOLDER=0
