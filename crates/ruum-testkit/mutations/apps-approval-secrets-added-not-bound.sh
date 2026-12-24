# An approval is not bound to new secrets (card APPROVER): the live version drops a secret,
# and the approved version asks for it again although nobody approved that.
DESCRIPTION="CHANGE_KEYS without secrets_added"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    "secrets_added",\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::a_request_names_new_secrets_and_binds_them -- --exact"
PLACEHOLDER=0
