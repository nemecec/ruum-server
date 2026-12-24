# During a rollout a server of the release before takes the approval of a new request by its old rules
# (card PUBLISH-2): it does not compare the internet addresses and the scheduled jobs.
DESCRIPTION="the bound manifest hash has no version"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    h\.update\(BOUND_VERSION\);\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::a_server_of_the_release_before_refuses_a_new_approval -- --exact"
PLACEHOLDER=0
