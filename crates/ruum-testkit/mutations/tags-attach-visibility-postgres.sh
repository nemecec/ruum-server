# The Postgres tag store skips tag visibility in attach and detach.
# Security rule: guests, scoped agents and share-link bearers attach or detach only tags they can
# see or made themselves; another tag is `not_found` (tags/mod.rs).
DESCRIPTION="Postgres TagStore::link skips tag visibility check"
FILE="crates/ruum-core/src/tags/postgres.rs"
PERL='s/(authz::require\(&\*self\.authz, &\*self\.nodes, ctx, node, Role::Edit\)\.await\?;)\s*self\.linkable\(ctx, tag\)\.await\?;/$1/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
