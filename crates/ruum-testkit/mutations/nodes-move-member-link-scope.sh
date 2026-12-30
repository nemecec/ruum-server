# An agent carries member links to targets outside its scope into another folder.
# Security rule: the scope of the caller limits `Permission::Share` on the member-link targets of a
# moved or restored subtree (nodes/rules.rs).
DESCRIPTION="require_share_targets does not ask whether a target is inside the scope"
FILE="crates/ruum-core/src/nodes/rules.rs"
PERL='s/\s*&& authz::in_scope_subtree\(nodes, ctx, target\)\.await\?(\s*\{\s*continue;)/$1/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
