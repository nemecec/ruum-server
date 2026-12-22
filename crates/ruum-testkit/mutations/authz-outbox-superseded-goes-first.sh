# A row that is tried again does not look at the rows after the pass (Kimi, TREE1-RC-1). Security
# rule: an old move never takes effect while a later one waits, not even for a moment.
DESCRIPTION="a late try sends what a later row took back"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if !names\.0\.is_empty\(\) \|\| !names\.1\.is_empty\(\) \{/if names.0.len() == usize::MAX {/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_superseded_update_is_never_sent -- --exact"
PLACEHOLDER=0
