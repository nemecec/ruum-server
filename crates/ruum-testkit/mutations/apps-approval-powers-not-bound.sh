# An approval is not bound to the powers of roles, the runtime and the source (card PUBLISH-2,
# WEB-1): the live side changes and the agent publishes something else than the person approved.
DESCRIPTION="CHANGE_KEYS without roles_changed, runtime and source"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    "roles_changed",\n    "runtime",\n    "source",\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::a_request_names_the_new_powers_of_a_role_and_binds_them -- --exact"
PLACEHOLDER=0
