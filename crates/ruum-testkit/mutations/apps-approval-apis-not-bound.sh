# An approval is not bound to offered APIs (card APPROVER): the live version narrows or removes
# an API, and the approved version brings it back although nobody approved that.
DESCRIPTION="CHANGE_KEYS without apis_changed"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    "apis_changed",\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::a_request_names_offered_apis_and_binds_them -- --exact"
PLACEHOLDER=0
