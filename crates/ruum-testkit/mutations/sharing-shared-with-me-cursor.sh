# The cursor of "Shared with me" is not sealed.
# Security rule: a list cursor names nothing that the caller may not see; it is sealed and bound to
# the list, the tenant and the caller (sharing/rules.rs, `paging::seal_value`).
DESCRIPTION="the cursor of listSharedWithMe is not sealed"
FILE="crates/ruum-core/src/sharing/rules.rs"
PERL='s/crate::paging::seal_value\(key, SHARED_LIST, ctx, &shared_cursor\(at, node\)\)/{ let _ = (key, ctx); shared_cursor(at, node) }/'
TESTS="-p ruum-core --lib sharing::conformance"
PLACEHOLDER=0
