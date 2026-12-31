# The in-memory tag store lets an agent link a tag that it made, also while somebody else uses it out of
# the agent's sight.
# Security rule: an agent links a tag that it made only while it sees every item with it
# (tags/rules.rs, `sees_every`).
DESCRIPTION="The in-memory store does not ask whether the caller sees every item with the tag"
FILE="crates/ruum-core/src/tags/memory.rs"
PERL='s/rules::sees_every\(&\*self\.authz, &\*self\.nodes, ctx, &items\)\.await\?/{ let _ = \&items; true }/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
