# Moving or restoring a subtree into another folder skips the `share` check on its member-link
# targets.
# Security rule: moving or restoring a member link or a folder containing member links into
# another folder requires `Permission::Share` on every existing target (nodes/rules.rs).
DESCRIPTION="require_share_targets skips the share permission check on member-link targets"
FILE="crates/ruum-core/src/nodes/rules.rs"
PERL='s/if share(\s*&& cap == Some\(Role::Manage\))/if (share || true)$1/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
