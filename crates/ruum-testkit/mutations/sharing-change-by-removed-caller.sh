# The in-memory `updateGrant` does not look again whether the caller is in the tenant (card PEOPLE).
DESCRIPTION="an in-memory removed caller still changes a grant"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/self\.check_caller\(ctx\)\.await\?;\s+let after = self\.rights_snapshot\(ctx, node\)\.await\?;/let after = before.clone(); let _ = (ctx, node);/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
