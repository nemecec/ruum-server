# An approval is not bound to removed secrets (card APPROVER): the live version changes which
# secrets it uses between decision and use, and the approval is not marked stale.
DESCRIPTION="CHANGE_KEYS without secrets_removed"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/    "secrets_removed",\n//'
TESTS="-p ruum-core --lib apps::approvals::tests::a_request_names_removed_secrets_and_binds_them -- --exact"
PLACEHOLDER=0
