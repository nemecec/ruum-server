# The folder step copies a folder into itself (card PROVSAFE).
DESCRIPTION="a setup copies without an end"
FILE="crates/ruum-core/src/templates/setup.rs"
PERL='s/if inside\(s, ctx, parent, src\.id\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib templates::setup::tests::a_folder_step_never_copies_a_folder_into_itself -- --exact"
PLACEHOLDER=0
