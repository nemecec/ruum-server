# A user names a folder that they cannot see as the scope of an agent (in-memory store; card
# FILES-SAFE, AUTHZ-6). Rule: a hidden node gives the same 404 as an unknown ID.
DESCRIPTION="the in-memory stores do not check view on the scope root"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/if !super::postgres::scope_root_visible\(self\.deps\.authz\.as_deref\(\), ctx, node\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib agents::tests::memory_a_scope_root_must_be_visible -- --exact"
PLACEHOLDER=0
