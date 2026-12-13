# An agent with max_role < Manage bypasses its scope cap when granting an API binding via its
# user's `granted_by` app role (card B-3b). Security rule (decision 0006-3): user right
# intersected with agent scope.
DESCRIPTION="agent with narrower scope escalates via granted_by app role"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/\.is_some_and\(\|s\| s\.max_role < Role::Manage\)/.is_some_and(|_| false)/'
TESTS="-p ruum-core --lib apps::bindings::tests::api_bindings_are_checked_then_wait_for_b3 -- --exact"
PLACEHOLDER=0
