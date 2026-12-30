# The in-memory tag store skips tag visibility in attach and detach.
# Security rule: guests, scoped agents and share-link bearers attach or detach only tags they can
# see or made themselves; another tag is `not_found` (tags/mod.rs).
DESCRIPTION="MemoryTagStore attach and detach skip tag visibility check"
FILE="crates/ruum-core/src/tags/memory.rs"
PERL='s/(authz::require\(&\*self\.authz, &\*self\.nodes, ctx, node, Role::Edit\)\.await\?;)\s*self\.linkable\(ctx, tag\)\.await\?;/$1/g'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
